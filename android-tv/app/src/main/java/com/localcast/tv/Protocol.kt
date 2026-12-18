package com.localcast.tv

import org.json.JSONObject
import java.io.DataOutputStream
import java.io.IOException

object Protocol {
    const val DISCOVERY_PORT = 53318
    const val STREAM_PORT = 53320
    const val UDP_VIDEO_PORT = 53321
    const val MULTICAST_ADDR = "224.0.0.167"
    const val PROTOCOL_VERSION = 1

    const val FRAME_TYPE_VIDEO: Byte = 0x01
    const val FRAME_TYPE_AUDIO: Byte = 0x02
    const val FRAME_TYPE_PING: Byte = 0x03
    const val FRAME_TYPE_STOP: Byte = 0x04
    const val FRAME_TYPE_KEYFRAME_REQ: Byte = 0x05
    const val FRAME_TYPE_STATS: Byte = 0x06
    const val FRAME_TYPE_PONG: Byte = 0x07
    const val FRAME_TYPE_GAMEPAD: Byte = 0x08
    const val FRAME_TYPE_DIAG: Byte = 0x09
    const val FRAME_TYPE_INPUT: Byte = 0x0A
    const val FRAME_TYPE_RUMBLE: Byte = 0x0B
    const val FRAME_TYPE_BENCH: Byte = 0x0C
    const val FRAME_TYPE_BENCH_ACK: Byte = 0x0D

    // Gamepad button bitmask shared with Linux virtual Xbox 360 controller
    const val GP_BTN_A = 1 shl 0
    const val GP_BTN_B = 1 shl 1
    const val GP_BTN_X = 1 shl 2
    const val GP_BTN_Y = 1 shl 3
    const val GP_BTN_LB = 1 shl 4
    const val GP_BTN_RB = 1 shl 5
    const val GP_BTN_BACK = 1 shl 6
    const val GP_BTN_START = 1 shl 7
    const val GP_BTN_GUIDE = 1 shl 8
    const val GP_BTN_LS = 1 shl 9
    const val GP_BTN_RS = 1 shl 10
    const val GP_DPAD_UP = 1 shl 11
    const val GP_DPAD_DOWN = 1 shl 12
    const val GP_DPAD_LEFT = 1 shl 13
    const val GP_DPAD_RIGHT = 1 shl 14

    const val UDP_MAGIC: Int = 0x4C43
    const val UDP_FLAG_DATA: Byte = 0x00
    const val UDP_FLAG_PARITY: Byte = 0x01
    const val UDP_HEADER_LEN: Int = 20

    const val MAX_FRAME_SIZE = 16 * 1024 * 1024 // 16 MiB
    const val MAX_AUDIO_FRAME_SIZE = 256 * 1024 // 256 KiB cap for PCM/Opus audio chunks
}

data class StartHandshake(
    val width: Int,
    val height: Int,
    val fps: Int,
    val videoCodec: String,
    val lowLatency: Boolean,
    val transport: String,
    val feedback: Boolean,
    val diagLog: Boolean,
    val hdr: Boolean,
    val encrypt: Boolean,
    val encNonce: String,
    val encPubkey: String,
    val benchmark: Boolean,
    val audioEnabled: Boolean,
    val audioSampleRate: Int,
    val audioChannels: Int,
    val audioFormat: String,
    val senderName: String,
    val senderId: String,
    val pin: String
) {
    val isHevc: Boolean
        get() = videoCodec.equals("h265", ignoreCase = true) ||
            videoCodec.equals("hevc", ignoreCase = true)

    val isAv1: Boolean
        get() = videoCodec.equals("av1", ignoreCase = true)

    val isUdpTransport: Boolean
        get() = transport.equals("udp", ignoreCase = true)

    val isOpusAudio: Boolean
        get() = audioFormat.equals("opus", ignoreCase = true)

    companion object {
        private fun optCleanString(obj: JSONObject, key: String, fallback: String = ""): String {
            if (obj.isNull(key)) return fallback
            return obj.optString(key, fallback)
        }

        fun fromJson(line: String): StartHandshake {
            val obj = JSONObject(line)
            if (obj.optString("type") != "start") {
                throw IOException("Unexpected handshake type: ${obj.optString("type")}")
            }
            val width = obj.optInt("width", 1920)
            val height = obj.optInt("height", 1080)
            val fps = obj.optInt("fps", 60)
            val rawCodec = obj.optString("video_codec", "h264").trim().lowercase()
            val videoCodec = when (rawCodec) {
                "", "h264", "avc" -> "h264"
                "h265", "hevc" -> "h265"
                "av1", "av01" -> "av1"
                else -> throw IOException("Unsupported video codec: $rawCodec")
            }
            val lowLatency = obj.optBoolean("low_latency", true)
            val rawTransport = obj.optString("transport", "tcp").trim().lowercase()
            val transport = if (rawTransport == "udp") "udp" else "tcp"
            val feedback = obj.optBoolean("feedback", false)
            val diagLog = obj.optBoolean("diag_log", false)
            val hdr = obj.optBoolean("hdr", false)
            val encrypt = obj.optBoolean("encrypt", false)
            val encNonce = optCleanString(obj, "enc_nonce").trim().take(64)
            val encPubkey = optCleanString(obj, "enc_pubkey").trim().take(64)
            val benchmark = obj.optBoolean("benchmark", false)
            val audioEnabled = obj.optBoolean("audio_enabled", false)
            val audioSampleRate = obj.optInt("audio_sample_rate", 48000)
            val audioChannels = obj.optInt("audio_channels", 2)
            val rawAudioFmt = obj.optString("audio_format", "pcm_s16le").trim().lowercase()
            val audioFormat = when (rawAudioFmt) {
                "", "pcm_s16le" -> "pcm_s16le"
                "opus" -> "opus"
                else -> throw IOException("Unsupported audio format: $rawAudioFmt")
            }
            val rawSenderName = optCleanString(obj, "sender_name", "Linux PC")
                .filter { !it.isISOControl() }
                .trim()
                .take(128)
            val senderName = rawSenderName.ifEmpty { "Linux PC" }
            val senderId = optCleanString(obj, "sender_id").trim().take(128)
            val pin = optCleanString(obj, "pin").trim().take(16)

            if (!benchmark) {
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
            }

            return StartHandshake(
                width = width,
                height = height,
                fps = fps,
                videoCodec = videoCodec,
                lowLatency = lowLatency,
                transport = transport,
                feedback = feedback,
                diagLog = diagLog,
                hdr = hdr,
                encrypt = encrypt,
                encNonce = encNonce,
                encPubkey = encPubkey,
                benchmark = benchmark,
                audioEnabled = audioEnabled,
                audioSampleRate = audioSampleRate,
                audioChannels = audioChannels,
                audioFormat = audioFormat,
                senderName = senderName,
                senderId = senderId,
                pin = pin
            )
        }
    }
}

fun buildFrameHeader(frameType: Byte, ptsUs: Long, payloadLen: Int): ByteArray {
    val hdr = ByteArray(13)
    hdr[0] = frameType
    for (i in 0 until 8) {
        hdr[1 + i] = ((ptsUs ushr ((7 - i) * 8)) and 0xFFL).toByte()
    }
    hdr[9] = ((payloadLen ushr 24) and 0xFF).toByte()
    hdr[10] = ((payloadLen ushr 16) and 0xFF).toByte()
    hdr[11] = ((payloadLen ushr 8) and 0xFF).toByte()
    hdr[12] = (payloadLen and 0xFF).toByte()
    return hdr
}

@Throws(IOException::class)
fun writeControlFrame(
    out: DataOutputStream,
    frameType: Byte,
    ptsUs: Long,
    payload: ByteArray = ByteArray(0),
    cipher: StreamCipher? = null
) {
    if (cipher != null) {
        val wireLen = payload.size + Crypto.TAG_LEN
        val header = buildFrameHeader(frameType, ptsUs, wireLen)
        val encrypted = cipher.encryptTcp(header, payload)
        out.write(header)
        out.write(encrypted)
        out.flush()
    } else {
        out.writeByte(frameType.toInt())
        out.writeLong(ptsUs)
        out.writeInt(payload.size)
        if (payload.isNotEmpty()) {
            out.write(payload)
        }
        out.flush()
    }
}

fun encodeTelemetryPayload(
    renderFpsX10: Int,
    decodeUsAvg: Int,
    droppedFrames: Int,
    queueDepth: Int
): ByteArray {
    val buf = ByteArray(12)
    val fpsClamped = renderFpsX10.coerceIn(0, 0xFFFF)
    val decClamped = decodeUsAvg.coerceAtLeast(0)
    val dropClamped = droppedFrames.coerceAtLeast(0)
    val qClamped = queueDepth.coerceIn(0, 0xFFFF)

    buf[0] = ((fpsClamped ushr 8) and 0xFF).toByte()
    buf[1] = (fpsClamped and 0xFF).toByte()
    buf[2] = ((decClamped ushr 24) and 0xFF).toByte()
    buf[3] = ((decClamped ushr 16) and 0xFF).toByte()
    buf[4] = ((decClamped ushr 8) and 0xFF).toByte()
    buf[5] = (decClamped and 0xFF).toByte()
    buf[6] = ((dropClamped ushr 24) and 0xFF).toByte()
    buf[7] = ((dropClamped ushr 16) and 0xFF).toByte()
    buf[8] = ((dropClamped ushr 8) and 0xFF).toByte()
    buf[9] = (dropClamped and 0xFF).toByte()
    buf[10] = ((qClamped ushr 8) and 0xFF).toByte()
    buf[11] = (qClamped and 0xFF).toByte()
    return buf
}

fun encodeGamepadPayload(
    buttons: Int,
    lx: Int,
    ly: Int,
    rx: Int,
    ry: Int,
    lt: Int,
    rt: Int,
    padId: Int = 0
): ByteArray {
    val buf = ByteArray(16)
    val b = buttons and 0xFFFF
    val lxC = lx.coerceIn(-32768, 32767)
    val lyC = ly.coerceIn(-32768, 32767)
    val rxC = rx.coerceIn(-32768, 32767)
    val ryC = ry.coerceIn(-32768, 32767)
    buf[0] = ((b ushr 8) and 0xFF).toByte()
    buf[1] = (b and 0xFF).toByte()
    buf[2] = ((lxC ushr 8) and 0xFF).toByte()
    buf[3] = (lxC and 0xFF).toByte()
    buf[4] = ((lyC ushr 8) and 0xFF).toByte()
    buf[5] = (lyC and 0xFF).toByte()
    buf[6] = ((rxC ushr 8) and 0xFF).toByte()
    buf[7] = (rxC and 0xFF).toByte()
    buf[8] = ((ryC ushr 8) and 0xFF).toByte()
    buf[9] = (ryC and 0xFF).toByte()
    buf[10] = lt.coerceIn(0, 255).toByte()
    buf[11] = rt.coerceIn(0, 255).toByte()
    buf[12] = (padId and 0xFF).toByte()
    return buf
}

fun encodeMouseMovePayload(dx: Int, dy: Int): ByteArray {
    val buf = ByteArray(12)
    val dxC = dx.coerceIn(-32768, 32767)
    val dyC = dy.coerceIn(-32768, 32767)
    buf[0] = 1
    buf[2] = ((dxC ushr 8) and 0xFF).toByte()
    buf[3] = (dxC and 0xFF).toByte()
    buf[4] = ((dyC ushr 8) and 0xFF).toByte()
    buf[5] = (dyC and 0xFF).toByte()
    return buf
}

fun encodeMouseButtonPayload(button: Int, pressed: Boolean): ByteArray {
    val buf = ByteArray(12)
    buf[0] = 2
    buf[1] = if (pressed) 1 else 0
    buf[2] = (button and 0xFF).toByte()
    return buf
}

fun encodeMouseScrollPayload(dy: Int, dx: Int = 0): ByteArray {
    val buf = ByteArray(12)
    val dyC = dy.coerceIn(-32768, 32767)
    val dxC = dx.coerceIn(-32768, 32767)
    buf[0] = 3
    buf[2] = ((dyC ushr 8) and 0xFF).toByte()
    buf[3] = (dyC and 0xFF).toByte()
    buf[4] = ((dxC ushr 8) and 0xFF).toByte()
    buf[5] = (dxC and 0xFF).toByte()
    return buf
}

fun encodeKeyEventPayload(linuxKeycode: Int, pressed: Boolean): ByteArray {
    val buf = ByteArray(12)
    val kc = linuxKeycode and 0xFFFF
    buf[0] = 4
    buf[1] = if (pressed) 1 else 0
    buf[2] = ((kc ushr 8) and 0xFF).toByte()
    buf[3] = (kc and 0xFF).toByte()
    return buf
}

fun encodeBenchAckPayload(bytesReceived: Long, durationMs: Int, jitterUs: Int): ByteArray {
    val buf = ByteArray(16)
    for (i in 0 until 8) {
        buf[i] = ((bytesReceived ushr ((7 - i) * 8)) and 0xFFL).toByte()
    }
    buf[8] = ((durationMs ushr 24) and 0xFF).toByte()
    buf[9] = ((durationMs ushr 16) and 0xFF).toByte()
    buf[10] = ((durationMs ushr 8) and 0xFF).toByte()
    buf[11] = (durationMs and 0xFF).toByte()
    buf[12] = ((jitterUs ushr 24) and 0xFF).toByte()
    buf[13] = ((jitterUs ushr 16) and 0xFF).toByte()
    buf[14] = ((jitterUs ushr 8) and 0xFF).toByte()
    buf[15] = (jitterUs and 0xFF).toByte()
    return buf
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

/**
 * Checks whether an H.265/HEVC Annex-B Access Unit contains an IRAP sync frame
 * (IDR_W_RADL=19, IDR_N_LP=20, CRA_NUT=21) or VPS/SPS parameter sets (32, 33).
 */
fun isH265Keyframe(data: ByteArray, length: Int): Boolean {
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
                val nalType = (data[nalOffset].toInt() ushr 1) and 0x3F
                if (nalType == 19 || nalType == 20 || nalType == 21 || nalType == 32 || nalType == 33) {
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

/**
 * Checks whether an AV1 OBU temporal unit contains a Sequence Header OBU (type 1),
 * which precedes every random-access keyframe in AV1 streams.
 */
fun isAv1Keyframe(data: ByteArray, length: Int): Boolean {
    var pos = 0
    while (pos < length) {
        val hdr = data[pos].toInt() and 0xFF
        val obuType = (hdr ushr 3) and 0x0F
        val hasExtension = (hdr and 0x04) != 0
        val hasSize = (hdr and 0x02) != 0
        if (obuType == 1) return true
        pos++
        if (hasExtension) {
            if (pos >= length) break
            pos++
        }
        if (hasSize) {
            var obuSize = 0L
            var shift = 0
            while (pos < length && shift < 56) {
                val b = data[pos++].toInt() and 0xFF
                obuSize = obuSize or ((b and 0x7F).toLong() shl shift)
                if ((b and 0x80) == 0) break
                shift += 7
            }
            if (obuSize < 0 || pos + obuSize > length) break
            pos += obuSize.toInt()
        } else {
            break
        }
    }
    return false
}

fun isVideoKeyframe(data: ByteArray, length: Int, videoCodec: String): Boolean = when {
    videoCodec.equals("av1", ignoreCase = true) -> isAv1Keyframe(data, length)
    videoCodec.equals("h265", ignoreCase = true) || videoCodec.equals("hevc", ignoreCase = true) ->
        isH265Keyframe(data, length)
    else -> isH264Keyframe(data, length)
}
