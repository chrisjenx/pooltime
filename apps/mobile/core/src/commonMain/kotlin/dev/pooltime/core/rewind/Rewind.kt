package dev.pooltime.core.rewind

import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.RewindMode
import dev.pooltime.core.proto.RewindOutcome
import dev.pooltime.core.proto.RewindPoint
import dev.pooltime.core.proto.RewindPoints
import dev.pooltime.core.proto.RewindRequest
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * Rewinding a session from the phone, as Claude Code's Esc Esc / `/rewind` does: pick one of your
 * earlier prompts, choose what to put back (the conversation, the code, or both), confirm (code
 * modes show the dry run's files first), and the prompt lands in the composer to edit and send.
 */

/** Where the rewind sheet is. */
sealed interface RewindSheet {
    /** The prompts, newest first: loading while they are fetched, or why they could not be. */
    data class Points(val loading: Boolean = false, val error: String? = null, val note: String? = null) : RewindSheet

    /** What to restore for [point]. */
    data class Modes(val point: RewindPoint) : RewindSheet

    /**
     * Confirm [mode] for [point]. Code modes show the dry run's [preview] (null while [previewing]).
     * [busy]: Claude is mid-turn, so confirming stops it (`force`).
     */
    data class Confirm(
        val point: RewindPoint,
        val mode: RewindMode,
        val busy: Boolean = false,
        val previewing: Boolean = false,
        val preview: RewindOutcome? = null,
        val previewError: String? = null,
    ) : RewindSheet
}

/** A rewind on its way: the request can take minutes (stop, restore, cut, restart). */
data class RewindRunning(val point: RewindPoint, val mode: RewindMode, val force: Boolean)

/** A finished rewind, for the confirmation (with the safety ref to copy). */
data class RewindDone(val outcome: RewindOutcome, val point: RewindPoint)

data class RewindUi(
    /** The latest points fetched (whether the machine supports rewinding, and the prompts). */
    val points: RewindPoints? = null,
    val sheet: RewindSheet? = null,
    val running: RewindRunning? = null,
    val done: RewindDone? = null,
    /** The agent's error, in full: it says what was changed already and where the safety ref is. */
    val error: String? = null,
)

/** Whether the session menu and a prompt's long press offer a rewind. */
sealed interface RewindAvailability {
    /** The session's machine is not known yet: offer nothing. */
    data object Unknown : RewindAvailability

    /** The machine can rewind (or has not said it can't yet: opening the sheet will). */
    data object Available : RewindAvailability

    data class Unavailable(val reason: String) : RewindAvailability
}

fun rewindAvailability(machine: MachineInfo?, points: RewindPoints?): RewindAvailability = when {
    machine == null -> RewindAvailability.Unknown
    Capability.REWIND !in machine.capabilities ->
        RewindAvailability.Unavailable("Update pooltime on ${machine.name} to rewind its sessions from here.")
    points != null && !points.supported ->
        RewindAvailability.Unavailable(sentence(points.unsupported ?: "Rewinding doesn't work on ${machine.name}."))
    else -> RewindAvailability.Available
}

/** The points as the picker lists them: newest first, like Claude Code's. */
fun RewindPoints.newestFirst(): List<RewindPoint> = points.asReversed()

/** The agent's reasons are clauses ("it is the session's first message…"): as a sentence. */
fun sentence(reason: String): String {
    val t = reason.trim()
    if (t.isEmpty()) return t
    val s = t.replaceFirstChar { it.uppercaseChar() }
    return if (s.last() in ".!?") s else "$s."
}

private val IMAGE_TAG = Regex("""\[Image #\d+]""")
private val SPACES = Regex("[ \t]{2,}")

/**
 * A rewound prompt as it goes in the composer: its `[Image #n]` tags out (the images are not put
 * back, so the tags would point at nothing), and no line left holding only a tag.
 */
fun promptForComposer(prompt: String): String =
    prompt.lines().mapNotNull { line ->
        if (!IMAGE_TAG.containsMatchIn(line)) line
        else line.replace(IMAGE_TAG, "").replace(SPACES, " ").trim().ifEmpty { null }
    }.joinToString("\n").trimEnd().trimStart('\n')

/** The agent refused because a turn is running (`force` would stop it). */
fun isBusyRefusal(message: String?): Boolean = message?.contains("middle of a turn") == true

/**
 * One session's rewind. It lives as long as the app (in [Rewinds]), not the screen: a rewind takes
 * minutes, and leaving the session meanwhile must neither cancel it nor lose its prompt. While the
 * screen is open its [listener] takes the result; otherwise the prompt is written to the session's
 * draft, where the composer finds it.
 */
class SessionRewind(
    val sessionId: String,
    private val scope: CoroutineScope,
    private val api: suspend () -> FleetApi?,
    private val drafts: DraftStore? = null,
    private val main: CoroutineDispatcher = Dispatchers.Main,
) {
    private val _ui = MutableStateFlow(RewindUi())
    val ui: StateFlow<RewindUi> = _ui.asStateFlow()

    /** The open session screen: gets a finished rewind's outcome (on the main thread). */
    var listener: ((RewindOutcome, RewindPoint) -> Unit)? = null

    private var loading: Job? = null
    private var previewJob: Job? = null

    private suspend fun client(): FleetApi = api() ?: throw IllegalStateException("not joined")

    /** Learn quietly whether the machine supports rewinding (once, when the screen opens). */
    fun check() {
        if (_ui.value.points != null || loading?.isActive == true) return
        loading = scope.launch {
            val p = runCatching { client().rewindPoints(sessionId) }.getOrNull() ?: return@launch
            _ui.update { it.copy(points = p) }
        }
    }

    /**
     * Open the picker, with fresh points. With [target] (a prompt's long press, "Rewind to here")
     * go straight to its modes when it can be rewound to.
     */
    fun open(target: String? = null) {
        if (_ui.value.running != null) return
        previewJob?.cancel()
        loading?.cancel()
        _ui.update { it.copy(sheet = RewindSheet.Points(loading = true), error = null) }
        loading = scope.launch {
            val p = try {
                client().rewindPoints(sessionId)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _ui.update { if (it.sheet == null) it else it.copy(sheet = RewindSheet.Points(error = e.message ?: "Couldn't load the prompts")) }
                return@launch
            }
            _ui.update { u ->
                if (u.sheet == null) return@update u.copy(points = p) // closed meanwhile
                val point = target?.let { t -> p.points.firstOrNull { it.uuid == t } }
                val sheet = when {
                    !p.supported || target == null -> RewindSheet.Points()
                    point == null -> RewindSheet.Points(note = "That message isn't a prompt of the live conversation; pick one below.")
                    point.disabled -> RewindSheet.Points(note = "That prompt can't be rewound to: " + (point.conversationUnavailable ?: point.codeUnavailable ?: "no mode works there") + ".")
                    else -> RewindSheet.Modes(point)
                }
                u.copy(points = p, sheet = sheet)
            }
        }
    }

    fun pick(point: RewindPoint) {
        if (point.disabled || _ui.value.running != null) return
        _ui.update { it.copy(sheet = RewindSheet.Modes(point)) }
    }

    /**
     * What to restore. The conversation alone goes at once (nothing on disk changes) unless Claude is
     * mid-turn; code modes confirm with the dry run's files first. [liveBusy]: the session's live
     * state says a turn runs (the points may be a moment old).
     */
    fun choose(mode: RewindMode, liveBusy: Boolean = false) {
        val s = _ui.value.sheet as? RewindSheet.Modes ?: return
        if (!s.point.allows(mode)) return
        val busy = _ui.value.points?.busy == true || liveBusy
        if (mode == RewindMode.Conversation && !busy) {
            run(s.point, mode, force = false)
            return
        }
        _ui.update { it.copy(sheet = RewindSheet.Confirm(s.point, mode, busy = busy, previewing = mode.code)) }
        if (mode.code) preview(s.point, mode)
    }

    /** Run the dry run again (it failed). */
    fun retryPreview() {
        val s = _ui.value.sheet as? RewindSheet.Confirm ?: return
        if (!s.mode.code || s.previewing) return
        _ui.update { it.copy(sheet = s.copy(previewing = true, previewError = null)) }
        preview(s.point, s.mode)
    }

    private fun preview(point: RewindPoint, mode: RewindMode) {
        previewJob?.cancel()
        previewJob = scope.launch {
            val result = try {
                Result.success(client().rewind(sessionId, RewindRequest(point.uuid, mode, dryRun = true)))
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                Result.failure(e)
            }
            _ui.update { u ->
                val c = u.sheet as? RewindSheet.Confirm
                if (c == null || c.point.uuid != point.uuid || c.mode != mode) return@update u
                u.copy(sheet = c.copy(previewing = false, preview = result.getOrNull(), previewError = result.exceptionOrNull()?.let { it.message ?: "The dry run failed" }))
            }
        }
    }

    /** Rewind as confirmed (stopping the turn when Claude is mid-turn). */
    fun confirm() {
        val s = _ui.value.sheet as? RewindSheet.Confirm ?: return
        if (s.previewing) return
        run(s.point, s.mode, force = s.busy)
    }

    /** One step back: confirm → modes → prompts → closed. */
    fun back() {
        val u = _ui.value
        when (val s = u.sheet) {
            is RewindSheet.Confirm -> {
                previewJob?.cancel()
                _ui.update { it.copy(sheet = RewindSheet.Modes(s.point)) }
            }
            is RewindSheet.Modes -> _ui.update { it.copy(sheet = RewindSheet.Points()) }
            is RewindSheet.Points, null -> dismiss()
        }
    }

    fun dismiss() {
        previewJob?.cancel()
        _ui.update { it.copy(sheet = null) }
    }

    fun dismissDone() = _ui.update { it.copy(done = null) }
    fun dismissError() = _ui.update { it.copy(error = null) }

    private fun run(point: RewindPoint, mode: RewindMode, force: Boolean) {
        if (_ui.value.running != null) return
        previewJob?.cancel()
        _ui.update { it.copy(sheet = null, running = RewindRunning(point, mode, force), done = null, error = null) }
        scope.launch {
            val out = try {
                client().rewind(sessionId, RewindRequest(point.uuid, mode, force = force))
            } catch (e: CancellationException) {
                _ui.update { it.copy(running = null) }
                throw e
            } catch (e: Exception) {
                val msg = e.message ?: "The rewind failed"
                _ui.update {
                    if (!force && isBusyRefusal(msg)) {
                        // Claude started a turn since the points were read: ask before stopping it.
                        it.copy(running = null, sheet = RewindSheet.Confirm(point, mode, busy = true, previewing = mode.code))
                    } else {
                        it.copy(running = null, error = msg)
                    }
                }
                if (!force && isBusyRefusal(msg) && mode.code) preview(point, mode)
                return@launch
            }
            withContext(main) {
                val l = listener
                if (l != null) {
                    l(out, point)
                } else if (drafts != null) {
                    // The screen was left meanwhile: the prompt waits in the session's draft.
                    val text = promptForComposer(out.prompt)
                    drafts.update(DraftKeys.session(sessionId), Draft(text, emptyList(), text.length, text.length))
                    drafts.flush()
                }
            }
            _ui.update { it.copy(running = null, done = RewindDone(out, point), points = null) }
            // The prompts changed (a conversation rewind drops the later ones): read them again.
            check()
        }
    }
}

/** Every session's [SessionRewind], for the app's lifetime. */
class Rewinds(
    private val scope: CoroutineScope,
    private val api: suspend () -> FleetApi?,
    private val drafts: DraftStore? = null,
    private val main: CoroutineDispatcher = Dispatchers.Main,
) {
    private val bySession = HashMap<String, SessionRewind>()

    fun of(sessionId: String): SessionRewind =
        bySession.getOrPut(sessionId) { SessionRewind(sessionId, scope, api, drafts, main) }
}
