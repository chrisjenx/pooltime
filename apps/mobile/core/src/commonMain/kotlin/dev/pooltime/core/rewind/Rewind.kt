package dev.pooltime.core.rewind

import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.util.nowMs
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
    data class Points(val loading: Boolean = false, val error: String? = null, val note: String? = null, val target: String? = null) : RewindSheet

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
    ) : RewindSheet {
        /**
         * Rewinding may be confirmed: a code restore only once the dry run listed its files (never
         * blind, even when the dry run failed: "Check again" or Back then).
         */
        val ready: Boolean get() = !previewing && (!mode.code || preview != null)
    }
}

/** A rewind on its way: the request can take minutes (stop, restore, cut, restart). */
data class RewindRunning(val point: RewindPoint, val mode: RewindMode, val force: Boolean)

/**
 * A finished rewind, for the confirmation (with the safety ref to copy). [placed]: its prompt went
 * in the composer; false when the user typed meanwhile (their text is kept, the banner offers it).
 */
data class RewindDone(val outcome: RewindOutcome, val point: RewindPoint, val placed: Boolean = true)

data class RewindUi(
    /** The latest points fetched (whether the machine supports rewinding, and the prompts). */
    val points: RewindPoints? = null,
    val sheet: RewindSheet? = null,
    val running: RewindRunning? = null,
    val done: RewindDone? = null,
    /** The agent's error, in full: it says what was changed already and where the safety ref is. */
    val error: String? = null,
    /** [error] is not a failure but no answer: the rewind may have run (a dropped connection). */
    val uncertain: Boolean = false,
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

/** `[Image #n]`, and the ` [Image: source: <path>]` the agent appends for an image sent from the phone. */
private val IMAGE_TAG = Regex("""\[Image(?: #\d+|: source: [^\]]*)]""")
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
 * No answer came for a real rewind (the connection dropped, or a proxy or the server gave up
 * waiting): the agent may well have finished it.
 */
fun isNoAnswer(e: Throwable): Boolean =
    e is ApiError.Unreachable || (e is ApiError.Server && e.status in setOf(502, 503, 504))

/** Where a finished rewind's prompt goes: the open session's composer, or its saved draft. */
interface RewindComposer {
    /** What is typed now. */
    fun text(): String

    /** Replace what is typed with a rewound prompt. */
    fun put(text: String)

    /** A rewind ended: [out] when it did, null when no answer came (the transcript may lag). */
    fun rewound(out: RewindOutcome?) {}
}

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
    private val clock: () -> Long = ::nowMs,
) {
    private val _ui = MutableStateFlow(RewindUi())
    val ui: StateFlow<RewindUi> = _ui.asStateFlow()

    /** The open session screen's composer; null when the screen is gone (the draft is used). */
    var composer: RewindComposer? = null

    /** The session's machine, for messages. */
    var machine: String? = null

    private var loading: Job? = null
    private var previewJob: Job? = null
    private var checkedAt = 0L

    /** The session's saved draft, when no screen is open. */
    private val draft: RewindComposer? = drafts?.let { d ->
        object : RewindComposer {
            val key = DraftKeys.session(sessionId)
            override fun text() = d.load(key).text
            override fun put(text: String) {
                d.update(key, Draft(text, emptyList(), text.length, text.length))
                d.flush()
            }
        }
    }

    private fun target(): RewindComposer? = composer ?: draft

    private suspend fun client(): FleetApi = api() ?: throw IllegalStateException("not joined")

    /**
     * Learn quietly whether the machine supports rewinding: when a menu that offers it opens, at most
     * once per [maxAgeMs] (so a stale "not supported" is read again; opening the sheet always is).
     */
    fun check(maxAgeMs: Long = CHECK_TTL_MS) {
        if (loading?.isActive == true) return
        if (_ui.value.points != null && clock() - checkedAt < maxAgeMs) return
        loading = scope.launch {
            val p = runCatching { client().rewindPoints(sessionId) }.getOrNull() ?: return@launch
            checkedAt = clock()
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
        _ui.update { it.copy(sheet = RewindSheet.Points(loading = true, target = target), error = null, uncertain = false) }
        loading = scope.launch {
            val p = try {
                client().rewindPoints(sessionId)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _ui.update { if (it.sheet == null) it else it.copy(sheet = RewindSheet.Points(error = e.message ?: "Couldn't load the prompts", target = target)) }
                return@launch
            }
            checkedAt = clock()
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

    /** "Try again": the prompts (keeping a long press's target), or the dry run, whichever failed. */
    fun retry() {
        when (val s = _ui.value.sheet) {
            is RewindSheet.Confirm -> retryPreview()
            is RewindSheet.Points -> open(s.target)
            else -> {}
        }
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
        if (!s.ready) return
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
    fun dismissError() = _ui.update { it.copy(error = null, uncertain = false) }

    /** The banner's "Use rewound prompt": the user's text was kept; replace it now. */
    fun useRewoundPrompt() {
        val d = _ui.value.done ?: return
        target()?.put(promptForComposer(d.outcome.prompt))
        _ui.update { it.copy(done = d.copy(placed = true)) }
    }

    private fun run(point: RewindPoint, mode: RewindMode, force: Boolean) {
        if (_ui.value.running != null) return
        previewJob?.cancel()
        _ui.update { it.copy(sheet = null, running = RewindRunning(point, mode, force), done = null, error = null, uncertain = false) }
        // What is typed now: a prompt coming back replaces only this (or an empty composer).
        val typedAtStart = target()?.text().orEmpty()
        scope.launch {
            val out = try {
                client().rewind(sessionId, RewindRequest(point.uuid, mode, force = force))
            } catch (e: CancellationException) {
                _ui.update { it.copy(running = null) }
                throw e
            } catch (e: Exception) {
                val msg = e.message ?: "The rewind failed"
                if (isNoAnswer(e)) {
                    // Not a failure we know of: the agent most likely finished. Catch up with it.
                    val where = machine ?: "the session's machine"
                    _ui.update {
                        it.copy(
                            running = null,
                            uncertain = true,
                            error = "The rewind may still be running or done on $where; the conversation will show it. " +
                                "No answer came back ($msg).",
                            points = null,
                        )
                    }
                    withContext(main) { composer?.rewound(null) }
                    check()
                    return@launch
                }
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
            val placed = withContext(main) {
                // The open screen's composer, or (the screen was left meanwhile) the session's draft.
                val c = target()
                val now = c?.text().orEmpty()
                // Typed meanwhile: keep it; the banner offers the prompt instead.
                val placed = c != null && (now.isBlank() || now == typedAtStart)
                if (placed) c?.put(promptForComposer(out.prompt))
                composer?.rewound(out)
                placed
            }
            _ui.update { it.copy(running = null, done = RewindDone(out, point, placed), points = null) }
            // The prompts changed (a conversation rewind drops the later ones): read them again.
            check()
        }
    }
}

/** How long a quiet [SessionRewind.check] answer is reused. */
const val CHECK_TTL_MS = 60_000L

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
