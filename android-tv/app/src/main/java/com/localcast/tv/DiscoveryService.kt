package com.localcast.tv

import android.content.Context
import android.media.MediaCodecList
import android.media.MediaFormat
import android.net.wifi.WifiManager
import android.os.Build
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
    private val deviceName: String,
    private val screenWidth: Int,
    private val screenHeight: Int
) {
    private val running = AtomicBoolean(false)
    private var workerThread: Thread? = null
    private var multicastLock: WifiManager.MulticastLock? = null
    private val deviceId: String = getOrCreateDeviceId()

    private fun getOrCreateDeviceId(): String {
        val prefs = context.getSharedPreferences("localcast", Context.MODE_PRIVATE)
        val existing = prefs.getString("device_id", null)
        if (existing != null) return existing
        val created = UUID.randomUUID().toString()
        prefs.edit().putString("device_id", created).apply()
        return created
    }

    private fun detectSupportedCodecs(): List<String> {
        val supported = mutableListOf("h264")
        try {
            val codecs = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
            val hasHwHevc = codecs.any { info ->
                if (info.isEncoder) return@any false
                if (!info.supportedTypes.any { it.equals(MediaFormat.MIMETYPE_VIDEO_HEVC, ignoreCase = true) }) {
                    return@any false
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    info.isHardwareAccelerated
                } else {
                    val name = info.name.lowercase()
                    !name.startsWith("omx.google.") && !name.startsWith("c2.android.") && !name.contains("sw")
                }
            }
            if (hasHwHevc) {
                supported.add("h265")
            }
        } catch (e: Exception) {
            Log.w(TAG, "Codec probe warning: ${e.message}")
        }
        return supported
    }

    private fun buildBeaconBytes(): ByteArray {
        val codecsArray = JSONArray().apply {
            for (c in detectSupportedCodecs()) put(c)
        }
        val json = JSONObject().apply {
            put("type", "localcast_receiver")
            put("version", Protocol.PROTOCOL_VERSION)
            put("id", deviceId)
            put("name", deviceName)
            put("model", "${Build.MANUFACTURER} ${Build.MODEL}".trim())
            put("stream_port", Protocol.STREAM_PORT)
            put("width", screenWidth)
            put("height", screenHeight)
            put("codecs", codecsArray)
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
        running.set(false)
        workerThread?.interrupt()
        workerThread = null
        try {
            multicastLock?.let { if (it.isHeld) it.release() }
        } catch (_: Exception) {}
        multicastLock = null
    }

    private fun runLoop() {
        val beaconBytes = buildBeaconBytes()
        var socket: MulticastSocket? = null
        try {
            socket = MulticastSocket(null).apply {
                reuseAddress = true
                broadcast = true
                soTimeout = 250
                bind(InetSocketAddress(Protocol.DISCOVERY_PORT))
            }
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
                val now = System.currentTimeMillis()
                if (now - lastBeaconMs >= 1500L) {
                    lastBeaconMs = now
                    try {
                        socket.send(DatagramPacket(beaconBytes, beaconBytes.size, broadcastAddr, Protocol.DISCOVERY_PORT))
                        socket.send(DatagramPacket(beaconBytes, beaconBytes.size, multicastGroup, Protocol.DISCOVERY_PORT))
                    } catch (e: Exception) {
                        Log.d(TAG, "Beacon send warning: ${e.message}")
                    }
                }

                // Listen for discovery probes
                try {
                    val packet = DatagramPacket(rxBuf, rxBuf.size)
                    socket.receive(packet)
                    val text = String(packet.data, 0, packet.length, Charsets.UTF_8)
                    val obj = JSONObject(text)
                    if (obj.optString("type") == "localcast_discover") {
                        val reply = DatagramPacket(beaconBytes, beaconBytes.size, packet.address, packet.port)
                        socket.send(reply)
                    }
                } catch (_: SocketTimeoutException) {
                    // Normal timeout
                } catch (_: Exception) {
                    // Ignore malformed packets
                }
            }
        } catch (e: Exception) {
            Log.e(TAG, "Discovery loop error: ${e.message}", e)
        } finally {
            try {
                socket?.close()
            } catch (_: Exception) {}
        }
    }

    companion object {
        private const val TAG = "LocalCastDiscovery"
    }
}
