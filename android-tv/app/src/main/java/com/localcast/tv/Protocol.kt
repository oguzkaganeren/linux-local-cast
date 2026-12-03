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
    const val MAX_AUDIO_FRAME_SIZE = 256 * 1024 // 256 KiB cap for PCM audio chunks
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
            val width = obj.optInt("width", 1920)
            val height = obj.optInt("height", 1080)
            val fps = obj.optInt("fps", 60)
            val audioEnabled = obj.optBoolean("audio_enabled", false)
            val audioSampleRate = obj.optInt("audio_sample_rate", 48000)
            val audioChannels = obj.optInt("audio_channels", 2)
            val senderName = obj.optString("sender_name", "Linux PC").trim().take(128).ifEmpty { "Linux PC" }

            if (width !in 160..7680 || height !in 120..4320) {
                throw IOException("Unsupported video dimensions: ${width}x${height}")
            }
            if (fps !in 1..240) {
                throw IOException("Unsupported frame rate: $fps")
            }
            if (audioEnabled) {
                if (audioSampleRate !in 8000..192000) {
                    throw IOException("Unsupported audio sample rate: $audioSampleRate")
                }
                if (audioChannels !in 1..2) {
                    throw IOException("Unsupported audio channel count: $audioChannels")
                }
            }

            return StartHandshake(
                width = width,
                height = height,
                fps = fps,
                audioEnabled = audioEnabled,
                audioSampleRate = audioSampleRate,
                audioChannels = audioChannels,
                senderName = senderName
            )
        }
    }
}

class ReusableMediaFrame(initialCapacity: Int = 256 * 1024) {
    var type: Byte = 0
    var ptsUs: Long = 0
    var length: Int = 0
    var payload: ByteArray = ByteArray(initialCapacity)
}

@Throws(IOException::class)
fun readMediaFrameInto(input: DataInputStream, out: ReusableMediaFrame) {
    val frameType = input.readByte()
    val ptsUs = input.readLong()
    val length = input.readInt()
    val maxAllowed = if (frameType == Protocol.FRAME_TYPE_AUDIO) {
        Protocol.MAX_AUDIO_FRAME_SIZE
    } else {
        Protocol.MAX_FRAME_SIZE
    }
    if (length < 0 || length > maxAllowed) {
        throw IOException("Invalid frame length: $length (max $maxAllowed)")
    }
    if (length > out.payload.size) {
        // Grow buffer cleanly to avoid repeated allocations on subsequent large frames
        val newCap = maxOf(length, out.payload.size * 2).coerceAtMost(Protocol.MAX_FRAME_SIZE)
        out.payload = ByteArray(newCap)
    }
    if (length > 0) {
        input.readFully(out.payload, 0, length)
    }
    out.type = frameType
    out.ptsUs = ptsUs
    out.length = length
}

/**
 * Checks whether an H.264 Annex-B Access Unit contains an IDR slice (NAL type 5)
 * or SPS (NAL type 7), indicating a clean decoder sync/recovery point.
 */
fun isH264Keyframe(data: ByteArray, length: Int): Boolean {
    var i = 0
    val limit = length - 4
    while (i <= limit) {
        if (data[i].toInt() == 0 && data[i + 1].toInt() == 0) {
            val nalOffset = when {
                data[i + 2].toInt() == 1 -> i + 3
                data[i + 2].toInt() == 0 && data[i + 3].toInt() == 1 -> i + 4
                else -> -1
            }
            if (nalOffset in 0 until length) {
                val nalType = data[nalOffset].toInt() and 0x1F
                if (nalType == 5 || nalType == 7) {
                    return true
                }
                i = nalOffset + 1
                continue
            }
        }
        i++
    }
    return false
}
