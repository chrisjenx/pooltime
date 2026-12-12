package dev.pooltime.ui.screens

import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.heightIn
import dev.pooltime.ui.theme.Spacing
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.pooltime.core.vm.OnboardingViewModel
import dev.pooltime.ui.components.Gap
import dev.pooltime.ui.components.PoolMark
import dev.pooltime.ui.components.rememberHaptics
import dev.pooltime.ui.platform.QrScanner
import dev.pooltime.ui.platform.qrScanSupported
import dev.pooltime.ui.theme.Mono
import org.koin.compose.viewmodel.koinViewModel

@Suppress("DEPRECATION")
@Composable
fun OnboardingScreen(vm: OnboardingViewModel = koinViewModel()) {
    val s by vm.state.collectAsStateWithLifecycle()
    val clipboard = LocalClipboardManager.current
    val haptics = rememberHaptics()
    var scanning by remember { mutableStateOf(false) }
    if (scanning) {
        QrScanner(
            onResult = {
                scanning = false
                haptics.confirm()
                vm.setCode(it)
            },
            onClose = { scanning = false },
        )
        return
    }
    Surface(Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
        Column(
            Modifier.fillMaxSize().safeDrawingPadding().imePadding().verticalScroll(rememberScrollState()).padding(24.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Column(Modifier.widthIn(max = 480.dp).fillMaxWidth()) {
                Gap(24)
                PoolMark(56.dp, ring = MaterialTheme.colorScheme.primary, wave = MaterialTheme.colorScheme.secondary)
                Gap(20)
                Text("pooltime", style = MaterialTheme.typography.displaySmall)
                Gap(6)
                Text(
                    "Your Claude Code fleet and subscription pool, on your phone.",
                    style = MaterialTheme.typography.bodyLarge,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Gap(28)
                Text("Join your fleet server", style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
                Gap(6)
                Text(
                    "On the machine running the fleet server, create a code for this phone. " +
                        "With --admin the phone also gets chat and pool status.",
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Gap(10)
                Surface(color = MaterialTheme.colorScheme.surfaceContainerHigh, shape = MaterialTheme.shapes.small) {
                    Text(
                        "pooltime server add-view phone --admin --qr",
                        style = Mono,
                        modifier = Modifier.fillMaxWidth().padding(12.dp),
                    )
                }
                Gap(20)
                OutlinedTextField(
                    value = s.code,
                    onValueChange = vm::setCode,
                    label = { Text("Join code") },
                    placeholder = { Text("ptj1.…") },
                    textStyle = Mono,
                    minLines = 3,
                    maxLines = 5,
                    isError = s.codeError != null,
                    supportingText = s.codeError?.let { e -> { Text(e) } },
                    modifier = Modifier.fillMaxWidth(),
                )
                // Wraps at a large font scale instead of squeezing the second button.
                FlowRow(horizontalArrangement = Arrangement.spacedBy(Spacing.s), verticalArrangement = Arrangement.spacedBy(Spacing.xs)) {
                    OutlinedButton(onClick = { clipboard.getText()?.text?.let(vm::setCode) }) { Text("Paste") }
                    if (qrScanSupported) OutlinedButton(onClick = { scanning = true }) { Text("Scan QR code") }
                }
                s.preview?.let { p ->
                    Gap(16)
                    Card(colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.primaryContainer)) {
                        Column(Modifier.padding(16.dp).fillMaxWidth()) {
                            Text("Server", style = MaterialTheme.typography.labelMedium)
                            Text(p.hostPort, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
                            Gap(6)
                            Text("Certificate", style = MaterialTheme.typography.labelMedium)
                            if (p.systemTrust) {
                                Text(
                                    "Verified by this device's certificate authorities; host name checked.",
                                    style = MaterialTheme.typography.bodySmall,
                                )
                            } else {
                                Text(p.fingerprint.chunked(4).take(4).joinToString(" ") + " …", style = Mono)
                                Gap(4)
                                Text(
                                    "Only this certificate will be trusted for this server.",
                                    style = MaterialTheme.typography.bodySmall,
                                )
                            }
                        }
                    }
                }
                s.error?.let {
                    Gap(16)
                    Text(it, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodyMedium)
                }
                Gap(24)
                Button(
                    onClick = {
                        haptics.tap()
                        vm.join()
                    },
                    enabled = s.preview != null && !s.joining,
                    modifier = Modifier.fillMaxWidth().heightIn(min = 52.dp),
                ) {
                    if (s.joining) {
                        CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                        Spacer(Modifier.size(12.dp))
                        Text("Joining…")
                    } else {
                        Text("Join")
                    }
                }
                Gap(12)
                Text(
                    "Codes are single use and expire after 10 minutes. The phone must reach the server " +
                        "(same network or VPN).",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
    }
}
