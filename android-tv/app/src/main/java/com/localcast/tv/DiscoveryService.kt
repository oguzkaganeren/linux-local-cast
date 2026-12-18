package com.localcast.tv

import android.content.Context
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.net.wifi.WifiManager
import android.os.Build
import android.os.SystemClock
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.net.DatagramPacket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.MulticastSocket
import java.net.SocketTimeoutException
import java.util.UUID
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Broadcasts LocalCast receiver presence on UDP 53318 and replies immediately
 * to discovery probes from Linux senders — zero internet required.
 */
class DiscoveryService(
    private val context: Context,
    private val deviceNameProvider: () -> String,
    private val screenWidth: Int,
    private val screenHeight: Int,
    private val isPinRequiredProvider: () -> Boolean = { false }
) {
    private val running = AtomicBoolean(false)
    private var workerThread: Thread? = null
    @Volatile
    private var activeSocket: MulticastSocket? = null
    private var multicastLock: WifiManager.MulticastLock? = null
    private val deviceId: String = getOrCreateDeviceId()
    private val appVersion: String = resolveAppVersion()

    private fun resolveAppVersion(): String = try {
        val pkgInfo = context.packageManager.getPackageInfo(context.packageName, 0)
        pkgInfo.versionName ?: "1.0.0"
    } catch (_: Exception) {
        "1.0.0"
    }

    private fun getOrCreateDeviceId(): String {
        val prefs = context.getSharedPreferences("localcast", Context.MODE_PRIVATE)
        val existing = prefs.getString("device_id", null)
        if (existing != null) return existing
        val created = UUID.randomUUID().toString()
        prefs.edit().putString("device_id", created).apply()
        return created
    }

    private fun detectSupportedCodecs(): Pair<List<String>, List<String>> {
        val videoCodecs = mutableListOf("h264")
        val audioCodecs = mutableListOf("pcm_s16le")
        try {
            val codecs = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
            var hasHwHevc = false
            var hasHwHevc10Bit = false
            var hasHwHdr10 = false
            var hasHwAv1 = false
            var hasOpus = false

            for (info in codecs) {
                if (info.isEncoder) continue
                val isHw = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    info.isHardwareAccelerated
                } else {
                    val name = info.name.lowercase()
                    !name.startsWith("omx.google.") && !name.startsWith("c2.android.") && !name.contains("sw")
                }

                if (isHw && info.supportedTypes.any { it.equals(MediaFormat.MIMETYPE_VIDEO_HEVC, ignoreCase = true) }) {
                    hasHwHevc = true
                    try {
                        val caps = info.getCapabilitiesForType(MediaFormat.MIMETYPE_VIDEO_HEVC)
                        for (pl in caps.profileLevels) {
                            if (pl.profile == MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10) {
                                hasHwHevc10Bit = true
                            }
                            if (pl.profile == MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10HDR10 ||
                                (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q &&
                                    pl.profile == MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10HDR10Plus)
                            ) {
                                hasHwHevc10Bit = true
                                hasHwHdr10 = true
                            }
                        }
                    } catch (_: Exception) {}
                }

                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q &&
                    isHw &&
                    info.supportedTypes.any { it.equals(MediaFormat.MIMETYPE_VIDEO_AV1, ignoreCase = true) }
                ) {
                    hasHwAv1 = true
                }

                if (info.supportedTypes.any { it.equals(MediaFormat.MIMETYPE_AUDIO_OPUS, ignoreCase = true) }) {
                    hasOpus = true
                }
            }

            if (hasHwHevc) videoCodecs.add("h265")
            if (hasHwHevc10Bit) videoCodecs.add("h265_10bit")
            if (hasHwHdr10) videoCodecs.add("hdr10")
            if (hasHwAv1) videoCodecs.add("av1")
            if (hasOpus) audioCodecs.add("opus")
        } catch (e: Exception) {
            Log.w(TAG, "Codec probe warning: ${e.message}")
        }
        return Pair(videoCodecs, audioCodecs)
    }

    private val cachedCodecs: Pair<List<String>, List<String>> by lazy { detectSupportedCodecs() }

    private fun buildBeaconBytes(): ByteArray {
        val (videoCodecs, audioCodecs) = cachedCodecs
        val codecsArray = JSONArray().apply {
            for (c in videoCodecs) put(c)
        }
        val audioCodecsArray = JSONArray().apply {
            for (c in audioCodecs) put(c)
        }
        val json = JSONObject().apply {
            put("type", "localcast_receiver")
            put("version", Protocol.PROTOCOL_VERSION)
            put("id", deviceId)
            put("name", deviceNameProvider())
            put("model", "${Build.MANUFACTURER} ${Build.MODEL}".trim())
            put("stream_port", Protocol.STREAM_PORT)
            put("width", screenWidth)
            put("height", screenHeight)
            put("codecs", codecsArray)
            put("audio_codecs", audioCodecsArray)
            put("pin_required", isPinRequiredProvider())
            put("app_version", appVersion)
        }
        return json.toString().toByteArray(Charsets.UTF_8)
    }

    fun start() {
        if (running.getAndSet(true)) return

        try {
            val wifiMgr = context.applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
            multicastLock = wifiMgr?.createMulticastLock("LocalCastDiscovery")?.apply {
                setReferenceCounted(true)
                acquire()
            }
        } catch (e: Exception) {
            Log.w(TAG, "MulticastLock unavailable: ${e.message}")
        }

        workerThread = Thread({
            runLoop()
        }, "LocalCast-Discovery").apply {
            isDaemon = true
            start()
        }
    }

    fun stop() {
        if (!running.getAndSet(false)) return
        try {
            activeSocket?.close()
        } catch (_: Exception) {}
        activeSocket = null
        workerThread?.interrupt()
        workerThread = null
        try {
            multicastLock?.let { if (it.isHeld) it.release() }
        } catch (_: Exception) {}
        multicastLock = null
    }

    private fun runLoop() {
        var socket: MulticastSocket? = null
        try {
            socket = MulticastSocket(null).apply {
                reuseAddress = true
                broadcast = true
                soTimeout = 250
                bind(InetSocketAddress(Protocol.DISCOVERY_PORT))
            }
            activeSocket = socket
            val multicastGroup = InetAddress.getByName(Protocol.MULTICAST_ADDR)
            try {
                socket.joinGroup(multicastGroup)
            } catch (e: Exception) {
                Log.w(TAG, "joinGroup failed (broadcast will still work): ${e.message}")
            }

            val broadcastAddr = InetAddress.getByName("255.255.255.255")
            val rxBuf = ByteArray(2048)
            var lastBeaconMs = 0L

            while (running.get()) {
                val now = SystemClock.elapsedRealtime()
                if (now - lastBeaconMs >= 1500L) {
                    lastBeaconMs = now
                    val beaconBytes = buildBeaconBytes()
                    try {
                        socket.send(DatagramPacket(beaconBytes, beaconBytes.size, broadcastAddr, Protocol.DISCOVERY_PORT))
                    } catch (e: Exception) {
                        Log.d(TAG, "Broadcast beacon send warning: ${e.message}")
                    }
                    try {
                        socket.send(DatagramPacket(beaconBytes, beaconBytes.size, multicastGroup, Protocol.DISCOVERY_PORT))
                    } catch (e: Exception) {
                        Log.d(TAG, "Multicast beacon send warning: ${e.message}")
                    }
                }

                try {
                    val packet = DatagramPacket(rxBuf, rxBuf.size)
                    socket.receive(packet)
                    val text = String(packet.data, 0, packet.length, Charsets.UTF_8)
                    val obj = JSONObject(text)
                    if (obj.optString("type") == "localcast_discover") {
                        val beaconBytes = buildBeaconBytes()
                        val reply = DatagramPacket(beaconBytes, beaconBytes.size, packet.address, packet.port)
                        socket.send(reply)
                    }
                } catch (_: SocketTimeoutException) {
                } catch (_: Exception) {
                }
            }
        } catch (e: Exception) {
            Log.e(TAG, "Discovery loop error: ${e.message}", e)
        } finally {
            if (activeSocket === socket) {
                activeSocket = null
            }
            try {
                socket?.close()
            } catch (_: Exception) {}
        }
    }

    companion object {
        private const val TAG = "LocalCastDiscovery"
    }
}
