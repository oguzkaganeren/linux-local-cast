package com.localcast.tv

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ProtocolTest {

    @Test
    fun parsesStartHandshakeAndSanitizesNullAndControlChars() {
        val json = """
            {
              "type":"start",
              "version":1,
              "width":1920,
              "height":1080,
              "fps":60,
              "video_codec":"h265",
              "transport":"udp",
              "encrypt":true,
              "enc_nonce":"aabbccdd00112233",
              "enc_pubkey":"${"11".repeat(32)}",
              "audio_enabled":true,
              "audio_sample_rate":48000,
              "audio_channels":2,
              "audio_format":"opus",
              "sender_name":"My\nPC\tBox",
              "sender_id":null,
              "pin":null
            }
        """.trimIndent()
        val hs = StartHandshake.fromJson(json)
        assertEquals(1920, hs.width)
        assertEquals(1080, hs.height)
        assertEquals(60, hs.fps)
        assertTrue(hs.isHevc)
        assertTrue(hs.isUdpTransport)
        assertTrue(hs.isOpusAudio)
        assertEquals("MyPCBox", hs.senderName)
        assertEquals("", hs.senderId)
        assertEquals("", hs.pin)
        assertEquals(64, hs.encPubkey.length)
        assertFalse(hs.benchmark)
    }

    @Test
    fun detectsH264Keyframes() {
        val idr = byteArrayOf(0, 0, 0, 1, 0x65, 0x88.toByte())
        val pFrame = byteArrayOf(0, 0, 0, 1, 0x41, 0x9a.toByte())
        assertTrue(isH264Keyframe(idr, idr.size))
        assertFalse(isH264Keyframe(pFrame, pFrame.size))
    }
}
