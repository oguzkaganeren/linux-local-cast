package com.localcast.tv

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class CryptoTest {

    @Test
    fun x25519MatchesRfc7748Section61() {
        val basepoint = ByteArray(32).apply { this[0] = 9 }
        val aliceSk = Crypto.decodeHex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")!!
        val alicePk = Crypto.x25519(aliceSk, basepoint)!!
        assertEquals(
            "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a",
            Crypto.encodeHex(alicePk)
        )

        val bobSk = Crypto.decodeHex("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb")!!
        val bobPk = Crypto.x25519(bobSk, basepoint)!!
        assertEquals(
            "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f",
            Crypto.encodeHex(bobPk)
        )

        val sharedA = Crypto.x25519(aliceSk, bobPk)!!
        val sharedB = Crypto.x25519(bobSk, alicePk)!!
        assertArrayEquals(sharedA, sharedB)
        assertEquals(
            "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742",
            Crypto.encodeHex(sharedA)
        )
        assertNull(Crypto.x25519(aliceSk, ByteArray(32)))
    }

    @Test
    fun chacha20Poly1305MatchesRfc8439Section282() {
        val key = Crypto.decodeHex("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f")!!
        val nonce = Crypto.decodeHex("070000004041424344454647")!!
        val aad = Crypto.decodeHex("50515253c0c1c2c3c4c5c6c7")!!
        val plaintext = "Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.".toByteArray(Charsets.US_ASCII)
        val expectedTag = Crypto.decodeHex("1ae10b594f09e26a7e902ecbd0600691")!!

        val ctTag = Crypto.encrypt(key, nonce, aad, plaintext)
        val tag = ctTag.copyOfRange(ctTag.size - Crypto.TAG_LEN, ctTag.size)
        assertArrayEquals(expectedTag, tag)

        val work = ctTag.copyOf()
        val decLen = Crypto.decryptInPlace(key, nonce, aad, aad.size, work, 0, work.size)
        assertEquals(plaintext.size, decLen)
        assertArrayEquals(plaintext, work.copyOfRange(0, decLen))

        val tampered = ctTag.copyOf().also { it[0] = (it[0].toInt() xor 1).toByte() }
        assertTrue(Crypto.decryptInPlace(key, nonce, aad, aad.size, tampered, 0, tampered.size) < 0)
    }

    @Test
    fun authProofAndSessionKeyV2AreSymmetric() {
        val (cSk, cPk) = Crypto.x25519Keypair()
        val (sSk, sPk) = Crypto.x25519Keypair()
        val cNonce = Crypto.generateRandomBytes(16)
        val sNonce = Crypto.generateRandomBytes(16)
        val sharedC = Crypto.x25519(cSk, sPk)!!
        val sharedS = Crypto.x25519(sSk, cPk)!!
        val secret = "4242".toByteArray(Charsets.UTF_8)

        val proofC = Crypto.computeAuthProof(sharedC, cPk, sPk, cNonce, sNonce, secret)
        val proofS = Crypto.computeAuthProof(sharedS, cPk, sPk, cNonce, sNonce, secret)
        assertArrayEquals(proofC, proofS)

        val keyC = Crypto.deriveSessionKeyV2(sharedC, secret, cNonce, sNonce)
        val keyS = Crypto.deriveSessionKeyV2(sharedS, secret, cNonce, sNonce)
        assertArrayEquals(keyC, keyS)
    }
}
