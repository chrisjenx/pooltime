package dev.pooltime.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.ArrowBack
import androidx.compose.material.icons.filled.ArrowDropDown
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Send
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material3.minimumInteractiveComponentSize
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.navigation3.runtime.entryProvider
import com.github.takahirom.roborazzi.captureRoboImage
import dev.pooltime.core.nav.NavState
import dev.pooltime.core.nav.Route
import dev.pooltime.core.nav.Tab
import dev.pooltime.core.proto.Block
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.repo.PaneWidthStore
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.sessions.profileLabelOf
import dev.pooltime.core.sessions.startDir
import dev.pooltime.core.sessions.stateLabel
import dev.pooltime.core.sessions.tilde
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.store.Preferences
import dev.pooltime.core.transcript.buildItems
import dev.pooltime.core.transcript.groupTools
import dev.pooltime.core.vm.TranscriptUi
import dev.pooltime.ui.components.ComposerActions
import dev.pooltime.ui.components.ComposerField
import dev.pooltime.ui.components.Gap
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.components.SectionLabel
import dev.pooltime.ui.components.SessionColorMark
import dev.pooltime.ui.components.barHeight
import dev.pooltime.ui.components.rememberResizableSplit
import dev.pooltime.ui.components.stateColor
import dev.pooltime.ui.screens.LocalModelPillMock
import dev.pooltime.ui.screens.SessionsScreen
import dev.pooltime.ui.screens.transcript.Composer
import dev.pooltime.ui.screens.transcript.TranscriptList
import dev.pooltime.ui.theme.PooltimeTheme
import dev.pooltime.ui.theme.Spacing
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.koin.compose.KoinApplicationPreview
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import java.io.File

/**
 * SPIKE ONLY: throwaway mockups of the model/effort control (docs/superpowers/specs/
 * 2026-12-19-app-model-effort-design.md) to judge screen space. The session screen is a copy of
 * SessionDetailScreen's bar + the real TranscriptList + a copy of Composer built from the real
 * ComposerField/ComposerActions (checked against the real Composer's height). The keyboard is a
 * grey stand-in of [IME_TYPICAL]/[IME_SMALL] dp, and "typing" is passed in (the real screen reads
 * the IME inset). Run: `./gradlew :ui:testAndroidHostTest --tests '*ModelEffortMockupTest*'
 * -Proborazzi.test.record=true`; PNGs and measurements land in ui/build/outputs/roborazzi/mockups/.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35])
class ModelEffortMockupTest {
    @get:Rule
    val rule = createComposeRule()

    enum class V { Today, A, B, C }

    private val session = FakeFleet.sessions()[1]
    private val draft = "Looks good. Add a test for the expired-token path too, then open the PR."

    // ---- the fake conversation ---------------------------------------------------------------

    private var n = 0
    private fun at(sec: Int) = "2026-12-19T10:00:${sec.toString().padStart(2, '0')}.000Z"
    private fun entry(role: String, sec: Int, vararg blocks: Block) = TranscriptEntry(offset = (n++).toLong(), uuid = "u$n", at = at(sec), role = role, blocks = blocks.toList())
    private fun text(t: String) = Block(type = Block.TEXT, text = t)
    private fun tool(id: String, name: String, vararg kv: Pair<String, String>) =
        Block(type = Block.TOOL_USE, id = id, name = name, input = buildJsonObject { kv.forEach { (k, v) -> put(k, v) } })
    private fun result(id: String, t: String) = Block(type = Block.TOOL_RESULT, toolUseId = id, text = t)

    private fun transcript(): TranscriptUi {
        val entries = listOf(
            entry("user", 0, text("The join code screen should accept a pasted code as well as a scanned one. Keep the scanner as the default.")),
            entry("assistant", 2, text("I'll look at the onboarding flow first.")),
            entry("assistant", 3, tool("t1", "Read", "file_path" to "/home/user/src/app/onboarding/JoinScreen.kt")),
            entry("user", 4, result("t1", "…")),
            entry("assistant", 5, tool("t2", "Grep", "pattern" to "parseJoinCode")),
            entry("user", 6, result("t2", "…")),
            entry("assistant", 8, text("The scanner hands its text to `parseJoinCode`, so a paste can reuse it. Plan:\n\n1. A **Paste code** button under the viewfinder.\n2. A text field sheet that trims spaces and validates as you type.\n3. The same error line the scanner uses for an expired code.")),
            entry("assistant", 9, tool("t3", "Edit", "file_path" to "/home/user/src/app/onboarding/JoinScreen.kt")),
            entry("user", 10, result("t3", "ok")),
            entry("assistant", 11, tool("t4", "Bash", "command" to "./gradlew :app:test", "description" to "Run the app tests")),
            entry("user", 14, result("t4", "BUILD SUCCESSFUL")),
            entry("assistant", 16, text("Done: the paste button is in, `parseJoinCode` is shared, and the tests pass. Want me to open a PR?")),
        )
        val items = buildItems(entries)
        return TranscriptUi(items = items, rows = groupTools(items), loaded = true)
    }

    // ---- the session screen --------------------------------------------------------------------

    private data class Look(val v: V, val typing: Boolean, val pending: Boolean = false)

    @OptIn(ExperimentalMaterial3Api::class)
    @Composable
    private fun SessionScreen(look: Look, onModel: () -> Unit = {}) {
        val s = session
        val typing = look.typing
        Scaffold(
            topBar = {
                TopAppBar(
                    title = {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            SessionColorMark(s, Modifier.padding(end = Spacing.s), height = if (typing) 20.dp else 32.dp)
                            Column {
                                Text(s.name, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                if (!typing) {
                                    val parts = listOfNotNull(stateLabel(s), s.machine, profileLabelOf(s, emptyList()), tilde(startDir(s)))
                                    if (look.v == V.B) {
                                        // Variant B: the model sits right after the state (so it survives the
                                        // ellipsis), in primary with a ▾; tapping the line opens the sheet.
                                        val label = if (look.pending) "→ Sonnet 5.5 · low…" else "Opus 5.5 · high ▾"
                                        Text(
                                            buildAnnotatedString {
                                                withStyle(SpanStyle(color = stateColor(s))) { append(parts[0]) }
                                                append(" · ")
                                                withStyle(SpanStyle(color = MaterialTheme.colorScheme.onSurface, fontWeight = FontWeight.SemiBold)) { append(label) }
                                                withStyle(SpanStyle(color = stateColor(s))) { append(" · " + parts.drop(1).joinToString(" · ")) }
                                            },
                                            style = MaterialTheme.typography.labelMedium,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                            modifier = Modifier.clickable(onClick = onModel),
                                        )
                                    } else {
                                        Text(parts.joinToString(" · "), style = MaterialTheme.typography.labelMedium, color = stateColor(s), maxLines = 1, overflow = TextOverflow.Ellipsis)
                                    }
                                }
                            }
                        }
                    },
                    navigationIcon = { IconButton(onClick = {}) { Icon(Icons.Default.ArrowBack, "Back") } },
                    actions = {
                        IconButton(onClick = {}) { Icon(Icons.Default.Info, "Details") }
                        IconButton(onClick = {}) { Icon(Icons.Default.MoreVert, "Actions") }
                    },
                    expandedHeight = barHeight(lines = if (typing) 1 else 2, compact = typing),
                    colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
                    modifier = Modifier.testTag(TAG_BAR),
                )
            },
            bottomBar = { MockComposer(look, Modifier.testTag(TAG_COMPOSER)) },
        ) { pad ->
            TranscriptList(transcript(), LinkHandler { }, {}, {}, Modifier.padding(pad).fillMaxSize().testTag(TAG_TRANSCRIPT))
        }
    }

    /** Composer.kt's Composer, minus suggestions, with the variant's control and note line. */
    @Composable
    private fun MockComposer(look: Look, modifier: Modifier = Modifier) {
        val value = TextFieldValue(if (look.typing) draft else "", TextRange(if (look.typing) draft.length else 0))
        Surface(color = MaterialTheme.colorScheme.surfaceContainer, tonalElevation = 2.dp, modifier = modifier) {
            Column(Modifier.fillMaxWidth()) {
                ComposerField(value, {}, "Message, / for commands, @ for files", enabled = true, onExpand = {})
                // Variant A (the design): the sendBlocked slot generalised into a note, shown while switching.
                if (look.v == V.A && look.pending) {
                    Text(
                        "Switching to Sonnet 5.5 · low…",
                        style = MaterialTheme.typography.labelMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.fillMaxWidth().padding(horizontal = Spacing.l).padding(top = Spacing.xs).testTag(TAG_NOTE),
                    )
                }
                ComposerActions(
                    start = {
                        IconButton(onClick = {}) { Icon(Icons.Default.Add, "Attach") }
                        when (look.v) {
                            V.A -> ModelButtonA(look.pending)
                            V.C -> ModelChipC(look.pending)
                            else -> {}
                        }
                    },
                    end = {
                        FilledIconButton(onClick = {}, enabled = value.text.isNotBlank(), modifier = Modifier.size(40.dp)) {
                            Icon(Icons.Default.Send, "Send", Modifier.size(20.dp))
                        }
                    },
                )
            }
        }
    }

    /** Variant A: Chat's TextButton (labelMedium, max 180 dp, 18 dp ▾); the model ellipsizes, the effort never does. */
    @Composable
    private fun RowScope.ModelButtonA(pending: Boolean) {
        TextButton(onClick = {}, modifier = Modifier.widthIn(max = 180.dp)) {
            if (pending) {
                CircularProgressIndicator(progress = { 0.7f }, modifier = Modifier.size(14.dp), strokeWidth = 2.dp)
                Spacer(Modifier.width(6.dp))
            }
            Text(if (pending) "Sonnet 5.5" else "Opus 5.5", style = MaterialTheme.typography.labelMedium, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f, fill = false))
            if (!pending) Text(" · high", style = MaterialTheme.typography.labelMedium, maxLines = 1, softWrap = false)
            Icon(Icons.Default.ArrowDropDown, null, Modifier.size(18.dp))
        }
    }

    /**
     * Variant C: a tonal chip in the same row (32 dp tall inside the row's 48 dp, so no height), whose
     * pending and failed states live inside the chip itself: no note line, ever.
     */
    @Composable
    private fun RowScope.ModelChipC(pending: Boolean) {
        Box(Modifier.minimumInteractiveComponentSize().padding(start = Spacing.xs)) {
            Surface(
                shape = RoundedCornerShape(50),
                color = MaterialTheme.colorScheme.secondaryContainer,
                contentColor = MaterialTheme.colorScheme.onSecondaryContainer,
                modifier = Modifier.height(32.dp).widthIn(max = 170.dp).clickable {},
            ) {
                Row(Modifier.padding(start = 12.dp, end = 6.dp), verticalAlignment = Alignment.CenterVertically) {
                    if (pending) {
                        CircularProgressIndicator(progress = { 0.7f }, modifier = Modifier.size(12.dp), strokeWidth = 1.5.dp, color = MaterialTheme.colorScheme.onSecondaryContainer)
                        Spacer(Modifier.width(6.dp))
                    }
                    Text(if (pending) "Sonnet 5.5" else "Opus 5.5", style = MaterialTheme.typography.labelLarge, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f, fill = false))
                    Text(if (pending) " · low" else " · high", style = MaterialTheme.typography.labelLarge, maxLines = 1, softWrap = false)
                    Icon(Icons.Default.ArrowDropDown, null, Modifier.size(18.dp))
                }
            }
        }
    }

    // ---- the sheet -------------------------------------------------------------------------------

    @Composable
    private fun ColumnScope.SheetContent() {
        Column(Modifier.weight(1f, fill = false).verticalScroll(rememberScrollState())) {
          Column(Modifier.padding(horizontal = Spacing.edge)) {
            Text("Model and effort", style = MaterialTheme.typography.titleMedium)
            Text("For this session only.", style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Gap(16)
            SectionLabel("Effort")
            Gap(8)
            val levels = listOf("Low", "Med", "High", "XHigh", "Max")
            SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
                levels.forEachIndexed { i, l ->
                    SegmentedButton(selected = i == 0, onClick = {}, shape = SegmentedButtonDefaults.itemShape(i, levels.size), icon = {}) {
                        Text(l, maxLines = 1, overflow = TextOverflow.Clip)
                    }
                }
            }
            Gap(4)
            Text("Higher effort thinks longer and uses more of your pool.", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Gap(16)
            SectionLabel("Model")
          }
            Column(Modifier.selectableGroup()) {
            listOf("Opus 5.5" to true, "Sonnet 5.5" to false, "Haiku 5.5" to false, "Fable 5.2" to false, "Default (Opus 5.5)" to false).forEachIndexed { i, (m, inUse) ->
                val selected = i == 1
                ListItem(
                    headlineContent = { Text(m, fontWeight = if (selected) FontWeight.SemiBold else null) },
                    leadingContent = { RadioButton(selected = selected, onClick = null) },
                    trailingContent = if (inUse) ({ Text("in use", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.primary) }) else null,
                    colors = ListItemDefaults.colors(containerColor = Color.Transparent),
                    modifier = Modifier.selectable(selected = selected, role = Role.RadioButton, onClick = {}),
                )
            }
            }
        }
        HorizontalDivider()
        Column(Modifier.padding(horizontal = Spacing.edge, vertical = Spacing.m)) {
            Text("Switches now. The next request rereads the conversation without its cache.", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Gap(8)
            Button(onClick = {}, modifier = Modifier.fillMaxWidth()) { Text("Switch") }
        }
    }

    /** The modal sheet drawn in place (scrim, rounded top, drag handle) over the session screen. */
    @Composable
    private fun WithSheet(look: Look) {
        Box(Modifier.fillMaxSize()) {
            SessionScreen(look)
            Box(Modifier.fillMaxSize().background(Color.Black.copy(alpha = 0.32f)))
            Surface(
                shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp),
                color = MaterialTheme.colorScheme.surfaceContainerLow,
                modifier = Modifier.align(Alignment.BottomCenter).fillMaxWidth().padding(top = 48.dp).testTag(TAG_SHEET),
            ) {
                Column {
                    Box(Modifier.fillMaxWidth().padding(vertical = 22.dp), contentAlignment = Alignment.Center) {
                        Surface(shape = RoundedCornerShape(50), color = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.4f), modifier = Modifier.size(32.dp, 4.dp)) {}
                    }
                    SheetContent()
                }
            }
        }
    }

    // ---- frames, measuring, saving ---------------------------------------------------------------

    /** The window, with the keyboard stand-in under the app when [ime] > 0. */
    private fun show(theme: ThemeMode = ThemeMode.Light, ime: Dp = 0.dp, content: @Composable () -> Unit) {
        rule.setContent {
            PooltimeTheme(theme) {
                KoinApplicationPreview(application = { modules(FakeFleet.module()) }) {
                    Column(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.background)) {
                        Box(Modifier.weight(1f).fillMaxWidth()) { content() }
                        if (ime > 0.dp) {
                            Box(Modifier.fillMaxWidth().height(ime).background(Color(0xFF9E9E9E)), contentAlignment = Alignment.Center) {
                                Text("keyboard (${ime.value.toInt()} dp stand-in)", color = Color.White, style = MaterialTheme.typography.titleMedium)
                            }
                        }
                    }
                }
            }
        }
        rule.mainClock.advanceTimeBy(2_000)
        rule.waitForIdle()
    }

    private fun h(tag: String): Float = rule.onNodeWithTag(tag, useUnmergedTree = true).getUnclippedBoundsInRoot().let { (it.bottom - it.top).value }

    private fun shot(name: String, vararg extra: Pair<String, Any>) {
        val dir = File("build/outputs/roborazzi/mockups").apply { mkdirs() }
        rule.onRoot().captureRoboImage("${dir.path}/$name.png")
        val root = rule.onRoot().getUnclippedBoundsInRoot()
        val m = linkedMapOf<String, Any>("window" to "${root.right.value.toInt()}x${root.bottom.value.toInt()}")
        m.putAll(extra)
        File(dir, "$name.txt").writeText(m.entries.joinToString("\n") { "${it.key}=${it.value}" } + "\n")
    }

    private fun session(name: String, look: Look, ime: Dp) {
        show(ime = ime) { SessionScreen(look) }
        shot(name, "transcript" to h(TAG_TRANSCRIPT), "bar" to h(TAG_BAR), "composer" to h(TAG_COMPOSER))
    }


    // Today (baseline): the real Composer must measure as the copy does, or the comparison is off.

    @Test
    @Config(qualifiers = "w412dp-h915dp-xhdpi")
    fun copyMatchesTheRealComposer() {
        show {
            Column {
                Composer(TextFieldValue(draft), {}, emptyList(), {}, onAttach = {}, busy = false, enabled = true, hint = "x", onSend = {}, modifier = Modifier.testTag("real"))
                MockComposer(Look(V.Today, typing = true), Modifier.testTag("copy"))
            }
        }
        assertEquals(h("real"), h("copy"), 0.5f)
    }

    @Test @Config(qualifiers = "w412dp-h915dp-xhdpi") fun todayTypicalClosed() = session("today-typical-closed", Look(V.Today, false), 0.dp)
    @Test @Config(qualifiers = "w412dp-h915dp-xhdpi") fun todayTypicalOpen() = session("today-typical-open", Look(V.Today, true), IME_TYPICAL)
    @Test @Config(qualifiers = "w360dp-h640dp-xhdpi") fun todaySmallClosed() = session("today-small-closed", Look(V.Today, false), 0.dp)
    @Test @Config(qualifiers = "w360dp-h640dp-xhdpi") fun todaySmallOpen() = session("today-small-open", Look(V.Today, true), IME_SMALL)

    @Test @Config(qualifiers = "w412dp-h915dp-xhdpi") fun aTypicalClosed() = session("a-typical-closed", Look(V.A, false), 0.dp)
    @Test @Config(qualifiers = "w412dp-h915dp-xhdpi") fun aTypicalOpen() = session("a-typical-open", Look(V.A, true), IME_TYPICAL)
    @Test @Config(qualifiers = "w360dp-h640dp-xhdpi") fun aSmallClosed() = session("a-small-closed", Look(V.A, false), 0.dp)
    @Test @Config(qualifiers = "w360dp-h640dp-xhdpi") fun aSmallOpen() = session("a-small-open", Look(V.A, true), IME_SMALL)
    @Test @Config(qualifiers = "w412dp-h915dp-xhdpi") fun aTypicalOpenPending() = session("a-typical-open-pending", Look(V.A, true, pending = true), IME_TYPICAL)
    @Test @Config(qualifiers = "w360dp-h640dp-xhdpi") fun aSmallOpenPending() = session("a-small-open-pending", Look(V.A, true, pending = true), IME_SMALL)

    @Test @Config(qualifiers = "w412dp-h915dp-xhdpi") fun bTypicalClosed() = session("b-typical-closed", Look(V.B, false), 0.dp)
    @Test @Config(qualifiers = "w412dp-h915dp-xhdpi") fun bTypicalOpen() = session("b-typical-open", Look(V.B, true), IME_TYPICAL)
    @Test @Config(qualifiers = "w360dp-h640dp-xhdpi") fun bSmallClosed() = session("b-small-closed", Look(V.B, false), 0.dp)
    @Test @Config(qualifiers = "w360dp-h640dp-xhdpi") fun bSmallOpen() = session("b-small-open", Look(V.B, true), IME_SMALL)
    @Test @Config(qualifiers = "w412dp-h915dp-xhdpi") fun bTypicalClosedPending() = session("b-typical-closed-pending", Look(V.B, false, pending = true), 0.dp)

    @Test @Config(qualifiers = "w412dp-h915dp-xhdpi") fun cTypicalClosed() = session("c-typical-closed", Look(V.C, false), 0.dp)
    @Test @Config(qualifiers = "w412dp-h915dp-xhdpi") fun cTypicalOpen() = session("c-typical-open", Look(V.C, true), IME_TYPICAL)
    @Test @Config(qualifiers = "w360dp-h640dp-xhdpi") fun cSmallClosed() = session("c-small-closed", Look(V.C, false), 0.dp)
    @Test @Config(qualifiers = "w360dp-h640dp-xhdpi") fun cSmallOpen() = session("c-small-open", Look(V.C, true), IME_SMALL)
    @Test @Config(qualifiers = "w412dp-h915dp-xhdpi") fun cTypicalOpenPending() = session("c-typical-open-pending", Look(V.C, true, pending = true), IME_TYPICAL)
    @Test @Config(qualifiers = "w360dp-h640dp-xhdpi") fun cSmallOpenPending() = session("c-small-open-pending", Look(V.C, true, pending = true), IME_SMALL)

    private fun sheet(name: String, theme: ThemeMode) {
        show(theme) { WithSheet(Look(V.A, false)) }
        shot(name, "sheet" to h(TAG_SHEET))
    }

    @Test @Config(qualifiers = "w412dp-h915dp-xhdpi") fun sheetTypical() = sheet("sheet-typical", ThemeMode.Light)
    @Test @Config(qualifiers = "w360dp-h640dp-xhdpi") fun sheetSmall() = sheet("sheet-small", ThemeMode.Light)
    @Test @Config(qualifiers = "w412dp-h915dp-xhdpi") fun sheetTypicalDark() = sheet("sheet-typical-dark", ThemeMode.Dark)

    // ---- the session list and New session ----------------------------------------------------------

    private fun list(name: String, pills: Boolean) {
        val models = mapOf("a2" to "Sonnet 5.5", "a4" to "gpt-6-sol", "a7" to "Haiku 5.5")
        show {
            androidx.compose.runtime.CompositionLocalProvider(LocalModelPillMock provides { s: FleetSession -> if (pills) models[s.sessionId.take(2)] else null }) {
                AppNavDisplay(
                    nav = NavState(),
                    onBack = {},
                    split = rememberResizableSplit(PaneWidthStore(Preferences(MemoryStore()))),
                    provider = entryProvider {
                        entry<Route.Sessions>(metadata = Panes.sessions) {
                            TabFrame(Tab.Sessions, {}, needsInput = 1) { SessionsScreen(onOpen = {}, onNew = {}, onSettings = {}) }
                        }
                        entry<Route.Session>(metadata = Panes.session) { }
                        entry<Route.Chats>(metadata = Panes.chats) { }
                        entry<Route.Pool> { }
                    },
                )
            }
        }
        shot(name)
    }

    @Test @Config(qualifiers = "w412dp-h915dp-xhdpi") fun listToday() = list("list-today", pills = false)
    @Test @Config(qualifiers = "w412dp-h915dp-xhdpi") fun listWithModelPill() = list("list-model-pill", pills = true)
    @Test @Config(qualifiers = "w360dp-h640dp-xhdpi") fun listWithModelPillSmall() = list("list-model-pill-small", pills = true)

    /** NewSessionScreen's form (its VM needs a server), with Model and Effort after Claude profile. */
    @OptIn(ExperimentalMaterial3Api::class)
    @Composable
    private fun NewSession(withPickers: Boolean) {
        Scaffold(
            topBar = {
                TopAppBar(
                    title = { Text("New session") },
                    navigationIcon = { IconButton(onClick = {}) { Icon(Icons.Default.Close, "Close") } },
                    colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
                )
            },
        ) { pad ->
            Column(Modifier.padding(pad).fillMaxSize().verticalScroll(rememberScrollState()).padding(Spacing.l)) {
                OutlinedTextField("", {}, label = { Text("What should Claude Code do?") }, minLines = 5, modifier = Modifier.fillMaxWidth())
                Text(
                    "Tip: @machine (or @remote, @local) and @repo/sub/folder in the prompt pick where it runs.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(top = 4.dp, start = 4.dp),
                )
                Gap(16)
                Picker("Repo", "app  ·  laptop, build-box")
                Gap(12)
                OutlinedTextField("", {}, label = { Text("Folder in the repo (optional)") }, singleLine = true, modifier = Modifier.fillMaxWidth())
                Gap(12)
                Picker("Machine", "Automatic (most headroom)")
                Gap(12)
                Picker("Claude profile", "personal (default)")
                if (withPickers) {
                    Gap(12)
                    Picker("Model", "Profile default", Modifier.testTag("model"))
                    Gap(12)
                    Picker("Effort", "Profile default")
                }
                Gap(12)
                OutlinedTextField("", {}, label = { Text("Name (optional)") }, placeholder = { Text("first words of the prompt") }, singleLine = true, modifier = Modifier.fillMaxWidth())
                Gap(24)
                Button(onClick = {}, enabled = false, modifier = Modifier.fillMaxWidth().heightIn(min = 52.dp).testTag("start")) { Text("Start session") }
            }
        }
    }

    @Composable
    private fun Picker(label: String, value: String, modifier: Modifier = Modifier) {
        OutlinedTextField(value, {}, readOnly = true, label = { Text(label) }, trailingIcon = { Icon(Icons.Default.ArrowDropDown, null) }, modifier = modifier.fillMaxWidth())
    }

    private fun newSession(name: String, withPickers: Boolean) {
        show { NewSession(withPickers) }
        val start = rule.onNodeWithTag("start", useUnmergedTree = true).getUnclippedBoundsInRoot()
        shot(name, "startButtonBottom" to start.bottom.value)
    }

    @Test @Config(qualifiers = "w412dp-h915dp-xhdpi") fun newSessionToday() = newSession("new-session-today", false)
    @Test @Config(qualifiers = "w412dp-h915dp-xhdpi") fun newSessionPickers() = newSession("new-session-pickers", true)
    @Test @Config(qualifiers = "w360dp-h640dp-xhdpi") fun newSessionPickersSmall() = newSession("new-session-pickers-small", true)

    private companion object {
        const val TAG_BAR = "mock-bar"
        const val TAG_COMPOSER = "mock-composer"
        const val TAG_TRANSCRIPT = "mock-transcript"
        const val TAG_NOTE = "mock-note"
        const val TAG_SHEET = "mock-sheet"
        val IME_TYPICAL = 300.dp
        val IME_SMALL = 270.dp
    }
}
