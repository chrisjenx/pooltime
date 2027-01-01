package dev.pooltime.ui.components

import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.calculateStartPadding
import androidx.compose.foundation.layout.calculateEndPadding
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.Density
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.unit.max
import dev.pooltime.ui.theme.Spacing
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import dev.pooltime.core.repo.SessionsRepository
import org.koin.compose.koinInject
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.PrInfo
import dev.pooltime.core.proto.UpdateProblem
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.repo.Link
import dev.pooltime.core.sessions.Group
import dev.pooltime.core.sessions.PrTone
import dev.pooltime.core.sessions.exited
import dev.pooltime.core.sessions.pulses
import dev.pooltime.ui.platform.reduceMotion
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import dev.pooltime.core.sessions.prTone
import dev.pooltime.core.sessions.doneButWorking
import dev.pooltime.core.sessions.stateGroup
import dev.pooltime.core.sessions.flagNote
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.repo.Dismissals
import dev.pooltime.core.util.nowMs
import androidx.compose.material3.SnackbarDuration
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.SnackbarResult
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.platform.testTag
import dev.pooltime.ui.platform.rememberBeingRemade
import androidx.lifecycle.compose.LifecycleStartEffect
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.launch
import dev.pooltime.ui.theme.LocalStatusColors
import org.koin.compose.koinInject
import dev.pooltime.core.repo.SettingsRepository
import androidx.compose.runtime.collectAsState

@Composable
fun stateColor(s: FleetSession): Color {
    val c = LocalStatusColors.current
    when (stateGroup(s)) {
        Group.NeedsInput -> return c.needsInput
        Group.Idle -> return c.muted
        Group.Scheduled -> return c.done
        else -> {}
    }
    return when (s.state) {
        SessionState.Blocked -> c.needsInput
        SessionState.Working, SessionState.Unknown -> c.working
        SessionState.Done -> if (doneButWorking(s)) c.working else c.done
        SessionState.Failed -> c.failed
        SessionState.Stopped -> c.muted
    }
}

/**
 * The state dot: pulses while the session works (one that needs its owner too, while it has other
 * work), hollow once its process has exited. Idle sessions and ones waiting on a scheduled wake-up
 * hold still.
 */
@Composable
fun StateGlyph(s: FleetSession, modifier: Modifier = Modifier, size: Int = 12) {
    val color = stateColor(s)
    // Working now (a turn, or work it started): a ring grows out of the dot and fades, like a ping,
    // so a running session stands out in the list. Still for idle, scheduled, waiting and finished.
    val live = pulses(s) && !reduceMotion()
    val fill = if (exited(s)) color.copy(alpha = 0.35f) else color
    if (!live) {
        Box(modifier.size(size.dp).clip(CircleShape).background(fill).semantics { stateDescription = "still" })
        return
    }
    val t = rememberInfiniteTransition(label = "pulse")
    val p by t.animateFloat(0f, 1f, infiniteRepeatable(tween(1400), RepeatMode.Restart), label = "p")
    Box(
        modifier.size(size.dp).semantics { stateDescription = "working" }.drawBehind {
            val r = this.size.minDimension / 2
            // The ring: from the dot's edge out to twice its radius, fading out.
            drawCircle(color, radius = r * (1f + p), alpha = 0.45f * (1f - p))
            drawCircle(color, radius = r * (0.85f + 0.15f * (1f - p)))
        },
    )
}

/** The dot of a session whose machine is offline: hollow and still, whatever it was doing. */
@Composable
fun OfflineGlyph(modifier: Modifier = Modifier, size: Int = 12) {
    val color = LocalStatusColors.current.muted
    Box(
        modifier.size(size.dp).clip(CircleShape)
            .border(1.5.dp, color, CircleShape)
            .semantics { stateDescription = "offline" },
    )
}

/** A session's machine is offline (or back and reconnecting): under the session's top bar. */
@Composable
fun OfflineBanner(text: String, modifier: Modifier = Modifier) {
    Surface(color = MaterialTheme.colorScheme.surfaceContainer, contentColor = MaterialTheme.colorScheme.onSurface, modifier = modifier.fillMaxWidth()) {
        Row(Modifier.padding(horizontal = Spacing.edge, vertical = Spacing.s), verticalAlignment = Alignment.CenterVertically) {
            OfflineGlyph()
            Spacer(Modifier.size(Spacing.s))
            Text(text, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 3)
        }
    }
}

@Composable
fun prColor(pr: PrInfo): Color {
    val c = LocalStatusColors.current
    return when (prTone(pr)) {
        PrTone.Merged -> c.merged
        PrTone.Attention -> c.needsInput
        PrTone.Passing -> c.done
        PrTone.Muted -> c.muted
    }
}

@Composable
fun Pill(text: String, color: Color, modifier: Modifier = Modifier, filled: Boolean = false) {
    Surface(
        modifier = modifier,
        shape = RoundedCornerShape(50),
        color = if (filled) color else color.copy(alpha = 0.14f),
        contentColor = if (filled) Color.White else color,
    ) {
        // One line, always: a pill that wraps at a large font scale reads as two broken words.
        Text(
            text,
            modifier = Modifier.padding(horizontal = Spacing.s, vertical = Spacing.xxs),
            style = MaterialTheme.typography.labelMedium,
            fontWeight = FontWeight.SemiBold,
            maxLines = 1,
            softWrap = false,
        )
    }
}

/** The session's Claude Code colour (`/color`) in this theme, or null when it has none. */
@Composable
fun sessionColor(s: FleetSession): Color? = s.color?.lowercase()?.let { LocalStatusColors.current.sessionColors[it] }

/** The width of a session's colour bar on the leading edge of its row. */
val SessionColorBarWidth = 6.dp

/**
 * A solid bar of [color] down the leading edge, the full height: the session's colour in the list,
 * easy to scan by. Nothing is drawn for a session without one (its row keeps the same insets).
 */
fun Modifier.sessionColorBar(color: Color?): Modifier =
    if (color == null) this else drawBehind {
        val w = SessionColorBarWidth.toPx()
        val x = if (layoutDirection == LayoutDirection.Rtl) size.width - w else 0f
        drawRect(color, topLeft = Offset(x, 0f), size = Size(w, size.height))
    }

/** The session's colour beside its name in a header: the list's bar, short and rounded. */
@Composable
fun SessionColorMark(s: FleetSession, modifier: Modifier = Modifier, height: Dp = 24.dp) {
    val color = sessionColor(s) ?: return
    Box(modifier.size(width = SessionColorBarWidth, height = height).clip(RoundedCornerShape(50)).background(color))
}

@Composable
fun CenteredMessage(
    title: String,
    body: String? = null,
    action: String? = null,
    onAction: (() -> Unit)? = null,
    loading: Boolean = false,
    /** A second, quieter thing to do. */
    other: String? = null,
    onOther: (() -> Unit)? = null,
) {
    // Scrolls when the space is short (landscape with the keyboard up, large fonts), centred otherwise.
    BoxWithConstraints(Modifier.fillMaxSize()) {
        val minHeight = if (constraints.hasBoundedHeight) maxHeight else 0.dp
        Column(
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.Center,
            modifier = Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).heightIn(min = minHeight).padding(Spacing.xxl),
        ) {
            val narrow = Modifier.widthIn(max = 420.dp)
            if (loading) {
                CircularProgressIndicator(strokeWidth = 3.dp)
                Spacer(Modifier.height(Spacing.xl))
            }
            Text(title, style = MaterialTheme.typography.titleLarge, textAlign = TextAlign.Center, modifier = narrow)
            if (body != null) {
                Spacer(Modifier.height(Spacing.s))
                Text(body, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, textAlign = TextAlign.Center, modifier = narrow)
            }
            if (action != null && onAction != null) {
                Spacer(Modifier.height(Spacing.xl))
                Button(onClick = onAction) { Text(action) }
            }
            if (other != null && onOther != null) TextButton(onClick = onOther) { Text(other) }
        }
    }
}

/** A thin banner under the top bar while the live stream is down. */
@Composable
fun LinkBanner(link: Link, onRetry: () -> Unit) {
    val (text, color) = when (link) {
        is Link.Reconnecting -> ("Reconnecting… " + (link.error?.message ?: "")).trim() to LocalStatusColors.current.needsInput
        is Link.Failed -> (link.error.message ?: "Disconnected") to MaterialTheme.colorScheme.error
        else -> return
    }
    Surface(color = color.copy(alpha = 0.12f), contentColor = color, modifier = Modifier.fillMaxWidth()) {
        Row(Modifier.padding(start = 16.dp, end = 4.dp, top = 2.dp, bottom = 2.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(text, style = MaterialTheme.typography.bodySmall, modifier = Modifier.weight(1f), maxLines = 3)
            TextButton(onClick = onRetry) { Text("Retry") }
        }
    }
}

/** Test tag: the bar of a failed update. */
const val UPDATE_BAR = "update-bar"

/**
 * An update that failed on one of the machines, in the server's words: over the session list. Nothing
 * here can run what it says, so it can be put away. Where a large font leaves few words to a line, the
 * button goes under the text.
 */
@Composable
fun UpdateBar(p: UpdateProblem, onDismiss: () -> Unit, modifier: Modifier = Modifier) {
    ActionBar(LocalStatusColors.current.needsInput, modifier.testTag(UPDATE_BAR), action = "Dismiss", onAction = onDismiss) {
        Text(p.title, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Medium)
        Text(p.body, style = MaterialTheme.typography.bodySmall)
    }
}

/** A bar over a list, in [color], with one button: beside the text, or under it where a large font leaves few words to a line. */
@Composable
fun ActionBar(color: Color, modifier: Modifier = Modifier, action: String, onAction: () -> Unit, text: @Composable () -> Unit) =
    ActionBar(color, modifier, actions = { TextButton(onClick = onAction) { Text(action, maxLines = 1) } }, text = text)

/** The same with [actions] of its own, and its words in [content]. */
@Composable
fun ActionBar(color: Color, modifier: Modifier = Modifier, content: Color = color, actions: @Composable () -> Unit, text: @Composable () -> Unit) {
    val said = @Composable { m: Modifier -> Column(m) { text() } }
    val dismiss = @Composable { m: Modifier -> Row(m, verticalAlignment = Alignment.CenterVertically) { actions() } }
    Surface(color = color.copy(alpha = 0.12f), contentColor = content, modifier = modifier.fillMaxWidth()) {
        BoxWithConstraints(Modifier.padding(start = Spacing.edge, end = Spacing.xs).padding(vertical = Spacing.xs)) {
            if (maxWidth / LocalDensity.current.fontScale < 260.dp) {
                Column {
                    said(Modifier.fillMaxWidth().padding(end = Spacing.m))
                    dismiss(Modifier.align(Alignment.End))
                }
            } else {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    said(Modifier.weight(1f))
                    dismiss(Modifier)
                }
            }
        }
    }
}

/** Test tags: the bar of a session with a flag, and its text (as a row's in the list). */
const val NEEDS_YOU_BAR = "needs-you-bar"
const val FLAG_TEXT = "flag-text"

/** The line of a row that says which session has its question. */
const val WITH_TEXT = "with-text"

/**
 * What the session needs its owner to do, in full, under the title: the words of the push that was
 * tapped, in the reconnect bar's look. Where a large font leaves few words to a line, the button
 * goes under the text. Text that would fill the screen scrolls, sooner over an open question's or
 * plan's card ([overCard]); how long it has waited stays in view.
 */
@Composable
fun NeedsYouBar(flag: NeedsYou, onDismiss: () -> Unit, modifier: Modifier = Modifier, overCard: Boolean = false) {
    val color = LocalStatusColors.current.needsInput
    // The age ticks without a new snapshot.
    var now by remember { mutableStateOf(nowMs()) }
    LaunchedEffect(flag.since) {
        while (true) {
            now = nowMs()
            delay(15_000)
        }
    }
    // Few lines over a card, as in landscape at a large font: all of it goes on one.
    val flat = overCard && with(LocalDensity.current) { LocalWindowInfo.current.containerSize.height.toDp() / fontScale } < 300.dp
    val most = if (flat) 48.dp else windowShare(if (overCard) 0.17f else 0.4f, max = Dp.Infinity)
    val said = @Composable { m: Modifier ->
        Box(m.heightIn(max = most).verticalScroll(rememberScrollState())) {
            Text("Needs you: ${flag.what}", Modifier.testTag(FLAG_TEXT), style = MaterialTheme.typography.bodyMedium)
        }
    }
    val note = @Composable { m: Modifier, lines: Int ->
        Text(flagNote(flag, now), m, style = MaterialTheme.typography.labelMedium, maxLines = lines, overflow = TextOverflow.Ellipsis)
    }
    val dismiss = @Composable { TextButton(onClick = onDismiss) { Text("Dismiss", maxLines = 1) } }
    Surface(color = color.copy(alpha = 0.12f), contentColor = color, modifier = modifier.fillMaxWidth().testTag(NEEDS_YOU_BAR)) {
        BoxWithConstraints(Modifier.padding(start = Spacing.edge, end = Spacing.xs).padding(vertical = if (flat) 0.dp else Spacing.xs)) {
            if (flat) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    said(Modifier.weight(3f))
                    note(Modifier.weight(2f, fill = false).padding(start = Spacing.m), 1)
                    dismiss()
                }
            } else if (maxWidth / LocalDensity.current.fontScale < 260.dp) {
                Column {
                    said(Modifier.fillMaxWidth().padding(end = Spacing.m))
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        note(Modifier.weight(1f), if (overCard) 2 else Int.MAX_VALUE)
                        dismiss()
                    }
                }
            } else {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Column(Modifier.weight(1f)) {
                        said(Modifier)
                        note(Modifier, Int.MAX_VALUE)
                    }
                    dismiss()
                }
            }
        }
    }
}

/**
 * The snackbars of a flag dismissed on this screen: what it was, with Undo while it is [held], and
 * why the server [refused] one. Leaving the screen, or the app, sends it at once ([onLeave]); a
 * screen made again because the phone was turned or folded offers the Undo for the time left.
 */
@Composable
fun DismissedFlag(held: Dismissals.Held?, refused: Flow<String>, snackbar: SnackbarHostState, onUndo: () -> Unit, onLeave: () -> Unit) {
    LaunchedEffect(held) {
        held ?: return@LaunchedEffect
        // Its time runs already: not behind another message.
        snackbar.currentSnackbarData?.dismiss()
        // Gone with [held], which has the time.
        val r = snackbar.showSnackbar("Dismissed: ${held.flag.what}", actionLabel = "Undo", duration = SnackbarDuration.Indefinite)
        if (r == SnackbarResult.ActionPerformed) onUndo()
    }
    val scope = rememberCoroutineScope()
    val remade = rememberBeingRemade()
    LifecycleStartEffect(refused) {
        // Only while on screen: a refusal that comes after is said by the next one.
        val said = scope.launch { refused.collect { snackbar.showSnackbar(it) } }
        onStopOrDispose {
            said.cancel()
            if (!remade()) onLeave()
        }
    }
}

/**
 * The fleet link as seen from screens without a live stream of their own (chat): when the
 * sessions stream cannot reach the server, chat cannot either, so say so before a send fails.
 */
@Composable
fun FleetLinkBanner() {
    val repo = koinInject<SessionsRepository>()
    val state by repo.state.collectAsStateWithLifecycle()
    LinkBanner(state.link) {
        repo.stop()
        repo.start()
    }
}

/** Haptic ticks that respect the user's setting. */
class Haptics(private val enabled: Boolean, private val fire: (HapticFeedbackType) -> Unit) {
    fun tap() {
        if (enabled) fire(HapticFeedbackType.TextHandleMove)
    }

    fun confirm() {
        if (enabled) fire(HapticFeedbackType.LongPress)
    }
}

@Composable
fun rememberHaptics(): Haptics {
    val settings by koinInject<SettingsRepository>().settings.collectAsState()
    val h = LocalHapticFeedback.current
    return Haptics(settings.haptics) { h.performHapticFeedback(it) }
}

@Composable
fun SectionLabel(text: String, modifier: Modifier = Modifier) {
    Text(
        text.uppercase(),
        modifier = modifier,
        style = MaterialTheme.typography.labelMedium,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        fontWeight = FontWeight.SemiBold,
    )
}

@Composable
fun Gap(h: Int) = Spacer(Modifier.height(h.dp))

val RowSpacing = Arrangement.spacedBy(Spacing.s)

/** The empty detail pane beside a list on a wide window, until something is picked. */
@Composable
fun DetailPlaceholder(text: String) {
    Box(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.surfaceContainerLow).padding(Spacing.xxl), contentAlignment = Alignment.Center) {
        Column(horizontalAlignment = Alignment.CenterHorizontally) {
            PoolMark(56.dp, ring = MaterialTheme.colorScheme.outlineVariant, wave = MaterialTheme.colorScheme.outline)
            Spacer(Modifier.height(16.dp))
            Text(text, style = MaterialTheme.typography.bodyLarge, color = MaterialTheme.colorScheme.onSurfaceVariant, textAlign = TextAlign.Center)
        }
    }
}

/**
 * The height of a top app bar whose title has [lines] lines (a title and its subtitle's): Material's
 * 64 dp (48 dp when [compact], while typing, D52) or what the text needs plus a margin, whichever is
 * taller. Material's bar grows to fit a taller title on its own, but then the lines touch its edges
 * and the content below; this keeps a margin at large font scales.
 */
@Composable
fun barHeight(lines: Int = 2, compact: Boolean = false): Dp {
    val t = MaterialTheme.typography
    val need = with(LocalDensity.current) {
        lineHeightDp(t.titleLarge) + (if (lines > 1) lineHeightDp(t.labelMedium) * (lines - 1) + Spacing.xs else 0.dp)
    } + Spacing.l
    val base = if (compact) 48.dp else TopAppBarDefaults.TopAppBarExpandedHeight
    return max(base, need)
}

/**
 * A line of [style] in dp. Under Android 14's non-linear font scaling the line height grows in
 * proportion to the font size (not by the smaller factor its own sp value would get).
 */
private fun Density.lineHeightDp(style: TextStyle): Dp = style.fontSize.toDp() * (style.lineHeight.value / style.fontSize.value)

/** A top bar title with an optional subtitle, of one line unless said; both ellipsize rather than wrap. */
@Composable
fun BarTitle(title: String, subtitle: String? = null, subtitleColor: Color = Color.Unspecified, subtitleLines: Int = 1) =
    BarTitle(title, AnnotatedString(subtitle.orEmpty()), subtitleColor, subtitleLines = subtitleLines)

/** The same with a styled subtitle of up to [subtitleLines] lines, and dots under the [underlined] part of it: it can be tapped. */
@Composable
fun BarTitle(title: String, subtitle: AnnotatedString, subtitleColor: Color = Color.Unspecified, underlined: IntRange? = null, subtitleLines: Int = 1) {
    val color = if (subtitleColor == Color.Unspecified) MaterialTheme.colorScheme.onSurfaceVariant else subtitleColor
    var layout by remember { mutableStateOf<TextLayoutResult?>(null) }
    Column {
        Text(title, maxLines = 1, overflow = TextOverflow.Ellipsis)
        if (subtitle.isNotEmpty()) {
            Text(
                subtitle,
                style = MaterialTheme.typography.labelMedium,
                color = color,
                maxLines = subtitleLines,
                overflow = TextOverflow.Ellipsis,
                onTextLayout = { layout = it },
                modifier = Modifier.drawBehind {
                    val l = layout ?: return@drawBehind
                    val part = underlined?.takeIf { it.last < l.layoutInput.text.length && l.getLineForOffset(it.last) == 0 } ?: return@drawBehind
                    val end = l.getBoundingBox(part.last).right.coerceAtMost(size.width)
                    val y = l.getLineBaseline(0) + 3.dp.toPx()
                    val dot = 1.dp.toPx()
                    drawLine(color, Offset(l.getBoundingBox(part.first).left, y), Offset(end, y), dot, pathEffect = PathEffect.dashPathEffect(floatArrayOf(dot, 2 * dot)))
                },
            )
        }
    }
}

/**
 * Scaffold padding for content that scrolls under the bottom system bar (edge to edge): the top and
 * sides of [pad] as padding; pass [bottomContentPadding] of the same [pad] to the list.
 */
@Composable
fun Modifier.scaffoldTopAndSides(pad: PaddingValues): Modifier {
    val dir = LocalLayoutDirection.current
    return this
        .padding(top = pad.calculateTopPadding(), start = pad.calculateStartPadding(dir), end = pad.calculateEndPadding(dir))
        .consumeWindowInsets(pad)
}

/** The bottom of [pad] (the navigation bar, or the bottom bar) plus [extra], as list content padding. */
fun bottomContentPadding(pad: PaddingValues, extra: Dp = 0.dp, horizontal: Dp = 0.dp, top: Dp = 0.dp): PaddingValues =
    PaddingValues(start = horizontal, end = horizontal, top = top, bottom = pad.calculateBottomPadding() + extra)
