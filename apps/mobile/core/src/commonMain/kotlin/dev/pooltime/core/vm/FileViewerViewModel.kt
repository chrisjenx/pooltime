package dev.pooltime.core.vm

import dev.pooltime.core.transcript.sensitivePath
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.transcript.FileKind
import dev.pooltime.core.transcript.HtmlAssets
import dev.pooltime.core.transcript.fileKind
import dev.pooltime.core.transcript.looksLikeText
import dev.pooltime.core.util.relativeFileLink
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

sealed interface FileUi {
    data object Loading : FileUi
    data class Failed(val message: String) : FileUi

    /**
     * [kind] is what the viewer shows: by extension, except that a file without a known type that is
     * not text shows as binary (metadata and open with). [html] is a page with its local assets
     * inlined (for [FileKind.Html]); [text] the text, cut at [MAX_TEXT] characters.
     */
    class Loaded(val kind: FileKind, val bytes: ByteArray, val html: String? = null, val missing: Int = 0) : FileUi {
        val text: String by lazy { bytes.decodeToString().let { if (it.length > MAX_TEXT) it.take(MAX_TEXT) + "\n…" else it } }
        val cut: Boolean get() = bytes.size > MAX_TEXT
    }

    companion object {
        /** Text past this many characters is cut (a highlighted block that long is slow to lay out). */
        const val MAX_TEXT = 200_000
    }
}

/**
 * A file a transcript links to, fetched from the session's machine through the fleet server. [session]
 * (empty when not known) lets the agent open what that session's transcript names, and the assets
 * of an HTML page it names.
 */
class FileViewerViewModel(
    val machine: String,
    val path: String,
    private val connection: ConnectionRepository,
    val session: String = "",
) : ViewModel() {
    private val _ui = MutableStateFlow<FileUi>(FileUi.Loading)
    val ui: StateFlow<FileUi> = _ui.asStateFlow()

    /** An HTML page's scripts run (off by default; nothing is ever loaded from the network). */
    private val _scripts = MutableStateFlow(false)
    val scripts: StateFlow<Boolean> = _scripts.asStateFlow()

    init {
        load()
    }

    fun setScripts(on: Boolean) {
        if (_scripts.value == on) return
        _scripts.value = on
        if (fileKind(path) == FileKind.Html) load()
    }

    fun load() {
        // The agent refuses these anyway (keys, credentials, `.env`); no need to ask.
        if (sensitivePath(path)) {
            _ui.value = FileUi.Failed("refused: sensitive file ($path)")
            return
        }
        _ui.value = FileUi.Loading
        viewModelScope.launch {
            _ui.value = try {
                val api = connection.api() ?: error("not joined")
                val bytes = api.file(machine, path, session)
                var kind = fileKind(path)
                if (kind == FileKind.Text && !withContext(Dispatchers.Default) { looksLikeText(bytes) }) kind = FileKind.Binary
                if (kind == FileKind.Html) {
                    val r = HtmlAssets.inline(withContext(Dispatchers.Default) { bytes.decodeToString() }, path, _scripts.value) { p ->
                        runCatching { api.file(machine, p, session) }.getOrNull()
                    }
                    FileUi.Loaded(kind, bytes, r.html, r.missing.size)
                } else {
                    FileUi.Loaded(kind, bytes)
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                FileUi.Failed(e.message ?: "could not load the file")
            }
        }
    }

    /** A link inside the page (`other.html`, `../docs/a.md`) as a path on the machine. */
    fun linkTarget(link: String): String? = relativeFileLink(path, link)
}
