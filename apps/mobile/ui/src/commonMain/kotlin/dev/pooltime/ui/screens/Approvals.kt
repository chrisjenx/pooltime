package dev.pooltime.ui.screens

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import dev.pooltime.core.proto.FetchApproval
import dev.pooltime.core.sessions.approvalExpiry
import dev.pooltime.core.sessions.approvalTitle
import dev.pooltime.core.sessions.sizeWords
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Spacing

/** Test tag of a file request's card. */
const val APPROVAL_CARD = "approval-card"

/**
 * A fetch waiting for the owner: who asks, each exact file (path, size) on which machine, why it
 * isn't shared without asking, when the request expires, and Approve (that one fetch, once) or Deny.
 */
@Composable
fun ApprovalCard(a: FetchApproval, now: Long, onAnswer: (FetchApproval, Boolean) -> Unit, modifier: Modifier = Modifier) {
    val warn = LocalStatusColors.current.needsInput
    Surface(
        color = warn.copy(alpha = 0.10f),
        shape = MaterialTheme.shapes.medium,
        modifier = modifier.fillMaxWidth().padding(horizontal = Spacing.m, vertical = Spacing.xs).testTag(APPROVAL_CARD),
    ) {
        Column(Modifier.padding(Spacing.m), verticalArrangement = Arrangement.spacedBy(Spacing.xs)) {
            Text("File request", style = MaterialTheme.typography.labelLarge, color = warn, fontWeight = FontWeight.SemiBold)
            Text(approvalTitle(a), style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.SemiBold)
            for (f in a.files) {
                Text(
                    "${f.path} · ${sizeWords(f.size)}",
                    style = MaterialTheme.typography.bodySmall,
                    fontFamily = FontFamily.Monospace,
                )
            }
            Text(
                "${a.reason.replaceFirstChar { it.uppercase() }} · ${approvalExpiry(a, now)}",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
                OutlinedButton(onClick = { onAnswer(a, false) }) { Text("Deny") }
                Spacer(Modifier.width(Spacing.s))
                Button(onClick = { onAnswer(a, true) }) { Text("Approve") }
            }
        }
    }
}
