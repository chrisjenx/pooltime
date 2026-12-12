package dev.pooltime.ui.components

import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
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
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.repo.Link
import dev.pooltime.core.sessions.PrTone
import dev.pooltime.core.sessions.badgeRgb
import dev.pooltime.core.sessions.processAlive
import dev.pooltime.core.sessions.prTone
import dev.pooltime.ui.theme.LocalStatusColors
import org.koin.compose.koinInject
import dev.pooltime.core.repo.SettingsRepository
import androidx.compose.runtime.collectAsState

@Composable
fun stateColor(s: FleetSession): Color {
    val c = LocalStatusColors.current
    return when (s.state) {
        SessionState.Blocked -> c.needsInput
        SessionState.Working, SessionState.Unknown -> c.working
        SessionState.Done -> c.done
        SessionState.Failed -> c.failed
        SessionState.Stopped -> c.muted
    }
}

/** The state dot: pulses while the session works, hollow once its process has exited. */
@Composable
fun StateGlyph(s: FleetSession, modifier: Modifier = Modifier, size: Int = 12) {
    val color = stateColor(s)
    val live = processAlive(s) && (s.state == SessionState.Working || s.state == SessionState.Unknown)
    val pulse = if (live) {
        val t = rememberInfiniteTransition(label = "pulse")
        val a by t.animateFloat(0.35f, 1f, infiniteRepeatable(tween(900), RepeatMode.Reverse), label = "a")
        a
    } else {
        1f
    }
    val exited = !processAlive(s) && s.state != SessionState.Blocked
    Box(
        modifier.size(size.dp).alpha(pulse).clip(CircleShape)
            .background(if (exited) color.copy(alpha = 0.35f) else color),
    )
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
        Text(
            text,
            modifier = Modifier.padding(horizontal = 8.dp, vertical = 2.dp),
            style = MaterialTheme.typography.labelMedium,
            fontWeight = FontWeight.SemiBold,
        )
    }
}

/** Claude Code's agent colour behind a session name, when it has one. */
@Composable
fun NameBadge(s: FleetSession) {
    val rgb = s.color?.let(::badgeRgb) ?: return
    Box(Modifier.size(8.dp).clip(CircleShape).background(Color(0xFF000000 or rgb)))
}

@Composable
fun CenteredMessage(
    title: String,
    body: String? = null,
    action: String? = null,
    onAction: (() -> Unit)? = null,
    loading: Boolean = false,
) {
    Box(Modifier.fillMaxSize().padding(32.dp), contentAlignment = Alignment.Center) {
        Column(horizontalAlignment = Alignment.CenterHorizontally, modifier = Modifier.widthIn(max = 420.dp)) {
            if (loading) {
                CircularProgressIndicator(strokeWidth = 3.dp)
                Spacer(Modifier.height(20.dp))
            }
            Text(title, style = MaterialTheme.typography.titleLarge, textAlign = TextAlign.Center)
            if (body != null) {
                Spacer(Modifier.height(8.dp))
                Text(body, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, textAlign = TextAlign.Center)
            }
            if (action != null && onAction != null) {
                Spacer(Modifier.height(20.dp))
                Button(onClick = onAction) { Text(action) }
            }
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

val RowSpacing = Arrangement.spacedBy(8.dp)

/** The empty detail pane beside a list on a wide window, until something is picked. */
@Composable
fun DetailPlaceholder(text: String) {
    Box(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.surfaceContainerLow), contentAlignment = Alignment.Center) {
        Column(horizontalAlignment = Alignment.CenterHorizontally) {
            PoolMark(56.dp, ring = MaterialTheme.colorScheme.outlineVariant, wave = MaterialTheme.colorScheme.outline)
            Spacer(Modifier.height(16.dp))
            Text(text, style = MaterialTheme.typography.bodyLarge, color = MaterialTheme.colorScheme.onSurfaceVariant, textAlign = TextAlign.Center)
        }
    }
}
