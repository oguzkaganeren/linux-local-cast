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
import java.io.DataOutputStream
import java.io.OutputStreamWriter
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.ServerSocket
import java.net.Socket
import java.net.SocketTimeoutException
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

interface StreamCallbacks {
    fun onStreamStarted(senderName: String, width: Int, height: Int)
    fun onStreamStopped(reason: String)
    fun onHudStats(primaryLine: String, secondaryLine: String)
    fun verifyPairing(senderId: String, pin: String): Boolean
    fun getSurface(): Surface?
}

private class PooledPacket(initialCapacity: Int) {
    var ptsUs: Long = 0L
    var length: Int = 0
    var needsKeyframeResync: Boolean = false
    var data: ByteArray = ByteArray(initialCapacity)

    fun ensureCapacity(required: Int) {
        if (required > data.size) {
            val newCap = maxOf(required, data.size * 2).coerceAtMost(Protocol.MAX_FRAME_SIZE)
            data = ByteArray(newCap)
        }
    }
}

/**
 * Lock-free fixed ring tracking PTS -> MediaCodec enqueue timestamp for zero-GC decode latency measurement.
 */
private class DecodeTimestampTracker {
    private val size = 32
    private val mask = size - 1
    private val ptsRing = LongArray(size)
    private val nsRing = LongArray(size)
    private var writePos = 0

    @Synchronized
    fun recordEnqueue(ptsUs: Long, nowNs: Long) {
        val idx = writePos and mask
        ptsRing[idx] = ptsUs
        nsRing[idx] = nowNs
        writePos++
    }

    @Synchronized
    fun measureDecodeUs(ptsUs: Long, nowNs: Long): Long {
        for (i in 0 until size) {
            if (ptsRing[i] == ptsUs && nsRing[i] > 0L) {
                val deltaUs = (nowNs - nsRing[i]) / 1000L
                nsRing[i] = 0L
                return if (deltaUs in 0L..500_000L) deltaUs else -1L
            }
        }
        return -1L
    }
}

/**
 * Listens on TCP 53320 (plus optional UDP+FEC video port 53321), performs LocalCast handshake,
 * decodes H.264/H.265 (8-bit & 10-bit Main10) directly to the Android TV Surface via hardware
 * MediaCodec, decodes Opus/PCM audio via AudioTrack, and sends real-time feedback/telemetry to PC.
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
    @Volatile
    private var activeUdpSocket: DatagramSocket? = null
    @Volatile
    private var activeControlOut: DataOutputStream? = null
    @Volatile
    private var activeFeedbackEnabled: Boolean = false
    private val activeControlLock = Any()
    private val gamepadOutQueue = ArrayBlockingQueue<ByteArray>(16)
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

    /**
     * Non-blocking UI-thread-safe enqueue of a 16-byte gamepad state packet to forward to PC.
     */
    fun sendGamepadInput(payload: ByteArray) {
        if (!sessionActive.get() || !activeFeedbackEnabled) return
        if (!gamepadOutQueue.offer(payload)) {
            gamepadOutQueue.poll()
            gamepadOutQueue.offer(payload)
        }
    }

    fun stopCurrentSession() {
        val out = activeControlOut
        val fb = activeFeedbackEnabled
        sessionActive.set(false)
        if (out != null && fb) {
            Thread({
                try {
                    synchronized(activeControlLock) {
                        writeControlFrame(out, Protocol.FRAME_TYPE_STOP, 0L)
                    }
                } catch (_: Exception) {}
                try {
                    activeUdpSocket?.close()
                } catch (_: Exception) {}
                try {
                    activeClientSocket?.close()
                } catch (_: Exception) {}
            }, "LocalCast-StopNotify").apply {
                isDaemon = true
                start()
            }
        } else {
            try {
                activeUdpSocket?.close()
            } catch (_: Exception) {}
            try {
                activeClientSocket?.close()
            } catch (_: Exception) {}
        }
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

    private fun sendJsonReply(
        socket: Socket,
        type: String,
        reason: String? = null,
        udpPort: Int? = null
    ) {
        val obj = JSONObject().put("type", type)
        if (reason != null) {
            obj.put("reason", reason)
        }
        if (udpPort != null && udpPort > 0) {
            obj.put("udp_port", udpPort)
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

    private fun createAndStartVideoDecoder(hs: StartHandshake, surface: Surface): MediaCodec {
        val mimeType = if (hs.isHevc) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        val preferredHwName = findPreferredHardwareDecoderName(mimeType)

        val configs = listOf<Pair<String, () -> MediaFormat>>(
            "ultra-low-latency-hw" to {
                MediaFormat.createVideoFormat(mimeType, hs.width, hs.height).apply {
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 4 * 1024 * 1024)
                    setInteger(MediaFormat.KEY_PRIORITY, 0)
                    setInteger(MediaFormat.KEY_OPERATING_RATE, Short.MAX_VALUE.toInt())
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                    }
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
                        "Video MediaCodec started: codec=$codecLabel profile=$profileLabel " +
                            "(${hs.videoCodec} ${hs.width}x${hs.height}@${hs.fps} lowLatency=${hs.lowLatency})"
                    )
                    return candidate
                } catch (e: Exception) {
                    lastError = e
                    Log.w(TAG, "Video MediaCodec codec=$codecLabel profile=$profileLabel failed: ${e.message}")
                    try {
                        candidate?.release()
                    } catch (_: Exception) {}
                }
            }
        }
        throw lastError ?: IllegalStateException("Failed to initialize ${hs.videoCodec} MediaCodec")
    }

    /**
     * Configures Android's built-in Opus MediaCodec decoder with standard RFC 7845 OpusHead CSD
     * for 48kHz stereo low-latency streaming.
     */
    private fun createAndStartOpusDecoder(sampleRate: Int, channels: Int): MediaCodec {
        val opusHead = ByteBuffer.allocate(19).order(ByteOrder.LITTLE_ENDIAN).apply {
            put("OpusHead".toByteArray(Charsets.US_ASCII))
            put(1.toByte()) // Version
            put(channels.toByte()) // Channel count
            putShort(312.toShort()) // Pre-skip samples
            putInt(sampleRate) // Input sample rate (48000)
            putShort(0.toShort()) // Output gain
            put(0.toByte()) // Channel mapping family 0
            flip()
        }
        val codecDelayNs = ByteBuffer.allocate(8).order(ByteOrder.LITTLE_ENDIAN)
            .putLong(6_500_000L).apply { flip() }
        val seekPreRollNs = ByteBuffer.allocate(8).order(ByteOrder.LITTLE_ENDIAN)
            .putLong(80_000_000L).apply { flip() }

        val format = MediaFormat.createAudioFormat(MediaFormat.MIMETYPE_AUDIO_OPUS, sampleRate, channels).apply {
            setByteBuffer("csd-0", opusHead)
            setByteBuffer("csd-1", codecDelayNs)
            setByteBuffer("csd-2", seekPreRollNs)
            setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 8192)
        }

        val decoder = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_AUDIO_OPUS)
        try {
            decoder.configure(format, null, null, 0)
            decoder.start()
            Log.i(TAG, "Opus MediaCodec decoder started (${sampleRate}Hz, ${channels}ch)")
            return decoder
        } catch (e: Exception) {
            try {
                decoder.release()
            } catch (_: Exception) {}
            throw e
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
        var videoCodec: MediaCodec? = null
        var opusCodec: MediaCodec? = null
        var audioTrack: AudioTrack? = null
        var udpSocket: DatagramSocket? = null
        var udpThread: Thread? = null
        var feedThread: Thread? = null
        var drainThread: Thread? = null
        var audioThread: Thread? = null
        var gamepadThread: Thread? = null
        var wifiLock: WifiManager.WifiLock? = null
        var stopReason = "Stream ended"
        var streamStartedNotified = false

        try {
            try {
                Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY)
            } catch (_: Exception) {}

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
                    "codec=${hs.videoCodec} transport=${hs.transport} lowLatency=${hs.lowLatency} " +
                    "audio=${hs.audioEnabled}(${hs.audioFormat}) feedback=${hs.feedback}"
            )

            // Optional PIN pairing verification (passes immediately when PIN protection is OFF on TV)
            if (!callbacks.verifyPairing(hs.senderId, hs.pin)) {
                Log.w(TAG, "Rejected unpaired sender ${hs.senderName} (PIN required)")
                try {
                    sendJsonReply(socket, "pin_required", "Enter the 4-digit PIN shown on TV")
                } catch (_: Exception) {}
                return
            }

            // Switch UI to SurfaceView and prepare hardware decoders BEFORE replying OK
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

            // Lock TV display cadence to stream FPS on Android 11+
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

            // Initialize hardware video MediaCodec
            videoCodec = try {
                createAndStartVideoDecoder(hs, surface)
            } catch (e: Exception) {
                stopReason = "Failed to initialize ${hs.videoCodec} decoder: ${e.message}"
                try {
                    sendJsonReply(socket, "error", stopReason)
                } catch (_: Exception) {}
                return
            }

            // Initialize Opus audio decoder if requested (errors cleanly so sender falls back to PCM)
            if (hs.audioEnabled && hs.isOpusAudio) {
                opusCodec = try {
                    createAndStartOpusDecoder(hs.audioSampleRate, hs.audioChannels)
                } catch (e: Exception) {
                    stopReason = "Failed to initialize audio Opus decoder: ${e.message}"
                    try {
                        sendJsonReply(socket, "error", stopReason)
                    } catch (_: Exception) {}
                    return
                }
            }

            // Bind optional UDP+FEC video socket if sender requested UDP transport
            var boundUdpPort: Int? = null
            if (hs.isUdpTransport) {
                val sock = try {
                    DatagramSocket(Protocol.UDP_VIDEO_PORT)
                } catch (_: Exception) {
                    try {
                        DatagramSocket(0)
                    } catch (e: Exception) {
                        Log.w(TAG, "UDP socket bind failed (${e.message}); falling back to TCP")
                        null
                    }
                }
                if (sock != null) {
                    try {
                        sock.receiveBufferSize = 2 * 1024 * 1024
                    } catch (_: Exception) {}
                    try {
                        sock.trafficClass = 0xB8
                    } catch (_: Exception) {}
                    sock.soTimeout = 250
                    udpSocket = sock
                    activeUdpSocket = sock
                    boundUdpPort = sock.localPort
                    Log.i(TAG, "UDP+FEC video receiver bound on port $boundUdpPort")
                }
            }

            // Keep Android TV Wi-Fi radio out of 802.11 Power Save Mode during active streaming
            wifiLock = acquireLowLatencyWifiLock()

            // Reply OK (with optional udp_port) and switch socket to active stream timeout
            sendJsonReply(socket, "ok", udpPort = boundUdpPort)
            socket.soTimeout = STREAM_TIMEOUT_MS

            // Bidirectional control/telemetry/gamepad writer (TV -> PC on same TCP socket when enabled)
            val controlOut = if (hs.feedback) DataOutputStream(socket.getOutputStream()) else null
            activeControlOut = controlOut
            activeFeedbackEnabled = hs.feedback
            gamepadOutQueue.clear()

            if (controlOut != null) {
                gamepadThread = Thread({
                    while (sessionActive.get() && running.get()) {
                        val gp = try {
                            gamepadOutQueue.poll(50, TimeUnit.MILLISECONDS)
                        } catch (_: InterruptedException) {
                            break
                        } ?: continue
                        try {
                            synchronized(activeControlLock) {
                                writeControlFrame(controlOut, Protocol.FRAME_TYPE_GAMEPAD, 0L, gp)
                            }
                        } catch (_: Exception) {
                            break
                        }
                    }
                }, "LocalCast-GamepadTx").apply {
                    isDaemon = true
                    start()
                }
            }

            val lastKeyframeReqNs = AtomicLong(0L)
            val sendKeyframeRequest = {
                if (controlOut != null && sessionActive.get()) {
                    val now = System.nanoTime()
                    val prev = lastKeyframeReqNs.get()
                    if (now - prev >= 200_000_000L && lastKeyframeReqNs.compareAndSet(prev, now)) {
                        try {
                            synchronized(activeControlLock) {
                                writeControlFrame(controlOut, Protocol.FRAME_TYPE_KEYFRAME_REQ, 0L)
                            }
                        } catch (_: Exception) {}
                    }
                }
            }

            val activeVideoCodec = videoCodec
            val decodeTracker = DecodeTimestampTracker()
            val droppedFramesCounter = AtomicLong(0L)

            // Zero-GC packet pool + bounded queue decoupling network receive from MediaCodec input
            val videoQueue = ArrayBlockingQueue<PooledPacket>(6)
            val videoPool = ArrayBlockingQueue<PooledPacket>(8)
            repeat(8) { videoPool.offer(PooledPacket(256 * 1024)) }

            // Optional UDP+FEC video receiver thread
            val activeUdp = udpSocket
            if (activeUdp != null) {
                udpThread = Thread({
                    try {
                        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY)
                    } catch (_: Exception) {}
                    val reassembler = UdpFecReassembler()
                    val rxBuf = ByteArray(2048)
                    val dgram = DatagramPacket(rxBuf, rxBuf.size)
                    var prevUnrecoverable = 0L

                    while (sessionActive.get() && running.get()) {
                        try {
                            dgram.length = rxBuf.size
                            activeUdp.receive(dgram)
                            val completed = reassembler.pushDatagram(dgram.data, dgram.length)
                            val curUnrecoverable = reassembler.unrecoverableDroppedFrames
                            if (curUnrecoverable > prevUnrecoverable) {
                                droppedFramesCounter.addAndGet(curUnrecoverable - prevUnrecoverable)
                                prevUnrecoverable = curUnrecoverable
                            }
                            if (completed != null) {
                                if (completed.hadUnrecoverableGap) {
                                    sendKeyframeRequest()
                                }
                                val pkt = videoPool.poll() ?: PooledPacket(maxOf(completed.length, 256 * 1024))
                                pkt.ensureCapacity(completed.length)
                                System.arraycopy(completed.data, 0, pkt.data, 0, completed.length)
                                pkt.ptsUs = completed.ptsUs
                                pkt.length = completed.length
                                pkt.needsKeyframeResync = completed.hadUnrecoverableGap

                                var queued = false
                                while (sessionActive.get() && running.get() && !queued) {
                                    queued = videoQueue.offer(pkt, 50, TimeUnit.MILLISECONDS)
                                }
                                if (!queued) {
                                    videoPool.offer(pkt)
                                }
                            }
                        } catch (_: SocketTimeoutException) {
                            // Normal poll timeout
                        } catch (e: Exception) {
                            if (sessionActive.get() && running.get()) {
                                Log.w(TAG, "UDP video receive warning: ${e.message}")
                            }
                            break
                        }
                    }
                }, "LocalCast-UdpVideo").apply {
                    isDaemon = true
                    start()
                }
            }

            // Video decoder feeder thread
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
                        if (pkt.needsKeyframeResync) {
                            awaitingKeyframe = true
                        }
                        if (awaitingKeyframe) {
                            if (!isVideoKeyframe(pkt.data, pkt.length, hs.isHevc)) {
                                sendKeyframeRequest()
                                continue
                            }
                            awaitingKeyframe = false
                        }

                        var inIdx = -1
                        while (sessionActive.get() && running.get() && inIdx < 0) {
                            inIdx = activeVideoCodec.dequeueInputBuffer(10_000)
                        }
                        if (inIdx >= 0) {
                            val inputBuf = activeVideoCodec.getInputBuffer(inIdx)
                            if (inputBuf != null && inputBuf.capacity() >= pkt.length) {
                                inputBuf.clear()
                                inputBuf.put(pkt.data, 0, pkt.length)
                                decodeTracker.recordEnqueue(pkt.ptsUs, System.nanoTime())
                                activeVideoCodec.queueInputBuffer(inIdx, 0, pkt.length, pkt.ptsUs, 0)
                            } else {
                                activeVideoCodec.queueInputBuffer(inIdx, 0, 0, 0, 0)
                                awaitingKeyframe = true
                                sendKeyframeRequest()
                                Log.w(
                                    TAG,
                                    "Video frame (${pkt.length} B) exceeded codec input capacity; requested keyframe"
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
                        pkt.needsKeyframeResync = false
                        videoPool.offer(pkt)
                    }
                }
            }, "LocalCast-VideoFeed").apply {
                isDaemon = true
                start()
            }

            // Drain decoded frames to Surface + send 1Hz TV telemetry back to PC
            drainThread = Thread({
                try {
                    Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY)
                } catch (_: Exception) {}
                val bufInfo = MediaCodec.BufferInfo()
                val nextInfo = MediaCodec.BufferInfo()
                val targetJitterNs = 12_000_000L
                val maxAheadNs = 65_000_000L
                val maxBehindNs = -10_000_000L
                var baseOffsetNs = Long.MIN_VALUE
                var lastPtsNs = Long.MIN_VALUE

                var statsWindowStartNs = System.nanoTime()
                var renderedInWindow = 0
                var decodeUsSum = 0L
                var decodeUsSamples = 0

                while (sessionActive.get()) {
                    try {
                        var outIdx = activeVideoCodec.dequeueOutputBuffer(bufInfo, 10_000)
                        val nowLoopNs = System.nanoTime()

                        // Periodically report TV render FPS, hardware decode latency, drops, & HUD stats
                        if (nowLoopNs - statsWindowStartNs >= 1_000_000_000L) {
                            val elapsedSec = (nowLoopNs - statsWindowStartNs) / 1_000_000_000.0
                            val fpsVal = renderedInWindow / elapsedSec
                            val fpsX10 = (fpsVal * 10.0).toInt()
                            val avgDecodeUs = if (decodeUsSamples > 0) {
                                (decodeUsSum / decodeUsSamples).toInt()
                            } else {
                                0
                            }
                            val dropsTotal = droppedFramesCounter.get().toInt()
                            if (controlOut != null) {
                                val payload = encodeTelemetryPayload(
                                    renderFpsX10 = fpsX10,
                                    decodeUsAvg = avgDecodeUs,
                                    droppedFrames = dropsTotal,
                                    queueDepth = videoQueue.size
                                )
                                try {
                                    synchronized(activeControlLock) {
                                        writeControlFrame(controlOut, Protocol.FRAME_TYPE_STATS, 0L, payload)
                                    }
                                } catch (_: Exception) {}
                            }

                            val transportLabel = if (boundUdpPort != null) "UDP+FEC" else "TCP"
                            val audioLabel = if (!hs.audioEnabled) "No Audio" else if (hs.isOpusAudio) "Opus" else "PCM"
                            val primaryHud = String.format(
                                java.util.Locale.US,
                                "%.1f FPS  •  %dx%d  •  %s  •  %s",
                                fpsVal,
                                hs.width,
                                hs.height,
                                hs.videoCodec.uppercase(),
                                transportLabel
                            )
                            val secondaryHud = String.format(
                                java.util.Locale.US,
                                "Decode: %.1f ms  •  Drop: %d  •  %s",
                                avgDecodeUs / 1000.0,
                                dropsTotal,
                                audioLabel
                            )
                            callbacks.onHudStats(primaryHud, secondaryHud)

                            statsWindowStartNs = nowLoopNs
                            renderedInWindow = 0
                            decodeUsSum = 0L
                            decodeUsSamples = 0
                        }

                        if (outIdx < 0) continue

                        var latestPtsUs = bufInfo.presentationTimeUs

                        // Drop older already-decoded frames on burst catch-up so latency snaps to real-time
                        while (sessionActive.get()) {
                            val newerIdx = activeVideoCodec.dequeueOutputBuffer(nextInfo, 0)
                            if (newerIdx >= 0) {
                                activeVideoCodec.releaseOutputBuffer(outIdx, false)
                                droppedFramesCounter.incrementAndGet()
                                outIdx = newerIdx
                                latestPtsUs = nextInfo.presentationTimeUs
                            } else {
                                break
                            }
                        }

                        val readyNs = System.nanoTime()
                        val decUs = decodeTracker.measureDecodeUs(latestPtsUs, readyNs)
                        if (decUs >= 0L) {
                            decodeUsSum += decUs
                            decodeUsSamples++
                        }
                        renderedInWindow++

                        if (hs.lowLatency) {
                            activeVideoCodec.releaseOutputBuffer(outIdx, true)
                        } else {
                            val ptsNs = latestPtsUs * 1000L
                            if (ptsNs <= 0L) {
                                activeVideoCodec.releaseOutputBuffer(outIdx, true)
                                continue
                            }

                            if (baseOffsetNs == Long.MIN_VALUE || (lastPtsNs != Long.MIN_VALUE && ptsNs < lastPtsNs)) {
                                baseOffsetNs = (readyNs + targetJitterNs) - ptsNs
                            }
                            lastPtsNs = ptsNs

                            var renderTimeNs = ptsNs + baseOffsetNs
                            val leadNs = renderTimeNs - readyNs

                            if (leadNs < maxBehindNs || leadNs > maxAheadNs) {
                                baseOffsetNs = (readyNs + targetJitterNs) - ptsNs
                                renderTimeNs = readyNs + targetJitterNs
                            } else {
                                val desiredOffsetNs = (readyNs + targetJitterNs) - ptsNs
                                baseOffsetNs += (desiredOffsetNs - baseOffsetNs) / 100L
                                renderTimeNs = ptsNs + baseOffsetNs
                            }

                            activeVideoCodec.releaseOutputBuffer(outIdx, renderTimeNs)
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

            // Initialize low-latency AudioTrack (+ optional Opus MediaCodec) with zero-GC buffer pool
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
                val activeOpus = opusCodec
                val queue = ArrayBlockingQueue<PooledPacket>(6)
                val pool = ArrayBlockingQueue<PooledPacket>(8)
                repeat(8) { pool.offer(PooledPacket(8 * 1024)) }
                audioQueue = queue
                audioPool = pool

                audioThread = Thread({
                    try {
                        Process.setThreadPriority(Process.THREAD_PRIORITY_AUDIO)
                    } catch (_: Exception) {}
                    val outInfo = MediaCodec.BufferInfo()
                    var pcmScratch = ByteArray(8192)

                    while (sessionActive.get() && running.get()) {
                        val pkt = try {
                            queue.poll(50, TimeUnit.MILLISECONDS)
                        } catch (_: InterruptedException) {
                            break
                        } ?: continue
                        try {
                            if (activeOpus != null) {
                                val inIdx = activeOpus.dequeueInputBuffer(10_000)
                                if (inIdx >= 0) {
                                    val inBuf = activeOpus.getInputBuffer(inIdx)
                                    if (inBuf != null && inBuf.capacity() >= pkt.length) {
                                        inBuf.clear()
                                        inBuf.put(pkt.data, 0, pkt.length)
                                        activeOpus.queueInputBuffer(inIdx, 0, pkt.length, pkt.ptsUs, 0)
                                    } else {
                                        activeOpus.queueInputBuffer(inIdx, 0, 0, 0, 0)
                                    }
                                }
                                var outIdx = activeOpus.dequeueOutputBuffer(outInfo, 5_000)
                                while (outIdx >= 0) {
                                    val outBuf = activeOpus.getOutputBuffer(outIdx)
                                    if (outBuf != null && outInfo.size > 0) {
                                        if (outInfo.size > pcmScratch.size) {
                                            pcmScratch = ByteArray(outInfo.size)
                                        }
                                        outBuf.position(outInfo.offset)
                                        outBuf.limit(outInfo.offset + outInfo.size)
                                        outBuf.get(pcmScratch, 0, outInfo.size)
                                        track.write(pcmScratch, 0, outInfo.size)
                                    }
                                    activeOpus.releaseOutputBuffer(outIdx, false)
                                    outIdx = activeOpus.dequeueOutputBuffer(outInfo, 0)
                                }
                            } else {
                                track.write(pkt.data, 0, pkt.length)
                            }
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

            // Read TCP stream frames (audio, PING/PONG, STOP, and video when in TCP mode)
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
                        pkt.needsKeyframeResync = false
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
                    Protocol.FRAME_TYPE_PING -> {
                        if (length > 0) {
                            if (length > scratchSkipBuf.size) scratchSkipBuf = ByteArray(length)
                            dataIn.readFully(scratchSkipBuf, 0, length)
                        }
                        // Immediately echo PONG with sender's timestamp for exact LAN RTT measurement
                        if (controlOut != null) {
                            try {
                                synchronized(activeControlLock) {
                                    writeControlFrame(controlOut, Protocol.FRAME_TYPE_PONG, ptsUs)
                                }
                            } catch (_: Exception) {}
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
            activeUdpSocket = null
            activeControlOut = null
            activeFeedbackEnabled = false
            gamepadOutQueue.clear()
            try {
                udpSocket?.close()
            } catch (_: Exception) {}
            try {
                wifiLock?.let { if (it.isHeld) it.release() }
            } catch (_: Exception) {}
            try {
                gamepadThread?.interrupt()
                gamepadThread?.join(300)
            } catch (_: Exception) {}
            try {
                udpThread?.interrupt()
                udpThread?.join(500)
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
                videoCodec?.stop()
                videoCodec?.release()
            } catch (_: Exception) {}
            try {
                opusCodec?.stop()
                opusCodec?.release()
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
