package dev.pooltime.ui.screens

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Scaffold
import androidx.compose.material3.adaptive.ExperimentalMaterial3AdaptiveApi
import androidx.compose.material3.adaptive.currentWindowAdaptiveInfo
import androidx.compose.material3.adaptive.layout.calculatePaneScaffoldDirective
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.pooltime.core.lists.Turn
import dev.pooltime.core.needs.NeedShown
import dev.pooltime.core.prompt.Prompts
import dev.pooltime.core.vm.AssistantUi
import dev.pooltime.core.vm.AssistantViewModel
import dev.pooltime.ui.components.BackPress
import dev.pooltime.ui.components.CenteredMessage
import dev.pooltime.ui.components.ComposerFocus
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.components.rememberComposerFocus
import dev.pooltime.ui.components.rememberHaptics
import dev.pooltime.ui.components.roomy
import dev.pooltime.ui.screens.board.AnswerActions
import dev.pooltime.ui.screens.board.AnswerArea
import dev.pooltime.ui.screens.board.AssistantPage
import dev.pooltime.ui.screens.board.BoardTab
import dev.pooltime.ui.screens.board.Choices
import dev.pooltime.ui.screens.board.Pane
import dev.pooltime.ui.screens.board.NewsBars
import dev.pooltime.ui.screens.board.OfflineStrip
import dev.pooltime.ui.screens.board.PictureViewer
import dev.pooltime.ui.screens.board.QUESTIONS_SHEET
import dev.pooltime.ui.screens.board.QUESTION_PANE
import dev.pooltime.ui.screens.board.QuestionBar
import dev.pooltime.ui.screens.board.QuestionBody
import dev.pooltime.ui.screens.board.QuestionHead
import dev.pooltime.ui.screens.board.QuestionList
import dev.pooltime.ui.screens.board.Reading
import dev.pooltime.ui.screens.prompt.PromptBody
import dev.pooltime.ui.screens.prompt.PromptDesk
import dev.pooltime.ui.screens.transcript.QuestionCard
import dev.pooltime.ui.screens.board.TellBar
import dev.pooltime.ui.screens.board.counting
import dev.pooltime.ui.screens.board.questionKey
import dev.pooltime.ui.screens.board.rememberNow
import org.koin.compose.koinInject
import org.koin.compose.viewmodel.koinViewModel
import org.koin.core.parameter.parametersOf

/** Test tag of the dialog card of a session that waits. */
const val NEED_DIALOG = "need-dialog"

/**
 * An assistant: what it asks, what was asked of it and how far that is, with its chat a tap away.
 * [answering]: from the oldest question of all assistants through the others, under the name of the one
 * that asks, and then back.
 */
@OptIn(ExperimentalMaterial3AdaptiveApi::class)
@Composable
fun AssistantScreen(
    first: String,
    answering: Boolean,
    onBack: () -> Unit,
    onOpenFile: (machine: String, path: String, session: String) -> Unit,
    onOpenPort: (machine: String, port: Int) -> Unit,
    onOpenSession: (sessionId: String) -> Unit,
) {
    val vm: AssistantViewModel = koinViewModel(key = "assistant:$answering:$first") { parametersOf(first, answering) }
    val ui by vm.ui.collectAsStateWithLifecycle()
    DisposableEffect(vm) {
        vm.shown()
        onDispose { vm.left() }
    }
    LaunchedEffect(vm) { vm.done.collect { onBack() } }
    // The open question is open again after the app was stopped.
    var open by rememberSaveable { mutableStateOf<String?>(null) }
    remember(vm) { open?.let(vm::select) }
    LaunchedEffect(ui.board.current?.id, ui.board.loaded) { if (ui.board.loaded) open = ui.board.current?.id }
    val tab = rememberSaveable { mutableStateOf(BoardTab.ForYou) }
    val wide = calculatePaneScaffoldDirective(currentWindowAdaptiveInfo()).maxHorizontalPartitions > 1
    // Beside the page there is room for its first question; but one that comes takes the chat from nobody who reads it there.
    val beside = rememberSaveable { mutableStateOf(false) }
    LaunchedEffect(wide, ui.asking, ui.own.firstOrNull()?.id, ui.shown != null, beside.value) {
        if (!wide || ui.asking || ui.shown == null || beside.value) return@LaunchedEffect
        val next = ui.own.firstOrNull()
        if (next == null) beside.value = true else vm.select(next.id, own = false)
    }
    val toPage = !answering && !wide && ui.asking && tab.value == BoardTab.ForYou
    val id = ui.shown?.id
    if (id == null) {
        CenteredMessage("Loading…", null, loading = true)
        return
    }
    key(id) {
        val part = rememberAssistantPart(vm, ui, tab, beside, wide, onOpenFile, onOpenSession)
        SessionDetailScreen(id, { if (toPage) vm.select(null) else onBack() }, onOpenFile, onOpenPort, onOpenSession, assistant = part)
        BackPress(enabled = toPage) { vm.select(null) }
        BackPress(enabled = part.viewing != null) { part.viewing = null }
    }
}

/** What [SessionDetailScreen] shows of an assistant beside its chat. */
@Stable
class AssistantPart internal constructor(
    private val vm: AssistantViewModel,
    val ui: AssistantUi,
    tab: MutableState<BoardTab>,
    val wide: Boolean,
    viewing: MutableState<Int?>,
    private val actions: AnswerActions,
    /** The own-words field's, and that of the field for the assistant. */
    private val focus: ComposerFocus,
    private val tellFocus: ComposerFocus,
    /** That of the chat's. */
    internal val chatFocus: ComposerFocus,
    private val reading: Reading,
    private val about: MutableState<String?>,
    private val beside: MutableState<Boolean>,
    private val onFile: (machine: String, path: String, session: String) -> Unit,
    private val onOpenSession: (String) -> Unit,
    /** The permission prompts of the session whose wait is open. */
    private val desk: PromptDesk?,
    private val onSent: () -> Unit,
) {
    var tab by tab
        private set

    /** The picture open in the viewer. */
    var viewing by viewing

    val waiting: Int get() = ui.own.size + ui.others.size

    fun turn(list: String, to: Turn) {
        vm.turn(list, to)
    }

    /** A question has the screen, or its side of it. */
    val asking: Boolean get() = ui.asking

    /** The chat stands beside the page. */
    val chatBeside: Boolean get() = tab == BoardTab.Chat || !asking

    fun show(t: BoardTab) {
        viewing = null
        tab = t
        if (t == BoardTab.ForYou) beside.value = false
    }

    /** Where the session's fields let go of the keyboard, as a file opens. */
    fun leave() {
        focus.leave()
        tellFocus.leave()
    }

    /** What it asks and what was asked of it; on a narrow window the open question in its place. */
    @Composable
    internal fun Body(modifier: Modifier, links: LinkHandler, onOpenFile: (String) -> Unit, typing: Boolean, choices: Boolean) {
        if (asking && !wide) return Asked(modifier, links, onOpenFile, typing, choices)
        AssistantPage(ui, onSelect = { select(it) }, onAbout = {
            about.value = it
            tellFocus.request()
        }, onOpenChat = { show(BoardTab.Chat) }, onOpenSession = onOpenSession, modifier = modifier)
    }

    private fun select(id: String) {
        tab = BoardTab.ForYou
        vm.select(id)
    }

    @Composable
    private fun Asked(modifier: Modifier, links: LinkHandler, onOpenFile: (String) -> Unit, typing: Boolean, choices: Boolean) {
        val item = ui.board.current ?: return
        val now = rememberNow(counting(ui.board))
        var list by rememberSaveable { mutableStateOf(false) }
        Column(modifier.fillMaxSize()) {
            if (!typing || roomy()) QuestionHead(ui.board, item, now, onList = { list = true }, onStep = vm::step, onOpenSession = onOpenSession)
            Question(links, onOpenFile, typing, choices, Modifier.weight(1f))
        }
        if (list) Questions(now) { list = false }
    }

    @Composable
    private fun Question(links: LinkHandler, onOpenFile: (String) -> Unit, typing: Boolean, choices: Boolean, modifier: Modifier) {
        val item = ui.board.current ?: return
        desk?.let { return PromptBody(it, rememberNow(false), modifier) }
        val need = item.need
        QuestionBody(
            ui.board, item, links, vm::picture, { viewing = it }, onOpenFile, reading, typing, modifier, onOpenSession = onOpenSession,
            answers = when {
                need == null -> if (choices) ({ q -> Choices(ui.board, item, q, actions, focus, typing, reading, reading.pane) }) else null
                // Nothing takes an answer until it is read, nor where it says why not.
                need.read == null || need.read?.shut != null -> null
                need.read?.call != null -> ({ _ -> DialogCard(need, links) })
                else -> ({ q -> Choices(ui.board, item, q, actions, focus, typing, reading, reading.pane) })
            },
        )
    }

    /** The card of an open dialog, as the session's own screen has it. */
    @Composable
    private fun DialogCard(need: NeedShown, links: LinkHandler) {
        val call = need.read?.call ?: return
        Column(Modifier.testTag(NEED_DIALOG)) {
            QuestionCard(call, busy = false, onLink = links, onAnswer = { text, answers -> if (vm.answerDialog(text, answers)) onSent() })
        }
    }

    @OptIn(ExperimentalMaterial3Api::class)
    @Composable
    private fun Questions(now: Long, onClose: () -> Unit) {
        ModalBottomSheet(onDismissRequest = onClose, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true), modifier = Modifier.testTag(QUESTIONS_SHEET)) {
            QuestionList(ui.board, now, ui.board.current?.id, { id ->
                onClose()
                select(id)
            }, {})
        }
    }

    /** Under [Body]. [fill]: on the lower half of a fold that lies flat, with the choices. */
    @Composable
    internal fun Bottom(modifier: Modifier, typing: Boolean, fill: Boolean = false) {
        if (asking && !wide) Answers(modifier, typing, fill) else TellBar(ui, vm, about, tellFocus, actions, modifier, news = chatBeside)
    }

    /** An answer that can still be taken back, where something else has the place of [Bottom]. */
    @Composable
    internal fun Held() = NewsBars(ui.board, actions, heldOnly = true)

    @Composable
    internal fun Answers(modifier: Modifier, typing: Boolean, fill: Boolean = false, viewer: Boolean = false) = Column(modifier) {
        if (!typing) OfflineStrip(ui)
        // A session's wait has its answers under what it wrote, unless it is read or nothing takes one.
        val need = ui.board.current?.need
        // Under a picture there is no field where none would send: a dialog's card, or a wait that takes nothing.
        if (!(viewer && need != null && (need.read == null || need.read?.shut != null || need.read?.call != null))) AnswerArea(ui.board, actions, focus, typing, if (fill) Modifier.weight(1f) else Modifier, viewer = viewer, desk = desk, choices = reading.takeIf { fill && (need == null || need.read?.let { it.shut == null && it.call == null } == true) })
    }

    /** The open question beside the page. */
    @OptIn(ExperimentalMaterial3Api::class)
    @Composable
    internal fun QuestionSide(links: LinkHandler, onOpenFile: (String) -> Unit, typing: Boolean) {
        val item = ui.board.current ?: return
        val now = rememberNow(counting(ui.board))
        Scaffold(
            modifier = Modifier.testTag(QUESTION_PANE),
            topBar = { QuestionBar(ui.board, item, now, brief = typing && !roomy(), onOpenSession, onStep = vm::step) },
            bottomBar = { Answers(Modifier, typing) },
        ) { pad -> Question(links, onOpenFile, typing, choices = true, Modifier.padding(pad)) }
    }

    /** The picture open in the viewer in place of [content]. */
    @Composable
    internal fun PicturesOr(typing: Boolean, onOpenFile: (String) -> Unit, content: @Composable () -> Unit) {
        val q = ui.board.current?.question
        val at = viewing
        if (q == null || at == null || q.pictures.isEmpty()) return content()
        PictureViewer(
            q, at, vm::picture, vm::retryPicture, { viewing = it },
            // A picture lies where it was made; a page beside it is the question's.
            { path -> vm.madeBy(q, path)?.takeIf { q.pictures.any { p -> p.path == path } }?.let { onFile(it.machine, path, it.sessionId) } ?: onOpenFile(path) }, onOpenSession.takeIf { q.from?.session in ui.board.sessions }, { viewing = null },
            answers = { Answers(Modifier, typing, viewer = true) },
        )
    }
}

@Composable
private fun rememberAssistantPart(vm: AssistantViewModel, ui: AssistantUi, tab: MutableState<BoardTab>, beside: MutableState<Boolean>, wide: Boolean, onFile: (String, String, String) -> Unit, onOpenSession: (String) -> Unit): AssistantPart {
    val current = ui.board.current
    val picture = key(questionKey(current)) { rememberSaveable { mutableStateOf<Int?>(null) } }
    val reading = key(questionKey(current)) {
        var seen by rememberSaveable { mutableStateOf(false) }
        val scroll = rememberScrollState()
        remember(scroll) { Reading(Pane(scroll), seen) { seen = true } }
    }
    val about = rememberSaveable { mutableStateOf<String?>(null) }
    val focus = rememberComposerFocus()
    val tellFocus = rememberComposerFocus()
    val chatFocus = rememberComposerFocus()
    val haptics = rememberHaptics()
    val stays = tab.value == BoardTab.Chat || tellFocus.focused || chatFocus.focused
    LaunchedEffect(vm, stays) { vm.stay(stays) }
    val actions = remember(vm, picture) {
        fun taken(it: Boolean) = it.also { if (it) haptics.confirm() }
        AnswerActions(
            onPick = { _, o ->
                if (taken(vm.pick(o))) picture.value = null
            },
            onSay = { _, words -> taken(vm.say(words)) },
            words = vm::words,
            onType = vm::type,
            onUndo = {
                haptics.tap()
                vm.undo()
                tab.value = BoardTab.ForYou
            },
            onSend = {}, onBack = {}, onTakeBack = { vm.undo() },
            onAgain = { taken(vm.again()) },
            onSelect = vm::select,
            onNoticed = vm::noticed,
            onOpenChat = {
                picture.value = null
                tab.value = BoardTab.Chat
            },
            onToChat = {}, onDiscard = {}, onForget = {},
            onOpenSession = onOpenSession,
        )
    }
    val prompts: Prompts = koinInject()
    val desk = current?.prompt?.let { p -> PromptDesk(prompts, p.session, p.prompts, p.session.projectDir, haptics, onOpenSession = { onOpenSession(p.session.sessionId) }, putInChat = null) }
    return AssistantPart(vm, ui, tab, wide, picture, actions, focus, tellFocus, chatFocus, reading, about, beside, onFile, onOpenSession, desk) { haptics.confirm() }
}
