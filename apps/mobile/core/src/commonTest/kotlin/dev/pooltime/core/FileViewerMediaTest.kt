package dev.pooltime.core

import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.advanceTimeBy
import dev.pooltime.core.media.MediaCache
import dev.pooltime.core.media.MediaFiles
import dev.pooltime.core.media.TooLarge
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SettingsRepository
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.store.Preferences
import dev.pooltime.core.transcript.FileKind
import dev.pooltime.core.transcript.fileKind
import dev.pooltime.core.transcript.mediaExt
import dev.pooltime.core.transcript.mimeOf
import dev.pooltime.core.transcript.pageUsesScripts
import dev.pooltime.core.transcript.sniffKind
import dev.pooltime.core.vm.FileUi
import dev.pooltime.core.vm.FileViewerViewModel
import io.ktor.client.engine.mock.respond
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** A media folder in memory. */
private class FakeMediaFiles(stale: List<String> = emptyList()) : MediaFiles {
    val files = LinkedHashMap<String, Int>().apply { stale.forEach { put(it, 1) } }
    var cleared = 0

    override fun write(name: String, bytes: ByteArray): String {
        files[name] = bytes.size
        return "/cache/media/$name"
    }

    override fun delete(name: String) {
        files.remove(name)
    }

    override fun clear() {
        cleared++
        files.clear()
    }
}

class FileViewerMediaTest {
    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "view")

    @AfterTest
    fun tearDown() = Dispatchers.resetMain()

    @Test
    fun videoAudioAndAnimatedImagesRouteToTheirViewers() {
        for (p in listOf("/a/demo.mp4", "/a/clip.MOV", "/a/x.webm", "/a/x.m4v", "/a/x.mkv")) assertEquals(FileKind.Video, fileKind(p), p)
        for (p in listOf("/a/a.mp3", "/a/a.m4a", "/a/a.wav", "/a/a.ogg", "/a/a.flac", "/a/a.aac", "/a/a.opus")) assertEquals(FileKind.Audio, fileKind(p), p)
        for (p in listOf("/a/spin.gif", "/a/anim.webp", "/a/shot.png")) assertEquals(FileKind.Image, fileKind(p), p)
        // Other binaries still show the card with "Open with".
        assertEquals(FileKind.Binary, fileKind("/a/build.zip"))
        assertEquals(FileKind.Binary, fileKind("/a/font.woff2"))
        assertEquals("video/quicktime", mimeOf("/a/clip.mov"))
        assertEquals("audio/mp4", mimeOf("/a/a.m4a"))
        assertEquals("mov", mediaExt("/a/clip.MOV"))
        assertNull(mediaExt("/a/shot.png"))
    }

    @Test
    fun aFileWithoutAnExtensionIsKnownByItsFirstBytes() {
        fun b(vararg parts: Any): ByteArray = parts.flatMap { p ->
            when (p) {
                is String -> p.encodeToByteArray().toList()
                is Int -> listOf(p.toByte())
                else -> error("bad part")
            }
        }.toByteArray()
        assertEquals(FileKind.Image to "gif", sniffKind(b("GIF89a", 1, 0, 1, 0)))
        assertEquals(FileKind.Image to "png", sniffKind(b(0x89, "PNG", 13, 10)))
        assertEquals(FileKind.Image to "webp", sniffKind(b("RIFF", 0, 0, 0, 0, "WEBPVP8X")))
        assertEquals(FileKind.Video to "mp4", sniffKind(b(0, 0, 0, 0x20, "ftypisom")))
        assertEquals(FileKind.Video to "mov", sniffKind(b(0, 0, 0, 0x14, "ftypqt  ")))
        assertEquals(FileKind.Audio to "m4a", sniffKind(b(0, 0, 0, 0x20, "ftypM4A ")))
        assertEquals(FileKind.Video to "webm", sniffKind(b(0x1A, 0x45, 0xDF, 0xA3)))
        assertEquals(FileKind.Audio to "wav", sniffKind(b("RIFF", 0, 0, 0, 0, "WAVEfmt ")))
        assertEquals(FileKind.Audio to "mp3", sniffKind(b("ID3", 4, 0)))
        assertEquals(FileKind.Audio to "ogg", sniffKind(b("OggS", 0)))
        assertEquals(FileKind.Pdf to "pdf", sniffKind(b("%PDF-1.7")))
        assertNull(sniffKind(b(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11)))
        assertNull(sniffKind(ByteArray(0)))
    }

    @Test
    fun theAgentsSizeRefusalBecomesAClearMessage() {
        val t = TooLarge.parse("/Users/me/Movies/demo.mov is 31 MiB; the limit is 25 MiB")
        assertEquals(TooLarge(31, 25), t)
        assertEquals("Too large to open on the phone (31 MB, limit 25 MB)", t!!.message)
        // The agent rounds down: a file just over the cap says 25 MiB.
        assertEquals("Too large to open on the phone (over 25 MB, limit 25 MB)", TooLarge(25, 25).message)
        assertNull(TooLarge.parse("no file at /a/b.mp4"))
        assertNull(TooLarge.parse(null))
    }

    @Test
    fun copiesLiveWhileTheirPlayerDoesAndStayUnderTheBound() = runTest {
        val files = FakeMediaFiles(stale = listOf("m0.mp4", "m7.mov"))
        val cache = MediaCache(files, maxBytes = 100)
        // What a killed app left behind goes when the cache is made.
        assertEquals(1, files.cleared)
        assertTrue(files.files.isEmpty())

        val a = cache.acquire("mp4", ByteArray(40))
        val b = cache.acquire("m4a", ByteArray(40))
        assertEquals("/cache/media/${a.name}", a.path)
        assertTrue(a.name.endsWith(".mp4") && b.name.endsWith(".m4a"))
        assertTrue(a.name != b.name)

        // Both play: a third copy goes over the bound rather than deleting a file under a player.
        val c = cache.acquire("mp4", ByteArray(40))
        assertEquals(setOf(a.name, b.name, c.name), files.files.keys)

        // A player goes: its copy is deleted.
        cache.release(b)
        assertEquals(setOf(a.name, c.name), files.files.keys)
        assertEquals(listOf(a.name, c.name), cache.names())
    }

    @Test
    fun scriptsAreFoundInElementsHandlersAndLinks() {
        assertTrue(pageUsesScripts("<html><body><div id=app></div><SCRIPT>render()</SCRIPT></body></html>"))
        assertTrue(pageUsesScripts("<button class=\"go\" onclick=\"go()\">Go</button>"))
        assertTrue(pageUsesScripts("<body\n  onload = 'init()'>"))
        assertTrue(pageUsesScripts("<a href=\"javascript:void(0)\">x</a>"))
        assertFalse(pageUsesScripts("<html><style>.a{color:red}</style><svg><path d='M0 0'/></svg><p>Click onclick= to start</p></html>"))
        assertFalse(pageUsesScripts("<div data-online=\"yes\" class=\"bonus\">text</div>"))
    }

    @Test
    fun alwaysRunningScriptsIsRememberedPerMachine() {
        val prefs = Preferences(MemoryStore())
        val s = SettingsRepository(prefs)
        assertFalse(s.scriptsAlways("build-box"))
        s.setScriptsAlways("build-box", true)
        s.setScriptsAlways("laptop", true)
        // A new repository (the app restarted) reads the same choice.
        val again = SettingsRepository(prefs)
        assertTrue(again.scriptsAlways("build-box"))
        assertEquals(setOf("build-box", "laptop"), again.settings.value.scriptMachines)
        again.setScriptsAlways("build-box", false)
        assertFalse(SettingsRepository(prefs).scriptsAlways("build-box"))
        again.clearScriptMachines()
        assertTrue(SettingsRepository(prefs).settings.value.scriptMachines.isEmpty())
    }

    /** The viewer's state once the file is in (it decodes off the main thread, in real time). */
    private suspend fun FileViewerViewModel.settled(): FileUi = ui.first { it !is FileUi.Loading }

    private fun viewer(
        path: String,
        settings: SettingsRepository? = null,
        media: MediaCache? = null,
        scheduler: kotlinx.coroutines.test.TestCoroutineScheduler,
        respond: suspend io.ktor.client.engine.mock.MockRequestHandleScope.(io.ktor.client.request.HttpRequestData) -> io.ktor.client.request.HttpResponseData,
    ): FileViewerViewModel {
        val engine = testEngine(scheduler, respond)
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }
        return FileViewerViewModel("build-box", path, conn, "", media, settings)
    }

    @Test
    fun aFileThatNeverComesEndsInAnErrorWithRetry() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        var asked = 0
        val engine = testEngine(testScheduler) { _ ->
            asked++
            kotlinx.coroutines.awaitCancellation()
        }
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }
        val vm = FileViewerViewModel("laptop", "/Users/me/Documents/a.png", conn, "s1", loadTimeout = 90.seconds)
        runCurrent()
        assertEquals(FileUi.Loading, vm.ui.value)
        advanceTimeBy(91.seconds)
        runCurrent()
        val failed = assertIs<FileUi.Failed>(vm.ui.value, "not Loading for ever")
        assertTrue(failed.message.contains("laptop"), failed.message)
        // Try again asks again.
        vm.load()
        runCurrent()
        assertEquals(2, asked)
        assertEquals(FileUi.Loading, vm.ui.value)
    }

    @Test
    fun aFileOverTheCapShowsItsSizeNotAnError() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val vm = viewer("/Users/me/Movies/demo.mov", scheduler = testScheduler) {
            respond(
                """{"error":"/Users/me/Movies/demo.mov is 31 MiB; the limit is 25 MiB"}""",
                HttpStatusCode.NotFound,
                headersOf(HttpHeaders.ContentType, "application/json"),
            )
        }
        assertEquals(FileUi.TooBig(TooLarge(31, 25)), vm.settled())
    }

    @Test
    fun aFileTheAgentFoundElsewhereShowsAndLinksFromWhereItIs() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val asked = mutableListOf<String?>()
        val vm = viewer("/Users/me/wt/compare.html", scheduler = testScheduler) { req ->
            asked += req.url.parameters["path"]
            if (asked.size == 1) {
                respond("<p>hi</p>", HttpStatusCode.OK, headersOf(FleetApi.FILE_PATH_HEADER, "%2FUsers%2Fme%2Fout%2Fmy%20cmp%2Fcompare.html"))
            } else {
                respond("x", HttpStatusCode.OK)
            }
        }
        assertEquals("/Users/me/wt/compare.html", vm.shownPath.value)
        val u = assertIs<FileUi.Loaded>(vm.settled())
        assertEquals(FileKind.Html, u.kind)
        assertEquals("/Users/me/out/my cmp/compare.html", vm.shownPath.value)
        // A relative link goes from where the file really is.
        assertEquals("/Users/me/out/my cmp/other.html", vm.linkTarget("other.html"))
        // Without the header (older servers) the path is the one asked for.
        val plain = viewer("/Users/me/wt/notes.md", scheduler = testScheduler) { respond("# hi", HttpStatusCode.OK) }
        assertIs<FileUi.Loaded>(plain.settled())
        assertEquals("/Users/me/wt/notes.md", plain.shownPath.value)
    }

    @Test
    fun aFileFromAnotherMachineSaysWhichAndItsPageLoadsFromThere() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val asked = mutableListOf<String>()
        val vm = viewer("/Users/me/wt/compare.html", scheduler = testScheduler) { req ->
            asked += "${req.url.encodedPath.substringAfterLast('/')} ${req.url.parameters["path"]} ${req.url.parameters["session"].orEmpty()}".trim()
            val elsewhere = headersOf(FleetApi.FILE_MACHINE_HEADER to listOf("mini%202"), FleetApi.FILE_SESSION_HEADER to listOf("s-asks"))
            when {
                asked.size == 1 -> respond("<img src=\"a.png\"><img src=\"b.png\">", HttpStatusCode.OK, elsewhere)
                // This one is on neither: a third machine's file is not the page's.
                req.url.parameters["path"].orEmpty().endsWith("b.png") -> respond(byteArrayOf(1), HttpStatusCode.OK, headersOf(FleetApi.FILE_MACHINE_HEADER, "mini-3"))
                else -> respond(byteArrayOf(1), HttpStatusCode.OK)
            }
        }
        assertEquals(vm.machine, vm.shownMachine.value)
        val u = assertIs<FileUi.Loaded>(vm.settled())
        assertEquals("mini 2", vm.shownMachine.value)
        assertEquals(setOf("mini%202 /Users/me/wt/a.png s-asks", "mini%202 /Users/me/wt/b.png s-asks"), asked.drop(1).toSet())
        assertEquals(1, u.missing)
    }

    @Test
    fun aFileThatIsNowhereIsToldApartFromOneThatDidNotCome() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        suspend fun failure(error: String) = assertIs<FileUi.Failed>(
            viewer("/a/b.png", scheduler = testScheduler) {
                respond("""{"error":"$error"}""", HttpStatusCode.NotFound, headersOf(HttpHeaders.ContentType, "application/json"))
            }.settled(),
        )
        val gone = failure("no file on mini-1 or mini-2 at /a/b.png")
        assertTrue(gone.missing)
        assertEquals("no file on mini-1 or mini-2 at /a/b.png", gone.message)
        assertFalse(failure("machine mini-1 is offline").missing)
    }

    @Test
    fun aVideoPlaysFromACopyThatGoesWithItsPlayer() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val files = FakeMediaFiles()
        val vm = viewer("/tmp/rec", media = MediaCache(files), scheduler = testScheduler) {
            respond(byteArrayOf(0, 0, 0, 0x20) + "ftypisom".encodeToByteArray() + ByteArray(64), HttpStatusCode.OK)
        }
        val u = assertIs<FileUi.Loaded>(vm.settled())
        assertEquals(FileKind.Video, u.kind)
        val copy = vm.acquireMedia()!!
        assertTrue(copy.path.endsWith(".mp4"))
        assertEquals(setOf(copy.name), files.files.keys)
        vm.releaseMedia(copy)
        // Released off the main thread.
        kotlinx.coroutines.withContext(Dispatchers.Default) { kotlinx.coroutines.delay(50) }
        assertTrue(files.files.isEmpty())
    }

    @Test
    fun aMachineWhosePagesAlwaysRunScriptsOpensThemRunning() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val settings = SettingsRepository(Preferences(MemoryStore()))
        val page: suspend io.ktor.client.engine.mock.MockRequestHandleScope.(io.ktor.client.request.HttpRequestData) -> io.ktor.client.request.HttpResponseData = {
            respond("<div id=app></div><script>document.getElementById('app').textContent='hi'</script>", HttpStatusCode.OK)
        }
        val off = viewer("/tmp/mock.html", settings, scheduler = testScheduler, respond = page)
        assertTrue(assertIs<FileUi.Loaded>(off.settled()).usesScripts)
        assertFalse(off.scripts.value)

        off.alwaysRunScripts()
        assertTrue(off.scripts.value)
        assertIs<FileUi.Loaded>(off.settled())
        assertTrue(settings.scriptsAlways("build-box"))

        val next = viewer("/tmp/other.html", settings, scheduler = testScheduler, respond = page)
        assertTrue(next.scripts.value)
        assertIs<FileUi.Loaded>(next.settled())
        // Switched off for one page; the machine's choice stays.
        next.setScripts(false)
        assertFalse(next.scripts.value)
        assertTrue(settings.scriptsAlways("build-box"))
        // Nothing left running on the main dispatcher after the test.
        assertIs<FileUi.Loaded>(next.settled())
    }
}
