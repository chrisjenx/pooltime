package dev.pooltime.core

import dev.pooltime.core.fixtures.Fixtures
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.JoinCode
import dev.pooltime.core.proto.JoinCodeException
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.FleetApiFactory
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.MemoryStore
import io.ktor.client.engine.mock.respond
import io.ktor.http.HttpStatusCode
import kotlinx.coroutines.test.runTest
import kotlin.io.encoding.Base64
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class JoinCodeTest {
    private val fp = "ab".repeat(32)

    private fun encode(json: String, prefix: String = "ptj1.") =
        prefix + Base64.UrlSafe.withPadding(Base64.PaddingOption.ABSENT).encode(json.encodeToByteArray())

    @Test
    fun decodesAndNormalises() {
        val code = encode("""{"url":"https://fleet.example.lan:3470/","fingerprint":"${fp.uppercase()}","code":"c0ffee"}""")
        val jc = JoinCode.decode("  ${code.chunked(20).joinToString("\n")}  ")
        assertEquals("https://fleet.example.lan:3470", jc.url)
        assertEquals(fp, jc.fingerprint)
        assertEquals("c0ffee", jc.code)
        assertEquals("fleet.example.lan:3470", jc.hostPort)
        assertFalse(jc.systemTrust)
    }

    @Test
    fun decodesTheServersSystemTrustCode() {
        // Written by the Rust test tests/it/mobile_fixtures.rs from JoinCode::system.
        val jc = JoinCode.decode(Fixtures.joinCodeSystemTxt)
        assertTrue(jc.systemTrust)
        assertEquals("", jc.fingerprint)
        assertEquals("https://fleet.example.com", jc.url)
        assertEquals("0123456789abcdef0123456789abcdef", jc.code)
    }

    @Test
    fun aPinnedCodeNeverTurnsIntoSystemTrust() {
        // A ptj1 code naming a trust mode is refused rather than obeyed.
        assertFailsWith<JoinCodeException> {
            JoinCode.decode(encode("""{"url":"https://x:1","fingerprint":"$fp","code":"c","trust":"system"}"""))
        }
        // And one without a fingerprint is refused (it would otherwise mean system trust).
        assertFailsWith<JoinCodeException> { JoinCode.decode(encode("""{"url":"https://x:1","code":"c"}""")) }
    }

    @Test
    fun refusesUnknownOrAmbiguousV2Codes() {
        val unknown = assertFailsWith<JoinCodeException> {
            JoinCode.decode(encode("""{"url":"https://x","code":"c","trust":"dane"}""", "ptj2."))
        }
        assertTrue(unknown.message!!.contains("newer"))
        assertFailsWith<JoinCodeException> {
            JoinCode.decode(encode("""{"url":"https://x","fingerprint":"$fp","code":"c","trust":"system"}""", "ptj2."))
        }
        assertFailsWith<JoinCodeException> { JoinCode.decode(encode("""{"url":"https://x","code":"c"}""", "ptj2.")) }
        assertFailsWith<JoinCodeException> {
            JoinCode.decode(encode("""{"url":"http://x","code":"c","trust":"system"}""", "ptj2."))
        }
        val future = assertFailsWith<JoinCodeException> { JoinCode.decode(encode("{}", "ptj3.")) }
        assertTrue(future.message!!.contains("newer"))
    }

    @Test
    fun joiningWithASystemTrustCodeAsksForSystemTrust() = runTest {
        val engine = testEngine(testScheduler) { respond("""{"token":"ptf_new","role":"view","name":"phone"}""", HttpStatusCode.OK) }
        val pins = mutableListOf<String>()
        val factory = FleetApiFactory { s, fp, t -> pins += fp; FleetApi(engine, s, t) }
        val store = CredentialStore(MemoryStore())
        val c = ConnectionRepository(store, factory).join(Fixtures.joinCodeSystemTxt)
        // An empty fingerprint is what selects the system-trust engine (fleetHttpEngine).
        assertEquals(listOf(""), pins)
        assertEquals("", c.fingerprint)
        assertEquals("https://fleet.example.com", c.server)
        assertEquals(c, store.load())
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
        assertEquals("ptj2.abc", DeepLinks.parseJoin("pooltime://join/ptj2.abc"))
        assertEquals(null, DeepLinks.parseJoin("pooltime://join/ptj3.abc"))
    }
}
