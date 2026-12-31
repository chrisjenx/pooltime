package dev.pooltime.core.update

import dev.pooltime.core.media.TooLarge
import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FetchedFile
import dev.pooltime.core.net.machineOffline
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.transcript.sensitivePath
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlin.coroutines.coroutineContext

sealed interface AppFileUi {
    data object Loading : AppFileUi

    /** Its size, before anything is downloaded. */
    data class Found(val size: Long) : AppFileUi

    data class Downloading(val got: Long, val size: Long) : AppFileUi

    /** All here; Android reads it and checks its signature. */
    data object Checking : AppFileUi

    /** On the phone ([file]) and [verdict] says whether it may be installed. */
    data class Downloaded(val file: ApkFile, val verdict: ApkVerdict) : AppFileUi

    data class TooBig(val tooLarge: TooLarge) : AppFileUi

    /** The file couldn't be looked up. */
    data class Failed(val message: String) : AppFileUi

    /** The download stopped at [got] of [size]; it goes on from there. */
    data class Stopped(val got: Long, val size: Long, val message: String) : AppFileUi
}

/**
 * An APK a transcript links to: its size first, then on a tap the download, in parts from the
 * session's machine through the fleet server into the app's own folder, and what it is
 * ([ApkVerdict]). Installing is the screen's, with Android's own installer. It lives in
 * [AppDownloads], so a download goes on when its screen is left.
 */
class AppDownload internal constructor(
    val machine: String,
    val path: String,
    private val session: String,
    private val connection: ConnectionRepository,
    private val packages: AppPackages,
    private val scope: CoroutineScope,
    private val io: CoroutineDispatcher,
) {
    val installed: AppPackage get() = packages.installed

    private val _ui = MutableStateFlow<AppFileUi>(AppFileUi.Loading)
    val ui: StateFlow<AppFileUi> = _ui.asStateFlow()

    private val _shownPath = MutableStateFlow(path)
    val shownPath: StateFlow<String> = _shownPath.asStateFlow()

    private val _shownMachine = MutableStateFlow(machine)
    val shownMachine: StateFlow<String> = _shownMachine.asStateFlow()

    /** The session the file is read for, on the machine that has it. */
    private var from = session

    /** An older agent sent the whole file at once when only its size was asked. */
    private var whole: ByteArray? = null
    private var file: ApkFile? = null
    private var job: Job? = null

    /** Screens showing it. */
    internal var shown = 0

    /**
     * The download was asked for with "and install": Android's installer opens by itself, once, if
     * the screen is still there when the file is.
     */
    private var installNext = false

    /**
     * Looks the file up. [kept] is a download this screen had before Android stopped the app (it
     * may, when it is allowed to install apps): that one is shown again rather than fetched twice.
     * [sweep] removes what else an earlier run of the app left behind.
     */
    internal fun open(kept: String?, sweep: Boolean) {
        job = scope.launch {
            if (sweep) withContext(io) { packages.clear(kept) }
            val old = kept?.let { withContext(io) { packages.kept(it) } }
            if (old != null) {
                file = old
                check(old)
                // Only a finished download is worth keeping.
                val u = _ui.value
                if (u is AppFileUi.Downloaded && u.verdict !is ApkVerdict.Damaged) return@launch
            }
            look()
        }
    }

    /** Looks the file up again, after [AppFileUi.Failed] or when the download is gone. */
    fun retry() {
        job?.cancel()
        job = scope.launch { look() }
    }

    /** Downloads the file anew, from the start: what came was damaged. */
    fun again() {
        job?.cancel()
        job = scope.launch {
            look()
            download()
        }
    }

    private suspend fun look() {
        drop()
        if (sensitivePath(path)) {
            _ui.value = AppFileUi.Failed("refused: sensitive file ($path)")
            return
        }
        _ui.value = AppFileUi.Loading
        // As if for the first time: another machine may have it by now.
        _shownPath.value = path
        _shownMachine.value = machine
        from = session
        _ui.value = try {
            val head = part(0, 0)
            _shownPath.value = head.at ?: path
            // Another machine has it: every part comes from that one.
            head.machine?.let {
                _shownMachine.value = it
                from = head.session ?: session
            }
            whole = head.bytes.takeIf { head.size == null }
            AppFileUi.Found(head.size ?: head.bytes.size.toLong())
        } catch (e: Exception) {
            coroutineContext.ensureActive()
            TooLarge.parse(e.message)?.let { AppFileUi.TooBig(it) } ?: AppFileUi.Failed(e.message ?: "could not load the file")
        }
    }

    /** Downloads the file, or goes on with a download that stopped. */
    fun download() {
        val (got, size) = when (val u = _ui.value) {
            is AppFileUi.Found -> 0L to u.size
            is AppFileUi.Stopped -> u.got to u.size
            else -> return
        }
        _ui.value = AppFileUi.Downloading(got, size)
        installNext = true
        job?.cancel()
        job = scope.launch { fetch(got, size) }
    }

    /** Whether the installer is to open now, by itself; true once per download. */
    fun takeInstall(): Boolean = installNext.also { installNext = false }

    /** Stops the download and forgets what came. */
    fun cancel() {
        val u = _ui.value as? AppFileUi.Downloading ?: return
        val old = job
        val partial = file
        file = null
        old?.cancel()
        installNext = false
        _ui.value = AppFileUi.Found(u.size)
        scope.launch {
            old?.join()
            withContext(io) { partial?.delete() }
        }
    }

    private suspend fun fetch(start: Long, size: Long) {
        var got = start
        try {
            val to = file?.takeIf { got > 0 && it.size == got } ?: run {
                got = 0
                file?.let { withContext(io) { it.delete() } }
                withContext(io) { packages.start() }.also { file = it }
            }
            whole?.let {
                withContext(io) { to.append(it) }
                got = size
            }
            while (got < size) {
                val p = patiently { part(got, minOf(PART, size - got)) }
                if (p.size != size || p.bytes.isEmpty() || p.bytes.size > size - got) error("The file changed while it was downloading")
                coroutineContext.ensureActive()
                withContext(io) { to.append(p.bytes) }
                got += p.bytes.size
                _ui.value = AppFileUi.Downloading(got, size)
            }
            check(to)
        } catch (e: CancellationException) {
            coroutineContext.ensureActive()
            // Not this download was cancelled but the connection under it (the fleet was left).
            _ui.value = AppFileUi.Stopped(got, size, "The connection was closed")
        } catch (e: ApiError) {
            if (e is ApiError.Server && e.status == 404 && !e.machineOffline()) {
                // The file is gone, so there is nothing to go on with.
                drop()
                _ui.value = AppFileUi.Failed(e.message ?: "could not download the file")
                return
            }
            _ui.value = AppFileUi.Stopped(got, size, e.message ?: "the download stopped")
        } catch (e: Exception) {
            // Not the connection (a full disk, another file in its place): from the start.
            drop()
            _ui.value = AppFileUi.Failed(e.message ?: "could not download the file")
        }
    }

    private suspend fun check(f: ApkFile) {
        _ui.value = AppFileUi.Checking
        val v = verdict(f)
        if (shown == 0) installNext = false
        _ui.value = AppFileUi.Downloaded(f, v)
    }

    private suspend fun verdict(f: ApkFile) = withContext(io) { judge(packages.read(f), installed, packages.isInstalled(f)) }

    /**
     * Whether the downloaded file may be installed now, checked again: the folder may have been
     * cleared since. When not, the screen says so.
     */
    suspend fun readyToInstall(): ApkFile? {
        val u = _ui.value as? AppFileUi.Downloaded ?: return null
        if (u.verdict !is ApkVerdict.Update) return null
        if (withContext(io) { packages.kept(u.file.name) } == null) {
            retry()
            return null
        }
        // Quietly: the card stays as it is while the file is read again.
        _ui.value = AppFileUi.Downloaded(u.file, verdict(u.file))
        return u.file.takeIf { (_ui.value as? AppFileUi.Downloaded)?.verdict is ApkVerdict.Update }
    }

    private suspend fun part(offset: Long, len: Long): FetchedFile {
        val api = connection.api() ?: error("not joined")
        return api.fileAt(_shownMachine.value, _shownPath.value, from, offset, len)
    }

    /** A lost connection is tried again a few times before the download stops. */
    private suspend fun <T> patiently(block: suspend () -> T): T {
        for (wait in RETRY_MS) {
            try {
                return block()
            } catch (e: ApiError.Unreachable) {
                delay(wait)
            }
        }
        return block()
    }

    /** Its screen is gone: whether nothing is worth keeping. A download under way, or cut, is. */
    internal fun left(): Boolean {
        if (_ui.value is AppFileUi.Downloading || _ui.value is AppFileUi.Checking || _ui.value is AppFileUi.Stopped) return false
        job?.cancel()
        scope.launch { drop() }
        return true
    }

    private suspend fun drop() {
        whole = null
        val f = file ?: return
        file = null
        withContext(io) { runCatching { f.delete() } }
    }

    companion object {
        /** Small enough for the progress to move, large enough not to wait on round trips. */
        const val PART = 2L shl 20
        private val RETRY_MS = listOf(1_000L, 3_000L, 6_000L)
    }
}

/**
 * The APKs opened from transcripts, app-wide: a download outlives its screen, and is found again,
 * finished or not, when the link is opened again. One whose screen is left before it began or once
 * it is there is forgotten, so the link opens what the machine has by then. On the main thread.
 */
class AppDownloads(
    private val connection: ConnectionRepository,
    private val packages: AppPackages,
    private val scope: CoroutineScope,
    private val io: CoroutineDispatcher = Dispatchers.Default,
) {
    private val all = HashMap<Triple<String, String, String>, AppDownload>()
    private var swept = false

    /**
     * The download of a link, for a screen that shows it until [leave]. [kept] is the file it had
     * before Android stopped the app (it may, when it is allowed to install apps).
     */
    fun show(machine: String, path: String, session: String, kept: String? = null): AppDownload {
        val sweep = !swept
        swept = true
        return all.getOrPut(Triple(machine, path, session)) {
            AppDownload(machine, path, session, connection, packages, scope, io).also { it.open(kept, sweep) }
        }.also { it.shown++ }
    }

    fun leave(d: AppDownload) {
        if (--d.shown > 0) return
        if (d.left()) all.values.remove(d)
    }
}
