package dev.pooltime.core.update

import dev.pooltime.core.net.ApiError
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.store.Preferences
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
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlin.coroutines.coroutineContext

/** The app the fleet server hands out: that of its own release. [signer] is its certificate's SHA-256. */
@Serializable
data class AppRelease(val version: String, val code: Long, val size: Long, val signer: String)

/** The server's answer. [preparing]: it is fetching one, ask again shortly. */
@Serializable
data class AppAnswer(val app: AppRelease? = null, val preparing: Boolean = false)

/** A newer app than the one installed. */
data class AppUpdateUi(
    val app: AppRelease,
    val step: Step = Step.Offered,
    /** Put away until a newer one. Settings still has it. */
    val hidden: Boolean = false,
    /** Asked for, and not handed to Android's installer yet. */
    val wanted: Boolean = false,
) {
    sealed interface Step {
        data object Offered : Step
        data class Getting(val got: Long) : Step

        /** On the phone and checked. */
        data class Ready(val file: ApkFile) : Step

        /** [opening]: it is here, but Android's installer didn't open. */
        data class Failed(val opening: Boolean = false) : Step
    }
}

/**
 * The app's own update: asks the fleet server for its app whenever the connection is there anew, offers
 * one that is newer, and on a tap downloads and checks it ([judge]). Handing it to Android's installer is
 * the screen's. Android only. On the main thread.
 */
class AppUpdate(
    private val connection: ConnectionRepository,
    private val prefs: Preferences,
    private val packages: AppPackages,
    fleet: StateFlow<SessionsState>,
    private val scope: CoroutineScope,
    private val io: CoroutineDispatcher = Dispatchers.Default,
) {
    private val _ui = MutableStateFlow<AppUpdateUi?>(null)
    val ui: StateFlow<AppUpdateUi?> = _ui.asStateFlow()

    private var job: Job? = null
    private var file: ApkFile? = null

    /** Screens that can open the installer now. */
    private var shown = 0

    init {
        scope.launch {
            fleet.map { it.link == Link.Live }.distinctUntilChanged().collectLatest { live ->
                if (!live) return@collectLatest
                // A server restarted onto a new release ends the connection, so this asks again then.
                for (wait in ASK_AGAIN_MS) {
                    if (!ask()) break
                    delay(wait)
                }
            }
        }
        scope.launch { connection.credentials.collectLatest { if (it == null) forget() } }
    }

    /** Whether to ask again shortly. */
    private suspend fun ask(): Boolean {
        val answer = try {
            connection.api()?.appOffer() ?: return false
        } catch (e: Exception) {
            coroutineContext.ensureActive()
            return e is ApiError.Unreachable
        }
        val app = answer.app
        when {
            // One being downloaded ends as a failed try, not without a word.
            app == null -> if (!answer.preparing && _ui.value?.wanted != true) forget()
            // An app built on somebody's machine has another key: this one couldn't go over it.
            app.code <= packages.installed.code || setOf(app.signer) != packages.installed.signers -> forget()
            _ui.value?.app == app -> Unit
            else -> {
                forget()
                _ui.value = AppUpdateUi(app, hidden = prefs.get(HIDDEN) == app.version)
            }
        }
        return answer.preparing
    }

    private fun forget() {
        job?.cancel()
        file = null
        _ui.value = null
    }

    fun hide() {
        val u = _ui.value ?: return
        job?.cancel()
        prefs.set(HIDDEN, u.app.version)
        _ui.value = AppUpdateUi(u.app, hidden = true)
    }

    /** Gets it, or what a try before got, to be installed next ([takeInstall]). */
    fun update() {
        val u = _ui.value ?: return
        prefs.set(HIDDEN, null)
        _ui.value = u.copy(hidden = false, wanted = true)
        if (u.step is AppUpdateUi.Step.Getting) return
        job?.cancel()
        job = scope.launch { get(u.app) }
    }

    fun shown(yes: Boolean) {
        shown += if (yes) 1 else -1
    }

    /** The file for Android's installer, once per [update]; null when there is nothing to install now. */
    fun takeInstall(): ApkFile? {
        val u = _ui.value ?: return null
        val ready = u.step as? AppUpdateUi.Step.Ready ?: return null
        if (!u.wanted) return null
        _ui.value = u.copy(wanted = false, step = AppUpdateUi.Step.Offered)
        return ready.file
    }

    /** What [takeInstall] gave couldn't be handed over. */
    fun notOpened() = change { it.copy(step = AppUpdateUi.Step.Failed(opening = true)) }

    private fun change(to: (AppUpdateUi) -> AppUpdateUi) {
        _ui.value = _ui.value?.let(to)
    }

    private suspend fun get(app: AppRelease) {
        try {
            val whole = kept(app) ?: download(app)
            val verdict = withContext(io) { judge(packages.read(whole), packages.installed) }
            coroutineContext.ensureActive()
            val apk = (verdict as? ApkVerdict.Update)?.apk
            if (apk == null || apk.code != app.code) {
                drop()
                change { it.copy(step = AppUpdateUi.Step.Failed()) }
                return
            }
            prefs.set(KEPT, "${app.version} ${whole.name}")
            // Nobody at the list: it never opens over something else, and the next tap has it at once.
            change { it.copy(step = if (shown > 0) AppUpdateUi.Step.Ready(whole) else AppUpdateUi.Step.Offered, wanted = shown > 0) }
        } catch (e: Exception) {
            coroutineContext.ensureActive()
            // What came stays, and the next try goes on from there.
            change { it.copy(step = AppUpdateUi.Step.Failed()) }
        }
    }

    /** All of it, from before; also from before Android stopped the app. */
    private suspend fun kept(app: AppRelease): ApkFile? {
        val (version, name) = prefs.get(KEPT)?.split(' ')?.takeIf { it.size == 2 } ?: return null
        if (version != app.version) return null
        return withContext(io) { packages.kept(name)?.takeIf { it.size == app.size } }?.also { file = it }
    }

    private suspend fun download(app: AppRelease): ApkFile {
        val to = file?.takeIf { withContext(io) { it.size in 1..<app.size } } ?: withContext(io) {
            packages.clear(null)
            packages.start()
        }.also { file = it }
        var got = to.size
        change { it.copy(step = AppUpdateUi.Step.Getting(got)) }
        while (got < app.size) {
            val p = patiently { (connection.api() ?: error("not joined")).appPart(app.version, got, minOf(AppDownload.PART, app.size - got)) }
            if (p.size != app.size || p.bytes.isEmpty() || p.bytes.size > app.size - got) {
                drop()
                error("the server sent something else")
            }
            coroutineContext.ensureActive()
            withContext(io) { to.append(p.bytes) }
            got += p.bytes.size
            change { it.copy(step = AppUpdateUi.Step.Getting(got)) }
        }
        return to
    }

    private suspend fun drop() {
        prefs.set(KEPT, null)
        val f = file ?: return
        file = null
        withContext(io) { runCatching { f.delete() } }
    }

    /** A connection that is gone for a while (the phone changes networks) is waited for. */
    private suspend fun <T> patiently(block: suspend () -> T): T {
        for (wait in RETRY_MS) {
            try {
                return block()
            } catch (e: ApiError.Unreachable) {
                delay(wait)
            } catch (e: ApiError.Server) {
                if (e.status != 404) throw e
                // The server was restarted: it checks the app it has before it hands it out again, or
                // has another one by now, which ends this download.
                ask()
                coroutineContext.ensureActive()
                delay(wait)
            } catch (e: CancellationException) {
                // This download, or only the connection under it.
                coroutineContext.ensureActive()
                delay(wait)
            }
        }
        return block()
    }

    companion object {
        private const val HIDDEN = "app.update.hidden"
        private const val KEPT = "app.update.kept"
        private val RETRY_MS = listOf(1_000L, 3_000L, 6_000L, 15_000L)
        private val ASK_AGAIN_MS = listOf(10_000L, 20_000L, 40_000L, 80_000L, 160_000L)
    }
}
