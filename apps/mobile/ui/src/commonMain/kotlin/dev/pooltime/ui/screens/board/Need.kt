package dev.pooltime.ui.screens.board

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import dev.pooltime.core.needs.Need
import dev.pooltime.core.needs.NeedShown
import dev.pooltime.core.needs.endOf
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.components.MarkdownText
import dev.pooltime.ui.theme.Spacing

/** Test tag of what a session wrote, under its own name. */
const val WROTE = "need-wrote"

/**
 * What a session that waits wrote, and why nothing takes an answer from here where nothing does. It is
 * the session's own: under its name, with a bar down its side, and never the owner's words.
 */
@Composable
internal fun NeedBody(shown: NeedShown, links: LinkHandler, onOpenSession: ((String) -> Unit)?) {
    val c = MaterialTheme.colorScheme
    val read = shown.read
    if (read == null) {
        Text("Reading what ${shown.name} wrote…", style = MaterialTheme.typography.bodyMedium, color = c.onSurfaceVariant)
        return
    }
    val plan = shown.need is Need.Plan
    // A yes to a plan needs all of it in view; anything else starts at its end, where it asks.
    val (end, cut) = if (plan) read.wrote to false else endOf(read.wrote)
    var all by rememberSaveable { mutableStateOf(false) }
    if (read.wrote.isNotBlank()) Column(Modifier.testTag(WROTE)) {
        Label(if (plan) "${shown.name}’s plan" else "${shown.name} wrote")
        Column(Modifier.padding(top = Spacing.xs).leadingRule(c.outlineVariant)) {
            MarkdownText(if (all) read.wrote else end, links, style = MaterialTheme.typography.bodyMedium.copy(color = c.onSurfaceVariant))
        }
        if (cut) Text(
            if (all) "Show less" else "Show all it wrote", style = MaterialTheme.typography.labelLarge, color = c.primary,
            modifier = Modifier.clickable(role = Role.Button) { all = !all }.heightIn(min = 48.dp).padding(start = 15.dp, top = Spacing.m, bottom = Spacing.xs),
        )
    }
    val why = read.shut ?: if (plan && read.options.isEmpty()) "Only the start of this plan can be read here. You can say yes only in the session." else null
    if (why != null) Column(verticalArrangement = Arrangement.spacedBy(Spacing.s)) {
        Text(why, style = MaterialTheme.typography.bodyLarge, color = c.onSurface)
        if (onOpenSession != null) Button(onClick = { onOpenSession(shown.session) }, modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp)) { Text("Open ${shown.name}") }
    }
}
