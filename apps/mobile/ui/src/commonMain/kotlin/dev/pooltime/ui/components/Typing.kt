package dev.pooltime.ui.components

import androidx.compose.ui.graphics.luminance
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.ui.platform.testTag
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.clickable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.ui.draw.clip
import dev.pooltime.ui.theme.Spacing
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.adaptive.currentWindowAdaptiveInfo
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.FocusManager
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.Stable
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import dev.pooltime.core.util.nowMs
import kotlinx.coroutines.delay
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInWindow
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.navigationevent.NavigationEventInfo
import androidx.navigationevent.compose.NavigationBackHandler
import androidx.navigationevent.compose.rememberNavigationEventState

/** Whether the soft keyboard is up (to tighten the chrome around a composer, D52). */
@Composable
fun imeVisible(): Boolean = WindowInsets.ime.getBottom(LocalDensity.current) > 0

/**
 * A composer's focus, so the keyboard never comes back by itself. A text field that keeps the focus
 * after its keyboard was put away raises the keyboard again whenever its window gets the focus back
 * (back from the photo picker, another app, a dialog or menu, a file opened beside it). So:
 * putting the keyboard away also lets go of the field's focus; leaving the screen (a file, the
 * picker, the app going to the background) lets go too and remembers whether the user was typing;
 * coming back gives the focus (and the keyboard) back only then.
 */
@Stable
class ComposerFocus internal constructor(private val manager: FocusManager, private val resume: MutableState<Long>) {
    val requester = FocusRequester()
    var focused by mutableStateOf(false)
        internal set
    internal var ime by mutableStateOf(false)

    /** When the user last typed with the keyboard up (the keyboard starts hiding before a pause is seen). */
    internal var typingAt = 0L

    private val typing: Boolean get() = (focused && ime) || (focused && nowMs() - typingAt < TYPING_GRACE_MS)

    /** Leaving (opening a file, the photo picker, the app going away): drop the focus, remember if typing. */
    fun leave() {
        if (resume.value == 0L && typing) resume.value = nowMs()
        if (focused) manager.clearFocus(force = true)
    }

    /**
     * Back: the focus (and so the keyboard) returns only if the user was typing when they left, and
     * left a short while ago (coming back to a session hours later is not picking up the typing).
     */
    fun back() {
        val left = resume.value
        if (left == 0L) return
        resume.value = 0L
        if (nowMs() - left > RESUME_WINDOW_MS) return
        runCatching { requester.requestFocus() }
    }

    /** Take the focus (and raise the keyboard) now: text was put in the composer to edit. */
    fun request() {
        runCatching { requester.requestFocus() }
    }

    internal fun release() {
        if (focused) manager.clearFocus(force = true)
    }

    private companion object {
        const val TYPING_GRACE_MS = 800L
        const val RESUME_WINDOW_MS = 5 * 60_000L
    }
}

/** See [ComposerFocus]; pass it to the composer's field. */
@Composable
fun rememberComposerFocus(): ComposerFocus {
    val manager = LocalFocusManager.current
    val resume = rememberSaveable { mutableStateOf(0L) }
    val f = remember(manager) { ComposerFocus(manager, resume) }
    val ime = imeVisible()
    f.ime = ime
    if (ime && f.focused) f.typingAt = nowMs()
    // The keyboard was put away (back, the keyboard's own button) while the field kept the focus:
    // let go of it. A short wait lets a keyboard that is only switching (or a fold) come back first.
    var wasUp by remember { mutableStateOf(false) }
    LaunchedEffect(ime) {
        if (ime) {
            wasUp = true
        } else if (wasUp) {
            wasUp = false
            delay(350)
            f.release()
        }
    }
    LifecycleEventEffect(Lifecycle.Event.ON_PAUSE) { f.leave() }
    LifecycleEventEffect(Lifecycle.Event.ON_RESUME) { f.back() }
    // Back on this screen after it left composition (a file opened over it on a phone).
    LaunchedEffect(f) { f.back() }
    return f
}

/** Attach a [ComposerFocus] to a text field. */
fun Modifier.composerFocus(f: ComposerFocus?): Modifier =
    if (f == null) this else this.focusRequester(f.requester).onFocusChanged { f.focused = it.isFocused }

/**
 * [fraction] of the window's height above the keyboard, at most [max] and at least [min]: caps for
 * panels stacked over a conversation, so a phone in landscape (about 400 dp tall) keeps room for the
 * conversation and its top bar.
 */
@Composable
fun windowShare(fraction: Float, max: Dp, min: Dp = 72.dp): Dp {
    val density = LocalDensity.current
    val visible = LocalWindowInfo.current.containerSize.height - WindowInsets.ime.getBottom(density)
    val h = with(density) { (visible * fraction).toDp() }
    return h.coerceIn(min, max.coerceAtLeast(min))
}

/** Over the keyboard there is room for more than what is typed: not on a phone on its side. */
@Composable
fun roomy(): Boolean = windowShare(1f, max = Dp.Infinity) >= 320.dp

/** A composer can grow to this share of the window's height above the keyboard, then it scrolls (D52). */
private const val COMPOSER_MAX_FRACTION = 0.4f

/**
 * The text box of a composer, as in the Claude and ChatGPT apps: the full width, no outline or box,
 * small insets; it grows with its text up to 40 % of the window height above the keyboard, then
 * scrolls. [onExpand] (shown once there are a few lines) opens the full-screen editor on the same
 * text. The buttons go in a [ComposerActions] row under it.
 */
@Composable
fun ComposerField(
    value: TextFieldValue,
    onValue: (TextFieldValue) -> Unit,
    hint: String,
    enabled: Boolean,
    onExpand: (() -> Unit)?,
    modifier: Modifier = Modifier,
    focus: ComposerFocus? = null,
    /** How the text is drawn (attachments' tags as chips, say); the text itself is unchanged. */
    visualTransformation: VisualTransformation = VisualTransformation.None,
) {
    // Of the height above the keyboard: with the keyboard up (and large fonts) 40 % of the whole
    // window left the conversation a sliver.
    val maxHeight = windowShare(COMPOSER_MAX_FRACTION, max = Dp.Infinity, min = 96.dp)
    var lines by remember { mutableIntStateOf(1) }
    val expand = onExpand != null && lines >= 3
    Box(modifier.fillMaxWidth()) {
        BasicTextField(
            value = value,
            onValueChange = onValue,
            enabled = enabled,
            textStyle = MaterialTheme.typography.bodyLarge.copy(color = MaterialTheme.colorScheme.onSurface),
            cursorBrush = SolidColor(MaterialTheme.colorScheme.primary),
            keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
            onTextLayout = { lines = it.lineCount },
            visualTransformation = visualTransformation,
            modifier = Modifier.fillMaxWidth().heightIn(min = 36.dp, max = maxHeight).composerFocus(focus).testTag(COMPOSER_FIELD)
                .padding(start = Spacing.l, end = if (expand) 44.dp else Spacing.l, top = 10.dp, bottom = 2.dp),
            decorationBox = { inner ->
                Box(contentAlignment = Alignment.CenterStart) {
                    if (value.text.isEmpty()) {
                        Text(hint, style = MaterialTheme.typography.bodyLarge, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }
                    inner()
                }
            },
        )
        if (expand) {
            // Exactly as wide as the text's end padding, so it never sits over the text.
            Box(
                Modifier.align(Alignment.TopEnd).padding(top = Spacing.xs, end = Spacing.xs).size(40.dp).clip(CircleShape)
                    .clickable(onClick = onExpand).semantics { contentDescription = "Expand the editor" },
                contentAlignment = Alignment.Center,
            ) { Text("⤢", style = MaterialTheme.typography.titleMedium, color = MaterialTheme.colorScheme.onSurfaceVariant) }
        }
    }
}

/** Test tags of a composer's parts, for the layout tests. */
const val COMPOSER_FIELD = "composer-field"
const val COMPOSER_ACTIONS = "composer-actions"

/**
 * The slim row under a [ComposerField]: attach, the mic and extras at the [start], send at the [end].
 * Its buttons keep 48 dp touch targets; the row adds no padding of its own above or below them.
 */
@Composable
fun ComposerActions(start: @Composable RowScope.() -> Unit, end: @Composable RowScope.() -> Unit) {
    Row(
        Modifier.fillMaxWidth().padding(start = Spacing.xs, end = Spacing.s).testTag(COMPOSER_ACTIONS),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        start()
        Spacer(Modifier.weight(1f))
        end()
    }
}

/**
 * The full-screen editor for long replies (D52), on the same text and cursor as the composer it
 * came from. Closing it keeps the text in the composer; [onSend] sends from here.
 */
@Composable
fun FullScreenEditor(
    title: String,
    value: TextFieldValue,
    onValue: (TextFieldValue) -> Unit,
    canSend: Boolean,
    onSend: () -> Unit,
    onClose: () -> Unit,
    visualTransformation: VisualTransformation = VisualTransformation.None,
    fieldModifier: Modifier = Modifier,
) {
    Dialog(onDismissRequest = onClose, properties = fullScreenDialogProperties()) {
        dev.pooltime.ui.platform.SystemBarsEffect(dark = MaterialTheme.colorScheme.background.luminance() < 0.5f)
        Surface(color = MaterialTheme.colorScheme.background, modifier = Modifier.fillMaxSize()) {
            // safeDrawing: the status and navigation bars, a landscape cutout, and the keyboard.
            Column(Modifier.fillMaxSize().safeDrawingPadding()) {
                Row(Modifier.fillMaxWidth().padding(horizontal = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                    IconButton(onClick = onClose) { Icon(Icons.Default.Close, "Close the editor") }
                    Text(title, style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f), maxLines = 1, overflow = TextOverflow.Ellipsis)
                    TextButton(onClick = onSend, enabled = canSend) { Text("Send") }
                }
                val focus = remember { FocusRequester() }
                LaunchedEffect(Unit) { focus.requestFocus() }
                BasicTextField(
                    value = value,
                    onValueChange = onValue,
                    textStyle = MaterialTheme.typography.bodyLarge.copy(color = MaterialTheme.colorScheme.onSurface),
                    cursorBrush = SolidColor(MaterialTheme.colorScheme.primary),
                    keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
                    visualTransformation = visualTransformation,
                    modifier = fieldModifier.fillMaxSize().padding(horizontal = 16.dp, vertical = 8.dp).focusRequester(focus),
                )
            }
        }
    }
}

/**
 * Tabletop posture (a foldable half open and lying flat, D47): [top] above the fold and [bottom]
 * (the composer) below it, so the conversation is read on the upright half and typed on the flat
 * half. Anywhere else: [normal].
 */
@Composable
fun TabletopSplit(
    normal: @Composable () -> Unit,
    top: @Composable () -> Unit,
    bottom: @Composable () -> Unit,
) {
    val posture = currentWindowAdaptiveInfo().windowPosture
    val hinge = posture.hingeList.firstOrNull { !it.isVertical && it.isSeparating }
    if (!posture.isTabletop || hinge == null) {
        normal()
        return
    }
    var originY by remember { mutableIntStateOf(0) }
    val density = LocalDensity.current
    val above = with(density) { (hinge.bounds.top - originY).coerceAtLeast(0f).toDp() }
    val gap = with(density) { hinge.bounds.height.toDp() }
    Column(Modifier.fillMaxSize().onGloballyPositioned { originY = it.positionInWindow().y.toInt() }) {
        Box(Modifier.fillMaxWidth().height(above)) { top() }
        Spacer(Modifier.height(gap))
        Box(Modifier.fillMaxWidth().weight(1f)) { bottom() }
    }
}

/**
 * Back (system back, predictive back, iOS swipe) closes something on this screen first while
 * [enabled], such as an open search (D49). Composed last wins, like any back handler.
 */
@Composable
fun BackPress(enabled: Boolean, onBack: () -> Unit) {
    val state = rememberNavigationEventState(NavigationEventInfo.None)
    NavigationBackHandler(state = state, isBackEnabled = enabled, onBackCompleted = onBack)
}

/** A dialog that covers the whole window, status bar included (Android draws it edge to edge). */
expect fun fullScreenDialogProperties(): DialogProperties

/** Focus this field (and so raise the keyboard) when it first appears: a search box opened by a tap. */
@Composable
fun Modifier.focusOnShow(): Modifier {
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { focus.requestFocus() }
    return focusRequester(focus)
}
