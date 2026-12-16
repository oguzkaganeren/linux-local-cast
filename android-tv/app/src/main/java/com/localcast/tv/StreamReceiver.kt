package com.localcast.tv

import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaCodecList
import android.media.MediaFormat
import android.net.wifi.WifiManager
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

private class PooledPacket(initialCapacity: Int) {
    var ptsUs: Long = 0L
    var length: Int = 0
    var data: ByteArray = ByteArray(initialCapacity)

    fun ensureCapacity(required: Int) {
        if (required > data.size) {
            val newCap = maxOf(required, data.size * 2).coerceAtMost(Protocol.MAX_FRAME_SIZE)
            data = ByteArray(newCap)
        }
    }
}

/**
 * Listens on TCP 53320, performs LocalCast handshake, decodes H.264/H.265 Annex-B frames
 * directly to the Android TV Surface via hardware MediaCodec, and plays 48kHz PCM via AudioTrack.
 */
class StreamReceiver(
    private val context: Context,
    private val callbacks: StreamCallbacks
) {
    private val running = AtomicBoolean(false)
    private val sessionActive = AtomicBoolean(false)
    @Volatile
    private var serverSocket: ServerSocket? = null
    @Volatile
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

    private fun acquireLowLatencyWifiLock(): WifiManager.WifiLock? {
        return try {
            val wifiMgr = context.applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
                ?: return null
            val mode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                WifiManager.WIFI_MODE_FULL_LOW_LATENCY
            } else {
                @Suppress("DEPRECATION")
                WifiManager.WIFI_MODE_FULL_HIGH_PERF
            }
            wifiMgr.createWifiLock(mode, "LocalCastStream").apply {
                setReferenceCounted(false)
                acquire()
            }
        } catch (e: Exception) {
            Log.w(TAG, "WifiLock unavailable: ${e.message}")
            null
        }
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

                if (!sessionActive.compareAndSet(false, true)) {
                    // Reject concurrent sender immediately as documented in PROTOCOL.md
                    Thread({
                        try {
                            client.soTimeout = 2_000
                            sendJsonReply(client, "error", "Already receiving from another device")
                        } catch (_: Exception) {
                        } finally {
                            try {
                                client.close()
                            } catch (_: Exception) {}
                        }
                    }, "LocalCast-RejectBusy").apply {
                        isDaemon = true
                        start()
                    }
                    continue
                }

                client.tcpNoDelay = true
                try {
                    client.receiveBufferSize = 1024 * 1024
                } catch (_: Exception) {}
                try {
                    client.trafficClass = 0xB8 // DSCP EF for Wi-Fi WMM low-latency priority
                } catch (_: Exception) {}
                activeClientSocket = client
                Thread({
                    handleClient(client)
                }, "LocalCast-Client").apply {
                    isDaemon = true
                    start()
                }
            }
        } catch (e: Exception) {
            Log.e(TAG, "Server error: ${e.message}", e)
        }
    }

    private fun sendJsonReply(socket: Socket, type: String, reason: String? = null) {
        val obj = JSONObject().put("type", type)
        if (reason != null) {
            obj.put("reason", reason)
        }
        val writer = OutputStreamWriter(socket.getOutputStream(), Charsets.UTF_8)
        writer.write(obj.toString() + "\n")
        writer.flush()
    }

    private fun findPreferredHardwareDecoderName(mimeType: String): String? {
        return try {
            val infos = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
            val hw = infos.firstOrNull { info ->
                if (info.isEncoder) return@firstOrNull false
                if (!info.supportedTypes.any { it.equals(mimeType, ignoreCase = true) }) {
                    return@firstOrNull false
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    info.isHardwareAccelerated
                } else {
                    val lower = info.name.lowercase()
                    !lower.startsWith("omx.google.") && !lower.startsWith("c2.android.") && !lower.contains("sw")
                }
            }
            hw?.name
        } catch (e: Exception) {
            Log.w(TAG, "Decoder enumeration failed: ${e.message}")
            null
        }
    }

    private fun createAndStartDecoder(hs: StartHandshake, surface: Surface): MediaCodec {
        val mimeType = if (hs.isHevc) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        val preferredHwName = findPreferredHardwareDecoderName(mimeType)

        val configs = listOf<Pair<String, () -> MediaFormat>>(
            "ultra-low-latency-hw" to {
                MediaFormat.createVideoFormat(mimeType, hs.width, hs.height).apply {
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 4 * 1024 * 1024)
                    setInteger(MediaFormat.KEY_PRIORITY, 0)
                    // Hint VPU clock governor to run at max decode rate (minimizes per-frame decode time)
                    setInteger(MediaFormat.KEY_OPERATING_RATE, Short.MAX_VALUE.toInt())
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                    }
                    // Safe vendor low-latency extensions (ignored or rejected cleanly by fallback)
                    setInteger("vendor.qti-ext-dec-low-latency.enable", 1)
                    setInteger("vendor.rtc-ext-dec-low-latency.enable", 1)
                    setInteger("vendor.low-latency.enable", 1)
                }
            },
            "low-latency+operating-rate" to {
                MediaFormat.createVideoFormat(mimeType, hs.width, hs.height).apply {
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 4 * 1024 * 1024)
                    setInteger(MediaFormat.KEY_PRIORITY, 0)
                    setInteger(MediaFormat.KEY_OPERATING_RATE, maxOf(hs.fps * 2, 120))
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                    }
                }
            },
            "low-latency-standard" to {
                MediaFormat.createVideoFormat(mimeType, hs.width, hs.height).apply {
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 2 * 1024 * 1024)
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                    }
                }
            },
            "basic-compatible" to {
                MediaFormat.createVideoFormat(mimeType, hs.width, hs.height)
            }
        )

        var lastError: Exception? = null
        val decoderCreators = buildList<Pair<String, () -> MediaCodec>> {
            if (preferredHwName != null) {
                add(preferredHwName to { MediaCodec.createByCodecName(preferredHwName) })
            }
            add("default($mimeType)" to { MediaCodec.createDecoderByType(mimeType) })
        }

        for ((codecLabel, creator) in decoderCreators) {
            for ((profileLabel, formatBuilder) in configs) {
                var candidate: MediaCodec? = null
                try {
                    candidate = creator()
                    candidate.configure(formatBuilder(), surface, null, 0)
                    candidate.start()
                    Log.i(
                        TAG,
                        "MediaCodec started: codec=$codecLabel profile=$profileLabel " +
                            "(${hs.videoCodec} ${hs.width}x${hs.height}@${hs.fps} lowLatency=${hs.lowLatency})"
                    )
                    return candidate
                } catch (e: Exception) {
                    lastError = e
                    Log.w(TAG, "MediaCodec codec=$codecLabel profile=$profileLabel failed: ${e.message}")
                    try {
                        candidate?.release()
                    } catch (_: Exception) {}
                }
            }
        }
        throw lastError ?: IllegalStateException("Failed to initialize ${hs.videoCodec} MediaCodec")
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
        var feedThread: Thread? = null
        var drainThread: Thread? = null
        var audioThread: Thread? = null
        var wifiLock: WifiManager.WifiLock? = null
        var stopReason = "Stream ended"
        var streamStartedNotified = false

        try {
            try {
                Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY)
            } catch (_: Exception) {}

            // Prevent Slowloris / stalled handshake from holding the session indefinitely
            socket.soTimeout = HANDSHAKE_TIMEOUT_MS

            val bufferedIn = BufferedInputStream(socket.getInputStream(), 512 * 1024)
            val handshakeLine = readUtf8Line(bufferedIn)
            if (handshakeLine.isEmpty()) {
                return
            }

            val hs = try {
                StartHandshake.fromJson(handshakeLine)
            } catch (e: Exception) {
                Log.w(TAG, "Rejected invalid handshake: ${e.message}")
                try {
                    sendJsonReply(socket, "error", e.message ?: "Invalid handshake")
                } catch (_: Exception) {}
                return
            }
            Log.i(
                TAG,
                "Handshake from ${hs.senderName}: ${hs.width}x${hs.height}@${hs.fps} " +
                    "codec=${hs.videoCodec} lowLatency=${hs.lowLatency} audio=${hs.audioEnabled}"
            )

            // Switch UI to SurfaceView and prepare hardware decoder BEFORE replying OK,
            // so initialization failures (e.g. unsupported H.265) return a clean JSON error to the sender.
            callbacks.onStreamStarted(hs.senderName, hs.width, hs.height)
            streamStartedNotified = true
            var surface: Surface? = null
            for (i in 0 until 40) {
                surface = callbacks.getSurface()
                if (surface != null && surface.isValid) break
                Thread.sleep(25)
            }
            if (surface == null || !surface.isValid) {
                stopReason = "Failed to prepare video surface"
                try {
                    sendJsonReply(socket, "error", stopReason)
                } catch (_: Exception) {}
                return
            }

            // Lock TV display cadence to stream FPS on Android 11+ (prevents 59.94/50Hz judder)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                try {
                    surface.setFrameRate(
                        hs.fps.toFloat(),
                        Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE
                    )
                } catch (e: Exception) {
                    Log.d(TAG, "setFrameRate hint ignored: ${e.message}")
                }
            }

            // Initialize hardware H.264/H.265 MediaCodec with progressive compatibility fallbacks
            codec = try {
                createAndStartDecoder(hs, surface)
            } catch (e: Exception) {
                stopReason = "Failed to initialize ${hs.videoCodec} decoder: ${e.message}"
                try {
                    sendJsonReply(socket, "error", stopReason)
                } catch (_: Exception) {}
                return
            }

            // Keep Android TV Wi-Fi radio out of 802.11 Power Save Mode during active streaming
            wifiLock = acquireLowLatencyWifiLock()

            // Reply OK once surface and decoder are ready, then switch to active stream timeout
            sendJsonReply(socket, "ok")
            socket.soTimeout = STREAM_TIMEOUT_MS

            val activeCodec = codec

            // Zero-GC packet pool + bounded queue decoupling TCP reading from MediaCodec input.
            // This ensures TCP drains immediately and audio packets behind video never stall.
            val videoQueue = ArrayBlockingQueue<PooledPacket>(6)
            val videoPool = ArrayBlockingQueue<PooledPacket>(8)
            repeat(8) { videoPool.offer(PooledPacket(256 * 1024)) }

            feedThread = Thread({
                try {
                    Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY)
                } catch (_: Exception) {}
                var awaitingKeyframe = true

                while (sessionActive.get() && running.get()) {
                    val pkt = try {
                        videoQueue.poll(25, TimeUnit.MILLISECONDS)
                    } catch (_: InterruptedException) {
                        break
                    } ?: continue

                    try {
                        if (pkt.length <= 0) continue
                        if (awaitingKeyframe) {
                            if (!isVideoKeyframe(pkt.data, pkt.length, hs.isHevc)) {
                                continue
                            }
                            awaitingKeyframe = false
                        }

                        // Wait for an available decoder input buffer instead of dropping P-frames
                        // (dropping any encoded P-frame corrupts the picture until the next IDR).
                        var inIdx = -1
                        while (sessionActive.get() && running.get() && inIdx < 0) {
                            inIdx = activeCodec.dequeueInputBuffer(10_000)
                        }
                        if (inIdx >= 0) {
                            val inputBuf = activeCodec.getInputBuffer(inIdx)
                            if (inputBuf != null && inputBuf.capacity() >= pkt.length) {
                                inputBuf.clear()
                                inputBuf.put(pkt.data, 0, pkt.length)
                                activeCodec.queueInputBuffer(inIdx, 0, pkt.length, pkt.ptsUs, 0)
                            } else {
                                activeCodec.queueInputBuffer(inIdx, 0, 0, 0, 0)
                                awaitingKeyframe = true
                                Log.w(
                                    TAG,
                                    "Video frame (${pkt.length} B) exceeded codec input capacity; awaiting keyframe"
                                )
                            }
                        }
                    } catch (_: IllegalStateException) {
                        sessionActive.set(false)
                        break
                    } catch (e: Exception) {
                        Log.w(TAG, "Decoder feed warning: ${e.message}")
                        sessionActive.set(false)
                        break
                    } finally {
                        videoPool.offer(pkt)
                    }
                }
            }, "LocalCast-VideoFeed").apply {
                isDaemon = true
                start()
            }

            // Drain decoded frames to Surface on a dedicated high-priority thread.
            // Crucially: drains all immediately ready frames and drops older queued decoded
            // frames on burst catch-up so SurfaceFlinger never starves MediaCodec's buffer pool
            // and visual latency stays locked to real-time during games.
            drainThread = Thread({
                try {
                    Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY)
                } catch (_: Exception) {}
                val bufInfo = MediaCodec.BufferInfo()
                val nextInfo = MediaCodec.BufferInfo()
                val targetJitterNs = 12_000_000L // Tight 12ms jitter absorption in Smooth mode
                val maxAheadNs = 65_000_000L
                val maxBehindNs = -10_000_000L
                var baseOffsetNs = Long.MIN_VALUE
                var lastPtsNs = Long.MIN_VALUE

                while (sessionActive.get()) {
                    try {
                        var outIdx = activeCodec.dequeueOutputBuffer(bufInfo, 10_000)
                        if (outIdx < 0) continue

                        var latestPtsUs = bufInfo.presentationTimeUs

                        // If multiple decoded frames are already ready simultaneously (e.g., after a
                        // brief Wi-Fi burst), drop stale older frames and render only the freshest one.
                        while (sessionActive.get()) {
                            val newerIdx = activeCodec.dequeueOutputBuffer(nextInfo, 0)
                            if (newerIdx >= 0) {
                                activeCodec.releaseOutputBuffer(outIdx, false)
                                outIdx = newerIdx
                                latestPtsUs = nextInfo.presentationTimeUs
                            } else {
                                break
                            }
                        }

                        if (hs.lowLatency) {
                            // Game mode: present immediately on next VSync with zero extra delay
                            activeCodec.releaseOutputBuffer(outIdx, true)
                        } else {
                            // Smooth mode: gentle VSync timestamp pacing to absorb Wi-Fi jitter
                            val nowNs = System.nanoTime()
                            val ptsNs = latestPtsUs * 1000L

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
                                baseOffsetNs = (nowNs + targetJitterNs) - ptsNs
                                renderTimeNs = nowNs + targetJitterNs
                            } else {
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

            // Initialize low-latency PCM AudioTrack on its own thread with a zero-GC buffer pool.
            val audioQueue: ArrayBlockingQueue<PooledPacket>?
            val audioPool: ArrayBlockingQueue<PooledPacket>?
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
                val targetAudioBuf = if (hs.lowLatency) {
                    maxOf(minBuf, 4096)
                } else {
                    maxOf(minBuf * 2, 12288)
                }
                val audioAttrs = if (hs.lowLatency) {
                    AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_GAME)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
                        .build()
                } else {
                    AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                        .build()
                }
                val builder = AudioTrack.Builder()
                    .setAudioAttributes(audioAttrs)
                    .setAudioFormat(
                        AudioFormat.Builder()
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setSampleRate(hs.audioSampleRate)
                            .setChannelMask(channelMask)
                            .build()
                    )
                    .setBufferSizeInBytes(targetAudioBuf)
                    .setTransferMode(AudioTrack.MODE_STREAM)

                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    builder.setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
                }

                val track = builder.build().apply { play() }
                audioTrack = track
                val queue = ArrayBlockingQueue<PooledPacket>(6)
                val pool = ArrayBlockingQueue<PooledPacket>(8)
                repeat(8) { pool.offer(PooledPacket(8 * 1024)) }
                audioQueue = queue
                audioPool = pool

                audioThread = Thread({
                    try {
                        Process.setThreadPriority(Process.THREAD_PRIORITY_AUDIO)
                    } catch (_: Exception) {}
                    while (sessionActive.get() && running.get()) {
                        val pkt = try {
                            queue.poll(50, TimeUnit.MILLISECONDS)
                        } catch (_: InterruptedException) {
                            break
                        } ?: continue
                        try {
                            track.write(pkt.data, 0, pkt.length)
                        } catch (e: Exception) {
                            Log.w(TAG, "Audio playback warning: ${e.message}")
                            break
                        } finally {
                            pool.offer(pkt)
                        }
                    }
                }, "LocalCast-AudioPlay").apply {
                    isDaemon = true
                    start()
                }
            } else {
                audioQueue = null
                audioPool = null
            }

            // Read binary frames directly into zero-GC pooled packets
            val dataIn = DataInputStream(bufferedIn)
            var scratchSkipBuf = ByteArray(16 * 1024)

            while (sessionActive.get() && running.get()) {
                val frameType = dataIn.readByte()
                val ptsUs = dataIn.readLong()
                val length = dataIn.readInt()
                val maxAllowed = if (frameType == Protocol.FRAME_TYPE_AUDIO) {
                    Protocol.MAX_AUDIO_FRAME_SIZE
                } else {
                    Protocol.MAX_FRAME_SIZE
                }
                if (length < 0 || length > maxAllowed) {
                    throw java.io.IOException("Invalid frame length: $length (max $maxAllowed)")
                }

                when (frameType) {
                    Protocol.FRAME_TYPE_VIDEO -> {
                        if (length == 0) continue
                        val pkt = videoPool.poll() ?: PooledPacket(maxOf(length, 256 * 1024))
                        pkt.ensureCapacity(length)
                        dataIn.readFully(pkt.data, 0, length)
                        pkt.ptsUs = ptsUs
                        pkt.length = length
                        var queued = false
                        while (sessionActive.get() && running.get() && !queued) {
                            queued = videoQueue.offer(pkt, 50, TimeUnit.MILLISECONDS)
                        }
                        if (!queued) {
                            videoPool.offer(pkt)
                        }
                    }
                    Protocol.FRAME_TYPE_AUDIO -> {
                        if (audioQueue != null && audioPool != null && length > 0) {
                            val pkt = audioPool.poll() ?: PooledPacket(maxOf(length, 8 * 1024))
                            pkt.ensureCapacity(length)
                            dataIn.readFully(pkt.data, 0, length)
                            pkt.ptsUs = ptsUs
                            pkt.length = length
                            if (!audioQueue.offer(pkt)) {
                                // Drop oldest stale audio chunk rather than blocking video or building audio lag
                                val stale = audioQueue.poll()
                                if (stale != null) audioPool.offer(stale)
                                if (!audioQueue.offer(pkt)) {
                                    audioPool.offer(pkt)
                                }
                            }
                        } else if (length > 0) {
                            if (length > scratchSkipBuf.size) {
                                scratchSkipBuf = ByteArray(length)
                            }
                            dataIn.readFully(scratchSkipBuf, 0, length)
                        }
                    }
                    Protocol.FRAME_TYPE_STOP -> {
                        if (length > 0) {
                            if (length > scratchSkipBuf.size) scratchSkipBuf = ByteArray(length)
                            dataIn.readFully(scratchSkipBuf, 0, length)
                        }
                        stopReason = "Sender stopped the stream"
                        break
                    }
                    Protocol.FRAME_TYPE_PING -> {
                        if (length > 0) {
                            if (length > scratchSkipBuf.size) scratchSkipBuf = ByteArray(length)
                            dataIn.readFully(scratchSkipBuf, 0, length)
                        }
                    }
                    else -> {
                        if (length > 0) {
                            if (length > scratchSkipBuf.size) scratchSkipBuf = ByteArray(length)
                            dataIn.readFully(scratchSkipBuf, 0, length)
                        }
                    }
                }
            }
        } catch (e: Exception) {
            Log.e(TAG, "Stream closed: ${e.message}", e)
            stopReason = "Connection lost"
        } finally {
            sessionActive.set(false)
            activeClientSocket = null
            try {
                wifiLock?.let { if (it.isHeld) it.release() }
            } catch (_: Exception) {}
            try {
                feedThread?.interrupt()
                feedThread?.join(500)
            } catch (_: Exception) {}
            try {
                drainThread?.interrupt()
                drainThread?.join(500)
            } catch (_: Exception) {}
            try {
                audioThread?.interrupt()
                audioThread?.join(500)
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

            if (streamStartedNotified) {
                callbacks.onStreamStopped(stopReason)
            }
        }
    }

    companion object {
        private const val TAG = "LocalCastStream"
        private const val HANDSHAKE_TIMEOUT_MS = 5_000
        private const val STREAM_TIMEOUT_MS = 15_000
    }
}
