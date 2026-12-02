package com.localcast.tv

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import android.view.Surface
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.io.OutputStreamWriter
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.atomic.AtomicBoolean

interface StreamCallbacks {
    fun onStreamStarted(senderName: String, width: Int, height: Int)
    fun onStreamStopped(reason: String)
    fun getSurface(): Surface?
}

/**
 * Listens on TCP 53320, performs LocalCast handshake, decodes H.264 Annex-B frames
 * directly to the Android TV Surface via hardware MediaCodec, and plays 48kHz PCM via AudioTrack.
 */
class StreamReceiver(private val callbacks: StreamCallbacks) {
    private val running = AtomicBoolean(false)
    private val sessionActive = AtomicBoolean(false)
    private var serverSocket: ServerSocket? = null
    private var activeClientSocket: Socket? = null
    private var serverThread: Thread? = null

    fun start() {
        if (running.getAndSet(true)) return
        serverThread = Thread({
            listenLoop()
        }, "LocalCast-TCPServer").apply {
            isDaemon = true
            start()
        }
    }

    fun stopCurrentSession() {
        sessionActive.set(false)
        try {
            activeClientSocket?.close()
        } catch (_: Exception) {}
    }

    fun stop() {
        running.set(false)
        stopCurrentSession()
        try {
            serverSocket?.close()
        } catch (_: Exception) {}
        serverThread?.interrupt()
        serverThread = null
    }

    private fun listenLoop() {
        try {
            val server = ServerSocket(Protocol.STREAM_PORT).apply {
                reuseAddress = true
            }
            serverSocket = server
            Log.i(TAG, "Listening on TCP port ${Protocol.STREAM_PORT}")

            while (running.get()) {
                val client = try {
                    server.accept()
                } catch (e: Exception) {
                    if (!running.get()) break
                    Log.w(TAG, "Accept error: ${e.message}")
                    continue
                }

                client.tcpNoDelay = true
                activeClientSocket = client
                sessionActive.set(true)
                handleClient(client)
                activeClientSocket = null
                sessionActive.set(false)
            }
        } catch (e: Exception) {
            Log.e(TAG, "Server error: ${e.message}", e)
        }
    }

    private fun readUtf8Line(input: BufferedInputStream): String {
        val baos = ByteArrayOutputStream()
        while (true) {
            val b = input.read()
            if (b == -1) break
            if (b == '\n'.code) break
            if (b != '\r'.code) baos.write(b)
            if (baos.size() > 16384) break
        }
        return baos.toString("UTF-8")
    }

    private fun handleClient(socket: Socket) {
        var codec: MediaCodec? = null
        var audioTrack: AudioTrack? = null
        var drainThread: Thread? = null
        var stopReason = "Yayın sonlandı"

        try {
            val bufferedIn = BufferedInputStream(socket.getInputStream(), 256 * 1024)
            val handshakeLine = readUtf8Line(bufferedIn)
            if (handshakeLine.isEmpty()) {
                return
            }

            val hs = StartHandshake.fromJson(handshakeLine)
            Log.i(TAG, "Handshake from ${hs.senderName}: ${hs.width}x${hs.height}@${hs.fps} audio=${hs.audioEnabled}")

            // Reply OK immediately
            val reply = JSONObject().put("type", "ok").toString() + "\n"
            val writer = OutputStreamWriter(socket.getOutputStream(), Charsets.UTF_8)
            writer.write(reply)
            writer.flush()

            // Switch UI to SurfaceView and wait briefly for surface if needed
            callbacks.onStreamStarted(hs.senderName, hs.width, hs.height)
            var surface: Surface? = null
            for (i in 0 until 40) {
                surface = callbacks.getSurface()
                if (surface != null && surface.isValid) break
                Thread.sleep(25)
            }
            if (surface == null || !surface.isValid) {
                stopReason = "Video yüzeyi hazırlanamadı"
                return
            }

            // Initialize hardware H.264 MediaCodec
            val format = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, hs.width, hs.height).apply {
                setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 2 * 1024 * 1024)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                }
            }
            codec = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC).apply {
                configure(format, surface, null, 0)
                start()
            }

            // Drain decoded frames to Surface on a dedicated thread
            val activeCodec = codec
            drainThread = Thread({
                val bufInfo = MediaCodec.BufferInfo()
                while (sessionActive.get()) {
                    try {
                        val outIdx = activeCodec.dequeueOutputBuffer(bufInfo, 10_000)
                        if (outIdx >= 0) {
                            // render = true immediately displays on SurfaceView with minimal latency
                            activeCodec.releaseOutputBuffer(outIdx, true)
                        }
                    } catch (_: IllegalStateException) {
                        break
                    } catch (e: Exception) {
                        Log.w(TAG, "Decoder drain warning: ${e.message}")
                        break
                    }
                }
            }, "LocalCast-VideoDrain").apply {
                isDaemon = true
                start()
            }

            // Initialize low-latency PCM AudioTrack if audio is enabled
            if (hs.audioEnabled) {
                val channelMask = if (hs.audioChannels == 1) {
                    AudioFormat.CHANNEL_OUT_MONO
                } else {
                    AudioFormat.CHANNEL_OUT_STEREO
                }
                val minBuf = AudioTrack.getMinBufferSize(
                    hs.audioSampleRate,
                    channelMask,
                    AudioFormat.ENCODING_PCM_16BIT
                )
                val builder = AudioTrack.Builder()
                    .setAudioAttributes(
                        AudioAttributes.Builder()
                            .setUsage(AudioAttributes.USAGE_MEDIA)
                            .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                            .build()
                    )
                    .setAudioFormat(
                        AudioFormat.Builder()
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setSampleRate(hs.audioSampleRate)
                            .setChannelMask(channelMask)
                            .build()
                    )
                    .setBufferSizeInBytes(maxOf(minBuf * 2, 16384))
                    .setTransferMode(AudioTrack.MODE_STREAM)

                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    builder.setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
                }

                audioTrack = builder.build().apply { play() }
            }

            // Read binary frames loop
            val dataIn = DataInputStream(bufferedIn)
            while (sessionActive.get() && running.get()) {
                val frame = readMediaFrame(dataIn)
                when (frame.type) {
                    Protocol.FRAME_TYPE_VIDEO -> {
                        val inIdx = codec.dequeueInputBuffer(15_000)
                        if (inIdx >= 0) {
                            val inputBuf = codec.getInputBuffer(inIdx)
                            inputBuf?.clear()
                            inputBuf?.put(frame.payload)
                            codec.queueInputBuffer(inIdx, 0, frame.payload.size, frame.ptsUs, 0)
                        }
                    }
                    Protocol.FRAME_TYPE_AUDIO -> {
                        audioTrack?.write(frame.payload, 0, frame.payload.size)
                    }
                    Protocol.FRAME_TYPE_STOP -> {
                        stopReason = "Gönderici yayını durdurdu"
                        break
                    }
                    Protocol.FRAME_TYPE_PING -> {
                        // Keepalive, ignore
                    }
                }
            }
        } catch (e: Exception) {
            Log.i(TAG, "Stream closed: ${e.message}")
            stopReason = "Bağlantı kesildi"
        } finally {
            sessionActive.set(false)
            try {
                drainThread?.interrupt()
            } catch (_: Exception) {}
            try {
                codec?.stop()
                codec?.release()
            } catch (_: Exception) {}
            try {
                audioTrack?.stop()
                audioTrack?.release()
            } catch (_: Exception) {}
            try {
                socket.close()
            } catch (_: Exception) {}

            callbacks.onStreamStopped(stopReason)
        }
    }

    companion object {
        private const val TAG = "LocalCastStream"
    }
}
