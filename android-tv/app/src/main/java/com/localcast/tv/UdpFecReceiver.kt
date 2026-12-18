package com.localcast.tv

/**
 * Reassembles MTU-safe UDP video datagrams with burst-resistant interleaved strided XOR FEC
 * and optional per-datagram ChaCha20-Poly1305 AEAD decryption.
 */
class UdpFecReassembler(private val encryptionKey: ByteArray? = null) {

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
        val stride: Int
    ) {
        val data: Array<ByteArray?> = arrayOfNulls(fragCount)
        val dataLen: IntArray = IntArray(fragCount)
        val parity: Array<ByteArray?> = arrayOfNulls(stride)
        val parityLen: IntArray = IntArray(stride)
        var receivedData = 0
    }

    private val active = LinkedHashMap<Int, FrameSlot>()
    private val chunkPool = ArrayDeque<ByteArray>(CHUNK_POOL_MAX)
    private var assembledBuf = ByteArray(256 * 1024)
    private var lastDeliveredId = 0

    private fun borrowChunk(minLen: Int): ByteArray {
        if (minLen <= CHUNK_BUF_SIZE) {
            chunkPool.removeFirstOrNull()?.let { return it }
            return ByteArray(CHUNK_BUF_SIZE)
        }
        return ByteArray(minLen)
    }

    private fun recycleSlot(slot: FrameSlot) {
        for (i in slot.data.indices) {
            val arr = slot.data[i]
            if (arr != null && arr.size == CHUNK_BUF_SIZE && chunkPool.size < CHUNK_POOL_MAX) {
                chunkPool.addLast(arr)
            }
            slot.data[i] = null
        }
        for (i in slot.parity.indices) {
            val arr = slot.parity[i]
            if (arr != null && arr.size == CHUNK_BUF_SIZE && chunkPool.size < CHUNK_POOL_MAX) {
                chunkPool.addLast(arr)
            }
            slot.parity[i] = null
        }
    }
    var fecRecoveredPackets: Long = 0L
        private set
    var unrecoverableDroppedFrames: Long = 0L
        private set

    fun pushDatagram(buf: ByteArray, length: Int): CompletedFrame? {
        if (length < Protocol.UDP_HEADER_LEN) return null
        val magic = ((buf[0].toInt() and 0xFF) shl 8) or (buf[1].toInt() and 0xFF)
        if (magic != Protocol.UDP_MAGIC) return null

        val flags = buf[2]
        val stride = buf[3].toInt() and 0xFF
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

        if (frameId == 0 || fragCount <= 0 || fragCount > MAX_FRAG_COUNT || stride !in 1..MAX_STRIDE) {
            return null
        }
        val validIdx = when (flags) {
            Protocol.UDP_FLAG_DATA -> fragIdx in 0 until fragCount
            Protocol.UDP_FLAG_PARITY -> fragIdx in 0 until stride
            else -> false
        }
        if (!validIdx) return null

        if (lastDeliveredId != 0 && (frameId - lastDeliveredId) <= 0) {
            return null
        }

        val rawBodyLen = length - Protocol.UDP_HEADER_LEN
        val bodyLen = if (encryptionKey != null) {
            val nonce = Crypto.udpNonce(flags, frameId, fragIdx, fragCount)
            val decLen = Crypto.decryptInPlace(
                key = encryptionKey,
                nonce = nonce,
                aad = buf,
                aadLen = Protocol.UDP_HEADER_LEN,
                buf = buf,
                offset = Protocol.UDP_HEADER_LEN,
                totalLen = rawBodyLen
            )
            if (decLen < 0) return null
            decLen
        } else {
            rawBodyLen
        }

        if (flags == Protocol.UDP_FLAG_PARITY && bodyLen < 2) return null

        var slot = active[frameId]
        if (slot == null) {
            while (active.size >= 6) {
                val anchor = lastDeliveredId
                val oldestKey = active.keys.minByOrNull { it - anchor } ?: break
                active.remove(oldestKey)?.let { recycleSlot(it) }
            }
            slot = FrameSlot(frameId, ptsUs, fragCount, stride)
            active[frameId] = slot
        } else if (slot.fragCount != fragCount || slot.stride != stride) {
            return null
        }

        val groupIdx: Int
        if (flags == Protocol.UDP_FLAG_DATA) {
            if (fragIdx !in 0 until fragCount) return null
            if (slot.data[fragIdx] == null) {
                val copy = borrowChunk(bodyLen)
                System.arraycopy(buf, Protocol.UDP_HEADER_LEN, copy, 0, bodyLen)
                slot.data[fragIdx] = copy
                slot.dataLen[fragIdx] = bodyLen
                slot.receivedData++
            }
            groupIdx = fragIdx % slot.stride
        } else if (flags == Protocol.UDP_FLAG_PARITY) {
            if (fragIdx !in 0 until slot.stride || bodyLen < 2) return null
            if (slot.parity[fragIdx] == null) {
                val copy = borrowChunk(bodyLen)
                System.arraycopy(buf, Protocol.UDP_HEADER_LEN, copy, 0, bodyLen)
                slot.parity[fragIdx] = copy
                slot.parityLen[fragIdx] = bodyLen
            }
            groupIdx = fragIdx
        } else {
            return null
        }

        // Attempt instant strided XOR recovery on group `groupIdx`
        val parity = slot.parity[groupIdx]
        if (parity != null) {
            val pLen = slot.parityLen[groupIdx]
            var missingIdx = -1
            var missingCount = 0
            var i = groupIdx
            while (i < slot.fragCount) {
                if (slot.data[i] == null) {
                    missingIdx = i
                    missingCount++
                }
                i += slot.stride
            }
            if (missingCount == 1 && missingIdx >= 0 && pLen >= 2) {
                var recLen = ((parity[0].toInt() and 0xFF) shl 8) or (parity[1].toInt() and 0xFF)
                var j = groupIdx
                while (j < slot.fragCount) {
                    if (j != missingIdx) {
                        recLen = recLen xor slot.dataLen[j]
                    }
                    j += slot.stride
                }
                if (recLen in 0..(pLen - 2)) {
                    val rec = borrowChunk(recLen)
                    System.arraycopy(parity, 2, rec, 0, recLen)
                    var k = groupIdx
                    while (k < slot.fragCount) {
                        val other = slot.data[k]
                        if (other != null) {
                            val limit = minOf(recLen, slot.dataLen[k])
                            for (b in 0 until limit) {
                                rec[b] = (rec[b].toInt() xor other[b].toInt()).toByte()
                            }
                        }
                        k += slot.stride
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
            val it = active.entries.iterator()
            while (it.hasNext()) {
                val entry = it.next()
                if ((entry.key - frameId) <= 0) {
                    recycleSlot(entry.value)
                    it.remove()
                }
            }
            lastDeliveredId = frameId

            // frame_id 0 is reserved/skipped on wraparound (-1 -> 1 is consecutive)
            val rawGap = if (prevDelivered == 0) {
                0
            } else {
                var diff = (frameId - prevDelivered) - 1
                if (prevDelivered == -1 && frameId == 1) diff = 0
                diff.coerceAtLeast(0)
            }
            val hadGap = rawGap > 0
            if (hadGap) {
                unrecoverableDroppedFrames += rawGap.toLong()
            }

            var totalLen = 0
            for (i in 0 until slot.fragCount) {
                totalLen += slot.dataLen[i]
                if (totalLen > Protocol.MAX_FRAME_SIZE) {
                    recycleSlot(slot)
                    unrecoverableDroppedFrames++
                    return null
                }
            }
            if (totalLen > assembledBuf.size) {
                assembledBuf = ByteArray(maxOf(totalLen, assembledBuf.size * 2).coerceAtMost(Protocol.MAX_FRAME_SIZE))
            }
            var pos = 0
            for (i in 0 until slot.fragCount) {
                val chunk = slot.data[i] ?: continue
                val cLen = slot.dataLen[i]
                System.arraycopy(chunk, 0, assembledBuf, pos, cLen)
                pos += cLen
            }
            recycleSlot(slot)
            val resultBuf = assembledBuf
            if (assembledBuf.size > 2 * 1024 * 1024 && totalLen <= 256 * 1024) {
                assembledBuf = ByteArray(256 * 1024)
            }
            return CompletedFrame(
                frameId = frameId,
                ptsUs = slot.ptsUs,
                data = resultBuf,
                length = totalLen,
                hadUnrecoverableGap = hadGap
            )
        }

        return null
    }

    companion object {
        const val MAX_STRIDE = 32
        const val MAX_FRAG_COUNT = (Protocol.MAX_FRAME_SIZE + 1199) / 1200
        private const val CHUNK_BUF_SIZE = 2048
        private const val CHUNK_POOL_MAX = 256
    }
}
