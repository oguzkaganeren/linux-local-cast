package com.localcast.tv

/**
 * Reassembles MTU-safe UDP video datagrams with instant XOR-block FEC recovery.
 * Recovers any single lost packet per FEC block with zero round-trip delay and
 * signals unrecoverable frame gaps so the receiver can request an immediate IDR keyframe.
 */
class UdpFecReassembler {

    data class CompletedFrame(
        val frameId: Int,
        val ptsUs: Long,
        val data: ByteArray,
        val length: Int,
        val hadUnrecoverableGap: Boolean
    )

    private class FrameSlot(
        val frameId: Int,
        val ptsUs: Long,
        val fragCount: Int,
        val fecK: Int
    ) {
        val numBlocks = (fragCount + fecK - 1) / fecK
        val data: Array<ByteArray?> = arrayOfNulls(fragCount)
        val dataLen: IntArray = IntArray(fragCount)
        val parity: Array<ByteArray?> = arrayOfNulls(numBlocks)
        val parityLen: IntArray = IntArray(numBlocks)
        var receivedData = 0
    }

    private val active = LinkedHashMap<Int, FrameSlot>()
    private var lastDeliveredId = 0
    var fecRecoveredPackets: Long = 0L
        private set
    var unrecoverableDroppedFrames: Long = 0L
        private set

    fun pushDatagram(buf: ByteArray, length: Int): CompletedFrame? {
        if (length < Protocol.UDP_HEADER_LEN) return null
        val magic = ((buf[0].toInt() and 0xFF) shl 8) or (buf[1].toInt() and 0xFF)
        if (magic != Protocol.UDP_MAGIC) return null

        val flags = buf[2]
        val fecK = (buf[3].toInt() and 0xFF).coerceAtLeast(1)
        val frameId = ((buf[4].toInt() and 0xFF) shl 24) or
            ((buf[5].toInt() and 0xFF) shl 16) or
            ((buf[6].toInt() and 0xFF) shl 8) or
            (buf[7].toInt() and 0xFF)
        val ptsUs = ((buf[8].toLong() and 0xFF) shl 56) or
            ((buf[9].toLong() and 0xFF) shl 48) or
            ((buf[10].toLong() and 0xFF) shl 40) or
            ((buf[11].toLong() and 0xFF) shl 32) or
            ((buf[12].toLong() and 0xFF) shl 24) or
            ((buf[13].toLong() and 0xFF) shl 16) or
            ((buf[14].toLong() and 0xFF) shl 8) or
            (buf[15].toLong() and 0xFF)
        val fragIdx = ((buf[16].toInt() and 0xFF) shl 8) or (buf[17].toInt() and 0xFF)
        val fragCount = ((buf[18].toInt() and 0xFF) shl 8) or (buf[19].toInt() and 0xFF)

        if (fragCount <= 0 || fragCount > 16384) return null

        // Ignore stale packets belonging to frames already delivered or superseded
        if (lastDeliveredId != 0 && (frameId - lastDeliveredId) <= 0) {
            return null
        }

        var slot = active[frameId]
        if (slot == null) {
            // Keep at most 4 frames in flight; evict oldest incomplete frame if newer frames arrive
            while (active.size >= 4) {
                val oldestKey = active.keys.firstOrNull() ?: break
                active.remove(oldestKey)
                unrecoverableDroppedFrames++
            }
            slot = FrameSlot(frameId, ptsUs, fragCount, fecK)
            active[frameId] = slot
        } else if (slot.fragCount != fragCount) {
            return null
        }

        val bodyLen = length - Protocol.UDP_HEADER_LEN
        val blockIdx: Int
        if (flags == Protocol.UDP_FLAG_DATA) {
            if (fragIdx !in 0 until fragCount) return null
            if (slot.data[fragIdx] == null) {
                val copy = ByteArray(bodyLen)
                System.arraycopy(buf, Protocol.UDP_HEADER_LEN, copy, 0, bodyLen)
                slot.data[fragIdx] = copy
                slot.dataLen[fragIdx] = bodyLen
                slot.receivedData++
            }
            blockIdx = fragIdx / slot.fecK
        } else if (flags == Protocol.UDP_FLAG_PARITY) {
            if (fragIdx !in 0 until slot.numBlocks || bodyLen < 2) return null
            if (slot.parity[fragIdx] == null) {
                val copy = ByteArray(bodyLen)
                System.arraycopy(buf, Protocol.UDP_HEADER_LEN, copy, 0, bodyLen)
                slot.parity[fragIdx] = copy
                slot.parityLen[fragIdx] = bodyLen
            }
            blockIdx = fragIdx
        } else {
            return null
        }

        // Attempt instant XOR FEC recovery on this block
        val parity = slot.parity[blockIdx]
        if (parity != null) {
            val pLen = slot.parityLen[blockIdx]
            val start = blockIdx * slot.fecK
            val end = minOf(start + slot.fecK, slot.fragCount)
            var missingIdx = -1
            var missingCount = 0
            for (i in start until end) {
                if (slot.data[i] == null) {
                    missingIdx = i
                    missingCount++
                }
            }
            if (missingCount == 1 && missingIdx >= 0 && pLen >= 2) {
                var recLen = ((parity[0].toInt() and 0xFF) shl 8) or (parity[1].toInt() and 0xFF)
                for (i in start until end) {
                    if (i != missingIdx) {
                        recLen = recLen xor slot.dataLen[i]
                    }
                }
                if (recLen in 0..(pLen - 2)) {
                    val rec = ByteArray(recLen)
                    System.arraycopy(parity, 2, rec, 0, recLen)
                    for (i in start until end) {
                        val other = slot.data[i] ?: continue
                        val limit = minOf(recLen, slot.dataLen[i])
                        for (j in 0 until limit) {
                            rec[j] = (rec[j].toInt() xor other[j].toInt()).toByte()
                        }
                    }
                    slot.data[missingIdx] = rec
                    slot.dataLen[missingIdx] = recLen
                    slot.receivedData++
                    fecRecoveredPackets++
                }
            }
        }

        if (slot.receivedData == slot.fragCount) {
            active.remove(frameId)
            val prevDelivered = lastDeliveredId
            var droppedOlder = 0
            val it = active.entries.iterator()
            while (it.hasNext()) {
                val entry = it.next()
                if ((entry.key - frameId) <= 0) {
                    it.remove()
                    droppedOlder++
                }
            }
            if (droppedOlder > 0) {
                unrecoverableDroppedFrames += droppedOlder
            }
            lastDeliveredId = frameId

            val hadGap = prevDelivered != 0 && (frameId - prevDelivered) > 1
            if (hadGap && droppedOlder == 0) {
                unrecoverableDroppedFrames += ((frameId - prevDelivered) - 1).coerceAtLeast(1)
            }

            var totalLen = 0
            for (i in 0 until slot.fragCount) {
                totalLen += slot.dataLen[i]
            }
            val assembled = ByteArray(totalLen)
            var pos = 0
            for (i in 0 until slot.fragCount) {
                val chunk = slot.data[i] ?: continue
                val cLen = slot.dataLen[i]
                System.arraycopy(chunk, 0, assembled, pos, cLen)
                pos += cLen
            }
            return CompletedFrame(
                frameId = frameId,
                ptsUs = slot.ptsUs,
                data = assembled,
                length = totalLen,
                hadUnrecoverableGap = hadGap
            )
        }

        return null
    }
}
