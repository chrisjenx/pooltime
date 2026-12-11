package dev.pooltime.core

import dev.pooltime.core.proto.JoinCode
import dev.pooltime.core.proto.JoinCodeException
import kotlin.io.encoding.Base64
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertTrue

class JoinCodeTest {
    private val fp = "ab".repeat(32)

    private fun encode(json: String) =
        "ptj1." + Base64.UrlSafe.withPadding(Base64.PaddingOption.ABSENT).encode(json.encodeToByteArray())

    @Test
    fun decodesAndNormalises() {
        val code = encode("""{"url":"https://fleet.example.lan:3470/","fingerprint":"${fp.uppercase()}","code":"c0ffee"}""")
        val jc = JoinCode.decode("  ${code.chunked(20).joinToString("\n")}  ")
        assertEquals("https://fleet.example.lan:3470", jc.url)
        assertEquals(fp, jc.fingerprint)
        assertEquals("c0ffee", jc.code)
        assertEquals("fleet.example.lan:3470", jc.hostPort)
    }

    @Test
    fun refusesWhatIsNotAJoinCode() {
        val e = assertFailsWith<JoinCodeException> { JoinCode.decode("hello") }
        assertTrue(e.message!!.contains("not a pooltime join code"))
        assertFailsWith<JoinCodeException> { JoinCode.decode("ptj1.!!!") }
        assertFailsWith<JoinCodeException> { JoinCode.decode(encode("""{"nope":1}""")) }
        assertFailsWith<JoinCodeException> {
            JoinCode.decode(encode("""{"url":"http://x:1","fingerprint":"$fp","code":"c"}"""))
        }
        assertFailsWith<JoinCodeException> {
            JoinCode.decode(encode("""{"url":"https://x:1","fingerprint":"abc","code":"c"}"""))
        }
    }
}

class DeepLinksTest {
    @Test
    fun parsesJoinLinks() {
        assertEquals("ptj1.abc", DeepLinks.parseJoin("pooltime://join/ptj1.abc"))
        assertEquals("ptj1.abc", DeepLinks.parseJoin("pooltime://join?code=ptj1.abc&x=1"))
        assertEquals(null, DeepLinks.parseJoin("https://join/ptj1.abc"))
        assertEquals(null, DeepLinks.parseJoin("pooltime://join/nope"))
        assertEquals(null, DeepLinks.parseJoin("pooltime://other/ptj1.abc"))
    }
}
