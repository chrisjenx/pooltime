package dev.pooltime.ui.screens

import dev.pooltime.ui.components.BarTitle
import dev.pooltime.ui.components.barHeight
import dev.pooltime.ui.components.bottomContentPadding
import dev.pooltime.ui.components.scaffoldTopAndSides
import dev.pooltime.ui.theme.Spacing
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.pooltime.core.pool.AccountView
import dev.pooltime.core.pool.Bar
import dev.pooltime.core.pool.BurnWeek
import dev.pooltime.core.pool.Health
import dev.pooltime.core.pool.PoolSummary
import dev.pooltime.core.vm.PoolViewModel
import dev.pooltime.ui.components.CenteredMessage
import dev.pooltime.ui.screens.board.rememberNow
import dev.pooltime.ui.theme.LocalStatusColors
import org.koin.compose.viewmodel.koinViewModel

/** The pool: accounts, this week's use and how long it lasts. Fetched on show and on pull. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun PoolScreen() {
    val vm: PoolViewModel = koinViewModel()
    val ui by vm.ui.collectAsStateWithLifecycle()
    val now = rememberNow(counting = false)
    LifecycleResumeEffect(vm) {
        vm.refresh()
        onPauseOrDispose { }
    }
    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    val sub = when {
                        ui.loading && ui.summary == null -> "loading…"
                        ui.updatedAt != null -> "updated " + ago(ui.updatedAt!!, now)
                        else -> null
                    }
                    BarTitle("Pool", sub)
                },
                expandedHeight = barHeight(),
                colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
            )
        },
    ) { pad ->
        Box(Modifier.scaffoldTopAndSides(pad).fillMaxSize()) {
            val s = ui.summary
            when {
                s == null && ui.unavailable -> CenteredMessage("Pool status is not available", ui.error)
                s == null && ui.error != null -> CenteredMessage("Could not load the pool", ui.error, action = "Retry", onAction = vm::refresh)
                s == null -> CenteredMessage("Loading the pool", loading = true)
                else -> PullToRefreshBox(isRefreshing = ui.loading, onRefresh = vm::refresh, modifier = Modifier.fillMaxSize()) {
                    PoolContent(s, ui.error, pad)
                }
            }
        }
    }
}

@Composable
private fun PoolContent(s: PoolSummary, error: String?, pad: PaddingValues) {
    LazyColumn(
        contentPadding = bottomContentPadding(pad, extra = Spacing.l, horizontal = Spacing.l, top = Spacing.l),
        verticalArrangement = Arrangement.spacedBy(Spacing.m),
        modifier = Modifier.fillMaxSize(),
    ) {
        if (error != null) item("error") {
            Text(error, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
        }
        item("summary") { SummaryCard(s) }
        if (s.weeks.isNotEmpty()) item("weeks") { WeeksCard(s.weeks) }
        item("accounts-title") {
            Text("Accounts", style = MaterialTheme.typography.titleMedium, modifier = Modifier.padding(top = 8.dp, start = 4.dp))
        }
        items(s.accounts, key = { it.id }) { AccountCard(it) }
    }
}

@Composable
private fun healthColor(h: Health): Color {
    val c = LocalStatusColors.current
    return when (h) {
        Health.Good -> c.done
        Health.Warn -> c.needsInput
        Health.Bad -> c.failed
    }
}

@Composable
private fun SummaryCard(s: PoolSummary) {
    Card(colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainer)) {
        Column(Modifier.padding(16.dp).fillMaxWidth()) {
            Text(s.runway, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold, color = healthColor(s.runwayHealth))
            Spacer(Modifier.height(12.dp))
            Text(s.used, style = MaterialTheme.typography.bodyMedium)
            Spacer(Modifier.height(6.dp))
            LinearProgressIndicator(
                progress = { s.usedFraction.toFloat() },
                modifier = Modifier.fillMaxWidth().height(8.dp).clip(RoundedCornerShape(4.dp)),
                drawStopIndicator = {},
            )
            Spacer(Modifier.height(6.dp))
            Text(s.left + " (7-day windows, reset per account)", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Spacer(Modifier.height(12.dp))
            Text(s.available, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            if (s.attention != null) {
                Text(s.attention!!, style = MaterialTheme.typography.bodyMedium, color = LocalStatusColors.current.needsInput, fontWeight = FontWeight.Medium)
            }
        }
    }
}

/** Subscriptions used per week, the current week last. */
@Composable
private fun WeeksCard(weeks: List<BurnWeek>) {
    val max = weeks.maxOf { it.subsUsed }.coerceAtLeast(0.1)
    val label = weeks.joinToString(", ") { "${it.week}: ${(it.subsUsed * 10).toInt() / 10.0}" }
    Card(colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainer)) {
        Column(Modifier.padding(16.dp).fillMaxWidth()) {
            Text("Subscriptions used per week", style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Spacer(Modifier.height(10.dp))
            Row(
                Modifier.fillMaxWidth().height(72.dp).semantics { contentDescription = label },
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalAlignment = Alignment.Bottom,
            ) {
                weeks.forEachIndexed { i, w ->
                    val last = i == weeks.lastIndex
                    Box(
                        Modifier.weight(1f).fillMaxHeight((w.subsUsed / max).toFloat().coerceIn(0.03f, 1f))
                            .clip(RoundedCornerShape(topStart = 3.dp, topEnd = 3.dp))
                            .background(if (last) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.primary.copy(alpha = 0.35f)),
                    )
                }
            }
            Spacer(Modifier.height(4.dp))
            Row(Modifier.fillMaxWidth()) {
                Text(weeks.first().week, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.weight(1f))
                Text("this week", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
    }
}

@Composable
private fun AccountCard(a: AccountView) {
    Card(colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainerLow)) {
        Column(Modifier.padding(16.dp).fillMaxWidth()) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Box(Modifier.size(10.dp).clip(CircleShape).background(healthColor(a.health)))
                Spacer(Modifier.width(10.dp))
                Text(a.id, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
                Spacer(Modifier.width(Spacing.s))
                Text(listOfNotNull(a.provider.takeIf { it != "anthropic" }, a.plan).joinToString(" · "), style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1)
            }
            Spacer(Modifier.height(Spacing.xs))
            // One text, so a long detail wraps under the state instead of being squeezed beside it.
            val health = healthColor(a.health)
            Text(
                buildAnnotatedString {
                    withStyle(SpanStyle(color = health, fontWeight = FontWeight.Medium)) { append(a.label) }
                    if (a.detail != null) append(" · " + a.detail)
                    if (a.inFlight > 0) append(" · ${a.inFlight} in flight")
                },
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            a.bars.forEach { UsageBar(it) }
        }
    }
}

@Composable
private fun UsageBar(b: Bar) {
    val colors = LocalStatusColors.current
    val color = when {
        b.used >= 0.9 -> colors.failed
        b.used >= 0.7 -> colors.needsInput
        else -> MaterialTheme.colorScheme.primary
    }
    Column(Modifier.padding(top = 10.dp)) {
        // Wraps (the reset time goes under the label) rather than squeezing the label at large fonts.
        FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            Text(b.label, style = MaterialTheme.typography.labelMedium, modifier = Modifier.padding(end = Spacing.s))
            Text("${percent(b.used)} %" + (b.reset?.let { " · $it" } ?: ""), style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        Spacer(Modifier.height(4.dp))
        LinearProgressIndicator(
            progress = { b.used.toFloat() },
            color = color,
            modifier = Modifier.fillMaxWidth().height(6.dp).clip(RoundedCornerShape(3.dp)),
            drawStopIndicator = {},
        )
    }
}

/** Whole percent of [part], rounded down, but 0.29 is 29. */
internal fun percent(part: Double): Int = (part * 100 + 1e-6).toInt()

private fun ago(at: Long, now: Long): String {
    val s = (now - at) / 1000
    return when {
        s < 60 -> "just now"
        s < 3600 -> "${s / 60} min ago"
        else -> "${s / 3600} h ago"
    }
}
