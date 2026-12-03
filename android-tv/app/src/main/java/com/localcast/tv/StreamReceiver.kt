package com.localcast.tv

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.os.Process
import android.util.Log
import android.view.Surface
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.io.OutputStreamWriter
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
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
                try {
                    client.receiveBufferSize = 512 * 1024
                } catch (_: Exception) {}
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

    private fun createAndStartDecoder(hs: StartHandshake, surface: Surface): MediaCodec {
        val configs = listOf<Pair<String, () -> MediaFormat>>(
            "low-latency+operating-rate" to {
                MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, hs.width, hs.height).apply {
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 4 * 1024 * 1024)
                    setInteger(MediaFormat.KEY_PRIORITY, 0)
                    setInteger(MediaFormat.KEY_OPERATING_RATE, maxOf(hs.fps, 60))
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                    }
                }
            },
            "low-latency-standard" to {
                MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, hs.width, hs.height).apply {
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 2 * 1024 * 1024)
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                    }
                }
            },
            "basic-compatible" to {
                MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, hs.width, hs.height)
            }
        )

        var lastError: Exception? = null
        for ((label, formatBuilder) in configs) {
            var candidate: MediaCodec? = null
            try {
                candidate = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
                candidate.configure(formatBuilder(), surface, null, 0)
                candidate.start()
                Log.i(TAG, "MediaCodec started with profile=$label (${hs.width}x${hs.height}@${hs.fps})")
                return candidate
            } catch (e: Exception) {
                lastError = e
                Log.w(TAG, "MediaCodec profile=$label failed: ${e.message}")
                try {
                    candidate?.release()
                } catch (_: Exception) {}
            }
        }
        throw lastError ?: IllegalStateException("Failed to initialize H.264 MediaCodec")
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
        var audioThread: Thread? = null
        var stopReason = "Stream ended"

        try {
            try {
                Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY)
            } catch (_: Exception) {}

            val bufferedIn = BufferedInputStream(socket.getInputStream(), 512 * 1024)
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
                stopReason = "Failed to prepare video surface"
                return
            }

            // Initialize hardware H.264 MediaCodec with progressive compatibility fallbacks
            codec = createAndStartDecoder(hs, surface)

            // Drain decoded frames to Surface on a dedicated high-priority thread
            // with adaptive VSync frame pacing (~16ms jitter buffer) so Wi-Fi bursts
            // display at smooth, uniform intervals instead of double-frame / skipped-frame judder.
            val activeCodec = codec
            drainThread = Thread({
                try {
                    Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY)
                } catch (_: Exception) {}
                val bufInfo = MediaCodec.BufferInfo()
                val targetJitterNs = 16_000_000L // ~1 frame at 60Hz absorbs Wi-Fi micro-jitter
                val maxAheadNs = 80_000_000L
                val maxBehindNs = -10_000_000L
                var baseOffsetNs = Long.MIN_VALUE
                var lastPtsNs = Long.MIN_VALUE

                while (sessionActive.get()) {
                    try {
                        val outIdx = activeCodec.dequeueOutputBuffer(bufInfo, 10_000)
                        if (outIdx >= 0) {
                            val nowNs = System.nanoTime()
                            val ptsNs = bufInfo.presentationTimeUs * 1000L

                            if (ptsNs <= 0L) {
                                activeCodec.releaseOutputBuffer(outIdx, true)
                                continue
                            }

                            if (baseOffsetNs == Long.MIN_VALUE || (lastPtsNs != Long.MIN_VALUE && ptsNs < lastPtsNs)) {
                                baseOffsetNs = (nowNs + targetJitterNs) - ptsNs
                            }
                            lastPtsNs = ptsNs

                            var renderTimeNs = ptsNs + baseOffsetNs
                            val leadNs = renderTimeNs - nowNs

                            if (leadNs < maxBehindNs || leadNs > maxAheadNs) {
                                // Resync cleanly after a network stall or idle pause without freezing
                                baseOffsetNs = (nowNs + targetJitterNs) - ptsNs
                                renderTimeNs = nowNs + targetJitterNs
                            } else {
                                // Gently track PC <-> TV clock drift (1% EMA) to keep latency locked
                                val desiredOffsetNs = (nowNs + targetJitterNs) - ptsNs
                                baseOffsetNs += (desiredOffsetNs - baseOffsetNs) / 100L
                                renderTimeNs = ptsNs + baseOffsetNs
                            }

                            activeCodec.releaseOutputBuffer(outIdx, renderTimeNs)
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

            // Initialize low-latency PCM AudioTrack on its own thread so audio writes
            // can NEVER block TCP reading or video decoding.
            val audioQueue: ArrayBlockingQueue<ByteArray>? = if (hs.audioEnabled) {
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

                val track = builder.build().apply { play() }
                audioTrack = track
                val queue = ArrayBlockingQueue<ByteArray>(16)
                audioThread = Thread({
                    try {
                        Process.setThreadPriority(Process.THREAD_PRIORITY_AUDIO)
                    } catch (_: Exception) {}
                    while (sessionActive.get() && running.get()) {
                        try {
                            val pcm = queue.poll(50, TimeUnit.MILLISECONDS) ?: continue
                            track.write(pcm, 0, pcm.size)
                        } catch (_: InterruptedException) {
                            break
                        } catch (e: Exception) {
                            Log.w(TAG, "Audio playback warning: ${e.message}")
                            break
                        }
                    }
                }, "LocalCast-AudioPlay").apply {
                    isDaemon = true
                    start()
                }
                queue
            } else {
                null
            }

            // Read binary frames loop with reusable buffer (avoids per-frame GC pauses)
            val dataIn = DataInputStream(bufferedIn)
            val frame = ReusableMediaFrame(256 * 1024)
            var awaitingKeyframe = true

            while (sessionActive.get() && running.get()) {
                readMediaFrameInto(dataIn, frame)
                when (frame.type) {
                    Protocol.FRAME_TYPE_VIDEO -> {
                        if (frame.length == 0) continue
                        if (awaitingKeyframe) {
                            if (!isH264Keyframe(frame.payload, frame.length)) {
                                continue
                            }
                            awaitingKeyframe = false
                        }

                        // Wait for an available decoder input buffer instead of dropping P-frames
                        // (dropping any H.264 P-frame corrupts the picture until the next IDR).
                        var inIdx = -1
                        while (sessionActive.get() && running.get() && inIdx < 0) {
                            inIdx = codec.dequeueInputBuffer(10_000)
                        }
                        if (inIdx >= 0) {
                            val inputBuf = codec.getInputBuffer(inIdx)
                            if (inputBuf != null && inputBuf.capacity() >= frame.length) {
                                inputBuf.clear()
                                inputBuf.put(frame.payload, 0, frame.length)
                                codec.queueInputBuffer(inIdx, 0, frame.length, frame.ptsUs, 0)
                            } else {
                                // Return buffer unused and resync cleanly on the next IDR keyframe
                                codec.queueInputBuffer(inIdx, 0, 0, 0, 0)
                                awaitingKeyframe = true
                                Log.w(TAG, "Video frame (${frame.length} B) exceeded codec input capacity; awaiting keyframe")
                            }
                        }
                    }
                    Protocol.FRAME_TYPE_AUDIO -> {
                        if (audioQueue != null && frame.length > 0) {
                            val pcmCopy = frame.payload.copyOf(frame.length)
                            if (!audioQueue.offer(pcmCopy)) {
                                // Drop oldest stale audio chunk rather than blocking video
                                audioQueue.poll()
                                audioQueue.offer(pcmCopy)
                            }
                        }
                    }
                    Protocol.FRAME_TYPE_STOP -> {
                        stopReason = "Sender stopped the stream"
                        break
                    }
                    Protocol.FRAME_TYPE_PING -> {
                        // Keepalive, ignore
                    }
                }
            }
        } catch (e: Exception) {
            Log.e(TAG, "Stream closed: ${e.message}", e)
            stopReason = "Connection lost"
        } finally {
            sessionActive.set(false)
            try {
                drainThread?.interrupt()
            } catch (_: Exception) {}
            try {
                audioThread?.interrupt()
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
