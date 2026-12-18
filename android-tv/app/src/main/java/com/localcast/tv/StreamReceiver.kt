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
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.net.SocketTimeoutException
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

class AuthVerifyResult(
    val ok: Boolean,
    val secret: ByteArray = ByteArray(0),
    val newPairTokenHex: String? = null,
    val lockedOut: Boolean = false
)

interface StreamCallbacks {
    fun onStreamStarted(senderName: String, width: Int, height: Int)
    fun onStreamStopped(reason: String, isError: Boolean)
    fun onHudStats(primaryLine: String, secondaryLine: String)
    fun onRumble(padId: Int, strong: Int, weak: Int, durationMs: Int)
    fun isPinEnabled(): Boolean = false
    fun getReceiverDeviceId(): String = ""
    fun verifyAuthProof(
        senderId: String,
        shared: ByteArray,
        clientPk: ByteArray,
        serverPk: ByteArray,
        clientNonce: ByteArray,
        serverNonce: ByteArray,
        proof: ByteArray
    ): AuthVerifyResult
    fun getSurface(): Surface?
    fun getDisplayRefreshRate(): Float
}

private val EMPTY_BYTES = ByteArray(0)

private class ControlPacket(
    val type: Byte,
    val ptsUs: Long,
    val payload: ByteArray = EMPTY_BYTES
)

private class PooledPacket(private val baseCapacity: Int) {
    var ptsUs: Long = 0L
    var length: Int = 0
    var needsKeyframeResync: Boolean = false
    var data: ByteArray = ByteArray(baseCapacity)

    fun ensureCapacity(required: Int) {
        if (required > data.size) {
            val newCap = maxOf(required, data.size * 2).coerceAtMost(Protocol.MAX_FRAME_SIZE)
            data = ByteArray(newCap)
        }
    }

    fun shrinkIfOversized() {
        val threshold = maxOf(baseCapacity * 4, 2 * 1024 * 1024)
        if (data.size > threshold) {
            data = ByteArray(baseCapacity)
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
    private val sessionGen = AtomicLong(0L)
    private val activeSessionToken = AtomicLong(0L)
    private val stopRequestedToken = AtomicLong(0L)
    private val rejectExecutor = Executors.newFixedThreadPool(2) { r ->
        Thread(r, "LocalCast-RejectBusy").apply { isDaemon = true }
    }
    @Volatile
    private var serverSocket: ServerSocket? = null
    @Volatile
    private var activeClientSocket: Socket? = null
    @Volatile
    private var activeUdpSocket: DatagramSocket? = null
    @Volatile
    private var activeControlOut: DataOutputStream? = null
    @Volatile
    private var activeControlCipher: StreamCipher? = null
    @Volatile
    private var activeFeedbackEnabled: Boolean = false
    private val activeControlLock = Any()
    private val highControlQueue = ArrayBlockingQueue<ControlPacket>(64)
    private val lowControlQueue = ArrayBlockingQueue<ControlPacket>(32)
    private val controlSignal = java.util.concurrent.Semaphore(0)
    private val audioDelayMs = AtomicInteger(0)
    private var serverThread: Thread? = null

    fun setAudioDelayMs(ms: Int) {
        audioDelayMs.set(ms.coerceIn(-150, 150))
    }

    fun getAudioDelayMs(): Int = audioDelayMs.get()

    fun start() {
        if (running.getAndSet(true)) return
        serverThread = Thread({
            listenLoop()
        }, "LocalCast-TCPServer").apply {
            isDaemon = true
            start()
        }
    }

    private fun enqueueControl(type: Byte, ptsUs: Long = 0L, payload: ByteArray = EMPTY_BYTES) {
        if (!sessionActive.get() || !activeFeedbackEnabled) return
        val pkt = ControlPacket(type, ptsUs, payload)
        val isLow = type == Protocol.FRAME_TYPE_DIAG || type == Protocol.FRAME_TYPE_STATS
        val q = if (isLow) lowControlQueue else highControlQueue
        var added = q.offer(pkt)
        if (!added) {
            q.poll()
            added = q.offer(pkt)
        }
        if (added) {
            controlSignal.release()
        }
    }

    private fun clearControlQueues() {
        highControlQueue.clear()
        lowControlQueue.clear()
        controlSignal.drainPermits()
    }

    /**
     * Non-blocking UI-thread-safe enqueue of a 16-byte gamepad state packet to forward to PC.
     */
    fun sendGamepadInput(payload: ByteArray) {
        enqueueControl(Protocol.FRAME_TYPE_GAMEPAD, 0L, payload)
    }

    /**
     * Non-blocking UI-thread-safe enqueue of a 12-byte remote mouse/keyboard packet to forward to PC.
     */
    fun sendRemoteInput(payload: ByteArray) {
        enqueueControl(Protocol.FRAME_TYPE_INPUT, 0L, payload)
    }

    fun stopCurrentSession() {
        val token = activeSessionToken.get()
        if (token == 0L) return
        stopRequestedToken.set(token)
        // Capture local snapshots so a subsequent session's sockets are never closed by this teardown.
        val out = activeControlOut
        val cipher = activeControlCipher
        val fb = activeFeedbackEnabled
        val udpSnapshot = activeUdpSocket
        val clientSnapshot = activeClientSocket
        Thread({
            if (out != null && fb) {
                try {
                    synchronized(activeControlLock) {
                        writeControlFrame(out, Protocol.FRAME_TYPE_STOP, 0L, EMPTY_BYTES, cipher)
                    }
                } catch (_: Exception) {}
            }
            try {
                udpSnapshot?.close()
            } catch (_: Exception) {}
            try {
                clientSnapshot?.close()
            } catch (_: Exception) {}
        }, "LocalCast-StopNotify").apply {
            isDaemon = true
            start()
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
        rejectExecutor.shutdownNow()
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
            val server = ServerSocket().apply {
                reuseAddress = true
                bind(InetSocketAddress(Protocol.STREAM_PORT))
            }
            serverSocket = server
            Log.i(TAG, "Listening on TCP port ${Protocol.STREAM_PORT}")

            while (running.get()) {
                val client = try {
                    server.accept()
                } catch (e: Exception) {
                    if (!running.get()) break
                    Log.w(TAG, "Accept error: ${e.message}")
                    try { Thread.sleep(100) } catch (_: InterruptedException) { break }
                    continue
                }

                val token = sessionGen.incrementAndGet()
                if (!activeSessionToken.compareAndSet(0L, token)) {
                    try {
                        rejectExecutor.execute {
                            try {
                                client.soTimeout = 2_000
                                sendJsonReply(client, "error", "Already receiving from another device")
                            } catch (_: Exception) {
                            } finally {
                                try {
                                    client.close()
                                } catch (_: Exception) {}
                            }
                        }
                    } catch (_: Exception) {
                        try { client.close() } catch (_: Exception) {}
                    }
                    continue
                }
                sessionActive.set(true)

                client.tcpNoDelay = true
                try {
                    client.receiveBufferSize = 1024 * 1024
                } catch (_: Exception) {}
                try {
                    client.trafficClass = 0xB8 // DSCP EF for Wi-Fi WMM low-latency priority
                } catch (_: Exception) {}
                activeClientSocket = client
                Thread({
                    handleClient(client, token)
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
        udpPort: Int? = null,
        encrypted: Boolean = false,
        encNonce: String? = null,
        encPubkey: String? = null,
        pairTokenEnc: String? = null,
        deviceId: String? = null
    ) {
        val obj = JSONObject().put("type", type)
        if (reason != null) {
            obj.put("reason", reason)
        }
        if (udpPort != null && udpPort > 0) {
            obj.put("udp_port", udpPort)
        }
        if (encrypted) {
            obj.put("encrypted", true)
        }
        if (!encNonce.isNullOrEmpty()) {
            obj.put("enc_nonce", encNonce)
        }
        if (!encPubkey.isNullOrEmpty()) {
            obj.put("enc_pubkey", encPubkey)
        }
        if (!pairTokenEnc.isNullOrEmpty()) {
            obj.put("pair_token_enc", pairTokenEnc)
        }
        if (!deviceId.isNullOrEmpty()) {
            obj.put("device_id", deviceId)
        }
        val writer = OutputStreamWriter(socket.getOutputStream(), Charsets.UTF_8)
        writer.write(obj.toString() + "\n")
        writer.flush()
    }

    private fun findPreferredHardwareDecoderName(
        mimeType: String,
        width: Int,
        height: Int,
        fps: Int,
        requireHdr10: Boolean
    ): String? {
        return try {
            val infos = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
            val candidates = infos.filter { info ->
                if (info.isEncoder) return@filter false
                if (!info.supportedTypes.any { it.equals(mimeType, ignoreCase = true) }) {
                    return@filter false
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    info.isHardwareAccelerated
                } else {
                    val lower = info.name.lowercase()
                    !lower.startsWith("omx.google.") && !lower.startsWith("c2.android.") && !lower.contains("sw")
                }
            }
            val matchesCaps: (android.media.MediaCodecInfo) -> Boolean = { info ->
                try {
                    val caps = info.getCapabilitiesForType(mimeType)
                    val vc = caps.videoCapabilities
                    val sizeOk = vc == null || vc.areSizeAndRateSupported(width, height, fps.toDouble())
                    val hdrOk = !requireHdr10 || (mimeType.equals(MediaFormat.MIMETYPE_VIDEO_HEVC, true) &&
                        caps.profileLevels.any {
                            it.profile == android.media.MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10HDR10 ||
                                (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q &&
                                    it.profile == android.media.MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10HDR10Plus) ||
                                it.profile == android.media.MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10
                        }) || mimeType.equals("video/av01", true)
                    sizeOk && hdrOk
                } catch (_: Exception) {
                    false
                }
            }
            (candidates.firstOrNull(matchesCaps) ?: candidates.firstOrNull())?.name
        } catch (e: Exception) {
            Log.w(TAG, "Decoder enumeration failed: ${e.message}")
            null
        }
    }

    private fun createAndStartVideoDecoder(hs: StartHandshake, surface: Surface): Pair<MediaCodec, String> {
        val mimeType = when {
            hs.isAv1 -> if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                MediaFormat.MIMETYPE_VIDEO_AV1
            } else {
                "video/av01"
            }
            hs.isHevc -> MediaFormat.MIMETYPE_VIDEO_HEVC
            else -> MediaFormat.MIMETYPE_VIDEO_AVC
        }
        val preferredHwName = findPreferredHardwareDecoderName(mimeType, hs.width, hs.height, hs.fps, hs.hdr)

        val opRate = if (hs.width * hs.height > 1920 * 1080) {
            hs.fps.coerceIn(30, 120)
        } else {
            maxOf(hs.fps * 2, 120)
        }

        val applyHdrIfRequested: MediaFormat.() -> Unit = {
            if (hs.hdr) {
                setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT2020)
                setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_ST2084)
                setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED)
            }
        }

        val configs = listOf<Pair<String, () -> MediaFormat>>(
            "ultra-low-latency-hw" to {
                MediaFormat.createVideoFormat(mimeType, hs.width, hs.height).apply {
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 4 * 1024 * 1024)
                    setInteger(MediaFormat.KEY_PRIORITY, 0)
                    setInteger(MediaFormat.KEY_OPERATING_RATE, opRate)
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                    }
                    setInteger("vendor.qti-ext-dec-low-latency.enable", 1)
                    setInteger("vendor.rtc-ext-dec-low-latency.enable", 1)
                    setInteger("vendor.low-latency.enable", 1)
                    applyHdrIfRequested()
                }
            },
            "ultra-low-latency-no-oprate" to {
                MediaFormat.createVideoFormat(mimeType, hs.width, hs.height).apply {
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 4 * 1024 * 1024)
                    setInteger(MediaFormat.KEY_PRIORITY, 0)
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                    }
                    setInteger("vendor.qti-ext-dec-low-latency.enable", 1)
                    setInteger("vendor.rtc-ext-dec-low-latency.enable", 1)
                    setInteger("vendor.low-latency.enable", 1)
                    applyHdrIfRequested()
                }
            },
            "low-latency+operating-rate" to {
                MediaFormat.createVideoFormat(mimeType, hs.width, hs.height).apply {
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 4 * 1024 * 1024)
                    setInteger(MediaFormat.KEY_PRIORITY, 0)
                    setInteger(MediaFormat.KEY_OPERATING_RATE, opRate)
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                    }
                    applyHdrIfRequested()
                }
            },
            "low-latency-standard" to {
                MediaFormat.createVideoFormat(mimeType, hs.width, hs.height).apply {
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 2 * 1024 * 1024)
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                    }
                    applyHdrIfRequested()
                }
            },
            "basic-compatible" to {
                MediaFormat.createVideoFormat(mimeType, hs.width, hs.height).apply {
                    applyHdrIfRequested()
                }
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
                    val summary = "codec=$codecLabel profile=$profileLabel"
                    Log.i(
                        TAG,
                        "Video MediaCodec started: $summary " +
                            "(${hs.videoCodec} ${hs.width}x${hs.height}@${hs.fps} lowLatency=${hs.lowLatency})"
                    )
                    return Pair(candidate, summary)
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
        var totalRead = 0
        while (true) {
            val b = input.read()
            if (b == -1) break
            totalRead++
            if (totalRead > 16384) {
                throw java.io.IOException("Handshake line exceeded 16384 bytes")
            }
            if (b == '\n'.code) break
            if (b != '\r'.code) baos.write(b)
        }
        return baos.toString("UTF-8")
    }

    private fun handleClient(socket: Socket, token: Long) {
        val isAlive: () -> Boolean = {
            activeSessionToken.get() == token && stopRequestedToken.get() != token && running.get()
        }
        val abortSession: () -> Unit = {
            stopRequestedToken.set(token)
            try { socket.close() } catch (_: Exception) {}
        }
        var videoCodec: MediaCodec? = null
        var opusCodec: MediaCodec? = null
        var audioTrack: AudioTrack? = null
        var udpSocket: DatagramSocket? = null
        var udpThread: Thread? = null
        var feedThread: Thread? = null
        var drainThread: Thread? = null
        var audioThread: Thread? = null
        var gamepadThread: Thread? = null
        var sessionCipher: StreamCipher? = null
        var sessionKey: ByteArray? = null
        var wifiLock: WifiManager.WifiLock? = null
        var stopReason = "Stream ended"
        var stopIsError = false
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

            // Require encryption when PIN pairing is enabled to prevent plaintext downgrade
            val pinOn = callbacks.isPinEnabled()
            if (pinOn && !hs.encrypt && !hs.benchmark) {
                val msg = "Encrypted streaming is required when PIN pairing is enabled"
                try {
                    sendJsonReply(socket, "error", msg)
                } catch (_: Exception) {}
                return
            }

            // Ephemeral X25519 key exchange + zero-plaintext-PIN challenge-response
            var serverNonceHex: String? = null
            var serverPubkeyHex: String? = null
            var pairTokenEncHex: String? = null
            if (pinOn || (hs.encrypt && !hs.benchmark)) {
                val clientPk = Crypto.decodeHex(hs.encPubkey)
                val clientNonce = Crypto.decodeHex(hs.encNonce)
                if (clientPk == null || clientPk.size != 32 || clientNonce == null || clientNonce.size < 8) {
                    try {
                        sendJsonReply(socket, "error", "Update LocalCast sender: X25519 handshake required")
                    } catch (_: Exception) {}
                    return
                }
                val (sSk, sPk) = Crypto.x25519Keypair()
                val sNonceHex = Crypto.generateRandomNonceHex()
                val sNonce = Crypto.decodeHex(sNonceHex)!!
                val shared = Crypto.x25519(sSk, clientPk)
                java.util.Arrays.fill(sSk, 0.toByte())
                if (shared == null) {
                    try {
                        sendJsonReply(socket, "error", "Invalid X25519 public key")
                    } catch (_: Exception) {}
                    return
                }
                val sPkHex = Crypto.encodeHex(sPk)
                serverNonceHex = sNonceHex
                serverPubkeyHex = sPkHex

                var authSecret = ByteArray(0)
                var newPairTokenHex: String? = null
                try {
                    if (pinOn) {
                        sendJsonReply(
                            socket,
                            "auth_challenge",
                            reason = "Enter the 4-digit PIN shown on TV",
                            encNonce = sNonceHex,
                            encPubkey = sPkHex,
                            deviceId = callbacks.getReceiverDeviceId()
                        )
                        val respLine = readUtf8Line(bufferedIn)
                        if (respLine.isEmpty()) return
                        val respObj = JSONObject(respLine)
                        if (respObj.optString("type") != "auth_response") {
                            sendJsonReply(socket, "error", "Expected auth_response")
                            return
                        }
                        val proofHex = respObj.optString("auth_proof", "").trim()
                        val proof = Crypto.decodeHex(proofHex)
                        if (proof == null || proof.size != 32) {
                            sendJsonReply(socket, "pin_required", "Invalid PIN proof")
                            return
                        }
                        val verify = callbacks.verifyAuthProof(
                            hs.senderId, shared, clientPk, sPk, clientNonce, sNonce, proof
                        )
                        if (verify.lockedOut) {
                            sendJsonReply(socket, "error", "Too many failed PIN attempts; try again in 30s")
                            return
                        }
                        if (!verify.ok) {
                            Log.w(TAG, "Rejected unpaired sender ${hs.senderName} (invalid PIN/token)")
                            sendJsonReply(socket, "pin_required", "Enter the 4-digit PIN shown on TV")
                            return
                        }
                        authSecret = verify.secret
                        newPairTokenHex = verify.newPairTokenHex
                    }

                    if (hs.encrypt && !hs.benchmark) {
                        val key = Crypto.deriveSessionKeyV2(shared, authSecret, clientNonce, sNonce)
                        sessionKey = key
                        if (newPairTokenHex != null) {
                            val ptNonce = ByteArray(Crypto.NONCE_LEN).apply { this[0] = 0x04 }
                            val aad = "LocalCast-PairToken-v2".toByteArray(Charsets.US_ASCII)
                            val encTok = Crypto.encrypt(key, ptNonce, aad, newPairTokenHex.toByteArray(Charsets.UTF_8))
                            pairTokenEncHex = Crypto.encodeHex(encTok)
                        }
                    }
                } finally {
                    java.util.Arrays.fill(shared, 0.toByte())
                    java.util.Arrays.fill(authSecret, 0.toByte())
                }
            }

            // Fast-path LAN Speed / Jitter Benchmark mode (no UI switch, no MediaCodec needed)
            if (hs.benchmark) {
                sendJsonReply(socket, "ok")
                socket.soTimeout = STREAM_TIMEOUT_MS
                val benchIn = DataInputStream(bufferedIn)
                val benchOut = DataOutputStream(socket.getOutputStream())
                var benchBuf = ByteArray(64 * 1024)
                var benchStartNs = 0L
                var benchBytes = 0L
                var prevBenchNs = 0L
                var jitterSumNs = 0L
                var jitterSamples = 0L
                var prevDeltaNs = -1L

                while (isAlive()) {
                    val fType = benchIn.readByte()
                    val pts = benchIn.readLong()
                    val len = benchIn.readInt()
                    if (len < 0 || len > Protocol.MAX_FRAME_SIZE) break
                    if (len > benchBuf.size) benchBuf = ByteArray(len)
                    if (len > 0) benchIn.readFully(benchBuf, 0, len)

                    when (fType) {
                        Protocol.FRAME_TYPE_PING -> {
                            writeControlFrame(benchOut, Protocol.FRAME_TYPE_PONG, pts)
                        }
                        Protocol.FRAME_TYPE_BENCH -> {
                            val nowNs = System.nanoTime()
                            if (benchStartNs == 0L) benchStartNs = nowNs
                            if (prevBenchNs != 0L) {
                                val delta = nowNs - prevBenchNs
                                if (prevDeltaNs >= 0L) {
                                    jitterSumNs += kotlin.math.abs(delta - prevDeltaNs)
                                    jitterSamples++
                                }
                                prevDeltaNs = delta
                            }
                            prevBenchNs = nowNs
                            benchBytes += len.toLong()
                        }
                        Protocol.FRAME_TYPE_STOP -> {
                            val durMs = if (benchStartNs > 0L) {
                                ((System.nanoTime() - benchStartNs) / 1_000_000L).toInt().coerceAtLeast(1)
                            } else {
                                1
                            }
                            val avgJitterUs = if (jitterSamples > 0L) {
                                ((jitterSumNs / jitterSamples) / 1000L).toInt().coerceAtLeast(0)
                            } else {
                                0
                            }
                            val ack = encodeBenchAckPayload(benchBytes, durMs, avgJitterUs)
                            writeControlFrame(benchOut, Protocol.FRAME_TYPE_BENCH_ACK, 0L, ack)
                            break
                        }
                    }
                }
                return
            }

            val streamCipher = sessionKey?.let { StreamCipher(it) }
            sessionCipher = streamCipher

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
            val (startedVideoCodec, decoderSummary) = try {
                createAndStartVideoDecoder(hs, surface)
            } catch (e: Exception) {
                stopReason = "Failed to initialize ${hs.videoCodec} decoder: ${e.message}"
                try {
                    sendJsonReply(socket, "error", stopReason)
                } catch (_: Exception) {}
                return
            }
            videoCodec = startedVideoCodec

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

            // Reply OK (with optional udp_port and encryption nonce) and switch socket to active stream timeout
            sendJsonReply(
                socket,
                "ok",
                udpPort = boundUdpPort,
                encrypted = sessionKey != null,
                encNonce = serverNonceHex,
                encPubkey = serverPubkeyHex,
                pairTokenEnc = pairTokenEncHex,
                deviceId = callbacks.getReceiverDeviceId()
            )
            socket.soTimeout = STREAM_TIMEOUT_MS

            // Bidirectional non-blocking control/telemetry/gamepad writer (TV -> PC).
            // Never blocks VideoDrain or Client reader on TCP writes!
            val controlOut = if (hs.feedback) DataOutputStream(socket.getOutputStream()) else null
            activeControlOut = controlOut
            activeControlCipher = streamCipher
            activeFeedbackEnabled = hs.feedback
            clearControlQueues()

            if (controlOut != null) {
                gamepadThread = Thread({
                    while (isAlive()) {
                        var pkt = highControlQueue.poll() ?: lowControlQueue.poll()
                        if (pkt == null) {
                            try {
                                controlSignal.tryAcquire(50, TimeUnit.MILLISECONDS)
                            } catch (_: InterruptedException) {
                                break
                            }
                            pkt = highControlQueue.poll() ?: lowControlQueue.poll()
                        }
                        if (pkt == null) continue
                        try {
                            synchronized(activeControlLock) {
                                writeControlFrame(controlOut, pkt.type, pkt.ptsUs, pkt.payload, streamCipher)
                            }
                        } catch (_: Exception) {
                            break
                        }
                    }
                }, "LocalCast-ControlTx").apply {
                    isDaemon = true
                    start()
                }
            }

            val sendDiag: (String) -> Unit = { line ->
                if (hs.diagLog && controlOut != null && isAlive()) {
                    enqueueControl(Protocol.FRAME_TYPE_DIAG, 0L, line.toByteArray(Charsets.UTF_8))
                }
            }

            val displayHz = callbacks.getDisplayRefreshRate().toDouble().coerceIn(24.0, 240.0)
            sendDiag(
                "TV_INIT $decoderSummary display_hz=${String.format(java.util.Locale.US, "%.2f", displayHz)} " +
                    "stream=${hs.width}x${hs.height}@${hs.fps} codec=${hs.videoCodec} " +
                    "transport=${if (boundUdpPort != null) "UDP+FEC($boundUdpPort)" else "TCP"} " +
                    "audio=${if (hs.audioEnabled) hs.audioFormat else "off"} lowLatency=${hs.lowLatency}"
            )

            val lastKeyframeReqNs = AtomicLong(0L)
            val sendKeyframeRequest = {
                if (controlOut != null && isAlive()) {
                    val now = System.nanoTime()
                    val prev = lastKeyframeReqNs.get()
                    if (now - prev >= 250_000_000L && lastKeyframeReqNs.compareAndSet(prev, now)) {
                        enqueueControl(Protocol.FRAME_TYPE_KEYFRAME_REQ, 0L)
                    }
                }
            }

            val activeVideoCodec = videoCodec
            val decodeTracker = DecodeTimestampTracker()
            val droppedFramesCounter = AtomicLong(0L)

            // Zero-GC packet pool + bounded queue decoupling network receive from MediaCodec input
            // Sized at 12 slots so Wi-Fi packet bursts drain off the TCP socket immediately without stalling.
            val videoQueue = ArrayBlockingQueue<PooledPacket>(12)
            val videoPool = ArrayBlockingQueue<PooledPacket>(14)
            repeat(14) { videoPool.offer(PooledPacket(256 * 1024)) }

            // Optional UDP+FEC video receiver thread
            val activeUdp = udpSocket
            if (activeUdp != null) {
                udpThread = Thread({
                    try {
                        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY)
                    } catch (_: Exception) {}
                    val reassembler = UdpFecReassembler(sessionKey)
                    val rxBuf = ByteArray(2048)
                    val dgram = DatagramPacket(rxBuf, rxBuf.size)
                    var prevUnrecoverable = 0L

                    val peerAddr = socket.inetAddress
                    while (isAlive()) {
                        try {
                            dgram.length = rxBuf.size
                            activeUdp.receive(dgram)
                            if (peerAddr != null && dgram.address != peerAddr) {
                                continue
                            }
                            val completed = reassembler.pushDatagram(dgram.data, dgram.length)
                            val curUnrecoverable = reassembler.unrecoverableDroppedFrames
                            if (curUnrecoverable > prevUnrecoverable) {
                                val delta = curUnrecoverable - prevUnrecoverable
                                droppedFramesCounter.addAndGet(delta)
                                prevUnrecoverable = curUnrecoverable
                                sendDiag(
                                    "TV_DROP reason=udp_unrecoverable delta=$delta total_drops=${droppedFramesCounter.get()} " +
                                        "fec_recovered=${reassembler.fecRecoveredPackets}"
                                )
                            }
                            if (completed != null) {
                                if (completed.hadUnrecoverableGap) {
                                    sendKeyframeRequest()
                                }
                                if (completed.length > Protocol.MAX_FRAME_SIZE) {
                                    sendKeyframeRequest()
                                    continue
                                }
                                val pkt = videoPool.poll() ?: PooledPacket(maxOf(completed.length, 256 * 1024))
                                pkt.ensureCapacity(completed.length)
                                System.arraycopy(completed.data, 0, pkt.data, 0, completed.length)
                                pkt.ptsUs = completed.ptsUs
                                pkt.length = completed.length
                                pkt.needsKeyframeResync = completed.hadUnrecoverableGap

                                var queued = false
                                while (isAlive() && !queued) {
                                    queued = videoQueue.offer(pkt, 50, TimeUnit.MILLISECONDS)
                                }
                                if (!queued) {
                                    videoPool.offer(pkt)
                                }
                            }
                        } catch (_: SocketTimeoutException) {
                            // Normal poll timeout
                        } catch (e: Exception) {
                            if (isAlive()) {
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

                while (isAlive()) {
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
                            if (!isVideoKeyframe(pkt.data, pkt.length, hs.videoCodec)) {
                                sendDiag("TV_SKIP reason=awaiting_keyframe len=${pkt.length} vq=${videoQueue.size}")
                                sendKeyframeRequest()
                                continue
                            }
                            awaitingKeyframe = false
                        }

                        var inIdx = -1
                        while (isAlive() && inIdx < 0) {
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
                                sendDiag("TV_DROP reason=oversized_input len=${pkt.length} cap=${inputBuf?.capacity() ?: -1}")
                                sendKeyframeRequest()
                                Log.w(
                                    TAG,
                                    "Video frame (${pkt.length} B) exceeded codec input capacity; requested keyframe"
                                )
                            }
                        }
                    } catch (_: IllegalStateException) {
                        abortSession()
                        break
                    } catch (e: Exception) {
                        Log.w(TAG, "Decoder feed warning: ${e.message}")
                        abortSession()
                        break
                    } finally {
                        pkt.needsKeyframeResync = false
                        pkt.shrinkIfOversized()
                        videoPool.offer(pkt)
                    }
                }
            }, "LocalCast-VideoFeed").apply {
                isDaemon = true
                start()
            }

            val streamHz = hs.fps.toDouble().coerceIn(15.0, displayHz)
            val framePeriodNs = (1_000_000_000.0 / streamHz).toLong()
            val sharedVideoBaseOffsetNs = AtomicLong(Long.MIN_VALUE)

            drainThread = Thread({
                try {
                    Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY)
                } catch (_: Exception) {}
                val bufInfo = MediaCodec.BufferInfo()
                val nextInfo = MediaCodec.BufferInfo()

                val minJitterNs = if (hs.lowLatency) maxOf(framePeriodNs, 16_000_000L) else maxOf((framePeriodNs * 3L) / 2L, 24_000_000L)
                val maxJitterNs = if (hs.lowLatency) 45_000_000L else 65_000_000L
                // Keep SurfaceFlinger lead cap strictly above (maxJitterNs + 2 frames) so drainThread
                // never sleeps on normal frames and MediaCodec stays drained at real hardware speed (~4ms).
                val maxSurfaceLeadNs = maxJitterNs + (framePeriodNs * 2L)
                val lateDropThresholdNs = if (hs.lowLatency) -45_000_000L else -75_000_000L
                val resyncAheadNs = maxSurfaceLeadNs + 35_000_000L

                var adaptiveJitterNs = minJitterNs
                var jitterEmaNs = 0L
                var baseOffsetNs = Long.MIN_VALUE
                var lastPtsNs = Long.MIN_VALUE
                var lastArrivalNs = 0L
                var lastScheduledRenderNs = 0L
                var renderedTotal = 0L
                var lateStreakStartNs = 0L

                var statsWindowStartNs = System.nanoTime()
                var renderedInWindow = 0
                var decodeUsSum = 0L
                var decodeUsMin = Long.MAX_VALUE
                var decodeUsMax = 0L
                var decodeUsSamples = 0
                var arrGapMaxNs = 0L
                var ptsGapMaxNs = 0L
                var vqMax = 0
                var resyncsInWindow = 0
                var surfaceWaitsInWindow = 0

                while (isAlive()) {
                    try {
                        var outIdx = activeVideoCodec.dequeueOutputBuffer(bufInfo, 10_000)
                        val nowLoopNs = System.nanoTime()
                        val curVq = videoQueue.size
                        if (curVq > vqMax) vqMax = curVq

                        // Non-blocking 1Hz TV stats + HUD + diag tick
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
                                    queueDepth = curVq
                                )
                                enqueueControl(Protocol.FRAME_TYPE_STATS, 0L, payload)
                            }

                            if (hs.diagLog) {
                                val decMinMs = if (decodeUsMin == Long.MAX_VALUE) 0.0 else decodeUsMin / 1000.0
                                sendDiag(
                                    String.format(
                                        java.util.Locale.US,
                                        "TV_TICK fps=%.1f dec_min=%.1fms dec_avg=%.1fms dec_max=%.1fms buf=%dms jitter=%.1fms arr_max=%.1fms pts_max=%.1fms vq_max=%d drops=%d resyncs=%d waits=%d",
                                        fpsVal,
                                        decMinMs,
                                        avgDecodeUs / 1000.0,
                                        decodeUsMax / 1000.0,
                                        adaptiveJitterNs / 1_000_000L,
                                        jitterEmaNs / 1_000_000.0,
                                        arrGapMaxNs / 1_000_000.0,
                                        ptsGapMaxNs / 1_000_000.0,
                                        vqMax,
                                        dropsTotal,
                                        resyncsInWindow,
                                        surfaceWaitsInWindow
                                    )
                                )
                            }

                            val transportLabel = if (boundUdpPort != null) "UDP+FEC" else "TCP"
                            val encTag = if (sessionKey != null) "  •  ENC" else ""
                            val hdrTag = if (hs.hdr) " HDR10" else ""
                            val audioLabel = if (!hs.audioEnabled) "No Audio" else if (hs.isOpusAudio) "Opus" else "PCM"
                            val delayMs = audioDelayMs.get()
                            val delayTag = if (delayMs != 0) " (${if (delayMs > 0) "+" else ""}${delayMs}ms)" else ""
                            val primaryHud = String.format(
                                java.util.Locale.US,
                                "%.1f FPS  •  %dx%d  •  %s%s  •  %s%s",
                                fpsVal,
                                hs.width,
                                hs.height,
                                hs.videoCodec.uppercase(),
                                hdrTag,
                                transportLabel,
                                encTag
                            )
                            val secondaryHud = String.format(
                                java.util.Locale.US,
                                "Dec: %.1fms  •  Buf: %dms  •  Drop: %d  •  %s%s",
                                avgDecodeUs / 1000.0,
                                adaptiveJitterNs / 1_000_000L,
                                dropsTotal,
                                audioLabel,
                                delayTag
                            )
                            callbacks.onHudStats(primaryHud, secondaryHud)

                            statsWindowStartNs = nowLoopNs
                            renderedInWindow = 0
                            decodeUsSum = 0L
                            decodeUsMin = Long.MAX_VALUE
                            decodeUsMax = 0L
                            decodeUsSamples = 0
                            arrGapMaxNs = 0L
                            ptsGapMaxNs = 0L
                            vqMax = 0
                            resyncsInWindow = 0
                            surfaceWaitsInWindow = 0
                        }

                        if (outIdx < 0) continue

                        var curPtsUs = bufInfo.presentationTimeUs
                        var readyNs = System.nanoTime()

                        // Track Wi-Fi arrival jitter (fast attack on bursts, slow decay when stable)
                        val ptsNsInit = curPtsUs * 1000L
                        var lastDPtsNs = 0L
                        var lastDArrNs = 0L
                        if (lastPtsNs != Long.MIN_VALUE && lastArrivalNs != 0L && ptsNsInit > lastPtsNs) {
                            val dPts = ptsNsInit - lastPtsNs
                            val dArr = readyNs - lastArrivalNs
                            lastDPtsNs = dPts
                            lastDArrNs = dArr
                            if (dPts > ptsGapMaxNs) ptsGapMaxNs = dPts
                            if (dArr > arrGapMaxNs) arrGapMaxNs = dArr
                            if (dPts in 2_000_000L..100_000_000L && dArr in 0L..150_000_000L) {
                                val instJitter = kotlin.math.abs(dArr - dPts)
                                jitterEmaNs = if (instJitter > jitterEmaNs) {
                                    (jitterEmaNs * 3L + instJitter) / 4L
                                } else {
                                    (jitterEmaNs * 63L + instJitter) / 64L
                                }
                                adaptiveJitterNs = (minJitterNs + (jitterEmaNs * 3L) / 2L)
                                    .coerceIn(minJitterNs, maxJitterNs)
                            }
                        }

                        var ptsNs = ptsNsInit
                        if (ptsNs <= 0L) {
                            activeVideoCodec.releaseOutputBuffer(outIdx, true)
                            renderedInWindow++
                            continue
                        }

                        if (baseOffsetNs == Long.MIN_VALUE ||
                            renderedTotal == 3L ||
                            (lastPtsNs != Long.MIN_VALUE && ptsNs < lastPtsNs)
                        ) {
                            baseOffsetNs = (readyNs + adaptiveJitterNs) - ptsNs
                            lastScheduledRenderNs = 0L
                        }

                        var renderTimeNs = ptsNs + baseOffsetNs
                        var leadNs = renderTimeNs - readyNs

                        // Skip late_drain drops during initial MediaCodec warm-up (first 10 frames),
                        // then drop stale frames only when genuinely behind deadline AND a newer frame is ready.
                        while (isAlive() && renderedTotal >= 10L && leadNs < lateDropThresholdNs) {
                            val newerIdx = activeVideoCodec.dequeueOutputBuffer(nextInfo, 0)
                            if (newerIdx >= 0) {
                                activeVideoCodec.releaseOutputBuffer(outIdx, false)
                                val dropsNow = droppedFramesCounter.incrementAndGet()
                                if (hs.diagLog) sendDiag(
                                    String.format(
                                        java.util.Locale.US,
                                        "TV_DROP reason=late_drain lead_ms=%.1f d_pts=%.1fms d_arr=%.1fms buf=%dms vq=%d total_drops=%d",
                                        leadNs / 1_000_000.0,
                                        lastDPtsNs / 1_000_000.0,
                                        lastDArrNs / 1_000_000.0,
                                        adaptiveJitterNs / 1_000_000L,
                                        videoQueue.size,
                                        dropsNow
                                    )
                                )
                                outIdx = newerIdx
                                curPtsUs = nextInfo.presentationTimeUs
                                ptsNs = curPtsUs * 1000L
                                readyNs = System.nanoTime()
                                renderTimeNs = ptsNs + baseOffsetNs
                                leadNs = renderTimeNs - readyNs
                            } else {
                                break
                            }
                        }

                        val decUs = decodeTracker.measureDecodeUs(curPtsUs, readyNs)
                        if (decUs >= 0L) {
                            decodeUsSum += decUs
                            if (decUs < decodeUsMin) decodeUsMin = decUs
                            if (decUs > decodeUsMax) decodeUsMax = decUs
                            decodeUsSamples++
                        }

                        lastPtsNs = ptsNs
                        lastArrivalNs = readyNs

                        if (leadNs > resyncAheadNs) {
                            lateStreakStartNs = 0L
                            resyncsInWindow++
                            if (hs.diagLog) sendDiag(
                                String.format(
                                    java.util.Locale.US,
                                    "TV_RESYNC lead_ms=%.1f d_pts=%.1fms d_arr=%.1fms buf=%dms vq=%d",
                                    leadNs / 1_000_000.0,
                                    lastDPtsNs / 1_000_000.0,
                                    lastDArrNs / 1_000_000.0,
                                    adaptiveJitterNs / 1_000_000L,
                                    videoQueue.size
                                )
                            )
                            baseOffsetNs = (readyNs + adaptiveJitterNs) - ptsNs
                            renderTimeNs = readyNs + adaptiveJitterNs
                        } else if (leadNs < lateDropThresholdNs) {
                            // Transient Wi-Fi pause/burst: do NOT shift baseOffsetNs forward on the first
                            // delayed frame (shifting it +150ms caused a +130ms overshoot & Thread.sleep
                            // stalls on the following burst frames!). Render immediately and let the burst
                            // catch right back up to live clock; only re-anchor if stuck late for >450ms.
                            if (lateStreakStartNs == 0L) {
                                lateStreakStartNs = readyNs
                            }
                            if (readyNs - lateStreakStartNs > 450_000_000L) {
                                lateStreakStartNs = 0L
                                resyncsInWindow++
                                if (hs.diagLog) sendDiag(
                                    String.format(
                                        java.util.Locale.US,
                                        "TV_RESYNC lead_ms=%.1f d_pts=%.1fms d_arr=%.1fms buf=%dms vq=%d",
                                        leadNs / 1_000_000.0,
                                        lastDPtsNs / 1_000_000.0,
                                        lastDArrNs / 1_000_000.0,
                                        adaptiveJitterNs / 1_000_000L,
                                        videoQueue.size
                                    )
                                )
                                baseOffsetNs = (readyNs + adaptiveJitterNs) - ptsNs
                                renderTimeNs = readyNs + adaptiveJitterNs
                            } else {
                                renderTimeNs = readyNs
                            }
                        } else {
                            lateStreakStartNs = 0L
                            val desiredOffsetNs = (readyNs + adaptiveJitterNs) - ptsNs
                            val diff = desiredOffsetNs - baseOffsetNs
                            baseOffsetNs += if (diff < 0L) diff / 40L else diff / 160L
                            renderTimeNs = ptsNs + baseOffsetNs
                        }

                        val minGapNs = (framePeriodNs * 6L) / 10L
                        val maxAllowedRenderNs = readyNs + adaptiveJitterNs + framePeriodNs
                        if (lastScheduledRenderNs != 0L && renderTimeNs < lastScheduledRenderNs + minGapNs) {
                            renderTimeNs = minOf(lastScheduledRenderNs + framePeriodNs, maxAllowedRenderNs)
                        }

                        val waitLeadNs = (renderTimeNs - System.nanoTime()) - maxSurfaceLeadNs
                        if (waitLeadNs > 5_000_000L && waitLeadNs < 80_000_000L) {
                            surfaceWaitsInWindow++
                            Thread.sleep(waitLeadNs / 1_000_000L)
                        }

                        lastScheduledRenderNs = renderTimeNs
                        sharedVideoBaseOffsetNs.set(baseOffsetNs)
                        activeVideoCodec.releaseOutputBuffer(outIdx, renderTimeNs)
                        renderedInWindow++
                        renderedTotal++
                    } catch (_: IllegalStateException) {
                        abortSession()
                        break
                    } catch (_: InterruptedException) {
                        break
                    } catch (e: Exception) {
                        Log.w(TAG, "Decoder drain warning: ${e.message}")
                        abortSession()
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
                if (minBuf <= 0) {
                    throw java.io.IOException("Unsupported audio format: ${hs.audioSampleRate}Hz ${hs.audioChannels}ch (err=$minBuf)")
                }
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
                val buildAndPlayTrack: () -> AudioTrack = {
                    val b = AudioTrack.Builder()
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
                        b.setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
                    }
                    val t = b.build()
                    try {
                        t.play()
                    } catch (e: Exception) {
                        try { t.release() } catch (_: Exception) {}
                        throw e
                    }
                    t
                }

                var activeTrack = buildAndPlayTrack()
                audioTrack = activeTrack
                var currentAudioRate = hs.audioSampleRate
                val recreateTrack: () -> Boolean = {
                    Log.w(TAG, "AudioTrack dead object (route changed); recreating")
                    try { activeTrack.stop() } catch (_: Exception) {}
                    try { activeTrack.release() } catch (_: Exception) {}
                    try {
                        val next = buildAndPlayTrack()
                        if (currentAudioRate != next.sampleRate && currentAudioRate in 8000..192000) {
                            next.playbackRate = currentAudioRate
                        }
                        activeTrack = next
                        audioTrack = next
                        true
                    } catch (e: Exception) {
                        Log.w(TAG, "AudioTrack recreate failed: ${e.message}")
                        audioTrack = null
                        false
                    }
                }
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

                    while (isAlive()) {
                        val pkt = try {
                            queue.poll(50, TimeUnit.MILLISECONDS)
                        } catch (_: InterruptedException) {
                            break
                        } ?: continue
                        try {
                            // Align audio playback smoothly with video jitter buffer + user audio delay offset
                            val vBase = sharedVideoBaseOffsetNs.get()
                            if (vBase != Long.MIN_VALUE && pkt.ptsUs > 0L) {
                                val userDelayNs = audioDelayMs.get().toLong() * 1_000_000L
                                val targetPlayNs = (pkt.ptsUs * 1000L) + vBase + userDelayNs
                                val leadNs = targetPlayNs - System.nanoTime()
                                if (leadNs in 8_000_000L..160_000_000L) {
                                    // Subtract ~8ms AudioTrack internal latency so sound hits speakers right on video VSync
                                    val sleepMs = ((leadNs - 8_000_000L) / 1_000_000L).coerceIn(1L, 120L)
                                    Thread.sleep(sleepMs)
                                } else if (leadNs < -90_000_000L && queue.size >= 2) {
                                    // Audio fell noticeably behind video; drop one stale chunk to snap back in sync
                                    continue
                                }
                            }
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
                                while (outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED || outIdx >= 0) {
                                    if (outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                                        val fmt = activeOpus.outputFormat
                                        val outRate = fmt.getInteger(MediaFormat.KEY_SAMPLE_RATE)
                                        if (outRate in 8000..192000 && outRate != activeTrack.sampleRate) {
                                            currentAudioRate = outRate
                                            activeTrack.playbackRate = outRate
                                        }
                                        outIdx = activeOpus.dequeueOutputBuffer(outInfo, 0)
                                        continue
                                    }
                                    val outBuf = activeOpus.getOutputBuffer(outIdx)
                                    if (outBuf != null && outInfo.size > 0) {
                                        outBuf.position(outInfo.offset)
                                        outBuf.limit(outInfo.offset + outInfo.size)
                                        val written = activeTrack.write(outBuf, outInfo.size, AudioTrack.WRITE_BLOCKING)
                                        if (written == AudioTrack.ERROR_DEAD_OBJECT) {
                                            activeOpus.releaseOutputBuffer(outIdx, false)
                                            if (!recreateTrack()) {
                                                throw java.io.IOException("AudioTrack dead object (recreate failed)")
                                            }
                                            break
                                        }
                                    }
                                    activeOpus.releaseOutputBuffer(outIdx, false)
                                    outIdx = activeOpus.dequeueOutputBuffer(outInfo, 0)
                                }
                            } else {
                                val written = activeTrack.write(pkt.data, 0, pkt.length)
                                if (written == AudioTrack.ERROR_DEAD_OBJECT && !recreateTrack()) {
                                    throw java.io.IOException("AudioTrack dead object (recreate failed)")
                                }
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

            // Read TCP stream frames (audio, PING/PONG, RUMBLE, STOP, and video when in TCP mode)
            val dataIn = DataInputStream(bufferedIn)
            var scratchSkipBuf = ByteArray(16 * 1024)
            val headerBytes = ByteArray(13)

            while (isAlive()) {
                dataIn.readFully(headerBytes, 0, 13)
                val frameType = headerBytes[0]
                val ptsUs = ((headerBytes[1].toLong() and 0xFF) shl 56) or
                    ((headerBytes[2].toLong() and 0xFF) shl 48) or
                    ((headerBytes[3].toLong() and 0xFF) shl 40) or
                    ((headerBytes[4].toLong() and 0xFF) shl 32) or
                    ((headerBytes[5].toLong() and 0xFF) shl 24) or
                    ((headerBytes[6].toLong() and 0xFF) shl 16) or
                    ((headerBytes[7].toLong() and 0xFF) shl 8) or
                    (headerBytes[8].toLong() and 0xFF)
                val wireLength = ((headerBytes[9].toInt() and 0xFF) shl 24) or
                    ((headerBytes[10].toInt() and 0xFF) shl 16) or
                    ((headerBytes[11].toInt() and 0xFF) shl 8) or
                    (headerBytes[12].toInt() and 0xFF)
                val tagOverhead = if (streamCipher != null) Crypto.TAG_LEN else 0
                val maxAllowed = when (frameType) {
                    Protocol.FRAME_TYPE_VIDEO, Protocol.FRAME_TYPE_BENCH -> Protocol.MAX_FRAME_SIZE
                    Protocol.FRAME_TYPE_AUDIO -> Protocol.MAX_AUDIO_FRAME_SIZE
                    Protocol.FRAME_TYPE_DIAG -> 16 * 1024 + tagOverhead
                    else -> 1024 + tagOverhead
                }
                if (wireLength < tagOverhead || wireLength > maxAllowed) {
                    throw java.io.IOException("Invalid frame length: $wireLength (expected $tagOverhead..$maxAllowed)")
                }

                when (frameType) {
                    Protocol.FRAME_TYPE_VIDEO -> {
                        if (wireLength == 0 && streamCipher == null) continue
                        val pkt = videoPool.poll() ?: PooledPacket(maxOf(wireLength, 256 * 1024))
                        pkt.ensureCapacity(wireLength)
                        dataIn.readFully(pkt.data, 0, wireLength)
                        val plainLen = if (streamCipher != null) {
                            val d = streamCipher.decryptTcpInPlace(headerBytes, pkt.data, wireLength)
                            if (d < 0) throw java.io.IOException("Video frame AEAD authentication failed")
                            d
                        } else {
                            wireLength
                        }
                        if (plainLen <= 0) {
                            videoPool.offer(pkt)
                            continue
                        }
                        pkt.ptsUs = ptsUs
                        pkt.length = plainLen
                        pkt.needsKeyframeResync = false
                        var queued = false
                        while (isAlive() && !queued) {
                            queued = videoQueue.offer(pkt, 50, TimeUnit.MILLISECONDS)
                        }
                        if (!queued) {
                            videoPool.offer(pkt)
                        }
                    }
                    Protocol.FRAME_TYPE_AUDIO -> {
                        if (audioQueue != null && audioPool != null && wireLength > 0) {
                            val pkt = audioPool.poll() ?: PooledPacket(maxOf(wireLength, 8 * 1024))
                            pkt.ensureCapacity(wireLength)
                            dataIn.readFully(pkt.data, 0, wireLength)
                            val plainLen = if (streamCipher != null) {
                                val d = streamCipher.decryptTcpInPlace(headerBytes, pkt.data, wireLength)
                                if (d < 0) throw java.io.IOException("Audio frame AEAD authentication failed")
                                d
                            } else {
                                wireLength
                            }
                            if (plainLen <= 0) {
                                audioPool.offer(pkt)
                                continue
                            }
                            pkt.ptsUs = ptsUs
                            pkt.length = plainLen
                            if (!audioQueue.offer(pkt)) {
                                val stale = audioQueue.poll()
                                if (stale != null) audioPool.offer(stale)
                                if (!audioQueue.offer(pkt)) {
                                    audioPool.offer(pkt)
                                }
                            }
                        } else if (wireLength > 0) {
                            if (wireLength > scratchSkipBuf.size) {
                                scratchSkipBuf = ByteArray(wireLength)
                            }
                            dataIn.readFully(scratchSkipBuf, 0, wireLength)
                            if (streamCipher != null) {
                                if (streamCipher.decryptTcpInPlace(headerBytes, scratchSkipBuf, wireLength) < 0) {
                                    throw java.io.IOException("Frame AEAD authentication failed")
                                }
                            }
                        }
                    }
                    Protocol.FRAME_TYPE_RUMBLE -> {
                        if (wireLength > scratchSkipBuf.size) scratchSkipBuf = ByteArray(wireLength)
                        if (wireLength > 0) dataIn.readFully(scratchSkipBuf, 0, wireLength)
                        val plainLen = if (streamCipher != null) {
                            val d = streamCipher.decryptTcpInPlace(headerBytes, scratchSkipBuf, wireLength)
                            if (d < 0) throw java.io.IOException("Rumble frame AEAD authentication failed")
                            d
                        } else {
                            wireLength
                        }
                        if (plainLen >= 7) {
                            val padId = scratchSkipBuf[0].toInt() and 0xFF
                            val strong = ((scratchSkipBuf[1].toInt() and 0xFF) shl 8) or (scratchSkipBuf[2].toInt() and 0xFF)
                            val weak = ((scratchSkipBuf[3].toInt() and 0xFF) shl 8) or (scratchSkipBuf[4].toInt() and 0xFF)
                            val durationMs = ((scratchSkipBuf[5].toInt() and 0xFF) shl 8) or (scratchSkipBuf[6].toInt() and 0xFF)
                            callbacks.onRumble(padId, strong, weak, durationMs)
                        }
                    }
                    Protocol.FRAME_TYPE_PING -> {
                        if (wireLength > 0) {
                            if (wireLength > scratchSkipBuf.size) scratchSkipBuf = ByteArray(wireLength)
                            dataIn.readFully(scratchSkipBuf, 0, wireLength)
                            if (streamCipher != null) {
                                if (streamCipher.decryptTcpInPlace(headerBytes, scratchSkipBuf, wireLength) < 0) {
                                    throw java.io.IOException("Ping frame AEAD authentication failed")
                                }
                            }
                        }
                        if (controlOut != null) {
                            enqueueControl(Protocol.FRAME_TYPE_PONG, ptsUs)
                        }
                    }
                    Protocol.FRAME_TYPE_STOP -> {
                        if (wireLength > 0) {
                            if (wireLength > scratchSkipBuf.size) scratchSkipBuf = ByteArray(wireLength)
                            dataIn.readFully(scratchSkipBuf, 0, wireLength)
                            if (streamCipher != null) {
                                if (streamCipher.decryptTcpInPlace(headerBytes, scratchSkipBuf, wireLength) < 0) {
                                    throw java.io.IOException("Stop frame AEAD authentication failed")
                                }
                            }
                        }
                        stopReason = "Sender stopped the stream"
                        stopIsError = false
                        break
                    }
                    else -> {
                        if (wireLength > 0) {
                            if (wireLength > scratchSkipBuf.size) scratchSkipBuf = ByteArray(wireLength)
                            dataIn.readFully(scratchSkipBuf, 0, wireLength)
                            if (streamCipher != null) {
                                if (streamCipher.decryptTcpInPlace(headerBytes, scratchSkipBuf, wireLength) < 0) {
                                    throw java.io.IOException("Frame AEAD authentication failed")
                                }
                            }
                        }
                    }
                }
            }
        } catch (e: Exception) {
            val expectedStop = stopRequestedToken.get() == token || !running.get()
            if (!expectedStop) {
                Log.e(TAG, "Stream closed: ${e.message}", e)
                stopReason = e.message?.takeIf { it.isNotBlank() } ?: "Connection lost"
                stopIsError = true
            }
        } finally {
            stopRequestedToken.set(token)
            sessionActive.set(false)
            if (activeClientSocket === socket) {
                activeClientSocket = null
                activeControlOut = null
                activeControlCipher = null
                activeFeedbackEnabled = false
                clearControlQueues()
            }
            if (udpSocket != null && activeUdpSocket === udpSocket) {
                activeUdpSocket = null
            }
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
            try { videoCodec?.stop() } catch (_: Exception) {}
            try { videoCodec?.release() } catch (_: Exception) {}
            try { opusCodec?.stop() } catch (_: Exception) {}
            try { opusCodec?.release() } catch (_: Exception) {}
            try { audioTrack?.stop() } catch (_: Exception) {}
            try { audioTrack?.release() } catch (_: Exception) {}
            try { sessionCipher?.clear() } catch (_: Exception) {}
            sessionKey?.let { java.util.Arrays.fill(it, 0.toByte()) }
            try {
                socket.close()
            } catch (_: Exception) {}

            val owned = activeSessionToken.compareAndSet(token, 0L)
            if (streamStartedNotified && owned) {
                callbacks.onStreamStopped(stopReason, stopIsError)
            }
        }
    }

    companion object {
        private const val TAG = "LocalCastStream"
        private const val HANDSHAKE_TIMEOUT_MS = 5_000
        private const val STREAM_TIMEOUT_MS = 15_000
    }
}
