package dev.pooltime.core.vm

import dev.pooltime.core.transcript.sensitivePath
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pooltime.core.media.MediaCache
import dev.pooltime.core.media.MediaFile
import dev.pooltime.core.media.TooLarge
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SettingsRepository
import dev.pooltime.core.transcript.FileKind
import dev.pooltime.core.transcript.HtmlAssets
import dev.pooltime.core.transcript.fileKind
import dev.pooltime.core.transcript.looksLikeText
import dev.pooltime.core.transcript.mediaExt
import dev.pooltime.core.transcript.pageUsesScripts
import dev.pooltime.core.transcript.sniffKind
import dev.pooltime.core.util.relativeFileLink
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds

sealed interface FileUi {
    data object Loading : FileUi
    data class Failed(val message: String) : FileUi {
        /** There is no such file, on any machine it was looked for: not a failure to reach it. */
        val missing: Boolean get() = message.startsWith("no file ")
    }

    /** The file is over the fleet agent's cap: nothing to retry. */
    data class TooBig(val tooLarge: TooLarge) : FileUi

    /**
     * [kind] is what the viewer shows: by extension, except that a file without a known type that is
     * not text shows as what its first bytes say (an image, a video) or else as binary (metadata
     * and open with). [html] is a page with its local assets inlined (for [FileKind.Html]);
     * [usesScripts] whether the page has scripts (they are off unless switched on); [text] the
     * text, cut at [MAX_TEXT] characters. [mediaExt] is the extension a played copy of a video or
     * audio file gets.
     */
    class Loaded(
        val kind: FileKind,
        val bytes: ByteArray,
        val html: String? = null,
        val missing: Int = 0,
        val usesScripts: Boolean = false,
        val mediaExt: String? = null,
    ) : FileUi {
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
 * of an HTML page it names. [media] holds the copies videos and audio play from; [settings] the
 * machines whose pages run their scripts.
 */
class FileViewerViewModel(
    val machine: String,
    val path: String,
    private val connection: ConnectionRepository,
    val session: String = "",
    private val media: MediaCache? = null,
    private val settings: SettingsRepository? = null,
    /**
     * Longest the file may take to come before the viewer gives up with Try again, whatever the
     * request's own limits (a page's assets each fail by themselves).
     */
    private val loadTimeout: Duration = 90.seconds,
) : ViewModel() {
    private val _ui = MutableStateFlow<FileUi>(FileUi.Loading)
    val ui: StateFlow<FileUi> = _ui.asStateFlow()

    /**
     * Where the file really is: [path] until the agent says it found it elsewhere (a name in the
     * session's folder that the session wrote in another one). The title, kind and relative links go
     * by it.
     */
    private val _shownPath = MutableStateFlow(path)
    val shownPath: StateFlow<String> = _shownPath.asStateFlow()

    /** The machine the file came from: [machine], unless only another one has it. */
    private val _shownMachine = MutableStateFlow(machine)
    val shownMachine: StateFlow<String> = _shownMachine.asStateFlow()

    /**
     * An HTML page's scripts run: off by default, on from the start for a machine whose pages
     * always run them. Nothing is ever loaded from the network either way.
     */
    private val _scripts = MutableStateFlow(settings?.scriptsAlways(machine) == true)
    val scripts: StateFlow<Boolean> = _scripts.asStateFlow()

    /** Whether the page's scripts run was chosen for this page. */
    private var asked = false

    /** Copies being played, released when their player goes or with the view model. */
    private val playing = mutableListOf<MediaFile>()

    init {
        load()
    }

    fun setScripts(on: Boolean) {
        asked = true
        if (_scripts.value == on) return
        _scripts.value = on
        if (fileKind(_shownPath.value) == FileKind.Html) load()
    }

    /** "Always for <machine>": this machine's pages run their scripts from now on, this one too. */
    fun alwaysRunScripts() {
        settings?.setScriptsAlways(_shownMachine.value, true)
        setScripts(true)
    }

    /**
     * A copy of the loaded video or audio file for a player to play, held until [releaseMedia];
     * null without a media cache (previews) or when the copy cannot be written.
     */
    suspend fun acquireMedia(): MediaFile? {
        val u = _ui.value as? FileUi.Loaded ?: return null
        val cache = media ?: return null
        return try {
            // Kept track of even when the player left meanwhile: it goes with the view model then.
            withContext(NonCancellable) { cache.acquire(u.mediaExt ?: "bin", u.bytes).also { playing += it } }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            null
        }
    }

    /** The player showing [file] is gone. */
    fun releaseMedia(file: MediaFile) {
        playing.remove(file)
        val cache = media ?: return
        // Outlives the screen's scope: the copy goes even when the screen is closing.
        kotlinx.coroutines.CoroutineScope(Dispatchers.Default).launch(NonCancellable) { cache.release(file) }
    }

    override fun onCleared() {
        playing.toList().forEach(::releaseMedia)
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
                val fetched = withTimeout(loadTimeout) { api.fileAt(machine, path, session) }
                val bytes = fetched.bytes
                val real = fetched.at ?: path
                _shownPath.value = real
                val home = fetched.machine ?: machine
                _shownMachine.value = home
                // "Always run scripts" was said of one machine's pages, not of what others send.
                if (home != machine && !asked) _scripts.value = settings?.scriptsAlways(home) == true
                var kind = fileKind(real)
                var ext = mediaExt(real)
                if (kind == FileKind.Text && !withContext(Dispatchers.Default) { looksLikeText(bytes) }) {
                    // No extension to go by: the first bytes may still say what it is.
                    val sniffed = sniffKind(bytes)
                    kind = sniffed?.first ?: FileKind.Binary
                    ext = sniffed?.second
                }
                when (kind) {
                    FileKind.Html -> {
                        val text = withContext(Dispatchers.Default) { bytes.decodeToString() }
                        val r = HtmlAssets.inline(text, real, _scripts.value) { p ->
                            // Only from the page's own machine: another one's file of that path is not
                            // the page's, and its scripts would run as if it were.
                            runCatching { api.fileAt(home, p, fetched.session ?: session) }.getOrNull()?.takeIf { it.machine == null }?.bytes
                        }
                        FileUi.Loaded(kind, bytes, r.html, r.missing.size, usesScripts = withContext(Dispatchers.Default) { pageUsesScripts(text) })
                    }
                    FileKind.Video, FileKind.Audio -> FileUi.Loaded(kind, bytes, mediaExt = ext)
                    else -> FileUi.Loaded(kind, bytes)
                }
            } catch (e: TimeoutCancellationException) {
                FileUi.Failed("$machine didn't send the file in ${loadTimeout.inWholeSeconds} s")
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                TooLarge.parse(e.message)?.let { FileUi.TooBig(it) } ?: FileUi.Failed(e.message ?: "could not load the file")
            }
        }
    }

    /** A link inside the page (`other.html`, `../docs/a.md`) as a path on the machine. */
    fun linkTarget(link: String): String? = relativeFileLink(_shownPath.value, link)
}
