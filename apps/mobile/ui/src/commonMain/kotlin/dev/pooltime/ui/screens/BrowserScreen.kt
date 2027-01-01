package dev.pooltime.ui.screens

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowBack
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.SuggestionChip
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.lifecycle.compose.LifecycleStartEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.pooltime.core.proto.PortInfo
import dev.pooltime.core.vm.BrowserUi
import dev.pooltime.core.vm.BrowserViewModel
import dev.pooltime.ui.components.CenteredMessage
import dev.pooltime.ui.platform.BrowserView
import dev.pooltime.ui.theme.Spacing
import org.koin.compose.viewmodel.koinViewModel
import org.koin.core.parameter.parametersOf

/** Test tags. */
const val PORTS_ROW = "ports-row"
const val ANOTHER_PORT = "another-port"
const val BROWSER_PAGE = "browser-page"

/**
 * A machine's port in the in-app browser, through port tunnels: the page at
 * `http://127.0.0.1:<port>/` on the phone, which the tunnels carry to the machine's own port.
 * The tunnels live as long as the screen (and stop after a while in the background).
 */
@Composable
fun BrowserScreen(machine: String, session: String, port: Int, onBack: () -> Unit) {
    val vm: BrowserViewModel = koinViewModel(key = "$machine:$session:$port") { parametersOf(machine, session, port) }
    val ui by vm.ui.collectAsStateWithLifecycle()
    LifecycleStartEffect(vm) {
        vm.foreground()
        onStopOrDispose { vm.background() }
    }
    // The page that shows comes back after a turned phone and after a while in the background.
    var at by rememberSaveable(ui.url) { mutableStateOf(ui.url) }
    BrowserContent(
        ui,
        onBack = onBack,
        onReload = vm::reload,
        onOpenPort = vm::openPort,
        onNoticeShown = vm::noticeShown,
        page = { url, reload, m -> BrowserView(url, pageToOpen(url, at), reload, ui.clearWebData, vm::webDataCleared, { if (it.startsWith("http")) at = it }, m) },
    )
}

/** The page to open [url]'s port at: [last], the one it showed, when that is of this port. After the app was killed another one may not be open any more. */
internal fun pageToOpen(url: String, last: String): String =
    last.takeIf { it.startsWith(url) || it.startsWith(url.replace("127.0.0.1", "localhost")) } ?: url

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun BrowserContent(
    ui: BrowserUi,
    onBack: () -> Unit,
    onReload: () -> Unit,
    onOpenPort: (Int) -> Unit,
    onNoticeShown: () -> Unit = {},
    page: @Composable (url: String, reload: Int, modifier: Modifier) -> Unit,
) {
    val snackbar = remember { SnackbarHostState() }
    var menu by remember { mutableStateOf(false) }
    var asking by remember { mutableStateOf(false) }
    LaunchedEffect(ui.notice) {
        ui.notice?.let {
            snackbar.showSnackbar(it)
            onNoticeShown()
        }
    }
    if (asking) PortDialog(onDismiss = { asking = false }, onOpen = { asking = false; onOpenPort(it) })
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(ui.title, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.titleMedium) },
                navigationIcon = { IconButton(onClick = onBack) { Icon(Icons.Default.ArrowBack, "Back") } },
                actions = {
                    IconButton(onClick = onReload, enabled = ui.ready) { Icon(Icons.Default.Refresh, "Reload") }
                    // A page that calls a second local port (its API) needs that port open too.
                    if (ui.anyPort || ui.otherPorts.isNotEmpty()) {
                        IconButton(onClick = { menu = true }) { Icon(Icons.Default.MoreVert, "More") }
                        DropdownMenu(menu, { menu = false }) {
                            for (p in ui.otherPorts) {
                                DropdownMenuItem(
                                    text = { Text("Open ${portLabel(p)}") },
                                    onClick = { menu = false; onOpenPort(p.port) },
                                )
                            }
                            if (ui.anyPort) {
                                DropdownMenuItem(
                                    text = { Text("Open another port…") },
                                    onClick = { menu = false; asking = true },
                                    modifier = Modifier.testTag(ANOTHER_PORT),
                                )
                            }
                        }
                    }
                },
                colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
            )
        },
        snackbarHost = { SnackbarHost(snackbar) },
    ) { pad ->
        val body = Modifier.padding(pad).fillMaxSize()
        when {
            ui.error != null -> Column(body) { CenteredMessage("Can't open localhost:${ui.port}", ui.error) }
            ui.paused -> Column(body) { CenteredMessage("Paused", "The tunnels closed while the app was in the background.", loading = true) }
            !ui.ready -> Column(body) { CenteredMessage("Opening localhost:${ui.port}…", loading = true) }
            else -> page(ui.url, ui.reload, body.testTag(BROWSER_PAGE))
        }
    }
}

/**
 * The ports a session's processes listen on (`5173 · node`); a tap opens one in the in-app
 * browser. "Other port…" asks for any port, offered only when the machine allows it.
 */
@Composable
fun PortsRow(ports: List<PortInfo>, anyPort: Boolean, onOpen: (Int) -> Unit, modifier: Modifier = Modifier) {
    if (ports.isEmpty() && !anyPort) return
    var asking by remember { mutableStateOf(false) }
    if (asking) PortDialog(onDismiss = { asking = false }, onOpen = { asking = false; onOpen(it) })
    Row(
        modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(horizontal = Spacing.l).testTag(PORTS_ROW),
        horizontalArrangement = Arrangement.spacedBy(Spacing.s),
    ) {
        for (p in ports.sortedBy { it.port }) {
            SuggestionChip(onClick = { onOpen(p.port) }, label = { Text(portLabel(p), maxLines = 1) })
        }
        if (anyPort) {
            SuggestionChip(onClick = { asking = true }, label = { Text("Other port…") }, modifier = Modifier.testTag(ANOTHER_PORT))
        }
    }
}

/** `5173 · node`; the number alone when the process is not known. */
fun portLabel(p: PortInfo): String = if (p.process.isBlank()) "${p.port}" else "${p.port} · ${p.process}"

@Composable
private fun PortDialog(onDismiss: () -> Unit, onOpen: (Int) -> Unit) {
    var text by remember { mutableStateOf("") }
    val port = text.toIntOrNull()?.takeIf { it in 1..65535 }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Open another port") },
        text = {
            OutlinedTextField(
                value = text,
                onValueChange = { v -> text = v.filter(Char::isDigit).take(5) },
                label = { Text("Port") },
                singleLine = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
            )
        },
        confirmButton = { TextButton(onClick = { port?.let(onOpen) }, enabled = port != null) { Text("Open") } },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}
