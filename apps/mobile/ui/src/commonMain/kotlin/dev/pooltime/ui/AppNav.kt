package dev.pooltime.ui

import androidx.compose.material3.adaptive.ExperimentalMaterial3AdaptiveApi
import androidx.compose.material3.adaptive.currentWindowAdaptiveInfoV2
import androidx.compose.material3.adaptive.layout.PaneScaffoldDirective
import androidx.compose.material3.adaptive.layout.calculatePaneScaffoldDirective
import androidx.compose.material3.adaptive.navigation.BackNavigationBehavior
import androidx.compose.material3.adaptive.navigation3.ListDetailSceneStrategy
import androidx.compose.material3.adaptive.navigation3.rememberListDetailSceneStrategy
import androidx.compose.runtime.Composable
import androidx.lifecycle.viewmodel.navigation3.rememberViewModelStoreNavEntryDecorator
import androidx.navigation3.runtime.NavEntry
import androidx.navigation3.runtime.rememberDecoratedNavEntries
import androidx.navigation3.runtime.rememberSaveableStateHolderNavEntryDecorator
import androidx.navigation3.ui.NavDisplay
import dev.pooltime.core.nav.NavState
import dev.pooltime.core.nav.Route
import dev.pooltime.core.nav.Tab
import dev.pooltime.ui.components.DetailPlaceholder
import dev.pooltime.ui.components.ResizableSplit

private const val SESSIONS_SCENE = "sessions"
private const val CHATS_SCENE = "chats"

/**
 * Which pane each route takes when the window has room for the list and the detail side by side.
 * Routes without one (settings, a new session, the pool) are full screen.
 */
@OptIn(ExperimentalMaterial3AdaptiveApi::class)
internal object Panes {
    val sessions = ListDetailSceneStrategy.listPane(SESSIONS_SCENE) { DetailPlaceholder("Pick a session to read it here") }
    val session = ListDetailSceneStrategy.detailPane(SESSIONS_SCENE)
    val file = ListDetailSceneStrategy.extraPane(SESSIONS_SCENE)
    val chats = ListDetailSceneStrategy.listPane(CHATS_SCENE) { DetailPlaceholder("Pick a conversation, or start a new one") }
    val chat = ListDetailSceneStrategy.detailPane(CHATS_SCENE)
}

/**
 * The visible stack of [nav] (the Sessions tab's, then the current tab's) in one [NavDisplay].
 * Back pops one route of [nav] at a time, in every posture: single pane, two panes and tabletop.
 */
@OptIn(ExperimentalMaterial3AdaptiveApi::class)
@Composable
internal fun AppNavDisplay(
    nav: NavState,
    onBack: () -> Unit,
    split: ResizableSplit?,
    provider: (Route) -> NavEntry<Route>,
) {
    // Each tab's stack is decorated on its own, so switching tabs keeps the other tabs' scroll
    // positions, text and ViewModels (they stay "in the back stack" for the decorators).
    val decorated = Tab.entries.associateWith { tab ->
        rememberDecoratedNavEntries(
            backStack = nav.stack(tab),
            entryDecorators = listOf(
                rememberSaveableStateHolderNavEntryDecorator(),
                rememberViewModelStoreNavEntryDecorator(),
            ),
            entryProvider = provider,
        )
    }
    val start = decorated.getValue(NavState.START)
    val shown = if (nav.tab == NavState.START) start else start + decorated.getValue(nav.tab)
    NavDisplay(
        entries = shown,
        sceneStrategies = listOf(
            rememberListDetailSceneStrategy(
                directive = withoutFocus(calculatePaneScaffoldDirective(currentWindowAdaptiveInfoV2())),
                // The default (pop until the scaffold's layout changes) treats the list beside an
                // open session as the same layout as the list beside the placeholder, so it finds
                // nothing to go back to and back closes the app. One back per route instead: an
                // open session or chat clears to the placeholder, then the list leaves.
                backNavigationBehavior = BackNavigationBehavior.PopUntilContentChange,
                paneExpansionDragHandle = split?.handle,
                paneExpansionState = split?.state,
            ),
        ),
        onBack = onBack,
    )
}

/**
 * [d], but the open pane doesn't get the focus by itself: its first field would take it, so a phone turned
 * on its side raised the keyboard over a session that was only being read.
 */
@OptIn(ExperimentalMaterial3AdaptiveApi::class)
private fun withoutFocus(d: PaneScaffoldDirective) = PaneScaffoldDirective(
    maxHorizontalPartitions = d.maxHorizontalPartitions,
    horizontalPartitionSpacerSize = d.horizontalPartitionSpacerSize,
    maxVerticalPartitions = d.maxVerticalPartitions,
    verticalPartitionSpacerSize = d.verticalPartitionSpacerSize,
    defaultPanePreferredWidth = d.defaultPanePreferredWidth,
    defaultPanePreferredHeight = d.defaultPanePreferredHeight,
    excludedBounds = d.excludedBounds,
    shouldAutoFocusCurrentDestination = false,
)
