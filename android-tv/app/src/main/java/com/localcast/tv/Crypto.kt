package com.localcast.tv

import java.security.MessageDigest
import java.security.SecureRandom
import java.util.Arrays
import javax.crypto.Cipher
import javax.crypto.Mac
import javax.crypto.spec.IvParameterSpec
import javax.crypto.spec.SecretKeySpec

/**
 * Zero-dependency RFC 8439 ChaCha20-Poly1305 AEAD + HMAC-SHA256 key derivation
 * compatible with Android API 24+ and byte-for-byte identical to linux-sender/src/crypto.rs.
 */
object Crypto {
    const val KEY_LEN = 32
    const val NONCE_LEN = 12
    const val TAG_LEN = 16

    private val X25519_BASEPOINT = ByteArray(32).apply { this[0] = 9 }
    private val secureRandom = SecureRandom()

    fun generateRandomBytes(len: Int): ByteArray = ByteArray(len).also { secureRandom.nextBytes(it) }

    fun generateRandomNonceHex(): String = encodeHex(generateRandomBytes(16))

    private fun feCar(o: LongArray) {
        for (i in 0 until 16) {
            o[i] += 1L shl 16
            val c = o[i] shr 16
            if (i < 15) {
                o[i + 1] += c - 1L
            } else {
                o[0] += (c - 1L) * 38L
            }
            o[i] -= c shl 16
        }
    }

    private fun feSel(p: LongArray, q: LongArray, b: Long) {
        val c = (b - 1L).inv()
        for (i in 0 until 16) {
            val t = c and (p[i] xor q[i])
            p[i] = p[i] xor t
            q[i] = q[i] xor t
        }
    }

    private fun feUnpack(o: LongArray, n: ByteArray) {
        for (i in 0 until 16) {
            o[i] = (n[2 * i].toLong() and 0xFFL) + ((n[2 * i + 1].toLong() and 0xFFL) shl 8)
        }
        o[15] = o[15] and 0x7FFFL
    }

    private fun fePack(o: ByteArray, n: LongArray) {
        val t = n.copyOf()
        val m = LongArray(16)
        feCar(t); feCar(t); feCar(t)
        repeat(2) {
            m[0] = t[0] - 0xFFEDL
            for (i in 1 until 15) {
                m[i] = t[i] - 0xFFFFL - ((m[i - 1] shr 16) and 1L)
                m[i - 1] = m[i - 1] and 0xFFFFL
            }
            m[15] = t[15] - 0x7FFFL - ((m[14] shr 16) and 1L)
            val b = (m[15] shr 16) and 1L
            m[14] = m[14] and 0xFFFFL
            feSel(t, m, 1L - b)
        }
        for (i in 0 until 16) {
            o[2 * i] = (t[i] and 0xFFL).toByte()
            o[2 * i + 1] = ((t[i] shr 8) and 0xFFL).toByte()
        }
    }

    private fun feAdd(o: LongArray, a: LongArray, b: LongArray) {
        for (i in 0 until 16) o[i] = a[i] + b[i]
    }

    private fun feSub(o: LongArray, a: LongArray, b: LongArray) {
        for (i in 0 until 16) o[i] = a[i] - b[i]
    }

    private fun feMul(o: LongArray, a: LongArray, b: LongArray) {
        val t = LongArray(31)
        for (i in 0 until 16) {
            val ai = a[i]
            for (j in 0 until 16) {
                t[i + j] += ai * b[j]
            }
        }
        for (i in 0 until 15) {
            t[i] += 38L * t[i + 16]
        }
        System.arraycopy(t, 0, o, 0, 16)
        feCar(o); feCar(o)
    }

    private fun feSq(o: LongArray, a: LongArray) = feMul(o, a, a)

    private fun feInv(o: LongArray, input: LongArray) {
        val c = input.copyOf()
        for (a in 253 downTo 0) {
            feSq(c, c)
            if (a != 2 && a != 4) feMul(c, c, input)
        }
        System.arraycopy(c, 0, o, 0, 16)
    }

    /** Constant-time RFC 7748 X25519; returns null for all-zero low-order shared secret. */
    fun x25519(scalar: ByteArray, point: ByteArray): ByteArray? {
        if (scalar.size != 32 || point.size != 32) return null
        val z = scalar.copyOf()
        z[31] = ((z[31].toInt() and 127) or 64).toByte()
        z[0] = (z[0].toInt() and 248).toByte()

        val x = LongArray(16).also { feUnpack(it, point) }
        val a = LongArray(16).apply { this[0] = 1L }
        val b = x.copyOf()
        val c = LongArray(16)
        val d = LongArray(16).apply { this[0] = 1L }
        val e = LongArray(16)
        val f = LongArray(16)
        val c121665 = LongArray(16).apply { this[0] = 0xDB41L; this[1] = 1L }

        for (i in 254 downTo 0) {
            val r = ((z[i ushr 3].toInt() ushr (i and 7)) and 1).toLong()
            feSel(a, b, r)
            feSel(c, d, r)
            feAdd(e, a, c)
            feSub(a, a, c)
            feAdd(c, b, d)
            feSub(b, b, d)
            feSq(d, e)
            feSq(f, a)
            feMul(a, c, a)
            feMul(c, b, e)
            feAdd(e, a, c)
            feSub(a, a, c)
            feSq(b, a)
            feSub(c, d, f)
            feMul(a, c, c121665)
            feAdd(a, a, d)
            feMul(c, c, a)
            feMul(a, d, f)
            feMul(d, b, x)
            feSq(b, e)
            feSel(a, b, r)
            feSel(c, d, r)
        }
        val inv = LongArray(16)
        feInv(inv, c)
        feMul(a, a, inv)
        val out = ByteArray(32)
        fePack(out, a)
        Arrays.fill(z, 0.toByte())

        var acc = 0
        for (byte in out) acc = acc or (byte.toInt() and 0xFF)
        return if (acc == 0) null else out
    }

    fun x25519Keypair(): Pair<ByteArray, ByteArray> {
        val sk = generateRandomBytes(32)
        val pk = x25519(sk, X25519_BASEPOINT)
            ?: throw IllegalStateException("X25519 basepoint multiplication failed")
        return Pair(sk, pk)
    }

    fun computeAuthProof(
        shared: ByteArray,
        clientPk: ByteArray,
        serverPk: ByteArray,
        clientNonce: ByteArray,
        serverNonce: ByteArray,
        secret: ByteArray
    ): ByteArray {
        val label = "LocalCast-Auth-v2".toByteArray(Charsets.US_ASCII)
        val msg = ByteArray(label.size + 64 + clientNonce.size + serverNonce.size + secret.size)
        var pos = 0
        System.arraycopy(label, 0, msg, pos, label.size); pos += label.size
        System.arraycopy(clientPk, 0, msg, pos, 32); pos += 32
        System.arraycopy(serverPk, 0, msg, pos, 32); pos += 32
        System.arraycopy(clientNonce, 0, msg, pos, clientNonce.size); pos += clientNonce.size
        System.arraycopy(serverNonce, 0, msg, pos, serverNonce.size); pos += serverNonce.size
        System.arraycopy(secret, 0, msg, pos, secret.size)
        return try {
            hmacSha256(shared, msg)
        } finally {
            Arrays.fill(msg, 0.toByte())
        }
    }

    fun deriveSessionKeyV2(
        shared: ByteArray,
        secret: ByteArray,
        clientNonce: ByteArray,
        serverNonce: ByteArray
    ): ByteArray {
        val label = "LocalCast-v2-Salt".toByteArray(Charsets.US_ASCII)
        val salt = ByteArray(label.size + clientNonce.size + serverNonce.size)
        System.arraycopy(label, 0, salt, 0, label.size)
        System.arraycopy(clientNonce, 0, salt, label.size, clientNonce.size)
        System.arraycopy(serverNonce, 0, salt, label.size + clientNonce.size, serverNonce.size)

        val ikm = ByteArray(shared.size + secret.size)
        System.arraycopy(shared, 0, ikm, 0, shared.size)
        System.arraycopy(secret, 0, ikm, shared.size, secret.size)
        val prk = hmacSha256(salt, ikm)
        Arrays.fill(ikm, 0.toByte())
        val infoPrefix = "LocalCast-AEAD-Key-v2".toByteArray(Charsets.US_ASCII)
        val info = ByteArray(infoPrefix.size + 1)
        System.arraycopy(infoPrefix, 0, info, 0, infoPrefix.size)
        info[infoPrefix.size] = 0x01
        return try {
            hmacSha256(prk, info)
        } finally {
            Arrays.fill(prk, 0.toByte())
        }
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

        val mac = Mac.getInstance("HmacSHA256")
        mac.init(SecretKeySpec(salt, "HmacSHA256"))
        var prk = mac.doFinal(secret.toByteArray(Charsets.UTF_8))
        for (i in 0 until 4096) {
            mac.init(SecretKeySpec(prk, "HmacSHA256"))
            prk = mac.doFinal(salt)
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
        val actual = ByteArray(TAG_LEN)
        System.arraycopy(buf, offset + ctLen, actual, 0, TAG_LEN)
        if (!MessageDigest.isEqual(expected, actual)) return -1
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

class StreamCipher(rawKey: ByteArray) {
    private val key: ByteArray = rawKey.copyOf()
    private val keySpec = SecretKeySpec(key, "ChaCha20")
    private val nativeRxCipher: Cipher? = try {
        Cipher.getInstance("ChaCha20-Poly1305")
    } catch (_: Exception) {
        null
    }
    private val nativeTxCipher: Cipher? = try {
        Cipher.getInstance("ChaCha20-Poly1305")
    } catch (_: Exception) {
        null
    }
    private var rxSeq: Long = 0L
    private var txSeq: Long = 0L

    fun decryptTcpInPlace(headerAad: ByteArray, buf: ByteArray, totalLen: Int): Int {
        val nonce = Crypto.tcpNonce(0x01, rxSeq)
        val cipher = nativeRxCipher
        val plainLen = if (cipher != null) {
            if (totalLen < Crypto.TAG_LEN) return -1
            try {
                cipher.init(Cipher.DECRYPT_MODE, keySpec, IvParameterSpec(nonce))
                cipher.updateAAD(headerAad, 0, 13)
                cipher.doFinal(buf, 0, totalLen, buf, 0)
            } catch (_: Exception) {
                -1
            }
        } else {
            Crypto.decryptInPlace(key, nonce, headerAad, 13, buf, 0, totalLen)
        }
        if (plainLen >= 0) {
            rxSeq++
        }
        return plainLen
    }

    fun encryptTcp(headerAad: ByteArray, plaintext: ByteArray): ByteArray {
        val nonce = Crypto.tcpNonce(0x02, txSeq++)
        val cipher = nativeTxCipher
        return if (cipher != null) {
            try {
                cipher.init(Cipher.ENCRYPT_MODE, keySpec, IvParameterSpec(nonce))
                cipher.updateAAD(headerAad, 0, 13)
                cipher.doFinal(plaintext)
            } catch (_: Exception) {
                Crypto.encrypt(key, nonce, headerAad, plaintext)
            }
        } else {
            Crypto.encrypt(key, nonce, headerAad, plaintext)
        }
    }

    fun clear() {
        Arrays.fill(key, 0.toByte())
    }
}
