package dev.pooltime.core

import dev.pooltime.core.fixtures.Fixtures
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.net.ServerTrust
import dev.pooltime.core.net.fleetHttpEngine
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
        val trusts = mutableListOf<ServerTrust>()
        val factory = FleetApiFactory { s, trust, t -> trusts += trust; FleetApi(engine, s, t) }
        val store = CredentialStore(MemoryStore())
        val conn = ConnectionRepository(store, factory)
        val c = conn.join(Fixtures.joinCodeSystemTxt)
        assertEquals(listOf<ServerTrust>(ServerTrust.System), trusts)
        assertEquals("system", c.trust)
        assertEquals(ServerTrust.System, c.serverTrust)
        assertEquals("https://fleet.example.com", c.server)
        assertEquals(c, store.load())
        // The stored trust is what later connections use.
        conn.api()
        assertEquals(ServerTrust.System, trusts.last())
    }

    @Test
    fun storedCredentialsWithoutTrustArePinned() {
        // A record saved before system trust existed: no `trust` key.
        val store = MemoryStore()
        store.write("fleet.credentials", """{"server":"https://fleet.example.lan:3470","fingerprint":"$fp","token":"ptf_t","name":"phone","role":"admin"}""")
        val c = CredentialStore(store).load()!!
        assertEquals(null, c.trust)
        assertEquals(ServerTrust.Pinned(fp), c.serverTrust)
        // An empty fingerprint without an explicit system trust stays pinned, and pins nothing.
        val broken = c.copy(fingerprint = "")
        assertEquals(ServerTrust.Pinned(""), broken.serverTrust)
        assertFailsWith<IllegalArgumentException> { fleetHttpEngine(broken.serverTrust) }
        assertFailsWith<IllegalArgumentException> { fleetHttpEngine(ServerTrust.Pinned("abc")) }
    }

    @Test
    fun aPinnedJoinStoresItsPin() = runTest {
        val engine = testEngine(testScheduler) { respond("""{"token":"ptf_new","role":"view","name":"phone"}""", HttpStatusCode.OK) }
        val trusts = mutableListOf<ServerTrust>()
        val conn = ConnectionRepository(CredentialStore(MemoryStore())) { s, trust, t -> trusts += trust; FleetApi(engine, s, t) }
        val c = conn.join(Fixtures.joinCodeTxt)
        assertEquals(null, c.trust)
        assertTrue(trusts.single() is ServerTrust.Pinned)
        assertEquals(ServerTrust.Pinned(c.fingerprint), c.serverTrust)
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
