package dev.pooltime.ui.screens

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowBack
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material3.Button
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.compose.currentStateAsState
import dev.pooltime.core.transcript.APK_MIME
import dev.pooltime.core.transcript.basename
import dev.pooltime.core.update.ApkVerdict
import dev.pooltime.core.update.AppFileUi
import dev.pooltime.core.update.AppPackage
import dev.pooltime.core.vm.AppFileViewModel
import dev.pooltime.ui.components.BarTitle
import dev.pooltime.ui.components.CenteredMessage
import dev.pooltime.ui.components.barHeight
import dev.pooltime.ui.components.scaffoldTopAndSides
import dev.pooltime.ui.platform.AppInstaller
import dev.pooltime.ui.platform.SAVE_LABEL
import dev.pooltime.ui.platform.SaveSource
import kotlinx.coroutines.launch
import org.koin.compose.viewmodel.koinViewModel
import org.koin.core.parameter.parametersOf

/**
 * An APK a session links to: downloaded with its progress, checked ([ApkVerdict]) and, when it is
 * this app signed with the same key, handed to Android's installer, which always asks. The setting
 * that lets the app do so is asked for once, when it is needed.
 */
@Composable
internal fun AppFileScreen(machine: String, path: String, session: String, installer: AppInstaller, onBack: () -> Unit) {
    // Survives Android stopping the app, which it may do when the setting is switched on.
    var kept by rememberSaveable(path) { mutableStateOf<String?>(null) }
    var afterSetting by rememberSaveable(path) { mutableStateOf(false) }
    val vm: AppFileViewModel = koinViewModel(key = "apk:$machine:$path:$session") { parametersOf(machine, path, session, kept) }
    val app = vm.download
    val ui by app.ui.collectAsStateWithLifecycle()
    val shown by app.shownPath.collectAsStateWithLifecycle()
    val on by app.shownMachine.collectAsStateWithLifecycle()
    val scope = rememberCoroutineScope()
    val snackbar = remember { SnackbarHostState() }
    val save = rememberSaveWithNote(snackbar)
    var allowed by remember { mutableStateOf(installer.allowed()) }
    LifecycleResumeEffect(installer) {
        allowed = installer.allowed()
        onPauseOrDispose {}
    }
    fun install() {
        scope.launch {
            val file = app.readyToInstall() ?: return@launch
            if (!installer.install(file.path)) snackbar.showSnackbar("Android's installer didn't open")
        }
    }
    val done = ui as? AppFileUi.Downloaded
    LaunchedEffect(done) { if (done != null) kept = done.file.name }
    // The installer opens by itself once after the download, and once after the setting was
    // switched on: only over this screen, never over another one or another app.
    val here by LocalLifecycleOwner.current.lifecycle.currentStateAsState()
    LaunchedEffect(done?.file?.name, allowed, here) {
        if (done?.verdict !is ApkVerdict.Update || !allowed || here != Lifecycle.State.RESUMED) return@LaunchedEffect
        val next = app.takeInstall()
        if (next || afterSetting) {
            afterSetting = false
            install()
        }
    }
    var menu by remember { mutableStateOf(false) }
    fun saveIt() {
        done?.let { save(basename(shown), APK_MIME, SaveSource.OnDevice(it.file.path)) }
    }
    Scaffold(
        snackbarHost = { SnackbarHost(snackbar) },
        topBar = {
            TopAppBar(
                title = { BarTitle(basename(shown), "$on · $shown") },
                expandedHeight = barHeight(),
                navigationIcon = { IconButton(onClick = onBack) { Icon(Icons.Default.ArrowBack, "Back") } },
                actions = {
                    if (done != null) {
                        IconButton(onClick = { menu = true }) { Icon(Icons.Default.MoreVert, "More") }
                        DropdownMenu(menu, { menu = false }) {
                            DropdownMenuItem(text = { Text(SAVE_LABEL) }, onClick = {
                                menu = false
                                saveIt()
                            })
                        }
                    }
                },
                colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
            )
        },
    ) { pad ->
        Box(Modifier.scaffoldTopAndSides(pad).fillMaxSize()) {
            AppFile(
                ui, app.installed, allowed,
                onDownload = app::download,
                onCancel = app::cancel,
                onRetry = app::retry,
                onAgain = app::again,
                onSetting = {
                    afterSetting = true
                    installer.openSetting()
                },
                onInstall = ::install,
                onSave = ::saveIt,
            )
        }
    }
}

/** The card of an APK in each of its states. */
@Composable
internal fun AppFile(
    ui: AppFileUi,
    installed: AppPackage,
    allowed: Boolean,
    onDownload: () -> Unit = {},
    onCancel: () -> Unit = {},
    onRetry: () -> Unit = {},
    onAgain: () -> Unit = {},
    onSetting: () -> Unit = {},
    onInstall: () -> Unit = {},
    onSave: () -> Unit = {},
) {
    when (ui) {
        AppFileUi.Loading -> CenteredMessage("Loading…", null, loading = true)
        is AppFileUi.Failed -> CenteredMessage(
            if (ui.message.startsWith("no file ")) "File not found" else "Couldn't get the file", ui.message, "Try again", onRetry,
        )
        is AppFileUi.TooBig -> FileCard {
            Head("Android app · ${ui.tooLarge.sizeMb} MB")
            Say(
                "Too large to open here: the limit is ${ui.tooLarge.limitMb} MB." +
                    // Any file's limit: a machine from before APKs had their own.
                    if (ui.tooLarge.limitMb <= 25) " Update pooltime on its machine: newer ones send larger apps." else "",
            )
        }
        is AppFileUi.Found -> FileCard {
            Head("Android app · ${mb(ui.size)} MB")
            Main("Download and install", onDownload)
        }
        is AppFileUi.Downloading -> FileCard {
            Head("${mb(ui.got)} of ${mb(ui.size)} MB")
            LinearProgressIndicator({ part(ui.got, ui.size) }, Modifier.fillMaxWidth())
            OutlinedButton(onClick = onCancel, modifier = Modifier.fillMaxWidth()) { Text("Cancel") }
        }
        AppFileUi.Checking -> FileCard {
            Head("Checking the app…")
            LinearProgressIndicator(Modifier.fillMaxWidth())
        }
        is AppFileUi.Stopped -> FileCard {
            Head("Stopped at ${mb(ui.got)} of ${mb(ui.size)} MB")
            Say(ui.message)
            Main("Go on", onDownload)
        }
        is AppFileUi.Downloaded -> FileCard {
            val yours = installed.version
            when (val v = ui.verdict) {
                is ApkVerdict.Update -> {
                    Head(nameOf(v.apk))
                    if (allowed) {
                        val sameNumber = v.apk.version.substringBefore(' ') == yours.substringBefore(' ')
                        Say("You have $yours" + if (sameNumber) ": the same version, another build." else ".")
                        Main("Install", onInstall)
                    } else {
                        Say("Android needs your OK once: switch on “Allow from this source”. The install goes on when you come back.")
                        Main("Open the setting", onSetting)
                    }
                }
                is ApkVerdict.Same -> {
                    Head(nameOf(v.apk))
                    Say("You have this build.")
                }
                is ApkVerdict.Older -> {
                    Head(nameOf(v.apk))
                    Say("Older than yours, $yours. Android can't put an older version over a newer one.")
                }
                is ApkVerdict.OtherKey -> {
                    Head(nameOf(v.apk))
                    Say("Signed with another key than your pooltime, so it can't update it. Installing it by hand means removing pooltime first: you'd be signed out.")
                    Other(SAVE_LABEL, onSave)
                }
                is ApkVerdict.OtherApp -> {
                    Head(nameOf(v.apk))
                    Say("Another app. Only pooltime's own updates install from here.")
                    Main(SAVE_LABEL, onSave)
                }
                ApkVerdict.Damaged -> {
                    Head("Not a working Android app")
                    Say("The file is damaged or incomplete, or needs a newer Android.")
                    Main("Download again", onAgain)
                }
            }
        }
    }
}

private fun nameOf(a: AppPackage) = "${a.label} ${a.version}"

@Composable
private fun Head(text: String) = Text(text, style = MaterialTheme.typography.titleMedium)

@Composable
private fun Say(text: String) = Text(text, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)

@Composable
private fun Main(label: String, onClick: () -> Unit) = Button(onClick = onClick, modifier = Modifier.fillMaxWidth()) { Text(label) }

@Composable
private fun Other(label: String, onClick: () -> Unit) = OutlinedButton(onClick = onClick, modifier = Modifier.fillMaxWidth()) { Text(label) }

/** Whole megabytes, so the number doesn't flicker while it counts. */
private fun mb(n: Long): Long = (n + (1L shl 19)) shr 20

private fun part(got: Long, size: Long): Float = if (size <= 0) 0f else (got.toFloat() / size).coerceIn(0f, 1f)
