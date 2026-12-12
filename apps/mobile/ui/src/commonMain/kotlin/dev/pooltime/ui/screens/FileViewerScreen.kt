package dev.pooltime.ui.screens

import dev.pooltime.core.util.relativeFileLink
import dev.pooltime.core.util.webLink
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Box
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
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.pooltime.core.transcript.FileKind
import dev.pooltime.core.transcript.basename
import dev.pooltime.core.vm.FileUi
import dev.pooltime.core.vm.FileViewerViewModel
import dev.pooltime.ui.components.CenteredMessage
import dev.pooltime.ui.components.CodeBlock
import dev.pooltime.ui.components.FILE_LINK
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.components.MarkdownText
import dev.pooltime.ui.platform.HtmlView
import dev.pooltime.ui.platform.PdfView
import org.jetbrains.compose.resources.decodeToImageBitmap
import org.koin.compose.viewmodel.koinViewModel
import org.koin.core.parameter.parametersOf

/** A file on a session's machine: images, PDFs, Markdown, sandboxed HTML, or highlighted text. */
@Composable
fun FileViewerScreen(machine: String, path: String, onBack: () -> Unit, onOpenFile: (String) -> Unit) {
    val vm: FileViewerViewModel = koinViewModel(key = "$machine:$path") { parametersOf(machine, path) }
    val ui by vm.ui.collectAsStateWithLifecycle()
    val uri = LocalUriHandler.current
    val links = remember {
        LinkHandler { t ->
            when {
                t.startsWith(FILE_LINK) -> onOpenFile(t.removePrefix(FILE_LINK))
                else -> webLink(t)?.let { runCatching { uri.openUri(it) } } ?: relativeFileLink(path, t)?.let(onOpenFile)
            }
        }
    }
    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Column {
                        Text(basename(path), maxLines = 1, overflow = TextOverflow.Ellipsis)
                        Text("$machine · $path", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }
                },
                navigationIcon = { IconButton(onClick = onBack) { Icon(Icons.Default.ArrowBack, "Back") } },
                colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
            )
        },
    ) { pad ->
        Box(Modifier.padding(pad).fillMaxSize()) {
            when (val u = ui) {
                FileUi.Loading -> CenteredMessage("Loading…", null, loading = true)
                is FileUi.Failed -> CenteredMessage("Couldn't open the file", u.message, "Try again", vm::load)
                is FileUi.Loaded -> when (u.kind) {
                    FileKind.Image -> {
                        val bmp = remember(u) { runCatching { u.bytes.decodeToImageBitmap() }.getOrNull() }
                        if (bmp == null) CenteredMessage("Not an image this device can show", null)
                        else Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState())) {
                            Image(bmp, basename(path), Modifier.fillMaxWidth(), contentScale = ContentScale.FillWidth)
                        }
                    }
                    FileKind.Pdf -> PdfView(u.bytes, Modifier.fillMaxSize())
                    FileKind.Html -> HtmlView(u.text, Modifier.fillMaxSize())
                    FileKind.Markdown -> Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp)) {
                        MarkdownText(u.text, links)
                    }
                    FileKind.Text -> Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(12.dp)) {
                        CodeBlock(u.text, path.substringAfterLast('.', ""))
                    }
                }
            }
        }
    }
}
