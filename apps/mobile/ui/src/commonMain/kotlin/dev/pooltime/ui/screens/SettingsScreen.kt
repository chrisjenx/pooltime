package dev.pooltime.ui.screens

import dev.pooltime.ui.components.AppVersionLine
import dev.pooltime.ui.components.rememberAppUpdate
import dev.pooltime.ui.components.scaffoldTopAndSides
import dev.pooltime.ui.theme.Spacing
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowBack
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Card
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import dev.pooltime.core.push.PushStatus
import androidx.compose.material3.TextButton
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.repo.VoiceInput
import dev.pooltime.core.vm.SettingsViewModel
import dev.pooltime.core.vm.WeightsViewModel
import dev.pooltime.core.vm.suggestionText
import dev.pooltime.core.vm.weightLine
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.foundation.layout.size
import dev.pooltime.ui.components.Gap
import dev.pooltime.ui.components.SectionLabel
import dev.pooltime.ui.theme.Mono
import org.koin.compose.viewmodel.koinViewModel

@Composable
fun SettingsScreen(
    onBack: () -> Unit,
    onNotifications: () -> Unit = {},
    vm: SettingsViewModel = koinViewModel(),
    weights: WeightsViewModel = koinViewModel(),
) {
    val creds by vm.credentials.collectAsStateWithLifecycle()
    val settings by vm.settings.collectAsStateWithLifecycle()
    var confirmLeave by remember { mutableStateOf(false) }
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("Settings") },
                navigationIcon = { IconButton(onClick = onBack) { Icon(Icons.Default.ArrowBack, "Back") } },
                colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
            )
        },
    ) { pad ->
        Column(
            Modifier.scaffoldTopAndSides(pad).fillMaxSize().verticalScroll(rememberScrollState())
                .padding(Spacing.l).padding(bottom = pad.calculateBottomPadding()),
        ) {
            SectionLabel("Fleet server")
            Gap(8)
            creds?.let { c ->
                Card(Modifier.fillMaxWidth()) {
                    Column(Modifier.padding(16.dp)) {
                        Text(c.server.removePrefix("https://"), style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
                        Gap(4)
                        Text("Joined as ${c.name} (${c.role})", style = MaterialTheme.typography.bodyMedium)
                        Gap(8)
                        if (c.serverTrust == dev.pooltime.core.net.ServerTrust.System) {
                            Text("Certificate", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                            Text("Verified by this device's certificate authorities; host name checked.", style = MaterialTheme.typography.bodyMedium)
                        } else {
                            Text("Certificate SHA-256", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                            Text(c.fingerprint.chunked(4).joinToString(" "), style = Mono)
                        }
                        if (!c.isAdmin) {
                            Gap(8)
                            Text(
                                "Chat and pool status need an admin view: re-join with a code from `pooltime server add-view NAME --admin`.",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                }
            }
            ProjectWeights(weights)
            Gap(24)
            SectionLabel("Appearance")
            Gap(8)
            SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
                ThemeMode.entries.forEachIndexed { i, t ->
                    SegmentedButton(
                        selected = settings.theme == t,
                        onClick = { vm.setTheme(t) },
                        shape = SegmentedButtonDefaults.itemShape(i, ThemeMode.entries.size),
                    ) { Text(t.name, maxLines = 1, overflow = TextOverflow.Ellipsis) }
                }
            }
            if (dev.pooltime.ui.platform.hasBuiltinDictation()) {
                Gap(24)
                SectionLabel("Voice input")
                Gap(8)
                val voices = listOf(VoiceInput.Keyboard to "Keyboard", VoiceInput.Builtin to "Built-in")
                SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
                    voices.forEachIndexed { i, (v, label) ->
                        SegmentedButton(
                            selected = settings.voice == v,
                            onClick = { vm.setVoice(v) },
                            shape = SegmentedButtonDefaults.itemShape(i, voices.size),
                        ) { Text(label, maxLines = 1, overflow = TextOverflow.Ellipsis) }
                    }
                }
                Gap(4)
                Text(
                    when (settings.voice) {
                        VoiceInput.Keyboard -> "Dictate with your keyboard's mic key (on Gboard that includes Rambler). The composer shows no mic of its own."
                        VoiceInput.Builtin -> "The composer's mic opens the system speech recogniser. Gboard's Rambler is only in the keyboard's mic key."
                    },
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            Gap(16)
            Toggle("Offer to set up an assistant", settings.offersAssistant, set = vm::setOffersAssistant)
            Toggle("Haptic feedback", settings.haptics, set = vm::setHaptics)
            Toggle("Notifications", settings.notifications, set = vm::setNotifications)
            val push by vm.push.collectAsStateWithLifecycle()
            Text(
                pushText(push, settings.notifications),
                style = MaterialTheme.typography.bodySmall,
                color = if (push is PushStatus.Failed) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant,
            )
            if (push is PushStatus.Failed) TextButton(onClick = vm::retryPush) { Text("Try again") }
            if (settings.notifications) {
                TextButton(onClick = onNotifications, contentPadding = androidx.compose.foundation.layout.PaddingValues(0.dp)) {
                    Text("Notifications: categories, reminders, sound…")
                }
            }
            if (settings.scriptMachines.isNotEmpty()) {
                Gap(24)
                SectionLabel("Pages that run their scripts")
                Gap(4)
                for (m in settings.scriptMachines.sorted()) Toggle(m, true) { vm.setScriptsAlways(m, it) }
                Text(
                    "HTML pages from these machines open with their scripts running, still sandboxed: nothing is loaded from the network. Switch a machine off to be asked again.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            Gap(24)
            OutlinedButton(onClick = { confirmLeave = true }, modifier = Modifier.fillMaxWidth()) {
                Text("Leave this fleet", color = MaterialTheme.colorScheme.error)
            }
            Gap(24)
            AppVersionLine(rememberAppUpdate(dev.pooltime.ui.platform.rememberAppInstaller()))
        }
    }
    if (confirmLeave) {
        AlertDialog(
            onDismissRequest = { confirmLeave = false },
            title = { Text("Leave this fleet?") },
            text = { Text("This device forgets its token. To come back you need a new join code. (Revoke it on the server too: `pooltime server revoke NAME`.)") },
            confirmButton = {
                TextButton(onClick = {
                    confirmLeave = false
                    vm.leave()
                }) { Text("Leave", color = MaterialTheme.colorScheme.error) }
            },
            dismissButton = { TextButton(onClick = { confirmLeave = false }) { Text("Cancel") } },
        )
    }
}

/**
 * Each project's weight (what placement counts a session of it as), what it is seen to cost, and,
 * where that is clearly off, a suggestion an admin can apply with one tap. Only on servers that
 * have weights; nothing changes without that tap.
 */
@Composable
private fun ProjectWeights(vm: WeightsViewModel) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    if (!ui.available) return
    LaunchedEffect(Unit) { vm.refresh() }
    Gap(24)
    SectionLabel("Project weights")
    Gap(4)
    Text(
        "How much a session of each project counts when the server picks a machine (light 1, medium 2, heavy 3), next to what it is seen to cost over the last week.",
        style = MaterialTheme.typography.bodySmall,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
    )
    Gap(8)
    if (ui.loading && !ui.loaded) {
        CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
    } else if (ui.loaded && ui.weights.isEmpty()) {
        Text("No projects seen yet.", style = MaterialTheme.typography.bodyMedium)
    }
    ui.weights.forEach { w ->
        Row(Modifier.fillMaxWidth().padding(vertical = 6.dp), verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f).padding(end = Spacing.m)) {
                Text(w.project, style = MaterialTheme.typography.bodyLarge, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Text(weightLine(w), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                suggestionText(w)?.let {
                    Text("Behaves like $it", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.primary)
                }
            }
            if (ui.canApply && w.suggested != null) {
                if (ui.applying == w.project) {
                    CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                } else {
                    TextButton(onClick = { vm.apply(w) }, enabled = ui.applying == null) { Text("Apply") }
                }
            }
        }
    }
    if (ui.weights.any { it.suggested != null } && !ui.canApply) {
        Text(
            "Suggestions are applied by an admin view on a server with a config file (or `[fleet.weights]` in its config.toml).",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
    ui.error?.let {
        Text("Project weights: $it", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
        TextButton(onClick = vm::refresh) { Text("Try again") }
    }
}

@Composable
internal fun Toggle(label: String, on: Boolean, modifier: Modifier = Modifier, enabled: Boolean = true, set: (Boolean) -> Unit) {
    Row(Modifier.fillMaxWidth().padding(vertical = 6.dp), verticalAlignment = Alignment.CenterVertically) {
        Text(label, style = MaterialTheme.typography.bodyLarge, modifier = Modifier.weight(1f).padding(end = Spacing.m))
        Switch(on, set, modifier, enabled = enabled)
    }
}

/** One line on how "waiting" notifications reach this phone (D56–D59). */
private fun pushText(p: PushStatus, on: Boolean): String = when {
    !on -> "Off: no notifications."
    p is PushStatus.Registered -> "Pushed by your fleet server, also when the app is closed."
    p is PushStatus.ServerOff -> "While the app is open. For notifications when it is closed, enable [fleet.push] on the fleet server (see docs/push.md); this phone is already registered."
    p is PushStatus.ServerTooOld -> "While the app is open. The fleet server's pooltime is too old for remote push."
    p is PushStatus.Unavailable -> "While the app is open. This build has no Firebase configuration for remote push (see docs/push.md)."
    p is PushStatus.Failed -> "Remote push: ${p.message}"
    else -> "While the app is open."
}
