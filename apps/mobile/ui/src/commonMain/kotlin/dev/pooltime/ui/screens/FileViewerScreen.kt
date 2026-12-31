package dev.pooltime.ui.screens

import androidx.compose.material3.AlertDialog
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.runtime.LaunchedEffect
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import androidx.compose.foundation.layout.heightIn
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.platform.testTag

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowBack
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Share
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Button
import androidx.compose.material3.SnackbarDuration
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.SnackbarResult
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.pooltime.core.transcript.FileKind
import dev.pooltime.core.transcript.basename
import dev.pooltime.core.transcript.designKindLabel
import dev.pooltime.core.transcript.isApk
import dev.pooltime.core.transcript.looksLikeText
import dev.pooltime.core.transcript.mimeOf
import dev.pooltime.core.transcript.resolveFilePath
import dev.pooltime.core.util.webLink
import dev.pooltime.core.vm.FileUi
import dev.pooltime.core.vm.FileViewerViewModel
import dev.pooltime.ui.components.BarTitle
import dev.pooltime.ui.components.CenteredMessage
import dev.pooltime.ui.components.CodeBlock
import dev.pooltime.ui.components.FILE_LINK
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.components.MarkdownText
import dev.pooltime.ui.components.barHeight
import dev.pooltime.ui.components.scaffoldTopAndSides
import dev.pooltime.ui.components.MediaIcons
import dev.pooltime.ui.components.ZoomableImage
import dev.pooltime.ui.platform.HtmlView
import dev.pooltime.ui.platform.MediaPlayer
import dev.pooltime.ui.platform.SAVE_LABEL
import dev.pooltime.ui.platform.SaveSource
import dev.pooltime.ui.platform.rememberAppInstaller
import dev.pooltime.ui.platform.rememberFileSave
import dev.pooltime.ui.platform.rememberDecodedImage
import dev.pooltime.ui.platform.PdfView
import dev.pooltime.ui.platform.rememberFileHandoff
import dev.pooltime.ui.theme.Spacing
import org.koin.compose.viewmodel.koinViewModel
import org.koin.core.parameter.parametersOf
import kotlin.io.encoding.Base64

/**
 * A file on a session's machine: images (animated ones play; pinch or double-tap to zoom), video
 * and audio (played from an app-private copy), SVG, PDFs, Markdown, HTML (sandboxed, its own files
 * inlined, scripts off unless switched on, or its source), text, and for design and other files the
 * app cannot show, what it is and "Save" or "Open with" another app. Every file can be saved to the
 * device, and opened with or shared to another app. An APK is the app's own update, on Android
 * ([AppFileScreen]). A file over the fleet agent's cap says so, with its size.
 */
@Composable
fun FileViewerScreen(machine: String, path: String, session: String, onBack: () -> Unit, onOpenFile: (String) -> Unit) {
    val installer = rememberAppInstaller()
    if (installer != null && isApk(path)) AppFileScreen(machine, path, session, installer, onBack) else AnyFileScreen(machine, path, session, onBack, onOpenFile)
}

@Composable
private fun AnyFileScreen(machine: String, path: String, session: String, onBack: () -> Unit, onOpenFile: (String) -> Unit) {
    val vm: FileViewerViewModel = koinViewModel(key = "$machine:$path:$session") { parametersOf(machine, path, session) }
    val ui by vm.ui.collectAsStateWithLifecycle()
    // Where the file really is: the agent may find a name the session wrote in another folder.
    val shown by vm.shownPath.collectAsStateWithLifecycle()
    // And on which machine: another session's file may be on another one.
    val on by vm.shownMachine.collectAsStateWithLifecycle()
    val scripts by vm.scripts.collectAsStateWithLifecycle()
    val uri = LocalUriHandler.current
    val handoff = rememberFileHandoff()
    val snackbar = remember { SnackbarHostState() }
    val save = rememberSaveWithNote(snackbar)
    // A link inside the file: a web link to the browser, a file next to it (or anywhere on the
    // machine) to this viewer.
    val open: (String) -> Unit = remember(shown) {
        { t ->
            when {
                t.startsWith(FILE_LINK) -> resolveFilePath(t.removePrefix(FILE_LINK), shown.substringBeforeLast('/'))?.let(onOpenFile)
                webLink(t) != null -> runCatching { uri.openUri(webLink(t)!!) }
                t.startsWith("/") || t.startsWith("~/") -> onOpenFile(t)
                else -> vm.linkTarget(t)?.let(onOpenFile)
            }
        }
    }
    val links = remember(open) { LinkHandler { open(it) } }
    var leaving by remember { mutableStateOf<String?>(null) }
    leaving?.let { url ->
        AlertDialog(
            onDismissRequest = { leaving = null },
            title = { Text("Open this link?") },
            text = {
                Column(Modifier.heightIn(max = 240.dp).verticalScroll(rememberScrollState())) {
                    Text("The page's scripts are running, so the address may carry what the page read. It opens in the browser:")
                    Text(url, style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace, modifier = Modifier.padding(top = Spacing.s).testTag(LEAVE_URL))
                }
            },
            confirmButton = { TextButton(onClick = { leaving = null; runCatching { uri.openUri(url) } }) { Text("Open") } },
            dismissButton = { TextButton(onClick = { leaving = null }) { Text("Cancel") } },
        )
    }
    var source by rememberSaveable(path) { mutableStateOf(false) }
    var asText by rememberSaveable(path) { mutableStateOf(false) }
    var menu by remember { mutableStateOf(false) }
    val loaded = ui as? FileUi.Loaded
    val kind = loaded?.kind
    Scaffold(
        snackbarHost = { SnackbarHost(snackbar) },
        topBar = {
            TopAppBar(
                title = { BarTitle(basename(shown), "$on · $shown") },
                expandedHeight = barHeight(),
                navigationIcon = { IconButton(onClick = onBack) { Icon(Icons.Default.ArrowBack, "Back") } },
                actions = {
                    if (kind == FileKind.Html || kind == FileKind.Svg) {
                        TextButton(onClick = { source = !source }) { Text(if (source) "Page" else "Source") }
                    }
                    if (loaded != null) {
                        IconButton(onClick = { handoff(basename(shown), loaded.bytes, mimeOf(shown), false) }) { Icon(Icons.Default.Share, "Share") }
                        IconButton(onClick = { menu = true }) { Icon(Icons.Default.MoreVert, "More") }
                        DropdownMenu(menu, { menu = false }) {
                            DropdownMenuItem(text = { Text(SAVE_LABEL) }, onClick = {
                                menu = false
                                save(basename(shown), mimeOf(shown), SaveSource.Bytes(loaded.bytes))
                            })
                            DropdownMenuItem(text = { Text("Open with…") }, onClick = {
                                menu = false
                                handoff(basename(shown), loaded.bytes, mimeOf(shown), true)
                            })
                            if (kind == FileKind.Html) {
                                DropdownMenuItem(
                                    text = { Text(if (scripts) "Stop scripts" else "Run scripts") },
                                    onClick = {
                                        menu = false
                                        vm.setScripts(!scripts)
                                    },
                                    modifier = Modifier.testTag(SCRIPTS_MENU),
                                )
                                if (!scripts) {
                                    DropdownMenuItem(
                                        text = { Text("Always run scripts on $on", maxLines = 1, overflow = TextOverflow.Ellipsis) },
                                        onClick = {
                                            menu = false
                                            vm.alwaysRunScripts()
                                        },
                                    )
                                }
                            }
                        }
                    }
                },
                colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
            )
        },
    ) { pad ->
        // Scrolling content runs under the navigation bar, ending above it.
        val bottom = pad.calculateBottomPadding()
        Box(Modifier.scaffoldTopAndSides(pad).fillMaxSize()) {
            when (val u = ui) {
                FileUi.Loading -> CenteredMessage("Loading…", null, loading = true)
                is FileUi.Failed -> CenteredMessage(if (u.missing) "File not found" else "Couldn't open the file", u.message, "Try again", vm::load)
                is FileUi.TooBig -> TooBigFile(u, on)
                is FileUi.Loaded -> when {
                    (u.kind == FileKind.Html || u.kind == FileKind.Svg) && source -> TextFile(u, shown, links, bottom)
                    u.kind == FileKind.Image -> ImageFile(u, shown, bottom) { handoff(basename(shown), u.bytes, mimeOf(shown), true) }
                    u.kind == FileKind.Video || u.kind == FileKind.Audio -> MediaFileView(u, vm, bottom) {
                        handoff(basename(shown), u.bytes, mimeOf(shown), true)
                    }
                    u.kind == FileKind.Svg -> HtmlView(
                        "<body style=\"margin:0\"><img style=\"width:100%;height:auto\" src=\"data:image/svg+xml;base64,${Base64.encode(u.bytes)}\"></body>",
                        Modifier.fillMaxSize().padding(bottom = bottom),
                        shown,
                    )
                    u.kind == FileKind.Pdf -> PdfView(u.bytes, Modifier.fillMaxSize().padding(bottom = bottom))
                    u.kind == FileKind.Html -> Box(Modifier.fillMaxSize().padding(bottom = bottom)) {
                        Column(Modifier.fillMaxSize()) {
                            if (u.missing > 0) {
                                Text(
                                    "${u.missing} file(s) the page uses could not be fetched from $on",
                                    style = MaterialTheme.typography.labelMedium,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    modifier = Modifier.padding(horizontal = Spacing.m, vertical = Spacing.xs),
                                )
                            }
                            HtmlView(u.html ?: u.text, Modifier.fillMaxSize(), shown, scripts) { l ->
                                // Another of the machine's files opens here; a web link in the browser,
                                // after a look at the whole address when the page's scripts run (a
                                // script can write what it read into a link).
                                when {
                                    l.startsWith("/") || l.startsWith("~/") -> onOpenFile(l)
                                    scripts -> webLink(l)?.let { leaving = it }
                                    else -> webLink(l)?.let { runCatching { uri.openUri(it) } }
                                }
                            }
                        }
                        // Scripts off: a pill over the page for a few seconds, no row of its own (the
                        // menu switches them either way). Shown again each time they go off.
                        if (u.usesScripts && !scripts) {
                            ScriptsOffPill(onRun = { vm.setScripts(true) }, Modifier.align(Alignment.TopCenter).padding(top = Spacing.s))
                        }
                    }
                    u.kind == FileKind.Markdown -> Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(Spacing.l).padding(bottom = bottom)) {
                        MarkdownText(u.text, links)
                    }
                    (u.kind == FileKind.Design || u.kind == FileKind.Binary) && asText -> TextFile(u, shown, links, bottom)
                    u.kind == FileKind.Design || u.kind == FileKind.Binary -> OtherFile(
                        u, shown,
                        canText = remember(u) { looksLikeText(u.bytes) },
                        onText = { asText = true },
                        onSave = { save(basename(shown), mimeOf(shown), SaveSource.Bytes(u.bytes)) },
                        onOpenWith = { handoff(basename(shown), u.bytes, mimeOf(shown), true) },
                        onShare = { handoff(basename(shown), u.bytes, mimeOf(shown), false) },
                    )
                    else -> TextFile(u, shown, links, bottom)
                }
            }
        }
    }
}

@Composable
private fun TextFile(u: FileUi.Loaded, path: String, links: LinkHandler, bottom: androidx.compose.ui.unit.Dp) {
    Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(Spacing.m).padding(bottom = bottom)) {
        if (u.cut) {
            Text(
                "Showing the first ${FileUi.MAX_TEXT / 1000} thousand characters of ${sizeOf(u.bytes.size)}",
                style = MaterialTheme.typography.labelMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(bottom = Spacing.s),
            )
        }
        CodeBlock(u.text, path.substringAfterLast('.', ""), onLink = links)
    }
}

/**
 * An image, decoded off the main thread (a large screenshot takes a while), animated when it has
 * frames, fitted to the space and zoomable.
 */
@Composable
private fun ImageFile(u: FileUi.Loaded, path: String, bottom: androidx.compose.ui.unit.Dp, onOpenWith: () -> Unit) {
    when (val b = rememberDecodedImage(u.bytes)) {
        null -> CenteredMessage("Loading…", null, loading = true)
        else -> b.getOrNull()?.let { painter ->
            ZoomableImage(painter, basename(path), key = path, modifier = Modifier.fillMaxSize().padding(bottom = bottom))
        } ?: CenteredMessage("Not an image this device can show", "Open it with another app instead.", "Open with…", onOpenWith)
    }
}

/**
 * A video or audio file, played from a copy in the app's cache that exists while the player is
 * shown. A file the platform can't play offers other apps.
 */
@Composable
private fun MediaFileView(u: FileUi.Loaded, vm: FileViewerViewModel, bottom: androidx.compose.ui.unit.Dp, onOpenWith: () -> Unit) {
    var failed by remember(u) { mutableStateOf<String?>(null) }
    val copy by produceState<Result<dev.pooltime.core.media.MediaFile?>?>(null, u) {
        val f = vm.acquireMedia()
        value = Result.success(f)
        awaitDispose { f?.let(vm::releaseMedia) }
    }
    val video = u.kind == FileKind.Video
    val c = copy
    when {
        failed != null -> CenteredMessage("Can't play this on the phone", "${failed}. Open it with another app instead.", "Open with…", onOpenWith)
        c == null -> CenteredMessage("Loading…", null, loading = true)
        c.getOrNull() == null -> CenteredMessage("Couldn't get the file ready to play", "Open it with another app instead.", "Open with…", onOpenWith)
        video -> MediaPlayer(c.getOrNull()!!.path, true, Modifier.fillMaxSize().padding(bottom = bottom)) { failed = it }
        else -> Box(Modifier.fillMaxSize().padding(bottom = bottom).padding(Spacing.l), contentAlignment = Alignment.Center) {
            MediaPlayer(c.getOrNull()!!.path, false, Modifier.widthIn(max = 640.dp).fillMaxWidth().height(AUDIO_HEIGHT)) { failed = it }
        }
    }
}

private val AUDIO_HEIGHT = 240.dp

/** A file over the fleet agent's cap: its size and the limit, and no retry (it would fail again). */
@Composable
internal fun TooBigFile(u: FileUi.TooBig, machine: String) {
    CenteredMessage(
        u.tooLarge.message,
        "The fleet agent sends files of up to ${u.tooLarge.limitMb} MB. Open it on $machine instead.",
    )
}

/**
 * Over a page that has scripts while they are off (it may show little until they run): a small
 * pill that fades after [showForMs]; a tap runs them for this page. Takes no space of its own.
 */
@Composable
internal fun ScriptsOffPill(onRun: () -> Unit, modifier: Modifier = Modifier, showForMs: Long = SCRIPTS_PILL_MS) {
    var visible by remember { mutableStateOf(true) }
    LaunchedEffect(Unit) {
        delay(showForMs)
        visible = false
    }
    AnimatedVisibility(visible, modifier, enter = fadeIn(), exit = fadeOut()) {
        Surface(
            onClick = onRun,
            shape = CircleShape,
            color = MaterialTheme.colorScheme.inverseSurface,
            contentColor = MaterialTheme.colorScheme.inverseOnSurface,
            shadowElevation = 4.dp,
            modifier = Modifier.testTag(SCRIPTS_PILL),
        ) {
            Row(Modifier.padding(horizontal = Spacing.m, vertical = Spacing.s), verticalAlignment = Alignment.CenterVertically) {
                Icon(MediaIcons.Code, null, Modifier.size(16.dp))
                Text("Scripts off · Run", style = MaterialTheme.typography.labelLarge, modifier = Modifier.padding(start = Spacing.s))
            }
        }
    }
}

/** How long the scripts-off pill shows before it fades. */
const val SCRIPTS_PILL_MS = 4_000L

/** The pill over a page whose scripts are off. */
const val SCRIPTS_PILL = "scripts-pill"

/** The menu item that runs or stops the page's scripts. */
const val SCRIPTS_MENU = "scripts-menu"

/** A design file (or another file the app can't show): what it is, saving it, and other apps for it. */
@Composable
internal fun OtherFile(
    u: FileUi.Loaded,
    path: String,
    canText: Boolean,
    onText: () -> Unit,
    onSave: () -> Unit,
    onOpenWith: () -> Unit,
    onShare: () -> Unit,
) {
    FileCard {
        Text(
            (if (u.kind == FileKind.Design) designKindLabel(path) else "A file this app can't show") + " · " + sizeOf(u.bytes.size),
            style = MaterialTheme.typography.titleMedium,
        )
        Button(onClick = onSave, modifier = Modifier.fillMaxWidth()) { Text(SAVE_LABEL) }
        FlowRow(horizontalArrangement = Arrangement.spacedBy(Spacing.s)) {
            OutlinedButton(onClick = onOpenWith) { Text("Open with…") }
            OutlinedButton(onClick = onShare) { Text("Share") }
            if (canText) TextButton(onClick = onText) { Text("View as text") }
        }
    }
}

/** What a file is and what to do with it, for one the viewer has nothing to show of. */
@Composable
internal fun FileCard(content: @Composable ColumnScope.() -> Unit) {
    Box(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(Spacing.l), contentAlignment = Alignment.TopCenter) {
        Surface(shape = MaterialTheme.shapes.large, color = MaterialTheme.colorScheme.surfaceContainer, modifier = Modifier.widthIn(max = 520.dp).fillMaxWidth()) {
            Column(Modifier.padding(Spacing.l), verticalArrangement = Arrangement.spacedBy(Spacing.m), content = content)
        }
    }
}

/** [rememberFileSave], saying in [snackbar] how it went. */
@Composable
internal fun rememberSaveWithNote(snackbar: SnackbarHostState): (name: String, mime: String, source: SaveSource) -> Unit {
    val scope = rememberCoroutineScope()
    return rememberFileSave { saved ->
        scope.launch {
            val r = snackbar.showSnackbar(saved.message, saved.open?.let { "Open" }, duration = SnackbarDuration.Short)
            if (r == SnackbarResult.ActionPerformed) saved.open?.invoke()
        }
    }
}

/** A size for people: `512 bytes`, `12 KB`, `48.0 MB`, `1.5 GB`. */
internal fun sizeOf(n: Long): String = when {
    n < 1024 -> "$n bytes"
    n < 1024 * 1024 -> "${n / 1024} KB"
    n < 1024L * 1024 * 1024 -> "${(n / 1024.0 / 1024.0 * 10).toInt() / 10.0} MB"
    else -> "${(n / 1024.0 / 1024.0 / 1024.0 * 10).toInt() / 10.0} GB"
}

private fun sizeOf(n: Int): String = sizeOf(n.toLong())

/** The full address shown before leaving a page whose scripts run. */
const val LEAVE_URL = "leave-url"
