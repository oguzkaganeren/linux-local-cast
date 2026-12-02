package com.localcast.tv

import org.json.JSONObject
import java.io.DataInputStream
import java.io.IOException

object Protocol {
    const val DISCOVERY_PORT = 53318
    const val STREAM_PORT = 53320
    const val MULTICAST_ADDR = "224.0.0.167"
    const val PROTOCOL_VERSION = 1

    const val FRAME_TYPE_VIDEO: Byte = 0x01
    const val FRAME_TYPE_AUDIO: Byte = 0x02
    const val FRAME_TYPE_PING: Byte = 0x03
    const val FRAME_TYPE_STOP: Byte = 0x04

    const val MAX_FRAME_SIZE = 16 * 1024 * 1024 // 16 MiB
}

data class StartHandshake(
    val width: Int,
    val height: Int,
    val fps: Int,
    val audioEnabled: Boolean,
    val audioSampleRate: Int,
    val audioChannels: Int,
    val senderName: String
) {
    companion object {
        fun fromJson(line: String): StartHandshake {
            val obj = JSONObject(line)
            if (obj.optString("type") != "start") {
                throw IOException("Unexpected handshake type: ${obj.optString("type")}")
            }
            return StartHandshake(
                width = obj.optInt("width", 1920),
                height = obj.optInt("height", 1080),
                fps = obj.optInt("fps", 60),
                audioEnabled = obj.optBoolean("audio_enabled", false),
                audioSampleRate = obj.optInt("audio_sample_rate", 48000),
                audioChannels = obj.optInt("audio_channels", 2),
                senderName = obj.optString("sender_name", "Linux PC")
            )
        }
    }
}

data class MediaFrame(
    val type: Byte,
    val ptsUs: Long,
    val payload: ByteArray
)

@Throws(IOException::class)
fun readMediaFrame(input: DataInputStream): MediaFrame {
    val frameType = input.readByte()
    val ptsUs = input.readLong()
    val length = input.readInt()
    if (length < 0 || length > Protocol.MAX_FRAME_SIZE) {
        throw IOException("Invalid frame length: $length")
    }
    val payload = if (length > 0) {
        ByteArray(length).also { input.readFully(it) }
    } else {
        ByteArray(0)
    }
    return MediaFrame(frameType, ptsUs, payload)
}
