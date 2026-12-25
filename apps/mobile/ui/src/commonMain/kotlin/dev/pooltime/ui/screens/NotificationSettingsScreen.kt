package dev.pooltime.ui.screens

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowBack
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.style.TextOverflow
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.pooltime.core.notify.NotifyCategory
import dev.pooltime.core.push.PushStatus
import dev.pooltime.core.repo.NotificationPrefs
import dev.pooltime.core.vm.SettingsViewModel
import dev.pooltime.ui.components.Gap
import dev.pooltime.ui.components.SectionLabel
import dev.pooltime.ui.components.scaffoldTopAndSides
import dev.pooltime.ui.platform.rememberOpenNotificationSettings
import dev.pooltime.ui.theme.Spacing
import org.koin.compose.viewmodel.koinViewModel

fun notifyToggleTag(category: String) = "notify-toggle-$category"

/** The reminder interval choice for [minutes] (null: Off). */
fun intervalTag(minutes: Int?) = "notify-interval-${minutes ?: "off"}"

/** Settings > Notifications: which categories reach this phone, reminders, and the system's sound & priority. */
@Composable
fun NotificationSettingsScreen(onBack: () -> Unit, vm: SettingsViewModel = koinViewModel()) {
    val settings by vm.settings.collectAsStateWithLifecycle()
    val push by vm.push.collectAsStateWithLifecycle()
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("Notifications") },
                navigationIcon = { IconButton(onClick = onBack) { Icon(Icons.Default.ArrowBack, "Back") } },
                colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
            )
        },
    ) { pad ->
        Column(
            Modifier.scaffoldTopAndSides(pad).fillMaxSize().verticalScroll(rememberScrollState())
                .padding(Spacing.l).padding(bottom = pad.calculateBottomPadding()),
        ) {
            NotificationSettingsContent(settings.notify, settings.notifications, vm::setNotify, pushed = push is PushStatus.Registered)
        }
    }
}

/**
 * The settings themselves: Needs you and Finished on or off, the reminder interval (Off, or 5 to 60
 * minutes; disabled while Needs you is off), and a way to the system's per-category sound and importance. [on] is the main
 * Notifications switch; with it off everything here is disabled. [pushed]: the fleet server sends
 * this phone pushes, so reminders and Finished work while the app is closed.
 */
@Composable
fun NotificationSettingsContent(
    prefs: NotificationPrefs,
    on: Boolean,
    onChange: (NotificationPrefs) -> Unit,
    pushed: Boolean = true,
    onSoundAndPriority: () -> Unit = rememberOpenNotificationSettings(),
) = Column {
    val hint = @Composable { text: String ->
        Text(text, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
    if (!on) {
        hint("Notifications are off: switch them on in Settings first.")
        Gap(16)
    } else if (!pushed) {
        hint("The fleet server does not push to this phone yet, so reminders and Finished only come once it does (see Settings).")
        Gap(16)
    }
    SectionLabel("Categories")
    Gap(4)
    Toggle(NotifyCategory.NeedsInput.label, prefs.needsInput, Modifier.testTag(notifyToggleTag(NotifyCategory.NeedsInput.key)), enabled = on) {
        onChange(prefs.copy(needsInput = it))
    }
    hint("A session asks a question, waits for approval or needs something from you. Loud: sound and a banner.")
    Gap(8)
    Toggle(NotifyCategory.Finished.label, prefs.finished, Modifier.testTag(notifyToggleTag(NotifyCategory.Finished.key)), enabled = on) {
        onChange(prefs.copy(finished = it))
    }
    hint("A session finished its work. Quiet: no sound, in the notification shade only.")
    Gap(24)
    SectionLabel("Reminders")
    Gap(4)
    // Reminders are of what Needs you announces: nothing to remind of with it off (the server
    // sends none either).
    val reminding = on && prefs.needsInput
    hint(
        if (on && !prefs.needsInput) "Reminders follow Needs you: switch it on for them."
        else "While a session still waits for you, remind me every … minutes (at most 3 times).",
    )
    Gap(8)
    val options: List<Int?> = listOf(null) + NotificationPrefs.INTERVALS
    SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
        options.forEachIndexed { i, m ->
            SegmentedButton(
                selected = prefs.interval == m,
                onClick = { onChange(prefs.withInterval(m)) },
                enabled = reminding,
                shape = SegmentedButtonDefaults.itemShape(i, options.size),
                icon = {},
                modifier = Modifier.testTag(intervalTag(m)),
            ) { Text(m?.toString() ?: "Off", maxLines = 1, overflow = TextOverflow.Clip) }
        }
    }
    Gap(24)
    SectionLabel("Sound & priority")
    Gap(4)
    hint("Needs you, Reminders, Finished and System are each a notification category of the system: change their sound, vibration and importance there.")
    Gap(8)
    OutlinedButton(onClick = onSoundAndPriority, modifier = Modifier.fillMaxWidth()) { Text("Sound & priority…") }
}
