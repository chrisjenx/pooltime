package dev.pooltime.ui.screens

import androidx.compose.material3.HorizontalDivider
import androidx.compose.ui.semantics.Role
import dev.pooltime.core.lists.TurnBox
import dev.pooltime.core.lists.Turn
import dev.pooltime.core.util.clockTime
import dev.pooltime.ui.components.roomy
import androidx.compose.material3.SnackbarDuration
import androidx.compose.material3.SnackbarResult
import dev.pooltime.core.board.FileAt
import dev.pooltime.core.board.questionFile
import dev.pooltime.core.outbox.Why
import dev.pooltime.core.outbox.Delivery
import dev.pooltime.core.outbox.stuck
import dev.pooltime.core.outbox.HeldBy
import dev.pooltime.core.transcript.Item
import dev.pooltime.ui.screens.transcript.KeptActions
import dev.pooltime.ui.screens.transcript.KeptBubble
import dev.pooltime.ui.screens.transcript.KeptMessages
import dev.pooltime.ui.screens.transcript.LocalKeptActions
import dev.pooltime.ui.screens.transcript.BackgroundBar
import dev.pooltime.ui.screens.transcript.BackgroundSheetContent
import dev.pooltime.core.util.webLink
import androidx.compose.foundation.clickable
import androidx.compose.ui.draw.clip
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.ui.layout.boundsInWindow
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.unit.Dp
import dev.pooltime.ui.components.floats
import dev.pooltime.ui.components.windowShare
import dev.pooltime.ui.screens.prompt.LocalBarRoom
import dev.pooltime.ui.screens.prompt.PROMPT_LEAST
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowBack
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Send
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.prompt.PromptStep
import dev.pooltime.core.prompt.Prompts
import dev.pooltime.core.prompt.SessionPrompts
import dev.pooltime.core.sessions.nameOrId
import dev.pooltime.core.sessions.age
import dev.pooltime.core.sessions.prsOf
import dev.pooltime.core.sessions.rowAge
import dev.pooltime.core.sessions.startDir
import dev.pooltime.core.sessions.stateLabel
import dev.pooltime.core.sessions.question
import dev.pooltime.core.sessions.withLine
import dev.pooltime.core.sessions.withSpoken
import dev.pooltime.core.sessions.tilde
import dev.pooltime.core.util.nowMs
import dev.pooltime.core.vm.BoardUi
import dev.pooltime.core.vm.BoardViewModel
import dev.pooltime.core.vm.SessionDetailUi
import dev.pooltime.core.vm.SessionDetailViewModel
import dev.pooltime.core.vm.withChoice
import dev.pooltime.ui.components.FILE_LINK
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.platform.rememberImagePicker
import dev.pooltime.ui.platform.rememberFilePicker
import dev.pooltime.ui.screens.board.AnswerArea
import dev.pooltime.ui.screens.board.BoardAgeLine
import dev.pooltime.ui.screens.board.BoardPanes
import dev.pooltime.ui.screens.board.BoardTab
import dev.pooltime.ui.screens.board.BoardTabs
import dev.pooltime.ui.screens.board.NewsBars
import dev.pooltime.ui.screens.board.PicturesOr
import dev.pooltime.ui.screens.board.QuestionPane
import dev.pooltime.ui.screens.board.QuestionScreen
import dev.pooltime.ui.screens.board.QuestionsPane
import dev.pooltime.ui.screens.board.QuestionsSheet
import dev.pooltime.ui.screens.board.rememberAnswerActions
import dev.pooltime.ui.screens.board.rememberForYou
import dev.pooltime.ui.screens.board.rememberNow
import dev.pooltime.ui.screens.prompt.PromptDesk
import dev.pooltime.ui.screens.prompt.PromptPanel
import dev.pooltime.ui.screens.prompt.TakenBar
import androidx.compose.runtime.DisposableEffect
import dev.pooltime.ui.screens.transcript.Composer
import dev.pooltime.ui.screens.transcript.AttachmentDialog
import dev.pooltime.ui.screens.transcript.AskOrReply
import dev.pooltime.ui.screens.transcript.ChoiceChips
import dev.pooltime.ui.screens.transcript.TranscriptList
import androidx.compose.material.icons.filled.Info
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ModalBottomSheet
import dev.pooltime.core.sessions.profileLabelOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import androidx.lifecycle.compose.LifecycleStartEffect
import dev.pooltime.ui.components.CenteredMessage
import dev.pooltime.ui.components.TabletopSplit
import dev.pooltime.ui.components.imeVisible
import dev.pooltime.ui.components.Gap
import dev.pooltime.ui.components.DismissedFlag
import dev.pooltime.ui.components.FleetLinkBanner
import dev.pooltime.ui.components.LinkBanner
import dev.pooltime.ui.components.NeedsYouBar
import dev.pooltime.ui.components.OfflineBanner
import dev.pooltime.core.sessions.offlineMessage
import androidx.compose.ui.platform.testTag
import dev.pooltime.ui.components.Pill
import dev.pooltime.ui.components.SectionLabel
import dev.pooltime.core.model.ModelControl
import dev.pooltime.core.model.readout
import dev.pooltime.ui.screens.transcript.ModelButton
import dev.pooltime.ui.screens.transcript.ModelDetailLines
import dev.pooltime.ui.screens.transcript.ModelSheetContent
import dev.pooltime.ui.components.StateGlyph
import dev.pooltime.ui.components.prColor
import dev.pooltime.ui.components.rememberHaptics
import dev.pooltime.ui.components.stateColor
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Mono
import dev.pooltime.ui.theme.Spacing
import dev.pooltime.ui.components.barHeight
import androidx.compose.foundation.layout.widthIn
import androidx.compose.ui.platform.LocalDensity
import org.koin.compose.viewmodel.koinViewModel
import dev.pooltime.core.transcript.resolveFilePath
import dev.pooltime.ui.components.rememberComposerFocus
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import kotlinx.coroutines.launch
import org.koin.core.parameter.parametersOf
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import dev.pooltime.core.rewind.RewindAvailability
import dev.pooltime.core.rewind.RewindSheet
import dev.pooltime.core.repo.openNews
import dev.pooltime.ui.components.BackPress
import dev.pooltime.ui.components.LocalNewsReader
import dev.pooltime.ui.components.NewsOnScreen
import dev.pooltime.ui.components.NewsStrip
import dev.pooltime.core.rewind.rewindAvailability
import dev.pooltime.ui.screens.transcript.LocalPromptActions
import dev.pooltime.ui.screens.transcript.PromptActions
import dev.pooltime.ui.screens.transcript.RewindDoneBanner
import dev.pooltime.ui.screens.transcript.RewindErrorDialog
import dev.pooltime.ui.screens.transcript.RewindProgress
import dev.pooltime.ui.screens.transcript.RewindSheetContent

/** What of a session a screen shows: all of it, or on a wide window with a board one of the two sides; of an assistant its page. */
private enum class SessionPart { Whole, Questions, Chat, Page }

/** `Stands still 12m`, while [p] says that its session does and since when. */
private fun standsStill(p: SessionPrompts, now: Long): String? =
    p.first?.takeIf { p.stands && it.step != PromptStep.Over && it.prompt.askedAt > 0 }?.let { "Stands still ${age(now, it.prompt.askedAt)}" }

/** Test tag: the banner of a session whose machine is offline. */
const val OFFLINE_BANNER = "offline-banner"

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SessionDetailScreen(
    sessionId: String,
    onBack: () -> Unit,
    onOpenFile: (machine: String, path: String, session: String) -> Unit,
    onOpenPort: (machine: String, port: Int) -> Unit = { _, _ -> },
    onOpenSession: (sessionId: String) -> Unit = {},
    /** What an assistant's session shows beside its chat, in the place of a board. */
    assistant: AssistantPart? = null,
) {
    val vm: SessionDetailViewModel = koinViewModel(key = sessionId) { parametersOf(sessionId) }
    val ui by vm.ui.collectAsStateWithLifecycle()
    val transcript by vm.transcript.collectAsStateWithLifecycle()
    val snackbar = remember { SnackbarHostState() }
    val haptics = rememberHaptics()
    var menu by remember { mutableStateOf(false) }
    // An assistant's menu is a sheet: what pausing it and turning it off do stands there.
    val turnBox = assistant?.ui?.turnBox
    // Turning off is for good: it asks once more, of the list whose menu was used.
    var confirmOff by remember { mutableStateOf<String?>(null) }
    LaunchedEffect(turnBox?.list) {
        menu = false
        confirmOff = null
    }
    var renaming by remember { mutableStateOf(false) }
    var confirmRemove by remember { mutableStateOf(false) }
    var info by remember { mutableStateOf(false) }
    var background by remember { mutableStateOf(false) }
    var pickMove by remember { mutableStateOf(false) }
    var modelSheet by remember { mutableStateOf(false) }
    val rewind by vm.rewind.ui.collectAsStateWithLifecycle()
    val clipboard = LocalClipboardManager.current
    LaunchedEffect(vm) { vm.messages.collect { snackbar.showSnackbar(it) } }
    LaunchedEffect(vm) {
        vm.undo.collect { u ->
            // Its time runs from now: not behind another message.
            snackbar.currentSnackbarData?.dismiss()
            launch { if (snackbar.showSnackbar(u.said, actionLabel = "Undo", duration = SnackbarDuration.Long) == SnackbarResult.ActionPerformed) u.undo() }
        }
    }
    LaunchedEffect(vm) { vm.closed.collect { onBack() } }
    val copied = rememberCoroutineScope()
    // Raised by a kept message's line that waits for the question: opens its card.
    var unfold by remember { mutableStateOf(0) }
    val asks = transcript.question != null
    val keptActions = remember(vm, asks) {
        KeptActions(vm::sendAgain, vm::editKept, vm::deleteKept, onQuestion = if (asks) ({ unfold++ }) else null, onHold = haptics::confirm, onCopied = { copied.launch { snackbar.showSnackbar("Copied") } }, onHeld = vm::sendHeld)
    }
    val kept = remember(transcript.items) { transcript.items.mapNotNull { (it as? Item.UserText)?.kept } }
    val dismissed by vm.dismissed.collectAsStateWithLifecycle()
    DismissedFlag(dismissed, vm.refusedDismissals, snackbar, onUndo = vm::undoDismiss, onLeave = vm::sendDismissed)
    // The live transcript follows the screen: paused in the background or under another screen.
    // No "waiting" notification for the session on screen.
    val waiting = org.koin.compose.koinInject<dev.pooltime.core.notify.WaitingNotifications>()
    LifecycleStartEffect(vm) {
        vm.startTranscript()
        waiting.viewing = sessionId
        onStopOrDispose {
            vm.stopTranscript()
            if (waiting.viewing == sessionId) waiting.viewing = null
        }
    }
    val uri = LocalUriHandler.current
    val s = ui.session
    // What it told its owner that they have not read, unless the conversation on screen says it (null: not known yet).
    val held = LocalNewsReader.current?.held?.collectAsStateWithLifecycle()?.value.orEmpty()
    val news = s?.let { openNews(it, held) }
    var newsInView by remember(news?.at) { mutableStateOf<Boolean?>(null) }
    if (s != null && news != null) NewsOnScreen(s.sessionId, news.at, whole = newsInView == true)
    // Its machine is offline (or back, reconnecting): shown, nothing sent, live again by itself.
    val offline = ui.offline
    val offlineText = offline?.let { offlineMessage(it, nowMs()) }
    val focus = assistant?.chatFocus ?: rememberComposerFocus()
    val scope = rememberCoroutineScope()
    // The questions it keeps for its owner, when it has a board: they come first, its chat is beside.
    val boardVm: BoardViewModel = koinViewModel(key = "board:$sessionId") { parametersOf(sessionId) }
    val published by boardVm.ui.collectAsStateWithLifecycle()
    // An assistant's questions are on its list.
    val board = if (assistant == null) published else BoardUi()
    // The permission prompts it stands still at, before anything else it asks.
    val promptStore = org.koin.compose.koinInject<Prompts>()
    val own = s?.sessionId ?: sessionId
    val standing by remember(promptStore, own) { promptStore.of(own) }.collectAsStateWithLifecycle()
    DisposableEffect(promptStore, own) {
        promptStore.watch(own)
        onDispose { promptStore.unwatch(own) }
    }
    // What the sessions it looks after ask is in memory while this screen shows, not while it is under another.
    DisposableEffect(boardVm) {
        boardVm.screenShown()
        onDispose { boardVm.screenLeft() }
    }
    val putInChat = { words: String ->
        vm.setReply(withChoice(ui.reply, words))
        vm.saveNow()
    }
    val desk = s?.takeIf { standing.any }?.let { PromptDesk(promptStore, it, standing, startDir(it), haptics, onOpenSession = null, putInChat = putInChat) }
    val promptFocus = rememberComposerFocus()
    // One that comes while they type in the composer doesn't take it away.
    val promptFold = rememberSaveable(standing.first?.id) { mutableStateOf(focus.focused) }
    // What its panel needs of the window: the bars over it share the rest.
    var promptNeeds by remember { mutableStateOf(PROMPT_LEAST) }
    var takenHeight by remember { mutableIntStateOf(0) }
    val promptOpen = standing.first?.let { it.step != PromptStep.Over } == true && !promptFold.value
    val forYou = rememberForYou(board, boardVm, focus, dialog = standing.first?.id ?: transcript.question?.id ?: transcript.plan?.id)
    val hasBoard = board.info != null
    // Its own open question takes the place of the board's, unless they are writing there or opened one.
    val asking = transcript.question != null || transcript.plan != null || standing.any
    val dialog = asking && !forYou.focus.focused && !forYou.past
    // It went by itself from over a question of the board: a tap on its answers was not for that one.
    val stood = remember(boardVm) { booleanArrayOf(false) }
    SideEffect {
        if (stood[0] && !asking) boardVm.uncovered()
        stood[0] = dialog
    }
    // A file reference opens on the session's machine: absolute, `~/…` (the machine's home) or
    // relative to the session's folder.
    fun linksTo(find: (ref: String) -> FileAt?) = LinkHandler { t ->
        if (t.startsWith(FILE_LINK)) {
            if (s == null) return@LinkHandler
            val file = find(t.removePrefix(FILE_LINK))
            if (file == null) {
                scope.launch { snackbar.showSnackbar("Can't tell which folder ${t.removePrefix(FILE_LINK)} is in") }
                return@LinkHandler
            }
            // The composer lets go of the focus, so coming back never raises the keyboard by itself.
            focus.leave()
            forYou.focus.leave()
            assistant?.leave()
            onOpenFile(file.machine, file.path, file.session)
        } else {
            webLink(t)?.let { runCatching { uri.openUri(it) } }
        }
    }
    val links = remember(s?.machine, s?.cwd, s?.projectDir) {
        linksTo { ref -> s?.let { its -> resolveFilePath(ref, its.cwd.ifEmpty { its.projectDir })?.let { FileAt(its.machine, it, sessionId) } } }
    }
    // One in a question that another session asks is on that one's machine.
    val asker = assistant?.ui?.board?.asker ?: board.asker
    // What a session that an assistant looks after wrote is all its own: none of its paths is the assistant's.
    val theirs = assistant?.ui?.board?.current?.need != null
    val questionLinks = remember(links, theirs, s?.board?.path, asker?.sessionId, asker?.machine, asker?.cwd, asker?.projectDir) {
        when {
            asker == null -> links
            theirs -> linksTo { ref -> resolveFilePath(ref, asker.cwd.ifEmpty { asker.projectDir })?.let { FileAt(asker.machine, it, asker.sessionId) } }
            else -> linksTo { ref -> s?.let { questionFile(ref, it, asker) } }
        }
    }
    fun fieldValue(): TextFieldValue {
        val len = ui.reply.length
        val a = ui.selStart.takeIf { it in 0..len } ?: len
        val b = ui.selEnd.takeIf { it in a..len } ?: a
        return TextFieldValue(ui.reply, TextRange(a, b))
    }
    // Saved: the cursor survives the photo picker even when this process was killed meanwhile.
    var composer by rememberSaveable(stateSaver = TextFieldValue.Saver) { mutableStateOf(fieldValue()) }
    // Only edits made elsewhere (a choice chip, an image, a send) come back into the field; typed
    // text stays the field's own, so a late update cannot drop keystrokes.
    LaunchedEffect(ui.replyEdit) {
        if (ui.reply != composer.text) composer = fieldValue()
    }
    // A rewound prompt was put in the composer: raise the keyboard to edit it.
    LaunchedEffect(vm) { vm.focusComposer.collect { focus.request() } }
    val canRewind = rewindAvailability(ui.machine, rewind.points)
    val promptActions = remember(canRewind, rewind.running != null) {
        PromptActions(canRewind, rewind.running != null, onMenu = vm::checkRewind) { uuid -> focus.leave(); vm.openRewind(uuid) }
    }
    val pickImage = rememberImagePicker { vm.addImage(it.ext, it.base64) }
    val attach = {
        // Where the tag goes is saved now: the picker may outlive this process.
        vm.saveNow()
        focus.leave()
        pickImage()
    }
    // A file for the session's folder (a video, say): uploaded in chunks, its path put in the reply.
    val pickFile = rememberFilePicker { vm.uploadFile(it) }
    val attachFile = pickFile?.let { open ->
        {
            vm.saveNow()
            focus.leave()
            open()
        }
    }
    // A tapped attachment tag: its preview, progress or failure.
    var openTag by remember { mutableStateOf<Int?>(null) }
    openTag?.let { id ->
        val a = ui.attachments.firstOrNull { it.id == id }
        if (a == null) {
            openTag = null
        } else {
            val machine = s?.machine
            val path = a.path
            AttachmentDialog(
                a,
                onRemove = { openTag = null; vm.removeAttachment(id) },
                onRetry = { openTag = null; vm.retryUpload(id) },
                onOpen = if (machine != null && path != null) {
                    {
                        openTag = null
                        resolveFilePath(path, s.cwd.ifEmpty { s.projectDir })?.let { onOpenFile(machine, it, sessionId) }
                    }
                } else null,
                onDismiss = { openTag = null },
            )
        }
    }
    // A message sent while a question is open would answer it (Claude Code takes the session's next
    // message as the answer): ask first, and for this question (its id) alone.
    var confirmSend by remember { mutableStateOf<String?>(null) }
    val typing = imeVisible()
    val composerBox: @Composable (Modifier) -> Unit = { mod ->
        if (s != null) {
            val canReply = ui.machine?.capabilities?.contains(Capability.REPLY) != false
            val canImages = ui.machine?.capabilities?.contains(Capability.IMAGES) == true
            // An open question or plan takes the composer's place; folding it brings the field back.
            AskOrReply(
                question = transcript.question,
                onlyInSession = transcript.onlyInSession,
                takesNoText = transcript.takesNoText,
                plan = transcript.plan,
                busy = ui.busy,
                onLink = links,
                onAnswer = { card, text, answers -> haptics.confirm(); vm.answer(card, text, answers) },
                startFolded = focus.focused,
                onReplyInChat = { if (canReply && !ui.gone) focus.request() },
                // Kept by the session, not the screen: opening another session and back keeps them.
                savedPicks = vm::questionDraft,
                onPicks = { vm.saveQuestion(it.callId, it.picks, it.page) },
                savedWords = vm::planDraft,
                onWords = vm::savePlan,
                unfold = unfold,
                promptOpen = promptOpen,
                prompt = {
                    // The answer just taken stands over whatever comes next.
                    Column(Modifier.heightIn(max = LocalBarRoom.current)) {
                        Box(Modifier.onSizeChanged { takenHeight = it.height }) { TakenBar(s, standing, named = false) }
                        if (desk != null) PromptPanel(desk, promptFocus, rememberNow(false), promptFold) { promptNeeds = it }
                    }
                },
                noCard = {
                    BackgroundBar(transcript.background, transcript.live) { focus.leave(); background = true }
                    if (transcript.choices.isNotEmpty()) {
                        ChoiceChips(transcript.choices, enabled = canReply && !ui.gone) { haptics.tap(); vm.useChoice(it) }
                    }
                },
            ) { showField, top ->
                Composer(
                    value = composer,
                    onValue = {
                        composer = it
                        vm.onComposer(it.text, it.selection.end, it.selection.start)
                    },
                    suggestions = ui.suggestions,
                    onPick = { sug -> vm.pick(sug)?.let { (t, c) -> composer = TextFieldValue(t, TextRange(c)) } },
                    onAttach = if (canImages) attach else null,
                    onAttachFile = if (ui.canUpload) attachFile else null,
                    attachments = ui.attachments,
                    onAttachment = { focus.leave(); openTag = it },
                    sendBlocked = ui.sendBlocked,
                    busy = false,
                    // Also while its machine is away: what is sent then waits here for it.
                    enabled = canReply && !ui.gone,
                    hint = when {
                        ui.gone -> "This session is no longer in the fleet"
                        offline != null -> "Message · sends when ${offline.machine} is back"
                        !canReply -> "This machine's agent can't take replies (update pooltime there)"
                        transcript.takesNoText -> "Message · sends once the question is answered"
                        transcript.question != null -> "Message (the question above is still open)"
                        // Answered from here already: what is typed now is another message.
                        kept.any { ((it.delivery as? Delivery.Held)?.by as? HeldBy.Approval)?.here == true } -> "Message · read once you allow or deny"
                        kept.any { (it.delivery as? Delivery.Held)?.by is HeldBy.Approval } -> "Message · read after the approval in a terminal"
                        kept.any { it.answer && !it.delivery.stuck } -> "Message, / for commands, @ for files"
                        s.state == SessionState.Blocked -> "Answer ${nameOrId(s)}…"
                        else -> "Message, / for commands, @ for files"
                    },
                    onSend = {
                        // One that takes no message as its answer holds it back.
                        if (transcript.question != null && !transcript.takesNoText) {
                            confirmSend = transcript.question?.id
                        } else {
                            haptics.confirm()
                            // An Undo of an edit is over with it.
                            snackbar.currentSnackbarData?.dismiss()
                            vm.sendReply()
                            // Where what was sent shows.
                            if (hasBoard) forYou.showChat()
                        }
                    },
                    focus = focus,
                    title = "Reply to ${nameOrId(s)}",
                    modifier = mod,
                    top = top,
                    showField = showField,
                    extra = {
                        (ui.model as? ModelControl.Shown)?.let { c ->
                            ModelButton(c, onClick = { modelSheet = true })
                        }
                    },
                )
            }
        }
    }
    val answerActions = rememberAnswerActions(boardVm, forYou, haptics, onOpenSession, putInChat)
    // What a session that this one looks after stands still at, when that is what For you shows.
    val boardDesk = board.current?.prompt?.let { p -> PromptDesk(promptStore, p.session, p.prompts, s?.let(::startDir).orEmpty(), haptics, onOpenSession = { onOpenSession(p.session.sessionId) }, putInChat = null) }
    val openPath: (String) -> Unit = { links.open(FILE_LINK + it) }
    // The composer where For you has it: what became of the answers stands over it.
    val composerForYou: @Composable (Modifier) -> Unit = { mod ->
        Column(mod) {
            if (forYou.tab == BoardTab.ForYou) {
                board.taken?.let { TakenBar(it.session, it.prompts, named = true) }
                NewsBars(board, answerActions, heldOnly = typing)
            }
            composerBox(Modifier)
        }
    }
    // In the composer's place on For you: the answers to the question shown.
    val answersBox: @Composable (Boolean, Boolean) -> Unit = { viewer, fill ->
        val mod = if (fill) Modifier.fillMaxSize() else Modifier
        when {
            !board.loaded || s == null -> {}
            dialog || forYou.calm -> composerForYou(mod)
            else -> AnswerArea(board, answerActions, forYou.focus, typing, mod, viewer = viewer, desk = boardDesk, choices = forYou.reading.takeIf { fill })
        }
    }
    val screen: @Composable (Boolean, SessionPart) -> Unit = { withComposer, part ->
    val page = part == SessionPart.Page
    val questions = part == SessionPart.Questions || page
    // This bar is the session's only one: on a wide window over the questions too.
    // In large text an assistant's name needs two lines.
    val tall = assistant != null && !typing && LocalDensity.current.fontScale > 1.3f
    val whole = !questions || (forYou.wide && !page)
    // A prompt is open under these bars, and needs the room.
    val overPrompt = promptOpen || (questions && boardDesk != null)
    // On For you they are over what it asks and give way there; over the panel of the session's own they scroll.
    val givesWay = questions && !forYou.wide && boardDesk?.ui?.first?.let { it.step != PromptStep.Over } == true && s != null && board.loaded && !dialog && !forYou.calm
    val overPanel = promptOpen && withComposer && (part == SessionPart.Whole || page || (questions && !forYou.wide && dialog))
    val density = LocalDensity.current
    // How far down the bars at the top go, and where what is at the bottom begins (in the window).
    var top by remember { mutableIntStateOf(0) }
    var title by remember { mutableIntStateOf(0) }
    var end by remember { mutableFloatStateOf(0f) }
    var under by remember { mutableFloatStateOf(0f) }
    val nav = WindowInsets.navigationBars.getBottom(density)
    val room = (windowShare(1f, max = Dp.Infinity) - with(density) { (top + nav).toDp() }).coerceAtLeast(PROMPT_LEAST)
    val barsMost = if (overPanel) (windowShare(1f, max = Dp.Infinity) - with(density) { (title + nav + takenHeight).toDp() } - promptNeeds).coerceAtLeast(0.dp) else Dp.Infinity
    // Under the title: what there is to know, and the tabs.
    val bars: @Composable () -> Unit = {
        // What it needs you to do: also while it works, or its machine is away.
        if (!typing && !ui.gone) s?.needsYou?.let { f ->
            NeedsYouBar(f, overCard = transcript.question != null || transcript.plan != null || overPrompt, onDismiss = {
                haptics.tap()
                vm.dismissFlag()
            })
        }
        // Offline says so itself; the transcript is not followed meanwhile.
        if (page) {
            // The list is the server's: over its bar stands how old it is.
        } else if (offlineText != null) {
            OfflineBanner(offlineText, Modifier.testTag(OFFLINE_BANNER))
        } else if (questions) {
            FleetLinkBanner()
        } else if (!typing) {
            LinkBanner(if (transcript.unsupported) ui.link else transcript.link) { if (!transcript.unsupported) vm.retryTranscript() }
        }
        // The ports its processes listen on, opened in the in-app browser through the fleet.
        if (!typing && whole && s != null && ui.tunnels) {
            PortsRow(s.ports, ui.anyPort, onOpen = { onOpenPort(s.machine, it) }, Modifier.padding(bottom = Spacing.xs))
        }
        // Its news waits for the conversation, which may have it in view.
        val conversation = !questions && !transcript.unsupported && (transcript.loaded && transcript.items.isNotEmpty() || !transcript.loaded && transcript.loadError == null && offline == null)
        if (!typing && s != null && news != null && newsInView != true && !(conversation && newsInView == null)) NewsStrip(s.sessionId, news, overPrompt = overPrompt, clear = end - under)
        // A move runs for minutes: where it is, under the bar.
        if (!typing) s?.moving?.let { MoveBanner(it) }
        // A rewind runs for minutes: a line under the bar, and the session stays usable.
        if (whole) rewind.running?.let { RewindProgress(it) }
            ?: rewind.done?.let { d ->
                RewindDoneBanner(d, onCopy = { ref ->
                    clipboard.setText(AnnotatedString(ref))
                    scope.launch { snackbar.showSnackbar("Copied the safety ref") }
                }, onUsePrompt = vm.rewind::useRewoundPrompt, onDismiss = vm.rewind::dismissDone)
            }
        // While they write an answer too: the chat is another place.
        if (assistant != null && (!typing || (questions && roomy()))) BoardTabs(assistant.waiting, assistant.tab, assistant::show)
        if (hasBoard && (!typing || (questions && roomy()))) {
            BoardTabs(board.waiting, forYou.tab, { if (it == BoardTab.Chat) forYou.showChat() else forYou.showQuestions() })
            if (questions) BoardAgeLine(board, boardVm::reload)
        }
    }
    Scaffold(
        modifier = Modifier.onGloballyPositioned { end = it.boundsInWindow().bottom },
        topBar = {
            Column(Modifier.onSizeChanged { top = it.height }) bar@{
                if (part == SessionPart.Chat) {
                    // Beside the questions, whose bar has the session.
                    TopAppBar(
                        title = { Text("Chat") },
                        expandedHeight = barHeight(lines = 1, compact = typing),
                        colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
                    )
                    if (offline == null && !typing && ui.link == dev.pooltime.core.repo.Link.Live) LinkBanner(transcript.link) { vm.retryTranscript() }
                    return@bar
                }
                TopAppBar(
                    modifier = Modifier.onSizeChanged { title = it.height },
                    title = {
                        // The session's colour beside its name, as the list's bar shows it.
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            if (s != null) dev.pooltime.ui.components.SessionColorMark(s, Modifier.padding(end = Spacing.s), height = if (typing) 20.dp else 32.dp)
                            Column {
                                Text(s?.let(::nameOrId) ?: kept.firstOrNull()?.session?.ifEmpty { null } ?: assistant?.ui?.shown?.list?.title ?: "Session", maxLines = if (tall) 2 else 1, overflow = TextOverflow.Ellipsis)
                                // Compact while typing (D52): one line, a lower bar, no banner.
                                if (s != null && !typing) {
                                    Text(
                                        assistant?.ui?.takeIf { page }?.let { a -> a.old?.let { (if (a.offline) "Offline · list from " else "List from ") + clockTime(it, nowMs()) } } ?: listOfNotNull(
                                            turnBox?.going?.doing,
                                            offline?.let { if (it.reconnecting) "Reconnecting…" else "Offline" } ?: standsStill(standing, nowMs()) ?: if (turnBox?.paused == true) "Paused" else stateLabel(s),
                                            s.machine,
                                            profileLabelOf(s, emptyList()),
                                            tilde(startDir(s)),
                                        ).joinToString(" · "),
                                        style = MaterialTheme.typography.labelMedium,
                                        color = if (offline != null || turnBox?.paused == true || turnBox?.going != null || (page && assistant?.ui?.old != null)) MaterialTheme.colorScheme.onSurfaceVariant else if ((assistant?.waiting ?: 0) > 0) LocalStatusColors.current.needsInput else stateColor(s),
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                            }
                        }
                    },
                    navigationIcon = { IconButton(onClick = onBack) { Icon(Icons.Default.ArrowBack, "Back") } },
                    actions = {
                        if (s != null) IconButton(onClick = { info = true }) { Icon(Icons.Default.Info, "Details") }
                        if (s != null || turnBox != null) {
                            IconButton(onClick = {
                                menu = true
                                if (s != null) vm.checkRewind()
                            }) { Icon(Icons.Default.MoreVert, "Actions") }
                            val actions: @Composable () -> Unit = actions@{
                                if (s == null) return@actions
                                DropdownMenuItem(text = { Text(if (s.pinned) "Unpin" else "Pin") }, onClick = {
                                    menu = false
                                    vm.togglePin()
                                })
                                DropdownMenuItem(text = { Text("Rename") }, onClick = {
                                    menu = false
                                    renaming = true
                                })
                                if (canRewind != RewindAvailability.Unknown && offline == null) {
                                    val why = (canRewind as? RewindAvailability.Unavailable)?.reason
                                        ?: "A rewind is running.".takeIf { rewind.running != null }
                                    DropdownMenuItem(
                                        text = {
                                            Column(Modifier.padding(vertical = if (why != null) Spacing.s else 0.dp)) {
                                                Text("Rewind…")
                                                if (why != null) Text(why, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                                            }
                                        },
                                        enabled = why == null,
                                        onClick = {
                                            menu = false
                                            focus.leave()
                                            vm.openRewind()
                                        },
                                    )
                                }
                                if (ui.canMove) MoveMenuItem(s, ui.moveBlocked, onMove = {
                                    menu = false
                                    focus.leave()
                                    pickMove = true
                                }, onAbort = {
                                    menu = false
                                    vm.abortMove()
                                })
                                DropdownMenuItem(text = { Text("Stop") }, onClick = {
                                    menu = false
                                    vm.stop()
                                })
                                DropdownMenuItem(text = { Text("Remove", color = MaterialTheme.colorScheme.error) }, onClick = {
                                    menu = false
                                    confirmRemove = true
                                })
                            }
                            if (turnBox == null) DropdownMenu(menu, { menu = false }) { actions() }
                            else if (menu) {
                                ModalBottomSheet(onDismissRequest = { menu = false }, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
                                    Column(Modifier.verticalScroll(rememberScrollState()).padding(bottom = Spacing.s)) {
                                        TurnRows(turnBox) { to ->
                                            menu = false
                                            if (to == Turn.Off) confirmOff = turnBox.list
                                            else {
                                                haptics.confirm()
                                                assistant.turn(turnBox.list, to)
                                            }
                                        }
                                        if (s != null) HorizontalDivider(Modifier.padding(vertical = Spacing.xs))
                                        // In line with the choices above: an item has 12dp of its own.
                                        Column(Modifier.padding(horizontal = 12.dp)) { actions() }
                                    }
                                }
                            }
                        }
                    },
                    // Tall enough for both lines at any font scale; one line and lower while typing.
                    expandedHeight = barHeight(lines = if (typing || s == null) 1 else if (tall) 4 else 2, compact = typing),
                    colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
                )
                if (overPanel) Column(Modifier.heightIn(max = barsMost).verticalScroll(rememberScrollState())) { bars() } else if (!givesWay) bars()
            }
        },
        // Side by side, one for both panes ([BoardPanes]).
        snackbarHost = { if (!((hasBoard || assistant != null) && forYou.wide)) SnackbarHost(snackbar, Modifier.floats()) },
        bottomBar = { if (withComposer) CompositionLocalProvider(LocalBarRoom provides room) { if (page) { if (asking && !assistant!!.asking && !assistant.wide) Column {
            assistant.Held()
            composerBox(Modifier)
        } else assistant!!.Bottom(Modifier, typing) } else if (questions) answersBox(false, false) else if (part == SessionPart.Chat) composerForYou(Modifier) else Column {
            // What became of an answer is said also once the board is gone.
            if (!hasBoard && board.notice != null) NewsBars(BoardUi(name = board.name, notice = board.notice), answerActions, heldOnly = typing)
            composerBox(Modifier)
        } } },
    ) { pad ->
        val covered = with(density) { pad.calculateBottomPadding().toPx() }
        SideEffect { under = covered }
        if (page) {
            assistant!!.Body(Modifier.padding(pad), questionLinks, openPath, typing, choices = withComposer)
            return@Scaffold
        }
        if (questions && s != null) {
            if (forYou.wide) QuestionsPane(board, boardVm, forYou, Modifier.padding(pad))
            else QuestionScreen(board, boardVm, forYou, questionLinks, openPath, onOpenSession, boardDesk, typing, dialog, answerActions.takeIf { withComposer }, Modifier.padding(pad)) { if (givesWay) bars() }
            return@Scaffold
        }
        if (s == null) {
            // A message refused because the session is gone knows it before the list does.
            val removed = kept.any { it.delivery == Delivery.Refused(Why.Gone) }
            val gone = ui.gone || removed
            CompositionLocalProvider(LocalKeptActions provides keptActions) {
                KeptMessages(transcript.items, links, Modifier.padding(pad)) {
                    CenteredMessage(if (gone) "Session gone" else "Loading…", when {
                        removed -> "This session was removed. What you sent it is below."
                        gone -> "It was removed or its machine went offline."
                        else -> null
                    }, loading = !gone)
                }
            }
            return@Scaffold
        }
        if (offlineText != null && !transcript.loaded) {
            // No copy of the conversation on this device: the banner says why, and it loads once live.
            CompositionLocalProvider(LocalKeptActions provides keptActions) {
                KeptMessages(transcript.items, links, Modifier.padding(pad)) {
                    CenteredMessage(if (offline != null && offline.reconnecting) "Reconnecting…" else "Offline", "The conversation loads once ${s.machine} is back.")
                }
            }
            return@Scaffold
        }
        if (transcript.unsupported) {
            // An agent without transcripts: the peek, as before.
            Column(Modifier.padding(pad).fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp)) {
                // The bar above has the flag.
                SessionInfo(s, ui, flagCard = false, onOpenSession)
                Gap(12)
                CompositionLocalProvider(LocalKeptActions provides keptActions) {
                    transcript.items.filterIsInstance<Item.UserText>().forEach { i -> i.kept?.let { KeptBubble(i, it, links) } }
                }
                Text("Update pooltime on ${s.machine} to read this session's conversation here.", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            return@Scaffold
        }
        CompositionLocalProvider(LocalPromptActions provides promptActions, LocalKeptActions provides keptActions) {
            TranscriptList(transcript, links, vm::loadOlder, vm::loadSubagent, Modifier.padding(pad).fillMaxSize(), onRetryOlder = vm::retryOlder, onRetry = vm::retryTranscript, news = news, onNewsInView = { newsInView = it })
        }
    }
    }
    when {
        assistant != null && assistant.wide -> BoardPanes(
            snackbar,
            list = { screen(true, SessionPart.Page) },
            detail = {
                if (assistant.chatBeside) TabletopSplit(normal = { screen(true, SessionPart.Chat) }, top = { screen(false, SessionPart.Chat) }, bottom = { composerBox(Modifier.fillMaxSize()) })
                else assistant.PicturesOr(typing, openPath) { assistant.QuestionSide(questionLinks, openPath, typing) }
            },
        )
        assistant != null && assistant.tab == BoardTab.ForYou -> assistant.PicturesOr(typing, openPath) {
            TabletopSplit(
                normal = { screen(true, SessionPart.Page) },
                top = { screen(false, SessionPart.Page) },
                bottom = { if (asking && !assistant.asking) Column(Modifier.fillMaxSize()) {
                    assistant.Held()
                    composerBox(Modifier.weight(1f))
                } else assistant.Bottom(Modifier.fillMaxSize(), typing, fill = true) },
            )
        }
        !hasBoard -> TabletopSplit(normal = { screen(true, SessionPart.Whole) }, top = { screen(false, SessionPart.Whole) }, bottom = { composerBox(Modifier.fillMaxSize()) })
        forYou.wide -> BoardPanes(
            snackbar,
            list = { PicturesOr(board, boardVm, forYou, openPath, onOpenSession, answers = null) { screen(false, SessionPart.Questions) } },
            detail = {
                // Its own question shows with the conversation it comes from.
                if (forYou.chatBeside || dialog) {
                    TabletopSplit(normal = { screen(true, SessionPart.Chat) }, top = { screen(false, SessionPart.Chat) }, bottom = { composerForYou(Modifier.fillMaxSize()) })
                } else {
                    val question: @Composable (Boolean) -> Unit = { QuestionPane(board, boardVm, forYou, questionLinks, openPath, onOpenSession, boardDesk, typing, answerActions.takeIf { _ -> it }) { if (it) answersBox(false, false) } }
                    TabletopSplit(normal = { question(true) }, top = { question(false) }, bottom = { answersBox(false, true) })
                }
            },
        )
        else -> {
            val part = if (forYou.tab == BoardTab.Chat) SessionPart.Whole else SessionPart.Questions
            PicturesOr(board, boardVm, forYou, openPath, onOpenSession, answers = { answersBox(true, false) }) {
                TabletopSplit(
                    normal = { screen(true, part) },
                    top = { screen(false, part) },
                    bottom = { if (part == SessionPart.Questions) answersBox(false, true) else composerBox(Modifier.fillMaxSize()) },
                )
            }
        }
    }
    if (forYou.listOpen && hasBoard && !forYou.wide && board.items.isNotEmpty()) QuestionsSheet(board, forYou)
    if (info && s != null) {
        ModalBottomSheet(onDismissRequest = { info = false }) {
            Column(Modifier.verticalScroll(rememberScrollState()).padding(horizontal = 16.dp).padding(bottom = 24.dp)) {
                SessionInfo(s, ui) {
                    info = false
                    onOpenSession(it)
                }
            }
        }
    }
    if (pickMove && s != null) {
        ModalBottomSheet(onDismissRequest = { pickMove = false }) {
            MoveSheetContent(s, ui.moveChoices) { to ->
                pickMove = false
                haptics.confirm()
                vm.move(to)
            }
        }
    }
    val modelControl = ui.model as? ModelControl.Shown
    if (modelSheet && modelControl != null) {
        ModalBottomSheet(onDismissRequest = { modelSheet = false }, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
            ModelSheetContent(modelControl) { model, effort ->
                // Closes at once; the button shows the change going.
                modelSheet = false
                haptics.confirm()
                vm.changeModel(model, effort)
            }
        }
    }
    if (background) {
        ModalBottomSheet(onDismissRequest = { background = false }) {
            BackgroundSheetContent(transcript.background, transcript.live, links)
        }
    }
    if (rewind.sheet != null) {
        ModalBottomSheet(onDismissRequest = vm.rewind::dismiss, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
            // Back steps back inside the sheet (confirm → modes → prompts) before closing it.
            BackPress(enabled = rewind.sheet !is RewindSheet.Points, onBack = vm.rewind::back)
            RewindSheetContent(
                rewind,
                now = nowMs(),
                onPick = vm.rewind::pick,
                onChoose = vm::chooseRewind,
                onConfirm = { haptics.confirm(); vm.rewind.confirm() },
                onRetry = vm.rewind::retry,
                onBack = vm.rewind::back,
                onDismiss = vm.rewind::dismiss,
            )
        }
    }
    rewind.error?.let { err ->
        RewindErrorDialog(err, onCopy = { clipboard.setText(AnnotatedString(it)) }, onDismiss = vm.rewind::dismissError, uncertain = rewind.uncertain)
    }
    if (turnBox != null && turnBox.list == confirmOff && turnBox.going == null) {
        AlertDialog(
            onDismissRequest = { confirmOff = null },
            title = { Text("Turn off the assistant for ${turnBox.title}?") },
            text = { Text(turnBox.offAsks) },
            confirmButton = {
                TextButton(onClick = {
                    confirmOff = null
                    haptics.confirm()
                    assistant.turn(turnBox.list, Turn.Off)
                }) { Text("Turn off", color = MaterialTheme.colorScheme.error) }
            },
            dismissButton = { TextButton(onClick = { confirmOff = null }) { Text("Cancel") } },
        )
    }
    if (renaming && s != null) {
        var name by remember { mutableStateOf(s.name) }
        AlertDialog(
            onDismissRequest = { renaming = false },
            title = { Text("Rename session") },
            text = { OutlinedTextField(name, { name = it }, singleLine = true) },
            confirmButton = {
                TextButton(enabled = name.isNotBlank(), onClick = {
                    renaming = false
                    vm.rename(name)
                }) { Text("Rename") }
            },
            dismissButton = { TextButton(onClick = { renaming = false }) { Text("Cancel") } },
        )
    }
    // Another question, or none: what they say yes to here would answer that, or nothing.
    if (confirmSend != transcript.question?.id) confirmSend = null
    if (confirmSend != null) {
        AlertDialog(
            onDismissRequest = { confirmSend = null },
            title = { Text("Claude is waiting on its question") },
            text = {
                Text(
                    "Claude Code takes the next message as the answer to the open question, as if typed in its Other field. " +
                        "To answer with a choice, use the card above.",
                )
            },
            confirmButton = {
                TextButton(onClick = {
                    val of = confirmSend
                    confirmSend = null
                    if (of != vm.transcript.value.question?.id) return@TextButton
                    haptics.confirm()
                    vm.sendReply()
                }) { Text("Send as the answer") }
            },
            dismissButton = { TextButton(onClick = { confirmSend = null }) { Text("Cancel") } },
        )
    }
    if (confirmRemove && s != null) {
        AlertDialog(
            onDismissRequest = { confirmRemove = false },
            title = { Text("Remove ${nameOrId(s)}?") },
            text = { Text("This stops the session if it runs and removes it from ${s.machine}'s list.") },
            confirmButton = {
                TextButton(onClick = {
                    confirmRemove = false
                    vm.remove()
                }) { Text("Remove", color = MaterialTheme.colorScheme.error) }
            },
            dismissButton = { TextButton(onClick = { confirmRemove = false }) { Text("Cancel") } },
        )
    }
}


/** The peek: state, the question it waits on, what it does, PRs, and where it runs. */
@Composable
private fun SessionInfo(s: FleetSession, ui: SessionDetailUi, flagCard: Boolean = true, onOpenSession: (String) -> Unit) {
    Header(s)
    if (flagCard) s.needsYou?.let { WaitCard("Needs you", it.what, stateColor(s)) }
    if (s.state == SessionState.Blocked) {
        // Where another session has the question, that is the one to open.
        val open = s.with?.session?.takeIf { it.isNotBlank() }?.let { { onOpenSession(it) } }
        WaitCard(withLine(s) ?: "Waiting for you", question(s) ?: s.waitingFor ?: "This session needs input.", stateColor(s), withSpoken(s), open)
    }
    s.detail?.takeIf { it.isNotBlank() && it != s.needs }?.let {
        Gap(20)
        SectionLabel("Doing")
        Gap(6)
        Text(it, style = MaterialTheme.typography.bodyLarge)
    }
    val prs = prsOf(s)
    if (prs.isNotEmpty()) {
        Gap(20)
        SectionLabel("Pull requests")
        Gap(6)
        val uri = LocalUriHandler.current
        prs.forEach { pr ->
            Surface(
                shape = MaterialTheme.shapes.medium,
                color = MaterialTheme.colorScheme.surfaceContainer,
                modifier = Modifier.fillMaxWidth().padding(vertical = 4.dp).clickable { webLink(pr.url)?.let { runCatching { uri.openUri(it) } } },
            ) {
                Column(Modifier.padding(12.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text("#${pr.number}", fontWeight = FontWeight.SemiBold)
                        Pill(pr.state.ifEmpty { "unknown" }, prColor(pr))
                    }
                    if (pr.title.isNotEmpty()) Text(pr.title, style = MaterialTheme.typography.bodyMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
                    val checks = listOfNotNull(
                        pr.checksPassed.takeIf { it > 0 }?.let { "$it passed" },
                        pr.checksFailed.takeIf { it > 0 }?.let { "$it failed" },
                        pr.checksPending.takeIf { it > 0 }?.let { "$it pending" },
                    )
                    if (checks.isNotEmpty()) Text("Checks: " + checks.joinToString(", "), style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    Text(pr.url, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.primary, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            }
        }
    }
    s.modelInfo?.let { info ->
        Gap(20)
        SectionLabel("Model")
        Gap(6)
        ModelDetailLines(readout(s, info)) { label, value -> Detail(label, value) }
    }
    Gap(20)
    SectionLabel("Details")
    Gap(6)
    Detail("Machine", s.machine + (ui.machine?.let { if (it.online) "" else " (offline)" } ?: ""))
    profileLabelOf(s, emptyList())?.let { Detail("Claude profile", it) }
    // A session with no project runs in a folder of its own: its size, once measured.
    Detail("Folder", tilde(startDir(s)) + (s.folderBytes?.let { " · " + sizeOf(it) } ?: ""))
    if (s.cwd != startDir(s)) Detail("Runs in", tilde(s.cwd))
    s.worktreeBranch?.let { Detail("Branch", it) }
    s.movedFrom?.let { Detail("Moved from", it) }
    if (s.project.isNotEmpty()) Detail("Project", s.project)
    Detail("Session", s.sessionId, mono = true)
    // Why the server put it there (sessions it placed lately; older servers say nothing).
    // What the agent's cleanup did to its folder after it finished.
    s.cleaned?.takeIf { it.isNotBlank() }?.let {
        Text("Cleaned up: $it", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.padding(vertical = Spacing.xs))
    }
    s.placement?.summary?.takeIf { it.isNotBlank() }?.let { Detail("Placed", it) }
    s.placement?.warning?.takeIf { it.isNotBlank() }?.let {
        Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error, modifier = Modifier.padding(vertical = Spacing.xs))
    }
    if (s.degraded) {
        Gap(8)
        Text(
            "Claude Code's job file was unreadable on ${s.machine}; only basic fields are shown.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

/** What a session waits on its owner for. One that opens another session looks as every link does. */
@Composable
private fun WaitCard(title: String, text: String, color: Color, spoken: String? = null, onOpen: (() -> Unit)? = null) {
    Gap(16)
    Card(
        modifier = if (onOpen != null) Modifier.clip(CardDefaults.shape).clickable(onClickLabel = "Open the session", onClick = onOpen) else Modifier,
        colors = CardDefaults.cardColors(containerColor = color.copy(alpha = 0.12f)),
    ) {
        Column(Modifier.padding(16.dp).fillMaxWidth()) {
            Text(title, Modifier.semantics { if (spoken != null) contentDescription = spoken }, style = MaterialTheme.typography.labelLarge, color = if (onOpen != null) MaterialTheme.colorScheme.primary else color, fontWeight = FontWeight.SemiBold)
            Gap(6)
            Text(text, style = MaterialTheme.typography.bodyLarge)
        }
    }
}

@Composable
private fun Header(s: FleetSession) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        StateGlyph(s, size = 14)
        Spacer(Modifier.width(10.dp))
        Text(stateLabel(s), style = MaterialTheme.typography.titleMedium, color = stateColor(s), fontWeight = FontWeight.SemiBold)
        if (s.pinned) {
            Spacer(Modifier.width(Spacing.s))
            Pill("Pinned", MaterialTheme.colorScheme.primary)
        }
        Spacer(Modifier.weight(1f).widthIn(min = Spacing.s))
        Text(age(nowMs(), rowAge(s)), style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1)
    }
}

@Composable
private fun Detail(label: String, value: String, mono: Boolean = false) {
    // The label column grows with the font scale, so "Machine" is not broken over two lines.
    val labelWidth = 88.dp * LocalDensity.current.fontScale.coerceIn(1f, 1.8f)
    Row(Modifier.padding(vertical = Spacing.xs)) {
        Text(label, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.width(labelWidth).padding(end = Spacing.s))
        Text(value, style = if (mono) Mono else MaterialTheme.typography.bodyMedium)
    }
}

/** Pause or resume, and turn off, each with what it does. */
@Composable
private fun TurnRows(box: TurnBox, onTurn: (Turn) -> Unit) {
    box.choices.forEach { turn ->
        Column(
            Modifier.fillMaxWidth()
                // One at a time: the server hasn't answered the last one.
                .clickable(enabled = box.going == null, role = Role.Button) { onTurn(turn) }
                .padding(horizontal = 24.dp, vertical = Spacing.m),
        ) {
            Text(if (box.going == turn) turn.doing else turn.label, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold)
            Text(box.does(turn), style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
    }
}
