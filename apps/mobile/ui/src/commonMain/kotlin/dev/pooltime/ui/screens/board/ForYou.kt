package dev.pooltime.ui.screens.board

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
import dev.pooltime.core.vm.BoardUi
import dev.pooltime.core.vm.BoardViewModel
import dev.pooltime.core.vm.Stand
import dev.pooltime.ui.components.BackPress
import dev.pooltime.ui.components.CenteredMessage
import dev.pooltime.ui.components.ComposerFocus
import dev.pooltime.ui.components.Haptics
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.components.barHeight
import dev.pooltime.ui.components.rememberComposerFocus
import dev.pooltime.ui.components.rememberResizableSplit
import dev.pooltime.ui.platform.rememberBeingRemade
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
    /** There is room for the list beside the question (or the chat). */
    val wide: Boolean,
    /** Nothing needs its owner, so the composer is back. */
    val calm: Boolean,
) {
    var tab by tab
        private set

    /** The picture open in the viewer. */
    var viewing by picture

    /** The list is open over the question (it stands beside it where there is room). */
    var listOpen by list

    /** On a wide window: the chat stands beside the list, not the question. */
    val chatBeside: Boolean get() = tab == BoardTab.Chat || beside.value || calm

    /** The chat is another place: an answer still held goes. */
    fun showChat() {
        vm.leave()
        viewing = null
        listOpen = false
        tab = BoardTab.Chat
    }

    fun showQuestions() {
        tab = BoardTab.ForYou
        beside.value = false
    }

    fun select(id: String) {
        vm.select(id)
        viewing = null
        listOpen = false
        showQuestions()
    }
}

@OptIn(ExperimentalMaterial3AdaptiveApi::class)
@Composable
fun rememberForYou(ui: BoardUi, vm: BoardViewModel, chatFocus: ComposerFocus): ForYou {
    val tab = rememberSaveable { mutableStateOf(BoardTab.ForYou) }
    val beside = rememberSaveable { mutableStateOf(false) }
    val list = rememberSaveable { mutableStateOf(false) }
    // A picture belongs to its question.
    val picture = rememberSaveable(ui.current?.id) { mutableStateOf<Int?>(null) }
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
    val forYou = remember(vm, picture, focus, wide, calm) { ForYou(vm, tab, beside, picture, list, focus, wide, calm) }
    // One that needs nothing was opened from the calm list: back there first.
    BackPress(enabled = ui.info != null && forYou.tab == BoardTab.ForYou && ui.asks.isEmpty() && ui.current != null && ui.current?.stand != Stand.Unsent) { vm.select(null) }
    return forYou
}

/** What the answers do, [putInChat] with the words of a question that is no longer asked. */
@Composable
fun rememberAnswerActions(vm: BoardViewModel, forYou: ForYou, haptics: Haptics, putInChat: (String) -> Unit): AnswerActions = AnswerActions(
    onPick = { q, o ->
        haptics.confirm()
        vm.pick(q, o)
    },
    onSay = { q, words ->
        haptics.confirm()
        vm.say(q, words)
    },
    words = vm::words,
    onType = vm::type,
    onUndo = {
        haptics.tap()
        vm.undo()
        forYou.showQuestions()
    },
    onAgain = {
        haptics.confirm()
        vm.again(it)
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

/** For you on a narrow window: one question, or the list where the composer is back ([dialog]: with the session's own question in it). */
@Composable
fun QuestionScreen(ui: BoardUi, vm: BoardViewModel, forYou: ForYou, links: LinkHandler, onOpenFile: (String) -> Unit, onOpenSession: (String) -> Unit, typing: Boolean, dialog: Boolean, modifier: Modifier = Modifier) {
    val now = rememberNow(counting(ui))
    Column(modifier.fillMaxSize()) {
        val item = ui.current
        when {
            !ui.loaded -> NoListYet(ui, vm::reload)
            dialog || forYou.calm || item == null -> QuestionList(ui, now, null, forYou::select, forYou::showChat, barShown = true, header = { ListLead(ui, dialog) })
            else -> {
                if (!typing) QuestionHead(ui, item, now, onList = { forYou.listOpen = true }, onStep = vm::step, onOpenSession = onOpenSession)
                QuestionBody(ui, item, links, vm::picture, { forYou.viewing = it }, onOpenFile, Modifier.weight(1f))
            }
        }
    }
}

/** The list beside the question on a wide window. */
@Composable
fun QuestionsPane(ui: BoardUi, vm: BoardViewModel, forYou: ForYou, modifier: Modifier = Modifier) {
    val now = rememberNow(counting(ui))
    Column(modifier.fillMaxSize()) {
        if (!ui.loaded) return@Column NoListYet(ui, vm::reload)
        val bottom = WindowInsets.navigationBars.only(WindowInsetsSides.Bottom).asPaddingValues()
        QuestionList(
            ui, now, ui.current?.id.takeIf { !forYou.chatBeside }, forYou::select, forYou::showChat, contentPadding = bottom, barShown = true,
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

/** The question picked in the list beside it, with its [answers] in the composer's place. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun QuestionPane(ui: BoardUi, vm: BoardViewModel, forYou: ForYou, links: LinkHandler, onOpenFile: (String) -> Unit, onOpenSession: (String) -> Unit, typing: Boolean, answers: @Composable () -> Unit) {
    val item = ui.current
    val now = rememberNow(counting(ui))
    Scaffold(
        modifier = Modifier.testTag(QUESTION_PANE),
        topBar = {
            if (item != null) TopAppBar(
                title = {
                    Column {
                        Text(if (item.stand == Stand.Asks) "Question ${placeOf(ui, item)}" else placeOf(ui, item), maxLines = 1)
                        if (!typing) AskerLine(ui, item, now, onOpenSession, room = 0.dp)
                    }
                },
                expandedHeight = barHeight(lines = if (typing || item.question == null) 1 else 2, compact = typing),
                colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
            )
        },
        bottomBar = answers,
    ) { pad ->
        when {
            !ui.loaded -> Box(Modifier.padding(pad))
            item != null -> QuestionBody(ui, item, links, vm::picture, { forYou.viewing = it }, onOpenFile, Modifier.padding(pad))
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
    SnackbarHost(snackbar, Modifier.align(Alignment.BottomCenter).safeDrawingPadding())
    }
}
