package dev.pooltime.core

import dev.pooltime.core.upload.Sha256
import kotlin.test.Test
import kotlin.test.assertEquals

class Sha256Test {
    private fun hex(s: String) = Sha256().apply { update(s.encodeToByteArray()) }.hex()

    @Test
    fun knownVectors() {
        assertEquals("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855", hex(""))
        assertEquals("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", hex("abc"))
        assertEquals(
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            hex("abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        )
    }

    @Test
    fun inputFedInPiecesHashesAsAWhole() {
        // A million 'a's, fed in uneven pieces across block boundaries.
        val h = Sha256()
        val piece = ByteArray(7_919) { 'a'.code.toByte() }
        var left = 1_000_000
        while (left > 0) {
            val n = minOf(left, piece.size)
            h.update(piece, 0, n)
            left -= n
        }
        assertEquals("cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0", h.hex())
    }
}
