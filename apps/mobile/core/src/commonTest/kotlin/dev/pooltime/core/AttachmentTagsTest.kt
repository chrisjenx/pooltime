package dev.pooltime.core

import dev.pooltime.core.drafts.AttachmentState
import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftFile
import dev.pooltime.core.drafts.DraftImage
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.drafts.Guarded
import dev.pooltime.core.drafts.UPLOAD_INTERRUPTED
import dev.pooltime.core.drafts.attachmentsOf
import dev.pooltime.core.drafts.expandTokens
import dev.pooltime.core.drafts.fileToken
import dev.pooltime.core.drafts.guardEdit
import dev.pooltime.core.drafts.insertInline
import dev.pooltime.core.drafts.sendBlockedBy
import dev.pooltime.core.drafts.tokenName
import dev.pooltime.core.drafts.tokensIn
import dev.pooltime.core.drafts.withUpload
import dev.pooltime.core.drafts.withUploadDone
import dev.pooltime.core.drafts.withUploadFailed
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.PastedImage
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.upload.UploadPhase
import dev.pooltime.core.upload.UploadUi
import dev.pooltime.core.vm.SessionDetailViewModel
import io.ktor.client.engine.mock.respond
import io.ktor.client.engine.mock.toByteArray
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Attachments as one tag each in the reply's text: put in at the cursor, numbered, kept whole, expanded on send. */
class AttachmentTagsTest {
    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")

    @AfterTest
    fun tearDown() = Dispatchers.resetMain()

    @Test
    fun aTagGoesInLineAtTheCursor() {
        // Mid-word text gets a space each side; white space already there is used.
        assertEquals("see [Image #1] this", insertInline("see this", 4, 4, "[Image #1]").text)
        assertEquals("see [Image #1] this", insertInline("see this", 3, 3, "[Image #1]").text)
        // At the end, a space after it so typing carries on; the cursor is after that space.
        val end = insertInline("look", -1, -1, "[Image #1]")
        assertEquals("look [Image #1] ", end.text)
        assertEquals(end.text.length, end.cursor)
        // A selection is replaced; an empty text is just the tag.
        assertEquals("use [Image #1] one", insertInline("use THIS one", 4, 8, "[Image #1]").text)
        assertEquals("[Image #1] ", insertInline("", 0, 0, "[Image #1]").text)
    }

    @Test
    fun uploadsAndImagesAreNumberedTogetherPerDraft() {
        val d0 = Draft("a", images = listOf(DraftImage(1, "png", "AA")))
        val (d1, id1) = d0.withUpload("notes.pdf", "application/pdf", 10)
        assertEquals(2, id1)
        val (d2, id2) = d1.withUpload("shot.png", "image/png", 10)
        assertEquals(3, id2)
        assertEquals("a [File #2: notes.pdf] [Image #3] ", d2.text)
        assertTrue(d2.files.last().image)
        // A name that would break the tag is tidied, and a long one shortened (its extension kept).
        assertEquals("[File #4: a b.txt]", fileToken(4, "a]b.txt", image = false))
        assertEquals(32, tokenName("x".repeat(60) + ".mp4").length)
        assertTrue(tokenName("x".repeat(60) + ".mp4").endsWith("….mp4"))
    }

    private val tags = mapOf(1 to "[Image #1]", 2 to "[File #2: notes.pdf]")
    private val text = "see [Image #1] and [File #2: notes.pdf] ok"

    @Test
    fun oneBackspaceTakesAWholeTag() {
        val end = text.indexOf("[Image #1]") + "[Image #1]".length
        // The field took away the "]" only: the whole tag goes.
        val g = guardEdit(text, end, end, text.removeRange(end - 1, end), end - 1, end - 1, tags)
        assertEquals(Guarded("see  and [File #2: notes.pdf] ok", 4, 4), g)
        assertTrue(tokensIn(g.text, tags).map { it.id } == listOf(2))
        // A keyboard that rewrites the word before the cursor ("#1]" to "#1") is the same.
        val fileEnd = text.indexOf(" ok")
        val g2 = guardEdit(text, fileEnd, fileEnd, text.removeRange(fileEnd - 1, fileEnd), fileEnd - 1, fileEnd - 1, tags)
        assertEquals("see [Image #1] and  ok", g2.text)
        // Edits that leave the tags alone pass through.
        val typed = guardEdit(text, 3, 3, "seex [Image #1] and [File #2: notes.pdf] ok", 4, 4, tags)
        assertEquals(Guarded("seex [Image #1] and [File #2: notes.pdf] ok", 4, 4), typed)
        // Deleting a selection that covers a whole tag is fine too.
        val whole = text.removeRange(4, 14)
        assertEquals(whole, guardEdit(text, 4, 14, whole, 4, 4, tags).text)
    }

    @Test
    fun theCursorNeverRestsInsideATagAndATapIsSeen() {
        val start = text.indexOf("[Image #1]")
        val end = start + "[Image #1]".length
        // A tap (a jump) into the tag: the cursor goes after it, and the tag is reported tapped.
        assertEquals(Guarded(text, end, end, tapped = 1), guardEdit(text, 0, 0, text, start + 4, start + 4, tags))
        // One step in from either edge (arrow keys) skips across, no tap.
        assertEquals(Guarded(text, end, end), guardEdit(text, start, start, text, start + 1, start + 1, tags))
        assertEquals(Guarded(text, start, start), guardEdit(text, end, end, text, end - 1, end - 1, tags))
        // A selection ending inside a tag takes the whole tag.
        assertEquals(Guarded(text, 0, end), guardEdit(text, 0, 0, text, 0, start + 3, tags))
        // Typing inside a tag (as a keyboard might) goes after it.
        val inside = text.substring(0, start + 3) + "x" + text.substring(start + 3)
        val g = guardEdit(text, start + 3, start + 3, inside, start + 4, start + 4, tags)
        assertEquals(text.substring(0, end) + "x" + text.substring(end), g.text)
        assertEquals(end + 1, g.selStart)
    }

    @Test
    fun onSendAnUploadedFilesTagNamesItsPath() {
        val files = listOf(
            DraftFile(2, "notes.pdf", "application/pdf", 1_200_000, path = ".pooltime-uploads/notes.pdf"),
            DraftFile(3, "shot.png", "image/png", 10, image = true, path = ".pooltime-uploads/shot.png"),
        )
        assertEquals(
            "see [Image #1] and [File #2: .pooltime-uploads/notes.pdf (application/pdf, 1.2 MB)] and [Image #3: .pooltime-uploads/shot.png]",
            expandTokens("see [Image #1] and [File #2: notes.pdf] and [Image #3]", files),
        )
        // Text that only looks like a tag stays as typed.
        assertEquals("[File #9: x]", expandTokens("[File #9: x]", files))
    }

    @Test
    fun sendWaitsForUploadsAndAFailureBlocksIt() {
        val f = DraftFile(1, "clip.mp4", "video/mp4", 10)
        val going = attachmentsOf(emptyList(), listOf(f), mapOf(1 to UploadUi("clip.mp4", UploadPhase.Uploading, 0.4f)))
        assertEquals(AttachmentState.Uploading, going.single().state)
        assertTrue(sendBlockedBy(going)!!.contains("Waiting"))
        val failed = attachmentsOf(emptyList(), listOf(f.copy(error = "full")), emptyMap())
        assertEquals(AttachmentState.Failed, failed.single().state)
        assertTrue(sendBlockedBy(failed)!!.contains("failed"))
        val done = attachmentsOf(listOf(PastedImage(2, "png", "AA")), listOf(f.copy(path = "p")), emptyMap())
        assertEquals(listOf(AttachmentState.Ready, AttachmentState.Ready), done.map { it.state })
        assertNull(sendBlockedBy(done))
    }

    @Test
    fun aDraftKeepsItsUploadsTagsAcrossARestart() = runTest {
        val driver = testDriver()
        val store = DraftStore(driver, backgroundScope)
        val (d, id) = Draft("look", selStart = 4, selEnd = 4).withUpload("notes.pdf", "application/pdf", 5)
        val (d2, id2) = d.withUpload("clip.mp4", "video/mp4", 7)
        store.update(DraftKeys.session("s1"), d2.withUploadDone(id, ".pooltime-uploads/notes.pdf", 5).withUploadFailed(id2, "full"))
        store.flush()
        val back = DraftStore(driver, backgroundScope).load(DraftKeys.session("s1"))
        assertEquals("look [File #1: notes.pdf] [File #2: clip.mp4] ", back.text)
        assertEquals(listOf(".pooltime-uploads/notes.pdf", null), back.files.map { it.path })
        assertEquals(listOf(null, "full"), back.files.map { it.error })
    }

    private fun TestScope.vm(
        drafts: DraftStore,
        replies: MutableList<String> = mutableListOf(),
        replyDelay: Long = 0,
        uploads: dev.pooltime.core.upload.Uploads? = null,
    ): SessionDetailViewModel {
        val engine = testEngine(testScheduler) { req ->
            if (req.url.encodedPath.endsWith("/reply")) {
                replies += req.body.toByteArray().decodeToString()
                if (replyDelay > 0) kotlinx.coroutines.delay(replyDelay)
            }
            respond("""{"machine":"mini-1","result":{"ok":true}}""", HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "application/json"))
        }
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }
        val repo = SessionsRepository(conn, backgroundScope)
        return SessionDetailViewModel("s1", repo, conn, drafts, compute = StandardTestDispatcher(testScheduler), outbox = liveOutbox(repo, backgroundScope), uploads = uploads)
    }

    @Test
    fun typingOrPastingABracketJustBeforeATagLeavesTheTagAlone() {
        val t = "see [Image #1] ok"
        // "[" typed with the cursor just before the tag: the common start runs into the tag, but the
        // edit began at the cursor.
        val typed = guardEdit(t, 4, 4, "see [[Image #1] ok", 5, 5, tags)
        assertEquals(Guarded("see [[Image #1] ok", 5, 5), typed)
        val pasted = guardEdit(t, 4, 4, "see [note] [Image #1] ok", 11, 11, tags)
        assertEquals(Guarded("see [note] [Image #1] ok", 11, 11), pasted)
        assertEquals(listOf(1), tokensIn(pasted.text, tags).map { it.id })
    }

    @Test
    fun aJumpIntoATagIsATapOnlyFromAPointer() {
        val start = text.indexOf("[Image #1]")
        val end = start + "[Image #1]".length
        // Ctrl+arrow or a screen reader: past the tag the way it moved, no tap.
        assertEquals(Guarded(text, end, end), guardEdit(text, 0, 0, text, start + 4, start + 4, tags, pointer = false))
        assertEquals(Guarded(text, start, start), guardEdit(text, text.length, text.length, text, start + 4, start + 4, tags, pointer = false))
    }

    @Test
    fun onlyATagsFirstCopyIsLiveAndNamesAreTidied() {
        assertEquals(listOf(dev.pooltime.core.drafts.Token(1, 0, 10)), tokensIn("[Image #1] [Image #1]", tags))
        // Bidi controls go; a cut never splits a surrogate pair.
        assertEquals("evil.txt", tokenName("evil\u202E.txt"))
        val emoji = "a".repeat(26) + "\uD83D\uDE00" + "b".repeat(10) + ".mp4"
        val short = tokenName(emoji)
        assertTrue(short.none { it.isSurrogate() } || short.contains("\uD83D\uDE00"), short)
    }

    @Test
    fun aCutTagPastedBackWorksAgainAndExpiresOtherwise() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val vm = vm(DraftStore(testDriver(), backgroundScope))
        vm.onComposer("look ", 5)
        vm.addImage("png", "AAAA")
        runCurrent()
        val withTag = vm.ui.value.reply
        // Cut: the tag leaves the text, the image is set aside.
        vm.onComposer("look ", 5)
        runCurrent()
        assertTrue(vm.ui.value.images.isEmpty())
        // A new attachment meanwhile is numbered past it.
        vm.addImage("png", "BBBB")
        runCurrent()
        assertEquals(listOf(2), vm.ui.value.images.map { it.id })
        // Pasted back: it is an attachment again.
        vm.onComposer(vm.ui.value.reply + withTag.removePrefix("look "), 0)
        runCurrent()
        assertEquals(listOf(1, 2), vm.ui.value.images.map { it.id })
        // Cut again and left past the grace: pasting the tag back is plain text.
        vm.onComposer("look ", 5)
        testScheduler.advanceTimeBy(dev.pooltime.core.vm.REMOVED_GRACE_MS + 1)
        runCurrent()
        vm.onComposer("look [Image #1] ", 16)
        runCurrent()
        assertTrue(vm.ui.value.images.isEmpty())
    }

    /** A tap on a suggestion still shown after the send put it into an empty text, which crashed the app. */
    @Test
    fun suggestionsGoWithTheTextTheyWereFor() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val vm = vm(DraftStore(testDriver(), backgroundScope))
        vm.onComposer("/compact", 8)
        runCurrent()
        val offered = vm.ui.value.suggestions
        assertTrue(offered.isNotEmpty())
        vm.sendReply()
        runCurrent()
        assertEquals("", vm.ui.value.reply)
        assertTrue(vm.ui.value.suggestions.isEmpty())
        assertNull(vm.pick(offered[0]))
        // Nor after an edit that isn't typing: a chip, an image.
        vm.onComposer("/com", 4)
        vm.useChoice("Yes")
        runCurrent()
        assertTrue(vm.ui.value.suggestions.isEmpty())
        assertNull(vm.pick(offered[0]))
    }

    @Test
    fun whatIsAddedWhileAReplyGoesStaysAfterIt() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val drafts = DraftStore(testDriver(), backgroundScope)
        val replies = mutableListOf<String>()
        val vm = vm(drafts, replies, replyDelay = 1_000)
        vm.onComposer("hello", 5)
        vm.sendReply()
        runCurrent()
        // While the reply is on its way: an attachment and more text.
        vm.addImage("png", "AAAA")
        runCurrent()
        vm.onComposer(vm.ui.value.reply + "more", vm.ui.value.reply.length + 4)
        advanceUntilIdle()
        assertEquals("hello", Json.parseToJsonElement(replies.single()).jsonObject["text"]!!.jsonPrimitive.content)
        assertEquals("[Image #1] more", vm.ui.value.reply)
        assertEquals(listOf(1), vm.ui.value.images.map { it.id })
        drafts.flush()
        assertEquals("[Image #1] more", drafts.load(DraftKeys.session("s1")).text)
    }

    @Test
    fun aShareIntoTheOpenSessionGoesInItsComposer() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val drafts = DraftStore(testDriver(), backgroundScope)
        val d = StandardTestDispatcher(testScheduler)
        val uploads = dev.pooltime.core.upload.Uploads(backgroundScope, { null }, drafts, d, d, liveProgress = false)
        val vm = vm(drafts, uploads = uploads)
        vm.onComposer("typing ", 7)
        vm.addImage("png", "AAAA")
        uploads.of("s1").share(Shared("a link", listOf(dev.pooltime.core.sharedJpeg("BBBB", 1))))
        runCurrent()
        // Not lost to the screen's next save, and numbered on from what the screen has.
        assertTrue(vm.ui.value.reply.startsWith("typing [Image #1]"), vm.ui.value.reply)
        assertTrue(vm.ui.value.reply.contains("a link") && vm.ui.value.reply.contains("[Image #2]"), vm.ui.value.reply)
        assertEquals(listOf(1, 2), vm.ui.value.images.map { it.id })
        vm.onComposer(vm.ui.value.reply + "!", vm.ui.value.reply.length + 1)
        drafts.flush()
        assertEquals(listOf(1, 2), drafts.load(DraftKeys.session("s1")).images.map { it.id })
    }

    @Test
    fun aRestoredDraftsTagsStillWorkAndAnInterruptedUploadSaysSo() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val drafts = DraftStore(testDriver(), backgroundScope)
        // Saved before the app was killed: one upload done, one still going.
        drafts.update(
            DraftKeys.session("s1"),
            Draft(
                "see [File #1: notes.pdf] and [File #2: clip.mp4] ",
                files = listOf(DraftFile(1, "notes.pdf", "application/pdf", 5, path = ".pooltime-uploads/notes.pdf"), DraftFile(2, "clip.mp4", "video/mp4", 7)),
            ),
        )
        drafts.flush()
        val replies = mutableListOf<String>()
        val vm = vm(drafts, replies)
        runCurrent()
        val a = vm.ui.value.attachments
        assertEquals(listOf(AttachmentState.Ready, AttachmentState.Failed), a.map { it.state })
        assertEquals(UPLOAD_INTERRUPTED, a[1].error)
        assertTrue(vm.ui.value.sendBlocked != null)
        vm.sendReply()
        advanceUntilIdle()
        assertEquals(emptyList(), replies)
        // Removing the failed one (its tag goes too) lets the reply go, with the other's path.
        vm.removeAttachment(2)
        runCurrent()
        assertEquals("see [File #1: notes.pdf] and ", vm.ui.value.reply)
        assertNull(vm.ui.value.sendBlocked)
        vm.sendReply()
        advanceUntilIdle()
        val sent = Json.parseToJsonElement(replies.single()).jsonObject["text"]!!.jsonPrimitive.content
        assertEquals("see [File #1: .pooltime-uploads/notes.pdf (application/pdf, 5 bytes)] and", sent)
        assertEquals(Draft(), drafts.load(DraftKeys.session("s1")))
    }

    @Test
    fun anImageTagGoesAtTheCursorAndDeletingTheTagDropsTheImage() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val drafts = DraftStore(testDriver(), backgroundScope)
        val vm = vm(drafts)
        vm.onComposer("look here please", 9)
        vm.addImage("png", "AAAA")
        vm.addImage("jpg", "BBBB")
        runCurrent()
        assertEquals("look here [Image #1] [Image #2] please", vm.ui.value.reply)
        assertEquals(listOf(1, 2), vm.ui.value.attachments.map { it.id })
        // The field took the first tag away (one backspace, kept whole by the composer): its image goes.
        vm.onComposer("look here  [Image #2] please", 10)
        runCurrent()
        assertEquals(listOf(2), vm.ui.value.images.map { it.id })
        // The next one is numbered on from what is left.
        vm.addImage("png", "CCCC")
        runCurrent()
        assertEquals(listOf(2, 3), vm.ui.value.images.map { it.id })
        // And it all comes back from the draft.
        vm.saveNow()
        val back = drafts.load(DraftKeys.session("s1"))
        assertEquals(vm.ui.value.reply, back.text)
        assertEquals(listOf(2, 3), back.images.map { it.id })
    }
}
