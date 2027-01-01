package dev.pooltime.core

import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.transcript.isApk
import dev.pooltime.core.update.ApkFile
import dev.pooltime.core.update.ApkVerdict
import dev.pooltime.core.update.AppDownload
import dev.pooltime.core.update.AppDownloads
import dev.pooltime.core.update.AppFileUi
import dev.pooltime.core.update.AppPackage
import dev.pooltime.core.update.AppPackages
import dev.pooltime.core.update.judge
import io.ktor.client.engine.mock.MockRequestHandleScope
import io.ktor.client.engine.mock.respond
import io.ktor.client.request.HttpRequestData
import io.ktor.client.request.HttpResponseData
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

internal val MINE = AppPackage("dev.pooltime.app", "pooltime", "1.86.0 (a11ce55)", 1_086_000, setOf("key"))
internal val NEXT = MINE.copy(version = "1.87.0 (b24ce4b)", code = 1_087_000)

/** Downloads in memory; [says] is what the package manager reads in a file. */
internal class FakePackages(var says: AppPackage? = NEXT) : AppPackages {
    val files = LinkedHashMap<String, ByteArray>()
    var full = false
    private var seq = 0
    override val installed = MINE

    inner class F(override val name: String) : ApkFile {
        override val path get() = "/cache/updates/$name"
        override val size get() = files[name]?.size?.toLong() ?: 0L
        override fun append(bytes: ByteArray) {
            check(!full) { "No space left on device" }
            files[name] = files.getValue(name) + bytes
        }

        override fun delete() {
            files.remove(name)
        }
    }

    override fun start(): ApkFile = F("${seq++}.apk").also { files[it.name] = ByteArray(0) }
    override fun kept(name: String): ApkFile? = files[name]?.let { F(name) }
    override fun clear(name: String?) {
        files.keys.retainAll { it == name }
    }

    override fun read(file: ApkFile): AppPackage? = says
    override fun isInstalled(file: ApkFile) = false
}

class AppDownloadTest {
    /** Five and a half parts, every byte telling where it belongs. */
    private val apk = ByteArray((AppDownload.PART * 11 / 2).toInt()) { (it * 31 + it / 4096).toByte() }
    private val packages = FakePackages()
    private val asked = ArrayList<String>()

    private fun MockRequestHandleScope.part(req: HttpRequestData, all: ByteArray = apk): HttpResponseData {
        val from = req.url.parameters["offset"]!!.toInt()
        val len = req.url.parameters["len"]!!.toInt()
        return respond(all.copyOfRange(from, minOf(all.size, from + len)), HttpStatusCode.OK, headersOf(FleetApi.FILE_SIZE_HEADER, "${all.size}"))
    }

    private fun MockRequestHandleScope.says(error: String) =
        respond("""{"error":"$error"}""", HttpStatusCode.NotFound, headersOf(HttpHeaders.ContentType, "application/json"))

    private fun TestScope.downloads(respond: suspend MockRequestHandleScope.(HttpRequestData) -> HttpResponseData): AppDownloads {
        val engine = testEngine(testScheduler) { req ->
            asked += "${req.url.encodedPath.substringAfterLast('/')} ${req.url.parameters["offset"]}"
            respond(req)
        }
        val store = CredentialStore(MemoryStore()).apply { save(Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "view")) }
        return AppDownloads(ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }, packages, CoroutineScope(StandardTestDispatcher(testScheduler)), StandardTestDispatcher(testScheduler))
    }

    private fun AppDownloads.open(path: String = "/r/app.apk", kept: String? = null) = show("mini-1", path, "s1", kept)

    @Test
    fun onlyThisAppWithItsOwnKeyAndNotOlderIsAnUpdate() {
        val cases = listOf(
            NEXT to ApkVerdict.Update(NEXT),
            // Another build of the same release.
            MINE to ApkVerdict.Update(MINE),
            null to ApkVerdict.Damaged,
            NEXT.copy(signers = setOf("other")).let { it to ApkVerdict.OtherKey(it) },
            NEXT.copy(signers = emptySet()).let { it to ApkVerdict.OtherKey(it) },
            // The right key beside another one is not the same signature.
            NEXT.copy(signers = setOf("key", "other")).let { it to ApkVerdict.OtherKey(it) },
            MINE.copy(code = 1_085_999).let { it to ApkVerdict.Older(it) },
            // Another app, even one signed with the same key (a debug key signs many).
            NEXT.copy(id = "com.example.notes").let { it to ApkVerdict.OtherApp(it) },
            // The key decides before the version does.
            MINE.copy(code = 1, signers = setOf("other")).let { it to ApkVerdict.OtherKey(it) },
        )
        for ((apk, verdict) in cases) assertEquals(verdict, judge(apk, MINE), "$apk")
        assertEquals(ApkVerdict.OtherKey(NEXT), judge(NEXT, MINE.copy(signers = emptySet())))
        // A newer key that the installed one's handed over to, and never one that only says so of another.
        val moved = NEXT.copy(signers = setOf("new"), past = setOf("key", "new"))
        assertEquals(ApkVerdict.Update(moved), judge(moved, MINE))
        assertIs<ApkVerdict.OtherKey>(judge(moved.copy(past = setOf("other", "new")), MINE))
        assertIs<ApkVerdict.OtherKey>(judge(moved.copy(signers = emptySet()), MINE))
        assertIs<ApkVerdict.OtherKey>(judge(moved, MINE.copy(signers = setOf("key", "second"))))
        // Never back to the old key.
        assertIs<ApkVerdict.OtherKey>(judge(NEXT, MINE.copy(signers = setOf("new"), past = setOf("key", "new"))))
        assertEquals(ApkVerdict.Same(MINE), judge(MINE, MINE, same = true))
        assertTrue(isApk("/a/App.APK"))
        assertFalse(isApk("/a/apk"))
    }

    @Test
    fun itsSizeShowsFirstAndATapDownloadsItInParts() = runTest {
        val d = downloads { part(it) }.open()
        advanceUntilIdle()
        assertEquals(AppFileUi.Found(apk.size.toLong()), d.ui.value)
        assertEquals(listOf("mini-1 0"), asked, "nothing downloaded before the tap")
        assertFalse(d.takeInstall())
        d.download()
        advanceUntilIdle()
        val done = assertIs<AppFileUi.Downloaded>(d.ui.value)
        assertEquals(ApkVerdict.Update(NEXT), done.verdict)
        assertContentEquals(apk, packages.files[done.file.name])
        assertEquals(7, asked.size)
        // The installer opens by itself once.
        assertTrue(d.takeInstall())
        assertFalse(d.takeInstall())
        assertEquals(done.file.name, d.readyToInstall()?.name)
    }

    @Test
    fun aCutDownloadGoesOnWhereItStopped() = runTest {
        var down = true
        val all = downloads { req ->
            if (down && req.url.parameters["offset"]!!.toLong() >= 2 * AppDownload.PART) says("machine mini-1 is offline") else part(req)
        }
        val d = all.open()
        advanceUntilIdle()
        d.download()
        advanceUntilIdle()
        assertEquals(AppFileUi.Stopped(2 * AppDownload.PART, apk.size.toLong(), "machine mini-1 is offline"), d.ui.value)
        // Also when the screen was left meanwhile.
        all.leave(d)
        assertEquals(d, all.open())
        down = false
        asked.clear()
        d.download()
        advanceUntilIdle()
        assertEquals("mini-1 ${2 * AppDownload.PART}", asked.first())
        assertContentEquals(apk, packages.files[assertIs<AppFileUi.Downloaded>(d.ui.value).file.name])
    }

    @Test
    fun aFileThatIsGoneMeanwhileIsLookedUpAfresh() = runTest {
        var gone = true
        val d = downloads { req ->
            if (gone && req.url.parameters["offset"]!!.toLong() > 0) says("no file at /r/app.apk") else part(req)
        }.open()
        advanceUntilIdle()
        d.download()
        advanceUntilIdle()
        assertEquals("no file at /r/app.apk", assertIs<AppFileUi.Failed>(d.ui.value).message)
        assertTrue(packages.files.isEmpty())
        gone = false
        d.retry()
        advanceUntilIdle()
        assertIs<AppFileUi.Found>(d.ui.value)
    }

    @Test
    fun aLostConnectionIsTriedAgainByItself() = runTest {
        var lost = 2
        val d = downloads { req ->
            if (req.url.parameters["offset"]!!.toLong() == AppDownload.PART && lost-- > 0) awaitCancellation() else part(req)
        }.open()
        advanceUntilIdle()
        d.download()
        advanceUntilIdle()
        assertContentEquals(apk, packages.files[assertIs<AppFileUi.Downloaded>(d.ui.value).file.name])
    }

    @Test
    fun aDamagedFileIsDownloadedAgainWithOneTap() = runTest {
        packages.says = null
        val d = downloads { part(it) }.open()
        advanceUntilIdle()
        d.download()
        advanceUntilIdle()
        assertEquals(ApkVerdict.Damaged, assertIs<AppFileUi.Downloaded>(d.ui.value).verdict)
        packages.says = NEXT
        d.again()
        advanceUntilIdle()
        assertEquals(ApkVerdict.Update(NEXT), assertIs<AppFileUi.Downloaded>(d.ui.value).verdict)
        assertEquals(1, packages.files.size)
    }

    @Test
    fun aFileThatChangesMeanwhileIsNotPutTogetherFromTwo() = runTest {
        val d = downloads { req ->
            if (req.url.parameters["offset"] == "0") part(req) else part(req, apk + 1)
        }.open()
        advanceUntilIdle()
        d.download()
        advanceUntilIdle()
        assertEquals("The file changed while it was downloading", assertIs<AppFileUi.Failed>(d.ui.value).message)
        assertTrue(packages.files.isEmpty())
    }

    @Test
    fun aFullPhoneSaysSoAndKeepsNothing() = runTest {
        val d = downloads { part(it) }.open()
        advanceUntilIdle()
        packages.full = true
        d.download()
        advanceUntilIdle()
        assertEquals("No space left on device", assertIs<AppFileUi.Failed>(d.ui.value).message)
        assertTrue(packages.files.isEmpty())
    }

    @Test
    fun oneThatMayNotBeInstalledIsNeverHandedOver() = runTest {
        for (other in listOf(NEXT.copy(signers = setOf("other")), NEXT.copy(id = "com.example.notes"), MINE.copy(code = 1), null)) {
            packages.says = other
            val d = downloads { part(it) }.open()
            advanceUntilIdle()
            d.download()
            advanceUntilIdle()
            assertIs<AppFileUi.Downloaded>(d.ui.value)
            assertNull(d.readyToInstall(), "$other")
        }
        // Nor one that became another since it was checked.
        packages.says = NEXT
        val d = downloads { part(it) }.open()
        advanceUntilIdle()
        d.download()
        advanceUntilIdle()
        packages.says = NEXT.copy(signers = setOf("other"))
        assertNull(d.readyToInstall())
        assertIs<ApkVerdict.OtherKey>(assertIs<AppFileUi.Downloaded>(d.ui.value).verdict)
    }

    @Test
    fun aDownloadGoesOnWhenItsScreenIsLeftAndTheInstallerWaitsForIt() = runTest {
        val all = downloads { part(it) }
        val d = all.open()
        advanceUntilIdle()
        d.download()
        all.leave(d)
        advanceUntilIdle()
        assertIs<AppFileUi.Downloaded>(d.ui.value)
        assertEquals(d, all.open(), "the same one when the link is opened again")
        assertFalse(d.takeInstall(), "no installer over another screen, nor later by itself")
        // Left once it is there: gone, so the link opens what the machine has by then.
        all.leave(d)
        advanceUntilIdle()
        assertTrue(packages.files.isEmpty())
        assertTrue(d !== all.open())
    }

    @Test
    fun cancelForgetsWhatCame() = runTest {
        val d = downloads { req -> if (req.url.parameters["offset"]!!.toLong() > 0) awaitCancellation() else part(req) }.open()
        advanceUntilIdle()
        d.download()
        advanceTimeBy(1_000)
        assertEquals(AppFileUi.Downloading(AppDownload.PART, apk.size.toLong()), d.ui.value)
        d.cancel()
        advanceUntilIdle()
        assertTrue(packages.files.isEmpty())
        assertEquals(AppFileUi.Found(apk.size.toLong()), d.ui.value)
        assertFalse(d.takeInstall())
    }

    @Test
    fun aDownloadIsThereAgainAfterAndroidStoppedTheApp() = runTest {
        packages.files["9.apk"] = apk
        packages.files["old.apk"] = apk
        val d = downloads { part(it) }.open(kept = "9.apk")
        advanceUntilIdle()
        assertEquals("9.apk", assertIs<AppFileUi.Downloaded>(d.ui.value).file.name)
        assertEquals(emptyList(), asked, "not fetched twice")
        assertEquals(setOf("9.apk"), packages.files.keys, "what else was left behind is gone")
        assertNotNull(d.readyToInstall())
        // The folder was cleared meanwhile: from the start.
        packages.files.clear()
        assertNull(d.readyToInstall())
        advanceUntilIdle()
        assertIs<AppFileUi.Found>(d.ui.value)
    }

    @Test
    fun anotherMachinesFileComesFromThereAndTooLargeSaysSo() = runTest {
        val there = headersOf(FleetApi.FILE_MACHINE_HEADER to listOf("mini-2"), FleetApi.FILE_SESSION_HEADER to listOf("s2"), FleetApi.FILE_SIZE_HEADER to listOf("3"))
        val all = downloads { req ->
            when {
                req.url.parameters["path"] == "/r/huge.apk" -> says("/r/huge.apk is 312 MiB; the limit is 200 MiB")
                "mini-1" in req.url.encodedPath -> respond(ByteArray(0), HttpStatusCode.OK, there)
                else -> part(req, byteArrayOf(1, 2, 3)).also { assertEquals("s2", req.url.parameters["session"]) }
            }
        }
        val d = all.open()
        advanceUntilIdle()
        d.download()
        advanceUntilIdle()
        assertIs<AppFileUi.Downloaded>(d.ui.value)
        assertEquals(listOf("mini-1 0", "mini-2 0"), asked)
        assertEquals("mini-2", d.shownMachine.value)
        val huge = all.open("/r/huge.apk")
        advanceUntilIdle()
        assertEquals(312, assertIs<AppFileUi.TooBig>(huge.ui.value).tooLarge.sizeMb)
    }

    @Test
    fun anOlderAgentThatSendsTheWholeFileAtOnceWorksToo() = runTest {
        val d = downloads { respond(byteArrayOf(1, 2, 3), HttpStatusCode.OK) }.open()
        advanceUntilIdle()
        assertEquals(AppFileUi.Found(3), d.ui.value)
        d.download()
        advanceUntilIdle()
        assertContentEquals(byteArrayOf(1, 2, 3), packages.files[assertIs<AppFileUi.Downloaded>(d.ui.value).file.name])
        assertEquals(1, asked.size)
    }
}
