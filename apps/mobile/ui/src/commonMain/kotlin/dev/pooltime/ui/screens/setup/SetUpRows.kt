package dev.pooltime.ui.screens.setup

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.pooltime.core.lists.Begun
import dev.pooltime.core.lists.SettingUp
import dev.pooltime.core.sessions.humanDuration
import dev.pooltime.core.vm.SetUpOffer
import dev.pooltime.ui.components.rememberHaptics
import dev.pooltime.ui.screens.board.rememberNow
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.components.SessionColorBarWidth
import dev.pooltime.ui.theme.Spacing

/** Test tags in the session list: the offer, and the row of an assistant that is being set up. */
const val SET_UP_OFFER = "set-up-offer"
fun settingUpTag(project: String) = "setting-up:$project"

/** An assistant that isn't approved yet, among the assistants. */
@Composable
internal fun SettingUpRow(up: SettingUp, selected: Boolean, onOpen: () -> Unit) =
    UpRow(up.list.title, up.line, up.heeds, selected, Modifier.testTag(settingUpTag(up.list.project)), onOpen)

/** One just started, before it has a list. */
@Composable
internal fun BegunRow(b: Begun, onOpen: () -> Unit) {
    val now = rememberNow(counting = true)
    val where = if (b.machine.isEmpty()) "" else " on ${b.machine}"
    UpRow(short(b.project), "Starting$where · ${humanDuration(now - b.since)}", heeds = false, selected = false, Modifier.testTag(settingUpTag(b.project)), onOpen)
}

@Composable
private fun UpRow(title: String, line: String, heeds: Boolean, selected: Boolean, modifier: Modifier, onOpen: () -> Unit) {
    val c = MaterialTheme.colorScheme
    val colors = LocalStatusColors.current
    Column(modifier) {
        Row(Modifier.fillMaxWidth().then(if (selected) Modifier.background(colors.selected) else Modifier).clickable(role = Role.Button, onClick = onOpen).padding(start = SessionColorBarWidth + 10.dp, end = 16.dp, top = 10.dp, bottom = 10.dp)) {
            val glyph = Modifier.padding(top = 6.dp).size(12.dp)
            if (heeds) Box(glyph.background(colors.needsInput, CircleShape)) else CircularProgressIndicator(glyph, strokeWidth = 2.dp)
            Spacer(Modifier.width(12.dp))
            Column(Modifier.weight(1f)) {
                Text(title, style = MaterialTheme.typography.bodyLarge, fontWeight = FontWeight.SemiBold, maxLines = 2, overflow = TextOverflow.Ellipsis)
                Text(line, style = MaterialTheme.typography.bodyMedium, color = if (heeds) colors.needsInput else c.onSurfaceVariant, maxLines = 3, overflow = TextOverflow.Ellipsis)
            }
        }
        HorizontalDivider(Modifier.padding(start = 40.dp), color = c.outlineVariant.copy(alpha = 0.5f))
    }
}

/** To set one up: a card while there is none, a quiet row after that. A long press hides it. */
@OptIn(ExperimentalFoundationApi::class)
@Composable
internal fun OfferRow(offer: SetUpOffer, onOpen: () -> Unit, onHide: () -> Unit) {
    val haptics = rememberHaptics()
    var menu by remember { mutableStateOf(false) }
    val c = MaterialTheme.colorScheme
    val press = Modifier.combinedClickable(role = Role.Button, onLongClickLabel = "Hide", onLongClick = {
        haptics.tap()
        menu = true
    }, onClick = onOpen)
    val title = if (offer.another) "Set up another assistant" else "Set up an assistant" + offer.project?.let { " for ${short(it)}" }.orEmpty()
    val line = if (offer.another) "One for each repository" else "You say what you want, it runs the sessions that do it"
    Box(Modifier.testTag(SET_UP_OFFER)) {
        if (offer.another) Row(Modifier.fillMaxWidth().then(press).heightIn(min = 48.dp).padding(start = SessionColorBarWidth + 10.dp, end = 16.dp, top = 10.dp, bottom = 10.dp)) {
            Icon(Icons.Default.Add, null, Modifier.padding(top = 4.dp).size(16.dp), tint = c.onSurfaceVariant)
            Spacer(Modifier.width(8.dp))
            Column {
                Text(title, style = MaterialTheme.typography.bodyLarge, color = c.onSurfaceVariant)
                Text(line, style = MaterialTheme.typography.bodyMedium, color = c.onSurfaceVariant)
            }
        } else Surface(Modifier.fillMaxWidth().padding(horizontal = Spacing.edge, vertical = Spacing.xs), shape = MaterialTheme.shapes.large, color = c.primaryContainer, contentColor = c.onPrimaryContainer) {
            Row(Modifier.clip(MaterialTheme.shapes.large).then(press).padding(Spacing.l), verticalAlignment = Alignment.CenterVertically) {
                Icon(Icons.Default.Add, null, Modifier.size(24.dp))
                Spacer(Modifier.width(Spacing.m))
                Column(Modifier.weight(1f)) {
                    Text(title, style = MaterialTheme.typography.bodyLarge, fontWeight = FontWeight.SemiBold)
                    Text(line, style = MaterialTheme.typography.bodyMedium)
                }
            }
        }
        DropdownMenu(menu, { menu = false }) {
            DropdownMenuItem(text = { Text("Hide") }, onClick = {
                menu = false
                onHide()
            })
        }
    }
}
