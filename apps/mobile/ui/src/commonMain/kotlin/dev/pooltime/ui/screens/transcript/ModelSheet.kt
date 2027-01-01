package dev.pooltime.ui.screens.transcript

import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowDropDown
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.addPathNodes
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.pooltime.core.model.DEFAULT_CHOICE
import dev.pooltime.core.model.EFFORT_LEVELS
import dev.pooltime.core.model.MODEL_OPTIONS
import dev.pooltime.core.model.ModelApplies
import dev.pooltime.core.model.ModelControl
import dev.pooltime.core.model.ModelReadout
import dev.pooltime.core.model.effortLabel
import dev.pooltime.core.model.effortSegmentLabel
import dev.pooltime.core.model.modelButtonDescription
import dev.pooltime.core.model.modelFamily
import dev.pooltime.core.model.modelLabel
import dev.pooltime.ui.components.Gap
import dev.pooltime.ui.components.SectionLabel
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Spacing

/** Test tags of the model control. */
const val MODEL_BUTTON = "model-button"
const val MODEL_SWITCH = "model-switch"
const val MODEL_SHEET_ERROR = "model-sheet-error"
const val MODEL_SHEET_PENDING = "model-sheet-pending"

/** `ErrorOutline` (Material, Apache 2.0): the core icon set lacks it. */
private val ErrorOutlineIcon: ImageVector by lazy {
    ImageVector.Builder("ErrorOutline", 24.dp, 24.dp, 24f, 24f)
        .addPath(
            addPathNodes("M11 15h2v2h-2zm0-8h2v6h-2zm.99-5C6.47 2 2 6.48 2 12s4.47 10 9.99 10C17.52 22 22 17.52 22 12S17.52 2 11.99 2zM12 20c-4.42 0-8-3.58-8-8s3.58-8 8-8 8 3.58 8 8-3.58 8-8 8z"),
            fill = SolidColor(Color.Black),
        )
        .build()
}

/**
 * The composer's model button (`Opus 5.5 · high ▾`), beside `+`: a spinner in place of the arrow
 * while a change goes or waits for the turn (with the new choice's label), an error icon after a
 * failure (with what it still runs on). The model ellipsizes, the effort never does. TalkBack hears
 * each state change (polite live region).
 */
@Composable
fun ModelButton(c: ModelControl.Shown, onClick: () -> Unit, modifier: Modifier = Modifier) {
    val label = if (c is ModelControl.Pending) c.to else c.now.label
    val description = modelButtonDescription(c)
    // A TextButton's touch target is 48 dp tall at least (Material's minimum interactive size).
    TextButton(
        onClick = onClick,
        enabled = c.enabled,
        modifier = modifier.widthIn(max = 180.dp).testTag(MODEL_BUTTON).semantics {
            contentDescription = description
            liveRegion = LiveRegionMode.Polite
        },
    ) {
        Row(Modifier.clearAndSetSemantics {}, verticalAlignment = Alignment.CenterVertically) {
            Text(label.model, style = MaterialTheme.typography.labelMedium, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f, fill = false))
            label.effort?.let { Text(" · $it", style = MaterialTheme.typography.labelMedium, maxLines = 1, softWrap = false) }
            when (c) {
                is ModelControl.Pending -> CircularProgressIndicator(Modifier.padding(start = Spacing.xs, end = 2.dp).size(14.dp), strokeWidth = 2.dp)
                is ModelControl.Failed -> Icon(ErrorOutlineIcon, null, Modifier.padding(start = 2.dp).size(18.dp), tint = LocalStatusColors.current.failed)
                is ModelControl.Idle -> Icon(Icons.Default.ArrowDropDown, null, Modifier.size(18.dp))
            }
        }
    }
}

/** The alias the session restarts with (what the model rows start on): Default without a flag. */
private fun startModel(now: ModelReadout): String? =
    if (now.modelFlag == null) DEFAULT_CHOICE else modelFamily(now.modelFlag)?.takeIf { f -> MODEL_OPTIONS.any { it.id == f } }

/** The line above Switch: when a change applies. */
fun appliesText(applies: ModelApplies): String = when (applies) {
    ModelApplies.Now -> "Restarts the session now. The next request rereads the conversation without its cache."
    ModelApplies.AfterTurn -> "Applies when this turn ends."
    ModelApplies.NextMessage -> "Applies with your next message."
}

/**
 * The model and effort sheet's content (in a [androidx.compose.material3.ModalBottomSheet]): what it
 * runs on, a pending or failed change at the top, effort then model, and a Switch pinned below.
 * [onSwitch] gets the model and effort to send (null keeps one).
 */
@Composable
fun ColumnScope.ModelSheetContent(c: ModelControl.Shown, onSwitch: (model: String?, effort: String?) -> Unit) {
    val now = c.now
    val baseModel = startModel(now)
    val baseEffort = now.effort?.takeIf { it in EFFORT_LEVELS }
    // A pending or failed change starts selected, so Try again sends it again.
    val (wantModel, wantEffort) = when (c) {
        is ModelControl.Pending -> c.model to c.effort
        is ModelControl.Failed -> c.model to c.effort
        is ModelControl.Idle -> null to null
    }
    // What is picked stays while the session goes on (a turn that ends, another answer): only another start takes its place.
    var model by remember(baseModel, wantModel) { mutableStateOf(wantModel ?: baseModel) }
    var effort by remember(baseEffort, wantEffort) { mutableStateOf(wantEffort ?: baseEffort) }
    val sendModel = model?.takeIf { it != baseModel }
    val sendEffort = effort?.takeIf { it != baseEffort && now.effortFixedBy == null }
    val sending = c is ModelControl.Pending && c.sending
    val failed = c is ModelControl.Failed
    Column(Modifier.weight(1f, fill = false).verticalScroll(rememberScrollState())) {
        Column(Modifier.padding(horizontal = Spacing.edge)) {
            Text("Model and effort", style = MaterialTheme.typography.titleMedium)
            Text("For this session only.", style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            if (c is ModelControl.Pending) {
                Gap(8)
                Row(Modifier.testTag(MODEL_SHEET_PENDING), verticalAlignment = Alignment.CenterVertically) {
                    CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp)
                    Spacer(Modifier.width(Spacing.s))
                    Text("Switching to ${c.to.text}…", style = MaterialTheme.typography.bodyMedium)
                }
            }
            if (c is ModelControl.Failed) {
                Gap(8)
                Text(
                    "Couldn't switch: ${c.error}",
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.error,
                    modifier = Modifier.testTag(MODEL_SHEET_ERROR),
                )
            }
            Gap(16)
            SectionLabel("Effort")
            Gap(8)
            EffortChoice(effort, enabled = now.effortFixedBy == null) { effort = it }
            Gap(4)
            val note = when {
                now.effortFixedBy != null -> "Effort is fixed by ${now.effortFixedBy} on ${now.machine}."
                now.effortFromProfile && now.effort != null -> "Now: ${now.effort} (profile default)"
                else -> "Higher effort thinks longer and uses more of your pool."
            }
            Text(note, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            if (now.effortFlag != null && now.effortFixedBy == null) {
                TextButton(onClick = { effort = DEFAULT_CHOICE }, enabled = effort != DEFAULT_CHOICE) { Text("Use the profile's default effort") }
            }
            Gap(16)
            SectionLabel("Model")
        }
        Column(Modifier.selectableGroup()) {
            for (o in MODEL_OPTIONS) {
                val selected = model == o.id
                val inUse = o.id != DEFAULT_CHOICE && o.id == now.family
                ListItem(
                    headlineContent = { Text(o.label, fontWeight = if (selected) FontWeight.SemiBold else null) },
                    leadingContent = { RadioButton(selected = selected, onClick = null) },
                    trailingContent = if (inUse) ({ Text("in use", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.primary) }) else null,
                    colors = ListItemDefaults.colors(containerColor = Color.Transparent),
                    modifier = Modifier.testTag("model-option-${o.id}").selectable(selected = selected, role = Role.RadioButton) { model = o.id },
                )
            }
        }
    }
    HorizontalDivider()
    Column(Modifier.padding(horizontal = Spacing.edge, vertical = Spacing.m)) {
        Text(appliesText(now.applies), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        Gap(8)
        Button(
            onClick = { onSwitch(sendModel ?: wantModel.takeIf { failed }, sendEffort ?: wantEffort.takeIf { failed }) },
            enabled = c.enabled && !sending && (sendModel != null || sendEffort != null || (failed && (wantModel != null || wantEffort != null))),
            modifier = Modifier.fillMaxWidth().testTag(MODEL_SWITCH),
        ) { Text(if (failed) "Try again" else "Switch") }
    }
}

/**
 * The effort levels: segments, or radio rows at a large font scale or on a narrow window, where five
 * segments would not fit their words. Nothing selected when the effort is not known.
 */
@Composable
private fun EffortChoice(selected: String?, enabled: Boolean, onPick: (String) -> Unit) {
    val fontScale = LocalDensity.current.fontScale
    BoxWithConstraints(Modifier.fillMaxWidth()) {
        if (fontScale > 1.3f || maxWidth < 328.dp) {
            Column(Modifier.selectableGroup()) {
                for (l in EFFORT_LEVELS) {
                    ListItem(
                        headlineContent = { Text(effortLabel(l)) },
                        leadingContent = { RadioButton(selected = selected == l, onClick = null, enabled = enabled) },
                        colors = ListItemDefaults.colors(containerColor = Color.Transparent),
                        modifier = Modifier.testTag("effort-option-$l").selectable(selected = selected == l, enabled = enabled, role = Role.RadioButton) { onPick(l) },
                    )
                }
            }
        } else {
            SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
                EFFORT_LEVELS.forEachIndexed { i, l ->
                    SegmentedButton(
                        selected = selected == l,
                        onClick = { onPick(l) },
                        enabled = enabled,
                        shape = SegmentedButtonDefaults.itemShape(i, EFFORT_LEVELS.size),
                        icon = {},
                        modifier = Modifier.testTag("effort-option-$l"),
                    ) { Text(effortSegmentLabel(l), maxLines = 1, overflow = TextOverflow.Clip) }
                }
            }
        }
    }
}

/** Details' model lines: the last answer's model, what it restarts with, and the effort. */
@Composable
fun ModelDetailLines(now: ModelReadout, detail: @Composable (label: String, value: String) -> Unit) {
    detail("Last answer", now.answered?.let(::modelLabel) ?: "none yet")
    detail("Restarts with", (now.modelFlag?.let(::modelLabel) ?: "Profile default") + (now.effortFlag?.let { " · $it" } ?: ""))
    detail("Effort", now.effort?.let { if (now.effortFromProfile) "$it (profile default)" else it } ?: "profile default")
}
