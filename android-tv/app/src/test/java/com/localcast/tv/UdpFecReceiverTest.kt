package com.localcast.tv

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Test

class UdpFecReceiverTest {

    private fun makePacket(
        flags: Byte,
        stride: Int,
        frameId: Int,
        ptsUs: Long,
        fragIdx: Int,
        fragCount: Int,
        body: ByteArray
    ): ByteArray {
        val pkt = ByteArray(Protocol.UDP_HEADER_LEN + body.size)
        pkt[0] = ((Protocol.UDP_MAGIC ushr 8) and 0xFF).toByte()
        pkt[1] = (Protocol.UDP_MAGIC and 0xFF).toByte()
        pkt[2] = flags
        pkt[3] = stride.toByte()
        pkt[4] = ((frameId ushr 24) and 0xFF).toByte()
        pkt[5] = ((frameId ushr 16) and 0xFF).toByte()
        pkt[6] = ((frameId ushr 8) and 0xFF).toByte()
        pkt[7] = (frameId and 0xFF).toByte()
        for (i in 0 until 8) {
            pkt[8 + i] = ((ptsUs ushr ((7 - i) * 8)) and 0xFFL).toByte()
        }
        pkt[16] = ((fragIdx ushr 8) and 0xFF).toByte()
        pkt[17] = (fragIdx and 0xFF).toByte()
        pkt[18] = ((fragCount ushr 8) and 0xFF).toByte()
        pkt[19] = (fragCount and 0xFF).toByte()
        System.arraycopy(body, 0, pkt, Protocol.UDP_HEADER_LEN, body.size)
        return pkt
    }

    @Test
    fun rejectsInvalidHeadersBeforeAllocating() {
        val r = UdpFecReassembler()
        val badStride = makePacket(Protocol.UDP_FLAG_DATA, 200, 1, 100L, 0, 1, byteArrayOf(1, 2))
        assertNull(r.pushDatagram(badStride, badStride.size))

        val zeroId = makePacket(Protocol.UDP_FLAG_DATA, 1, 0, 100L, 0, 1, byteArrayOf(1, 2))
        assertNull(r.pushDatagram(zeroId, zeroId.size))

        val badIdx = makePacket(Protocol.UDP_FLAG_DATA, 1, 1, 100L, 5, 2, byteArrayOf(1, 2))
        assertNull(r.pushDatagram(badIdx, badIdx.size))
    }

    @Test
    fun recoversSingleDroppedFragmentUsingParity() {
        val r = UdpFecReassembler()
        val c0 = byteArrayOf(1, 2, 3, 4)
        val c1 = byteArrayOf(10, 20, 30, 40)
        val xorLen = c0.size xor c1.size
        val parityBody = ByteArray(2 + 4).apply {
            this[0] = ((xorLen ushr 8) and 0xFF).toByte()
            this[1] = (xorLen and 0xFF).toByte()
            for (i in 0 until 4) this[2 + i] = (c0[i].toInt() xor c1[i].toInt()).toByte()
        }
        val p0 = makePacket(Protocol.UDP_FLAG_DATA, 1, 7, 999L, 0, 2, c0)
        val pp = makePacket(Protocol.UDP_FLAG_PARITY, 1, 7, 999L, 0, 2, parityBody)
        assertNull(r.pushDatagram(p0, p0.size))
        val done = r.pushDatagram(pp, pp.size)
        assertNotNull(done)
        assertEquals(7, done!!.frameId)
        assertEquals(999L, done.ptsUs)
        assertArrayEquals(c0 + c1, done.data.copyOfRange(0, done.length))
        assertEquals(1L, r.fecRecoveredPackets)
    }
}
