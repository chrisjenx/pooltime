package dev.pooltime.ui.screens.board

import dev.pooltime.ui.components.roomy
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material3.adaptive.ExperimentalMaterial3AdaptiveApi
import androidx.compose.material3.adaptive.currentWindowAdaptiveInfo
import androidx.compose.material3.adaptive.layout.AnimatedPane
import androidx.compose.material3.adaptive.layout.ListDetailPaneScaffold
import androidx.compose.material3.adaptive.layout.PaneAdaptedValue
import androidx.compose.material3.adaptive.layout.ThreePaneScaffoldValue
import androidx.compose.material3.adaptive.layout.calculatePaneScaffoldDirective
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleStartEffect
import dev.pooltime.core.board.Unsent
import dev.pooltime.core.vm.BoardItem
import dev.pooltime.core.vm.BoardUi
import dev.pooltime.core.vm.BoardViewModel
import dev.pooltime.core.vm.Stand
import dev.pooltime.ui.components.BackPress
import dev.pooltime.ui.components.CenteredMessage
import dev.pooltime.ui.components.ComposerFocus
import dev.pooltime.ui.components.Haptics
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.components.barHeight
import dev.pooltime.ui.components.floats
import dev.pooltime.ui.components.rememberComposerFocus
import dev.pooltime.ui.components.rememberResizableSplit
import dev.pooltime.ui.platform.rememberBeingRemade
import dev.pooltime.ui.screens.prompt.CALL_LEAST
import dev.pooltime.ui.screens.prompt.GiveWay
import dev.pooltime.ui.screens.prompt.PromptBody
import dev.pooltime.ui.screens.prompt.PromptDesk
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Spacing

/** Test tags of the pane with the question shown, and of the list opened over it. */
const val QUESTION_PANE = "board-question-pane"
const val QUESTIONS_SHEET = "board-sheet"

/** Where the owner is in a session with a board. */
@Stable
class ForYou internal constructor(
    private val vm: BoardViewModel,
    tab: MutableState<BoardTab>,
    private val beside: MutableState<Boolean>,
    picture: MutableState<Int?>,
    list: MutableState<Boolean>,
    /** The own-words field's. */
    val focus: ComposerFocus,
    past: MutableState<String?>,
    /** There is room for the list beside the question (or the chat). */
    val wide: Boolean,
    /** Nothing needs its owner, so the composer is back. */
    val calm: Boolean,
    /** How far the question shown was read. */
    internal val reading: Reading,
) {
    var tab by tab
        private set

    /** The picture open in the viewer. */
    var viewing by picture

    /** The list is open over the question (it stands beside it where there is room). */
    var listOpen by list

    /** The question they opened though the session's own comes first, by id. */
    private var pastIt by past

    /** The question shown was opened though the session has one of its own open. */
    val past: Boolean get() = pastIt != null && pastIt == vm.ui.value.current?.id

    /** Back to the session's own question. */
    fun toDialog() {
        pastIt = null
    }

    /** On a wide window: the chat stands beside the list, not the question. */
    val chatBeside: Boolean get() = tab == BoardTab.Chat || beside.value || calm

    /** The chat is another place: an answer still held goes. */
    fun showChat() {
        vm.leave()
        viewing = null
        listOpen = false
        pastIt = null
        tab = BoardTab.Chat
    }

    fun showQuestions() {
        tab = BoardTab.ForYou
        beside.value = false
    }

    /** One item on or back ([by] 1 or -1). */
    fun step(by: Int) {
        val items = vm.ui.value.items
        items.getOrNull(items.indexOfFirst { it.id == vm.ui.value.current?.id } + by)?.let { select(it.id) }
    }

    fun select(id: String) {
        vm.select(id)
        pastIt = id
        viewing = null
        listOpen = false
        showQuestions()
    }
}

@OptIn(ExperimentalMaterial3AdaptiveApi::class)
@Composable
fun rememberForYou(ui: BoardUi, vm: BoardViewModel, chatFocus: ComposerFocus, dialog: String?): ForYou {
    val tab = rememberSaveable { mutableStateOf(BoardTab.ForYou) }
    val beside = rememberSaveable { mutableStateOf(false) }
    val list = rememberSaveable { mutableStateOf(false) }
    // The question shown is again after the app was stopped. What is saved for one is under its own
    // key: the inputs of rememberSaveable are not looked at when it is restored.
    var shown by rememberSaveable { mutableStateOf<String?>(null) }
    remember(vm) { vm.restore(shown) }
    LaunchedEffect(ui.loaded, ui.current?.id) { if (ui.loaded) shown = ui.current?.id }
    // A picture belongs to its question.
    val picture = key(questionKey(ui.current)) { rememberSaveable { mutableStateOf<Int?>(null) } }
    val past = key(dialog) { rememberSaveable { mutableStateOf<String?>(null) } }
    // So is how far it was read, and it starts at its top.
    val reading = key(questionKey(ui.current)) {
        var seen by rememberSaveable { mutableStateOf(false) }
        val scroll = rememberScrollState()
        remember(scroll) { Reading(Pane(scroll), seen) { seen = true } }
    }
    val focus = rememberComposerFocus()
    val wide = calculatePaneScaffoldDirective(currentWindowAdaptiveInfo()).maxHorizontalPartitions > 1
    // A question that comes while they type in the composer doesn't take it away.
    val was = remember { BooleanArray(1) }
    val calm = ui.calm || (was[0] && chatFocus.focused)
    SideEffect { was[0] = calm }
    // Nor does it take the chat from beside the list: they are reading it.
    LaunchedEffect(calm) { if (calm) beside.value = true }
    val remade = rememberBeingRemade()
    LifecycleStartEffect(vm) {
        onStopOrDispose { if (!remade()) vm.leave() }
    }
    val forYou = remember(vm, picture, past, focus, wide, calm, reading) { ForYou(vm, tab, beside, picture, list, focus, past, wide, calm, reading) }
    // One that needs nothing was opened from the calm list: back there first.
    BackPress(enabled = dialog != null && forYou.past && forYou.tab == BoardTab.ForYou) { forYou.toDialog() }
    BackPress(enabled = ui.info != null && forYou.tab == BoardTab.ForYou && ui.asks.isEmpty() && ui.current != null && ui.current?.stand != Stand.Unsent) { vm.select(null) }
    // What is shown finished has the question's place, and the pictures' too.
    LaunchedEffect(ui.finished != null) { if (ui.finished != null) forYou.viewing = null }
    BackPress(enabled = ui.finished != null && forYou.tab == BoardTab.ForYou) { vm.back() }
    return forYou
}

/** Which question an item is: what was typed, folded or opened for one is no other's. */
internal fun questionKey(item: BoardItem?): String? = item?.let { "${it.id}@${it.question?.at}:${it.prompt?.prompts?.first?.digest ?: it.asked}" }

/** What the answers do, [putInChat] with the words of a question that is no longer asked. */
@Composable
fun rememberAnswerActions(vm: BoardViewModel, forYou: ForYou, haptics: Haptics, onOpenSession: (String) -> Unit, putInChat: (String) -> Unit): AnswerActions = AnswerActions(
    onPick = { q, o ->
        if (vm.pick(q, o)) haptics.confirm()
    },
    onSay = { q, words ->
        vm.say(q, words).also { if (it) haptics.confirm() } || vm.ui.value.run { finished != null || finishing }
    },
    words = vm::words,
    onType = vm::type,
    onUndo = {
        haptics.tap()
        vm.undo()
        forYou.showQuestions()
    },
    onSend = {
        if (vm.send()) haptics.confirm()
    },
    onBack = {
        haptics.tap()
        vm.back()
    },
    onTakeBack = {
        haptics.tap()
        vm.takeBack(it)
    },
    onAgain = {
        if (vm.again(it)) haptics.confirm()
    },
    onSelect = forYou::select,
    onNoticed = vm::noticed,
    onOpenChat = forYou::showChat,
    onToChat = { u: Unsent ->
        // In the composer (and its draft) first, then gone from here.
        putInChat(u.words)
        vm.discard(u)
        forYou.showChat()
    },
    onDiscard = vm::discard,
    onForget = vm::forget,
    onOpenSession = onOpenSession,
)

/** Before the list was read for the first time. */
@Composable
private fun NoListYet(ui: BoardUi, onRetry: () -> Unit) {
    val error = ui.error
    when {
        ui.offline -> CenteredMessage("Offline", "The questions load once this phone reaches ${ui.machine.ifBlank { "the session's machine" }}.")
        error != null -> CenteredMessage("Couldn't load the questions", error, "Try again", onRetry)
        else -> CenteredMessage("Loading…", null, loading = true)
    }
}

/** What leads the list where no question is picked: that nothing waits, or that the session's own dialog comes first. */
@Composable
private fun ListLead(ui: BoardUi, dialog: Boolean) {
    if (!dialog) return CalmHeader(ui)
    Text(
        "${ui.name}’s own question comes first, then these",
        style = MaterialTheme.typography.titleMedium,
        fontWeight = FontWeight.SemiBold,
        color = LocalStatusColors.current.needsInput,
        modifier = Modifier.padding(horizontal = Spacing.edge, vertical = Spacing.m),
    )
}

/**
 * For you on a narrow window: one question, or the list where the composer is back ([dialog]: with the
 * session's own question in it). [answers]: null where the choices stand somewhere else. [bars]: the
 * screen's own, where a prompt is shown; they give way to it.
 */
@Composable
fun QuestionScreen(ui: BoardUi, vm: BoardViewModel, forYou: ForYou, links: LinkHandler, onOpenFile: (String) -> Unit, onOpenSession: (String) -> Unit, desk: PromptDesk?, typing: Boolean, dialog: Boolean, answers: AnswerActions?, modifier: Modifier = Modifier, bars: @Composable () -> Unit = {}) {
    val now = rememberNow(counting(ui))
    Column(modifier.fillMaxSize()) {
        val item = ui.current
        when {
            !ui.loaded -> NoListYet(ui, vm::reload)
            dialog || forYou.calm || item == null -> QuestionList(ui, now, null, forYou::select, forYou::showChat, barShown = true, header = { ListLead(ui, dialog) })
            else -> {
                val head = @Composable { if (!typing || roomy()) QuestionHead(ui, item, now, onList = { forYou.listOpen = true }, onStep = forYou::step, onOpenSession = onOpenSession) }
                if (desk != null) return@Column GiveWay(desk.ui.first?.id, CALL_LEAST, bars = bars, head = head) { PromptBody(desk, now) }
                val alone = alone(ui, item)
                if (!alone) head()
                Question(ui, vm, forYou, item, links, onOpenFile, onOpenSession, typing, answers, now.takeIf { alone }, Modifier.weight(1f))
            }
        }
    }
}

/** The question shown with its choices; [now] where the line that says who asks leads it. */
@Composable
private fun Question(ui: BoardUi, vm: BoardViewModel, forYou: ForYou, item: BoardItem, links: LinkHandler, onOpenFile: (String) -> Unit, onOpenSession: (String) -> Unit, typing: Boolean, answers: AnswerActions?, now: Long?, modifier: Modifier) = ui.finished?.let { SaidBody(it, links, modifier, lead = now?.let { { AskerLine(ui, item, it, onOpenSession, room = 6.dp) } }) } ?: QuestionBody(
    ui, item, links, vm::picture, { forYou.viewing = it }, onOpenFile, forYou.reading, typing, modifier,
    lead = now?.let { { AskerLine(ui, item, it, onOpenSession, room = 6.dp) } },
    answers = answers?.let { a -> { q -> Choices(ui, item, q, a, forYou.focus, typing, forYou.reading, forYou.reading.pane) } },
)

/** The list beside the question on a wide window. */
@Composable
fun QuestionsPane(ui: BoardUi, vm: BoardViewModel, forYou: ForYou, modifier: Modifier = Modifier) {
    val now = rememberNow(counting(ui))
    Column(modifier.fillMaxSize()) {
        if (!ui.loaded) return@Column NoListYet(ui, vm::reload)
        val bottom = WindowInsets.navigationBars.only(WindowInsetsSides.Bottom).asPaddingValues()
        QuestionList(
            ui, now, ui.current?.id.takeIf { !forYou.chatBeside || forYou.past }, forYou::select, forYou::showChat, contentPadding = bottom, barShown = true, beside = true,
            header = if (forYou.calm) { { CalmHeader(ui) } } else null,
        )
    }
}

/** The list over the question on a narrow window. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun QuestionsSheet(ui: BoardUi, forYou: ForYou) {
    ModalBottomSheet(onDismissRequest = { forYou.listOpen = false }, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true), modifier = Modifier.testTag(QUESTIONS_SHEET)) {
        QuestionList(ui, rememberNow(counting(ui)), ui.current?.id, forYou::select, forYou::showChat, contentPadding = PaddingValues(bottom = Spacing.l))
    }
}

/** The question picked in the list beside it, with [bottom] in the composer's place. [answers]: null where the choices stand there too. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun QuestionPane(ui: BoardUi, vm: BoardViewModel, forYou: ForYou, links: LinkHandler, onOpenFile: (String) -> Unit, onOpenSession: (String) -> Unit, desk: PromptDesk?, typing: Boolean, answers: AnswerActions?, bottom: @Composable () -> Unit) {
    val item = ui.current
    val now = rememberNow(counting(ui))
    val alone = item != null && alone(ui, item)
    val brief = typing && !roomy()
    Scaffold(
        modifier = Modifier.testTag(QUESTION_PANE),
        topBar = {
            if (item != null && !alone) TopAppBar(
                title = {
                    Column {
                        Text(if (item.stand == Stand.Asks) "Question ${placeOf(ui, item)}" else placeOf(ui, item), maxLines = 1)
                        if (!brief) AskerLine(ui, item, now, onOpenSession, room = 0.dp)
                    }
                },
                expandedHeight = barHeight(lines = if (brief || (item.question == null && item.prompt == null)) 1 else 2, compact = brief),
                colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
            )
        },
        bottomBar = bottom,
    ) { pad ->
        when {
            !ui.loaded -> Box(Modifier.padding(pad))
            desk != null -> PromptBody(desk, now, Modifier.padding(pad))
            item != null -> Question(ui, vm, forYou, item, links, onOpenFile, onOpenSession, typing, answers, now.takeIf { alone }, Modifier.padding(pad))
        }
    }
}

/** The picture open in the viewer in place of [content]; back closes it. */
@Composable
fun PicturesOr(ui: BoardUi, vm: BoardViewModel, forYou: ForYou, onOpenFile: (String) -> Unit, onOpenSession: (String) -> Unit, answers: (@Composable () -> Unit)?, content: @Composable () -> Unit) {
    val q = ui.current?.question
    val at = forYou.viewing
    val open = q != null && at != null && q.pictures.isNotEmpty()
    if (open) {
        PictureViewer(q!!, at!!, vm::picture, vm::retryPicture, { forYou.viewing = it }, onOpenFile, onOpenSession.takeIf { q.from?.session in ui.sessions }, { forYou.viewing = null }, answers = answers)
    } else {
        content()
    }
    BackPress(enabled = open) { forYou.viewing = null }
}

/** The list and what is picked in it side by side, with the app's own handle between them. */
@OptIn(ExperimentalMaterial3AdaptiveApi::class)
@Composable
fun BoardPanes(snackbar: SnackbarHostState, list: @Composable () -> Unit, detail: @Composable () -> Unit) {
    val split = rememberResizableSplit()
    Box(Modifier.fillMaxSize()) {
    ListDetailPaneScaffold(
        directive = calculatePaneScaffoldDirective(currentWindowAdaptiveInfo()),
        value = ThreePaneScaffoldValue(primary = PaneAdaptedValue.Expanded, secondary = PaneAdaptedValue.Expanded, tertiary = PaneAdaptedValue.Hidden),
        listPane = { AnimatedPane { list() } },
        detailPane = { AnimatedPane { detail() } },
        paneExpansionDragHandle = split.handle,
        paneExpansionState = split.state,
    )
    SnackbarHost(snackbar, Modifier.align(Alignment.BottomCenter).safeDrawingPadding().floats())
    }
}
