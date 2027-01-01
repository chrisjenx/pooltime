package dev.pooltime.ui.screens

import dev.pooltime.core.model.DEFAULT_CHOICE
import dev.pooltime.core.model.EFFORT_LEVELS
import dev.pooltime.core.model.MODEL_OPTIONS
import dev.pooltime.core.model.effortLabel
import dev.pooltime.core.model.modelLabel

import dev.pooltime.ui.components.scaffoldTopAndSides
import dev.pooltime.ui.theme.Spacing
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowDropDown
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.pooltime.core.sessions.NO_PROJECT
import dev.pooltime.core.sessions.targetLocation
import dev.pooltime.core.vm.NewSessionViewModel
import dev.pooltime.ui.components.Gap
import dev.pooltime.ui.components.rememberHaptics
import org.koin.compose.viewmodel.koinViewModel

@Composable
fun NewSessionScreen(onClose: () -> Unit, onStarted: (dev.pooltime.core.vm.Started) -> Unit, vm: NewSessionViewModel = koinViewModel()) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val haptics = rememberHaptics()
    LaunchedEffect(vm) {
        vm.started.collect {
            haptics.confirm()
            onStarted(it)
        }
    }
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("New session") },
                navigationIcon = { IconButton(onClick = onClose) { Icon(Icons.Default.Close, "Close") } },
                colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
            )
        },
    ) { pad ->
        // Edge to edge: the form scrolls under the navigation bar and above the keyboard (the
        // scaffold's insets are consumed first, so the keyboard's padding is not added twice).
        Column(
            Modifier.scaffoldTopAndSides(pad).fillMaxSize().imePadding().verticalScroll(rememberScrollState())
                .padding(Spacing.l).padding(bottom = pad.calculateBottomPadding()),
        ) {
            OutlinedTextField(
                value = ui.prompt,
                onValueChange = vm::setPrompt,
                label = { Text("What should Claude Code do?") },
                minLines = 5,
                modifier = Modifier.fillMaxWidth(),
            )
            Text(
                "Tip: @machine (or @remote, @local) and @repo/sub/folder (or @home for no project) in the prompt pick where it runs.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(top = 4.dp, start = 4.dp),
            )
            Gap(16)
            Picker(
                label = "Repo",
                value = if (ui.folder) NO_PROJECT_LABEL else ui.repos.firstOrNull { it.target == ui.repo }?.label
                    // Picked before a machine that has no copy of it: it still goes there, and is cloned first.
                    ?: ui.repo ?: if (ui.repos.size == 1) ui.repos[0].label else "Choose…",
                options = ui.repos.map { PickerOption(it.label + "  ·  " + it.machines.joinToString(", "), it.target) } +
                    // Only where an online machine (of the one chosen) can start a session without one.
                    if (ui.noProject) {
                        listOf(PickerOption(NO_PROJECT_LABEL, NO_PROJECT, "a new folder on the machine, deleted 7 days after the session finishes"))
                    } else {
                        emptyList()
                    },
                onPick = vm::setRepo,
            )
            // No project: no repo to pick a folder in.
            if (!ui.folder) {
                Gap(12)
                OutlinedTextField(
                    value = ui.subdir,
                    onValueChange = vm::setSubdir,
                    label = { Text("Folder in the repo (optional)") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
            }
            Gap(12)
            Picker(
                label = "Machine",
                value = ui.machine?.let(::placeLabel) ?: defaultLabel(ui.defaultPlace),
                options = listOf(
                    PickerOption<String?>(defaultLabel(ui.defaultPlace), null, if (ui.defaultOffline) "none online: starts on another machine" else null),
                ) +
                    ui.locations.filter { it != ui.defaultPlace }.map { PickerOption<String?>(placeLabel(it), it) } +
                    ui.machines.filter { it.online && it.canDispatch }.map { PickerOption<String?>(it.name, it.name) },
                onPick = vm::setMachine,
            )
            // Only where the server and the machine's agent take a profile, and there is a choice.
            if (ui.profiles.size > 1) {
                Gap(12)
                fun label(o: dev.pooltime.core.sessions.ProfileOption) = if (o.default) "${o.label} (default)" else o.label
                Picker(
                    label = "Claude profile",
                    value = ui.profiles.firstOrNull { it.id == ui.profile }?.let(::label) ?: "Default",
                    options = ui.profiles.map { PickerOption(label(it), it.id) },
                    onPick = vm::setProfile,
                )
            }
            // Only where the server and a machine it may start on take them; not remembered between starts.
            if (ui.canPickModel) {
                Gap(12)
                Picker(
                    label = "Model",
                    value = ui.model?.let(::modelLabel) ?: PROFILE_DEFAULT,
                    options = listOf(PickerOption<String?>(PROFILE_DEFAULT, null)) +
                        MODEL_OPTIONS.filter { it.id != DEFAULT_CHOICE }.map { PickerOption<String?>(it.label, it.id) },
                    onPick = vm::setModel,
                )
                Gap(12)
                Picker(
                    label = "Effort",
                    value = ui.effort?.let(::effortLabel) ?: PROFILE_DEFAULT,
                    options = listOf(PickerOption<String?>(PROFILE_DEFAULT, null)) + EFFORT_LEVELS.map { PickerOption<String?>(effortLabel(it), it) },
                    onPick = vm::setEffort,
                )
            }
            Gap(12)
            OutlinedTextField(
                value = ui.name,
                onValueChange = vm::setName,
                label = { Text("Name (optional)") },
                placeholder = { Text(vm.resolve().getOrNull()?.name ?: "first words of the prompt") },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            ui.error?.let {
                Gap(12)
                Text(it, color = MaterialTheme.colorScheme.error)
            }
            Gap(24)
            Button(
                onClick = {
                    haptics.tap()
                    vm.start()
                },
                enabled = ui.canSend,
                modifier = Modifier.fillMaxWidth().heightIn(min = 52.dp),
            ) {
                if (ui.sending) {
                    CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                    Spacer(Modifier.size(12.dp))
                    Text("Starting…")
                } else {
                    Text("Start session")
                }
            }
        }
    }
}

/** `Any remote machine` for `@remote`, or a machine's name. */
private fun placeLabel(machine: String): String = targetLocation(machine)?.let { "Any $it machine" } ?: machine

/** What the Machine picker says with nothing picked: where the fleet starts such a session. */
private fun defaultLabel(place: String?): String = place?.let { "${placeLabel(it)} (default)" } ?: "Any machine"

private const val NO_PROJECT_LABEL = "No project"
private const val PROFILE_DEFAULT = "Profile default"

/** A picker entry: what it shows (with an optional line under it) and what picking it sets. */
internal data class PickerOption<T>(val text: String, val value: T, val secondary: String? = null)

@Composable
internal fun <T> Picker(label: String, value: String, options: List<PickerOption<T>>, onPick: (T) -> Unit) {
    var open by remember { mutableStateOf(false) }
    Box(Modifier.fillMaxWidth()) {
        OutlinedTextField(
            value = value,
            onValueChange = {},
            readOnly = true,
            label = { Text(label) },
            trailingIcon = { Icon(Icons.Default.ArrowDropDown, null) },
            modifier = Modifier.fillMaxWidth(),
        )
        // A transparent layer over the read-only field opens the menu (a read-only field eats taps).
        Box(Modifier.matchParentSize().clickable { open = true })
        DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
            options.forEach { o ->
                DropdownMenuItem(
                    text = {
                        Column {
                            Text(o.text)
                            o.secondary?.let {
                                Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                            }
                        }
                    },
                    onClick = {
                        open = false
                        onPick(o.value)
                    },
                )
            }
        }
    }
}
