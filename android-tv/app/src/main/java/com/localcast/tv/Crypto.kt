package com.localcast.tv

import java.security.MessageDigest
import java.security.SecureRandom
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec

/**
 * Zero-dependency RFC 8439 ChaCha20-Poly1305 AEAD + HMAC-SHA256 key derivation
 * compatible with Android API 24+ and byte-for-byte identical to linux-sender/src/crypto.rs.
 */
object Crypto {
    const val KEY_LEN = 32
    const val NONCE_LEN = 12
    const val TAG_LEN = 16

    fun generateRandomNonceHex(): String {
        val bytes = ByteArray(16)
        SecureRandom().nextBytes(bytes)
        return encodeHex(bytes)
    }

    fun encodeHex(bytes: ByteArray): String {
        val hex = "0123456789abcdef"
        val sb = StringBuilder(bytes.size * 2)
        for (b in bytes) {
            val v = b.toInt() and 0xFF
            sb.append(hex[v ushr 4])
            sb.append(hex[v and 0x0F])
        }
        return sb.toString()
    }

    fun decodeHex(s: String): ByteArray? {
        val trimmed = s.trim()
        if (trimmed.length % 2 != 0) return null
        val out = ByteArray(trimmed.length / 2)
        for (i in out.indices) {
            val hi = hexVal(trimmed[i * 2]) ?: return null
            val lo = hexVal(trimmed[i * 2 + 1]) ?: return null
            out[i] = ((hi shl 4) or lo).toByte()
        }
        return out
    }

    private fun hexVal(c: Char): Int? = when (c) {
        in '0'..'9' -> c - '0'
        in 'a'..'f' -> c - 'a' + 10
        in 'A'..'F' -> c - 'A' + 10
        else -> null
    }

    fun hmacSha256(key: ByteArray, msg: ByteArray): ByteArray {
        val mac = Mac.getInstance("HmacSHA256")
        mac.init(SecretKeySpec(key, "HmacSHA256"))
        return mac.doFinal(msg)
    }

    fun deriveSessionKey(secret: String, clientNonce: ByteArray, serverNonce: ByteArray): ByteArray {
        val prefix = "LocalCast-v1-Salt".toByteArray(Charsets.US_ASCII)
        val salt = ByteArray(prefix.size + clientNonce.size + serverNonce.size)
        System.arraycopy(prefix, 0, salt, 0, prefix.size)
        System.arraycopy(clientNonce, 0, salt, prefix.size, clientNonce.size)
        System.arraycopy(serverNonce, 0, salt, prefix.size + clientNonce.size, serverNonce.size)

        var prk = hmacSha256(salt, secret.toByteArray(Charsets.UTF_8))
        for (i in 0 until 4096) {
            prk = hmacSha256(prk, salt)
        }

        val infoPrefix = "LocalCast-AEAD-Key-v1".toByteArray(Charsets.US_ASCII)
        val info = ByteArray(infoPrefix.size + 1)
        System.arraycopy(infoPrefix, 0, info, 0, infoPrefix.size)
        info[infoPrefix.size] = 0x01
        return hmacSha256(prk, info)
    }

    private fun le32(b: ByteArray, off: Int): Int =
        (b[off].toInt() and 0xFF) or
            ((b[off + 1].toInt() and 0xFF) shl 8) or
            ((b[off + 2].toInt() and 0xFF) shl 16) or
            ((b[off + 3].toInt() and 0xFF) shl 24)

    private fun putLe32(b: ByteArray, off: Int, v: Int) {
        b[off] = (v and 0xFF).toByte()
        b[off + 1] = ((v ushr 8) and 0xFF).toByte()
        b[off + 2] = ((v ushr 16) and 0xFF).toByte()
        b[off + 3] = ((v ushr 24) and 0xFF).toByte()
    }

    private fun putLe64(b: ByteArray, off: Int, v: Long) {
        for (i in 0 until 8) {
            b[off + i] = ((v ushr (i * 8)) and 0xFFL).toByte()
        }
    }

    private fun rotl32(v: Int, bits: Int): Int = (v shl bits) or (v ushr (32 - bits))

    private fun quarterRound(s: IntArray, a: Int, b: Int, c: Int, d: Int) {
        s[a] = s[a] + s[b]; s[d] = rotl32(s[d] xor s[a], 16)
        s[c] = s[c] + s[d]; s[b] = rotl32(s[b] xor s[c], 12)
        s[a] = s[a] + s[b]; s[d] = rotl32(s[d] xor s[a], 8)
        s[c] = s[c] + s[d]; s[b] = rotl32(s[b] xor s[c], 7)
    }

    private fun chacha20Block(key: ByteArray, counter: Int, nonce: ByteArray, out: ByteArray) {
        val state = IntArray(16)
        state[0] = 0x61707865
        state[1] = 0x3320646e
        state[2] = 0x79622d32
        state[3] = 0x6b206574
        for (i in 0 until 8) {
            state[4 + i] = le32(key, i * 4)
        }
        state[12] = counter
        state[13] = le32(nonce, 0)
        state[14] = le32(nonce, 4)
        state[15] = le32(nonce, 8)

        val w = state.copyOf()
        for (i in 0 until 10) {
            quarterRound(w, 0, 4, 8, 12)
            quarterRound(w, 1, 5, 9, 13)
            quarterRound(w, 2, 6, 10, 14)
            quarterRound(w, 3, 7, 11, 15)
            quarterRound(w, 0, 5, 10, 15)
            quarterRound(w, 1, 6, 11, 12)
            quarterRound(w, 2, 7, 8, 13)
            quarterRound(w, 3, 4, 9, 14)
        }

        for (i in 0 until 16) {
            putLe32(out, i * 4, w[i] + state[i])
        }
    }

    private fun chacha20Xor(key: ByteArray, initialCounter: Int, nonce: ByteArray, data: ByteArray, offset: Int, len: Int) {
        val block = ByteArray(64)
        var counter = initialCounter
        var pos = 0
        while (pos < len) {
            chacha20Block(key, counter, nonce, block)
            counter++
            val n = minOf(64, len - pos)
            for (i in 0 until n) {
                data[offset + pos + i] = (data[offset + pos + i].toInt() xor block[i].toInt()).toByte()
            }
            pos += n
        }
    }

    private class Poly1305(key: ByteArray) {
        private val r0: Long
        private val r1: Long
        private val r2: Long
        private val r3: Long
        private val r4: Long
        private val s0: Long
        private val s1: Long
        private val s2: Long
        private val s3: Long
        private var h0: Long = 0
        private var h1: Long = 0
        private var h2: Long = 0
        private var h3: Long = 0
        private var h4: Long = 0
        private val buf = ByteArray(16)
        private var bufLen = 0

        init {
            val t0 = le32(key, 0).toLong() and 0xFFFFFFFFL
            val t1 = le32(key, 4).toLong() and 0xFFFFFFFFL
            val t2 = le32(key, 8).toLong() and 0xFFFFFFFFL
            val t3 = le32(key, 12).toLong() and 0xFFFFFFFFL

            r0 = t0 and 0x03FFFFFFL
            r1 = ((t0 ushr 26) or (t1 shl 6)) and 0x03FFFF03L
            r2 = ((t1 ushr 20) or (t2 shl 12)) and 0x03FFC0FFL
            r3 = ((t2 ushr 14) or (t3 shl 18)) and 0x03F03FFFL
            r4 = (t3 ushr 8) and 0x000FFFFFL

            s0 = le32(key, 16).toLong() and 0xFFFFFFFFL
            s1 = le32(key, 20).toLong() and 0xFFFFFFFFL
            s2 = le32(key, 24).toLong() and 0xFFFFFFFFL
            s3 = le32(key, 28).toLong() and 0xFFFFFFFFL
        }

        private fun processBlock(block: ByteArray, off: Int, isFinal: Boolean) {
            val hibit = if (isFinal) 0L else (1L shl 24)
            val t0 = le32(block, off).toLong() and 0xFFFFFFFFL
            val t1 = le32(block, off + 4).toLong() and 0xFFFFFFFFL
            val t2 = le32(block, off + 8).toLong() and 0xFFFFFFFFL
            val t3 = le32(block, off + 12).toLong() and 0xFFFFFFFFL

            h0 += t0 and 0x03FFFFFFL
            h1 += ((t0 ushr 26) or (t1 shl 6)) and 0x03FFFFFFL
            h2 += ((t1 ushr 20) or (t2 shl 12)) and 0x03FFFFFFL
            h3 += ((t2 ushr 14) or (t3 shl 18)) and 0x03FFFFFFL
            h4 += (t3 ushr 8) or hibit

            val r1x5 = r1 * 5L
            val r2x5 = r2 * 5L
            val r3x5 = r3 * 5L
            val r4x5 = r4 * 5L

            var d0 = h0 * r0 + h1 * r4x5 + h2 * r3x5 + h3 * r2x5 + h4 * r1x5
            var d1 = h0 * r1 + h1 * r0 + h2 * r4x5 + h3 * r3x5 + h4 * r2x5
            var d2 = h0 * r2 + h1 * r1 + h2 * r0 + h3 * r4x5 + h4 * r3x5
            var d3 = h0 * r3 + h1 * r2 + h2 * r1 + h3 * r0 + h4 * r4x5
            var d4 = h0 * r4 + h1 * r3 + h2 * r2 + h3 * r1 + h4 * r0

            var c = d0 ushr 26; d0 = d0 and 0x03FFFFFFL
            d1 += c; c = d1 ushr 26; d1 = d1 and 0x03FFFFFFL
            d2 += c; c = d2 ushr 26; d2 = d2 and 0x03FFFFFFL
            d3 += c; c = d3 ushr 26; d3 = d3 and 0x03FFFFFFL
            d4 += c; c = d4 ushr 26; d4 = d4 and 0x03FFFFFFL
            d0 += c * 5L; c = d0 ushr 26; d0 = d0 and 0x03FFFFFFL
            d1 += c

            h0 = d0; h1 = d1; h2 = d2; h3 = d3; h4 = d4
        }

        fun update(data: ByteArray, offset: Int = 0, length: Int = data.size) {
            var pos = offset
            var rem = length
            if (bufLen > 0) {
                val take = minOf(16 - bufLen, rem)
                System.arraycopy(data, pos, buf, bufLen, take)
                bufLen += take
                pos += take
                rem -= take
                if (bufLen == 16) {
                    processBlock(buf, 0, false)
                    bufLen = 0
                }
            }
            while (rem >= 16) {
                processBlock(data, pos, false)
                pos += 16
                rem -= 16
            }
            if (rem > 0) {
                System.arraycopy(data, pos, buf, 0, rem)
                bufLen = rem
            }
        }

        fun pad16(len: Int) {
            val rem = len % 16
            if (rem != 0) {
                update(ByteArray(16 - rem))
            }
        }

        fun finalizeTag(): ByteArray {
            if (bufLen > 0) {
                val block = ByteArray(16)
                System.arraycopy(buf, 0, block, 0, bufLen)
                block[bufLen] = 1
                processBlock(block, 0, true)
            }

            var c = h1 ushr 26; h1 = h1 and 0x03FFFFFFL
            h2 += c; c = h2 ushr 26; h2 = h2 and 0x03FFFFFFL
            h3 += c; c = h3 ushr 26; h3 = h3 and 0x03FFFFFFL
            h4 += c; c = h4 ushr 26; h4 = h4 and 0x03FFFFFFL
            h0 += c * 5L; c = h0 ushr 26; h0 = h0 and 0x03FFFFFFL
            h1 += c

            var g0 = h0 + 5L; c = g0 ushr 26; g0 = g0 and 0x03FFFFFFL
            var g1 = h1 + c; c = g1 ushr 26; g1 = g1 and 0x03FFFFFFL
            var g2 = h2 + c; c = g2 ushr 26; g2 = g2 and 0x03FFFFFFL
            var g3 = h3 + c; c = g3 ushr 26; g3 = g3 and 0x03FFFFFFL
            val g4 = (h4 + c) - (1L shl 26)

            val mask = ((g4 ushr 63) - 1L)
            val nmask = mask.inv()
            h0 = (h0 and nmask) or (g0 and mask)
            h1 = (h1 and nmask) or (g1 and mask)
            h2 = (h2 and nmask) or (g2 and mask)
            h3 = (h3 and nmask) or (g3 and mask)
            h4 = (h4 and nmask) or (g4 and mask)

            val f0 = ((h0 or (h1 shl 26)) and 0xFFFFFFFFL) + s0
            val f1 = (((h1 ushr 6) or (h2 shl 20)) and 0xFFFFFFFFL) + s1 + (f0 ushr 32)
            val f2 = (((h2 ushr 12) or (h3 shl 14)) and 0xFFFFFFFFL) + s2 + (f1 ushr 32)
            val f3 = (((h3 ushr 18) or (h4 shl 8)) and 0xFFFFFFFFL) + s3 + (f2 ushr 32)

            val tag = ByteArray(16)
            putLe32(tag, 0, f0.toInt())
            putLe32(tag, 4, f1.toInt())
            putLe32(tag, 8, f2.toInt())
            putLe32(tag, 12, f3.toInt())
            return tag
        }
    }

    private fun poly1305AeadTag(
        key: ByteArray,
        nonce: ByteArray,
        aad: ByteArray,
        aadLen: Int,
        ct: ByteArray,
        ctOffset: Int,
        ctLen: Int
    ): ByteArray {
        val otkBlock = ByteArray(64)
        chacha20Block(key, 0, nonce, otkBlock)
        val mac = Poly1305(otkBlock)
        mac.update(aad, 0, aadLen)
        mac.pad16(aadLen)
        mac.update(ct, ctOffset, ctLen)
        mac.pad16(ctLen)
        val lens = ByteArray(16)
        putLe64(lens, 0, aadLen.toLong())
        putLe64(lens, 8, ctLen.toLong())
        mac.update(lens, 0, 16)
        return mac.finalizeTag()
    }

    fun encrypt(key: ByteArray, nonce: ByteArray, aad: ByteArray, plaintext: ByteArray): ByteArray {
        val out = ByteArray(plaintext.size + TAG_LEN)
        System.arraycopy(plaintext, 0, out, 0, plaintext.size)
        chacha20Xor(key, 1, nonce, out, 0, plaintext.size)
        val tag = poly1305AeadTag(key, nonce, aad, aad.size, out, 0, plaintext.size)
        System.arraycopy(tag, 0, out, plaintext.size, TAG_LEN)
        return out
    }

    fun decryptInPlace(
        key: ByteArray,
        nonce: ByteArray,
        aad: ByteArray,
        aadLen: Int,
        buf: ByteArray,
        offset: Int,
        totalLen: Int
    ): Int {
        if (totalLen < TAG_LEN) return -1
        val ctLen = totalLen - TAG_LEN
        val expected = poly1305AeadTag(key, nonce, aad, aadLen, buf, offset, ctLen)
        var diff = 0
        for (i in 0 until TAG_LEN) {
            diff = diff or (expected[i].toInt() xor buf[offset + ctLen + i].toInt())
        }
        if (diff != 0) return -1
        chacha20Xor(key, 1, nonce, buf, offset, ctLen)
        return ctLen
    }

    fun tcpNonce(dir: Byte, seq: Long): ByteArray {
        val n = ByteArray(NONCE_LEN)
        n[0] = dir
        for (i in 0 until 8) {
            n[4 + i] = ((seq ushr ((7 - i) * 8)) and 0xFFL).toByte()
        }
        return n
    }

    fun udpNonce(flags: Byte, frameId: Int, fragIdx: Int, fragCount: Int): ByteArray {
        val n = ByteArray(NONCE_LEN)
        n[0] = 0x03
        n[1] = flags
        n[4] = ((frameId ushr 24) and 0xFF).toByte()
        n[5] = ((frameId ushr 16) and 0xFF).toByte()
        n[6] = ((frameId ushr 8) and 0xFF).toByte()
        n[7] = (frameId and 0xFF).toByte()
        n[8] = ((fragIdx ushr 8) and 0xFF).toByte()
        n[9] = (fragIdx and 0xFF).toByte()
        n[10] = ((fragCount ushr 8) and 0xFF).toByte()
        n[11] = (fragCount and 0xFF).toByte()
        return n
    }
}

class StreamCipher(val key: ByteArray) {
    private var rxSeq: Long = 0L
    private var txSeq: Long = 0L

    fun decryptTcpInPlace(headerAad: ByteArray, buf: ByteArray, totalLen: Int): Int {
        val nonce = Crypto.tcpNonce(0x01, rxSeq++)
        return Crypto.decryptInPlace(key, nonce, headerAad, 13, buf, 0, totalLen)
    }

    fun encryptTcp(headerAad: ByteArray, plaintext: ByteArray): ByteArray {
        val nonce = Crypto.tcpNonce(0x02, txSeq++)
        return Crypto.encrypt(key, nonce, headerAad, plaintext)
    }
}
