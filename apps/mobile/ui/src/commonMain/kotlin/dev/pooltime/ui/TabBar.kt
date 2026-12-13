package dev.pooltime.ui

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.only
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.AccountCircle
import androidx.compose.material.icons.filled.Email
import androidx.compose.material.icons.automirrored.filled.List
import androidx.compose.material3.Badge
import androidx.compose.material3.BadgedBox
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ShortNavigationBar
import androidx.compose.material3.ShortNavigationBarItem
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import dev.pooltime.core.nav.Tab
import dev.pooltime.ui.components.imeVisible
import dev.pooltime.ui.theme.LocalStatusColors

/**
 * A tab's top-level screen (the session list, the chat list, the pool) with the switcher between
 * the tabs under it. The switcher belongs to the screen, not the window: on a phone it is the
 * bottom bar of the list, and with the list beside a session (an unfolded foldable, a tablet,
 * landscape) it sits under the list pane only, so the session keeps the full height and no rail
 * takes width from either pane. Hidden while the keyboard is up (searching the list).
 */
@Composable
internal fun TabFrame(tab: Tab, onSelect: (Tab) -> Unit, needsInput: Int, content: @Composable () -> Unit) {
    val bar = !imeVisible()
    Column(Modifier.fillMaxSize()) {
        // The bar pads itself clear of the system navigation bar; the screen above it must not too.
        val inset = WindowInsets.navigationBars.only(WindowInsetsSides.Bottom)
        Box(Modifier.weight(1f).then(if (bar) Modifier.consumeWindowInsets(inset) else Modifier)) { content() }
        if (bar) TabBar(tab, onSelect, needsInput)
    }
}

/** The three tabs, with the number of sessions waiting for you on Sessions. */
@Composable
internal fun TabBar(selected: Tab, onSelect: (Tab) -> Unit, needsInput: Int, modifier: Modifier = Modifier) {
    ShortNavigationBar(
        modifier = modifier.testTag(TAB_BAR),
        containerColor = MaterialTheme.colorScheme.surfaceContainer,
        windowInsets = WindowInsets.navigationBars.only(WindowInsetsSides.Bottom + WindowInsetsSides.Start),
    ) {
        for (t in Tab.entries) {
            ShortNavigationBarItem(
                selected = selected == t,
                onClick = { onSelect(t) },
                icon = {
                    if (t == Tab.Sessions && needsInput > 0) {
                        BadgedBox(badge = { NeedsInputBadge(needsInput) }) { Icon(tabIcon(t), null) }
                    } else {
                        Icon(tabIcon(t), null)
                    }
                },
                label = { Text(tabLabel(t), maxLines = 1) },
            )
        }
    }
}

@Composable
private fun NeedsInputBadge(n: Int) {
    val amber = LocalStatusColors.current.needsInput
    Badge(
        containerColor = amber,
        contentColor = if (amber.luminance() > 0.4f) Color.Black else Color.White,
        modifier = Modifier.semantics { contentDescription = if (n == 1) "1 needs input" else "$n need input" },
    ) { Text(if (n > 99) "99+" else "$n") }
}

internal fun tabLabel(t: Tab) = when (t) {
    Tab.Sessions -> "Sessions"
    Tab.Chat -> "Chat"
    Tab.Pool -> "Pool"
}

private fun tabIcon(t: Tab) = when (t) {
    Tab.Sessions -> Icons.AutoMirrored.Filled.List
    Tab.Chat -> Icons.Default.Email
    Tab.Pool -> Icons.Default.AccountCircle
}

/** The tab switcher under a tab's top-level screen. */
const val TAB_BAR = "tab-bar"
