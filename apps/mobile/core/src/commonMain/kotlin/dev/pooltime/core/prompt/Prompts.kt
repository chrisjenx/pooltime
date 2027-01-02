package dev.pooltime.core.prompt

import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.net.neverConnected
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.PermissionPrompt
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.sessions.asks
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.serialization.Serializable
import kotlinx.serialization.builtins.ListSerializer
import kotlinx.serialization.json.Json
import kotlin.time.TimeSource

/** Where a prompt stands for its owner. */
enum class PromptStep {
    /** Waits for an answer. */
    Open,

    /** An answer is under way. */
    Sending,

    /** No reply came to the answer: what became of it is being asked. */
    Checking,

    /** It can't be answered from here any more. It stays as long as it is on screen, without its choices. */
    Over,
}

/** What became of an answer that is not known to have been taken. */
enum class PromptNote {
    /** The machine of the session couldn't be reached: nothing was sent to it. */
    MachineAway,

    /** The fleet couldn't be reached at all: nothing was sent. */
    NotSent,

    /** The session is moving to another machine. */
    Moving,

    /** Its machine takes no answers. */
    Unsupported,

    /** No machine has the session now. */
    Gone,

    /** Not all of it can be shown here. */
    NotWhole,

    /** The server didn't take it, for a reason of its own. */
    Refused,

    /** Another answer came first. */
    AnsweredFirst,

    /** It waited there no longer. */
    MovedOn,

    /** What waited beside the prompt had ended: it may still stand in the session. */
    NoHook,

    /** No reply came, and the prompt still waits. */
    NoReply,

    /** It asks for something else than it did. */
    Changed,
}

class PromptItem internal constructor(
    val prompt: PermissionPrompt,
    val step: PromptStep = PromptStep.Open,
    val note: PromptNote? = null,
    /** What was sent last from here: true for an Allow; null when nothing was. */
    val sent: Boolean? = null,
    /** The answers to it (true: an Allow) that went out and of which nobody knows what became. */
    val unknown: Set<Boolean> = emptySet(),
    /** It has been on screen, as it is now, for [Prompts.SETTLE_MS]: a finger can be meant for it. */
    val ready: Boolean = false,
    /** All of it was on screen. */
    val readAll: Boolean = false,
    private val seen: MutableSet<Long> = HashSet(),
    /** The words typed for a Deny. */
    val words: String = "",
    /** What it asks isn't in memory any more: its screen was left, and only what became of an answer is kept. */
    internal val bare: Boolean = false,
) {
    val id: String get() = prompt.id
    val digest: String get() = prompt.digest
    val unsure: Boolean get() = unknown.isNotEmpty()

    /** Whether [part] of it (a line, say: [lineId]) was on screen. */
    fun saw(part: Long): Boolean = part in seen

    internal fun see(parts: Collection<Long>, all: Collection<Long>): PromptItem {
        seen += parts
        return copy(readAll = readAll || seen.containsAll(all))
    }

    /** Without what it asks, but for what the session's row says as well. */
    internal fun stripped() = PromptItem(PermissionPrompt(id, digest, prompt.tool, agent = prompt.agent, askedAt = prompt.askedAt), step, note, sent, unknown, words = words, bare = true)

    /** [prompt] is what it asks. */
    internal fun filled(prompt: PermissionPrompt) = PromptItem(prompt, step, note, sent, unknown, ready, readAll, seen, words)

    internal fun copy(
        step: PromptStep = this.step,
        note: PromptNote? = this.note,
        sent: Boolean? = this.sent,
        unknown: Set<Boolean> = this.unknown,
        ready: Boolean = this.ready,
        readAll: Boolean = this.readAll,
        words: String = this.words,
    ) = PromptItem(prompt, step, note, sent, unknown, ready, readAll, seen, words, bare)

    override fun toString() = "PromptItem($step, $note)"
}

/** An answer that the session took. */
data class Taken(val allowed: Boolean, val withWords: Boolean, val at: Long, val id: String = "")

/** Words typed for a Deny whose prompt is gone since the app was stopped; [sent]: they may have arrived. */
data class LeftWords(val words: String, val sent: Boolean)

class SessionPrompts internal constructor(
    /** The oldest first. The first is the one shown: the next comes only once that one is done with. */
    val items: List<PromptItem> = emptyList(),
    /** The last answer taken, for a while. */
    val taken: Taken? = null,
    val left: LeftWords? = null,
    /** It stands at a permission prompt, answerable from here or not. */
    val stands: Boolean = false,
    /** Its prompts can be answered from here. */
    val here: Boolean = false,
    /** What it asks couldn't be read. */
    val failed: Boolean = false,
    /** Nothing can be sent now. */
    val offline: Boolean = false,
) {
    val first: PromptItem? get() = items.firstOrNull()

    /** There is something to show in the composer's place. */
    val any: Boolean get() = first != null || stands || left != null

    override fun toString() = "SessionPrompts(${items.size}, stands=$stands)"
}

/** Whether [s] stands still at a permission prompt: not at a question, nor at a plan. */
fun atPrompt(s: FleetSession): Boolean {
    if (s.promptHooks.isNotEmpty()) return true
    if (!asks(s) || s.dialog != null || s.dialogHook != null) return false
    val tool = s.needs?.let(::toolOf)
    val what = s.waitingFor.orEmpty().lowercase()
    return !(tool ?: what).contains("plan", ignoreCase = true) && (tool != null || "permission" in what || "approval" in what)
}

/** Whether the prompts of [s] can be shown and answered from here: a hook waits, and its machine and the server both know how. */
fun answerable(snap: Snapshot?, s: FleetSession): Boolean =
    s.promptHooks.isNotEmpty() &&
        snap?.serverCapabilities?.contains(ServerCapability.PROMPT_ANSWERS) == true &&
        snap.machines.any { it.name == s.machine && Capability.PROMPT_ANSWERS in it.capabilities }

/**
 * [s] as it may be written to this device or shown on a locked screen: what it stands still at is
 * named by its tool alone. The first characters of the call, which its row has, stay in memory.
 */
fun withoutCall(s: FleetSession): FleetSession {
    val needs = s.needs ?: return s
    if (!atPrompt(s) && toolOf(needs) == null) return s
    return s.copy(needs = toolOf(needs)?.let { "approve $it" } ?: "approval", detail = s.detail.takeUnless { it == needs }, guess = null)
}

/** The tool in `approve Bash: git push`. */
fun toolOf(needs: String): String? =
    Regex("""^\s*approve\s+([\w.\-]{1,80})(:.*)?$""", setOf(RegexOption.IGNORE_CASE, RegexOption.MULTILINE)).find(needs)?.groupValues?.get(1)

/**
 * The permission prompts of the sessions on screen, and the answers given to them here. Everything
 * is in memory alone, but for the words of a Deny until the session has them, and the id of a prompt
 * that an answer went out to until it is known what became of that. What a prompt asks is there while
 * somebody watches, and [LEAVE_MS] longer.
 *
 * An answer goes to exactly the prompt that was on screen (its id and digest), at once or not at
 * all, and once: none waits for a connection, and none is tried again by itself. Where no reply
 * comes, what waits there now is asked, and no more is said than that shows.
 */
class Prompts(
    private val fleet: StateFlow<SessionsState>,
    private val api: () -> FleetApi?,
    private val drafts: DraftStore,
    private val scope: CoroutineScope,
    /** Counts ms, whatever the wall clock does. */
    private val ticks: () -> Long = TimeSource.Monotonic.markNow().let { { it.elapsedNow().inWholeMilliseconds } },
) {
    private inner class Place(val id: String) {
        val ui = MutableStateFlow(SessionPrompts())
        var watchers = 0
        var items = emptyList<PromptItem>()
        var taken: Taken? = null
        var left: LeftWords? = null
        var failed = false

        /** The hooks its row had when last asked, and whether it could be asked then. */
        var asked: List<String>? = null

        /** Those its row has listed: only one of these is over once it isn't there. */
        val listed = HashSet<String>()

        /** The prompts whose answer the session took: a list read before that still has them. */
        val done = HashSet<String>()

        var loading: Job? = null

        /** The screens that show a prompt, and which (`id digest`); the last one to come is under the finger. */
        val screens = LinkedHashMap<Any, String>()
        val shown: String? get() = screens.values.lastOrNull()
        var since = 0L
        var settling: Job? = null
        var clearing: Job? = null
    }

    @Serializable
    private class Words(val id: String = "", val words: String = "", val sent: Boolean = false)

    /** An answer to the prompt [id] went out, and it isn't known what became of it. */
    @Serializable
    private class Went(val id: String = "", val allow: Boolean = false)

    private val json = Json { ignoreUnknownKeys = true }
    private val places = HashMap<String, Place>()

    init {
        scope.launch { fleet.collect { places.values.toList().forEach(::look) } }
    }

    private fun place(session: String) = places[session] ?: Place(session).also {
        places[session] = it
        look(it)
    }

    fun of(session: String): StateFlow<SessionPrompts> = place(session).ui.asStateFlow()

    /** Follow the prompts of [session] until [unwatch]. */
    fun watch(session: String) {
        val p = place(session)
        if (p.watchers++ == 0) p.asked = null
        look(p)
    }

    fun unwatch(session: String) {
        val p = places[session] ?: return
        if (--p.watchers > 0) return
        // A screen that is made anew (unfolded, or dark now) goes on with what it showed.
        scope.launch {
            delay(LEAVE_MS)
            if (p.watchers <= 0) clear(p)
        }
    }

    private fun clear(p: Place) {
        p.loading?.cancel()
        p.clearing?.cancel()
        // Nothing of what it asked stays in memory. An answer under way goes on, and what became of it is known when they are back.
        p.items = p.items.filter { it.bare || it.step == PromptStep.Sending || it.step == PromptStep.Checking }.map { it.stripped() }
        p.taken = null
        p.left = null
        p.failed = false
        p.screens.clear()
        p.settling?.cancel()
        publish(p)
    }

    private fun row(p: Place): FleetSession? = fleet.value.snapshot?.sessions?.firstOrNull { it.sessionId == p.id }

    /** What the server says of it now; null while that isn't known. */
    private fun live(p: Place): FleetSession? = if (fleet.value.link == Link.Live && !fleet.value.cached) row(p) else null

    private fun look(p: Place) {
        val s = live(p)
        if (s == null) {
            // Asked again once it is back: anything may have changed.
            p.asked = null
        } else {
            val gone = p.listed - s.promptHooks.toSet()
            p.listed.clear()
            p.listed += s.promptHooks
            if (gone.isNotEmpty()) p.items = p.items.mapNotNull { if (it.id in gone) over(p, it) else it }
            if (!answerable(fleet.value.snapshot, s)) {
                p.asked = null
                p.failed = false
                p.loading?.cancel()
                // Nobody can say any more what became of an answer without a reply.
                p.items = p.items.map { if (it.step == PromptStep.Checking) it.copy(step = PromptStep.Over) else it }
                if (s.promptHooks.isEmpty()) wordsLeft(p)
            } else if (p.watchers > 0 && p.asked != s.promptHooks) {
                p.asked = s.promptHooks
                load(p)
            }
        }
        publish(p)
    }

    /** [x] is not there any more: gone from the list, or kept without its choices while it is on screen or has words. */
    private fun over(p: Place, x: PromptItem): PromptItem? = when {
        x.step == PromptStep.Checking -> x.copy(step = PromptStep.Over)
        x.step != PromptStep.Open -> x
        p.shown == key(x) || x.words.isNotBlank() -> x.copy(step = PromptStep.Over, note = null)
        else -> null
    }

    private fun load(p: Place) {
        p.loading?.cancel()
        p.loading = scope.launch {
            var wait = 2_000L
            while (true) {
                try {
                    val got = (api() ?: return@launch).prompts(p.id)
                    p.failed = false
                    take(p, got)
                    publish(p)
                    return@launch
                } catch (e: ApiError) {
                    p.failed = true
                    publish(p)
                }
                delay(wait)
                wait = (wait * 2).coerceAtMost(20_000)
            }
        }
    }

    /** What waits there now. */
    private fun take(p: Place, got: List<PermissionPrompt>) {
        val now = got.filter { it.id.isNotEmpty() && it.digest.isNotEmpty() && it.id !in p.done }.distinctBy { it.id }
        val kept = p.items.mapNotNull { x ->
            val n = now.firstOrNull { it.id == x.id }
            when {
                x.step == PromptStep.Sending -> if (x.bare && n != null) x.filled(n) else x
                n == null -> over(p, x)
                n.digest != x.digest -> PromptItem(n, note = PromptNote.Changed, words = x.words, unknown = x.unknown).also { restart(p, x, it) }
                x.step == PromptStep.Checking -> x.filled(n).copy(step = PromptStep.Open, note = PromptNote.NoReply, ready = false).also { restart(p, x, it) }
                // Its answer said that it is over: a list that still has it was read before that.
                x.step == PromptStep.Over && x.note != null -> x
                x.step == PromptStep.Over -> x.filled(n).copy(step = PromptStep.Open, ready = false).also { restart(p, x, it) }
                else -> x.filled(n)
            }
        }
        val words = load(p.id)
        val went = went(p.id)
        p.items = kept + now.filter { n -> kept.none { it.id == n.id } }.map { n ->
            PromptItem(n, words = words.words.takeIf { words.id == n.id }.orEmpty(), unknown = went.filter { it.id == n.id }.mapTo(HashSet()) { it.allow })
        }
        wordsLeft(p)
    }

    /** Words from before the app was stopped, for a prompt that is not there any more. */
    private fun wordsLeft(p: Place) {
        val w = load(p.id)
        p.left = LeftWords(w.words, w.sent).takeIf { w.words.isNotBlank() && p.items.none { it.id == w.id } && w.id !in p.done }
    }

    private fun load(session: String): Words =
        drafts.load(DraftKeys.prompt(session)).text.ifBlank { null }?.let { runCatching { json.decodeFromString(Words.serializer(), it) }.getOrNull() } ?: Words()

    private fun went(session: String): List<Went> =
        drafts.load(DraftKeys.promptSent(session)).text.ifBlank { null }?.let { runCatching { json.decodeFromString(ListSerializer(Went.serializer()), it) }.getOrNull() }.orEmpty()

    /** What became of these answers to the prompt [id] isn't known: [unknown], also after the app was stopped. */
    private fun unknown(p: Place, id: String, unknown: Set<Boolean>) {
        val k = DraftKeys.promptSent(p.id)
        val all = (went(p.id).filter { it.id != id } + unknown.map { Went(id, it) }).takeLast(MAX_WENT)
        if (all.isEmpty()) drafts.clear(k) else drafts.update(k, Draft(json.encodeToString(ListSerializer(Went.serializer()), all)))
    }

    private fun keep(p: Place, x: PromptItem, sent: Boolean) {
        val k = DraftKeys.prompt(p.id)
        if (x.words.isBlank()) { if (load(p.id).id == x.id) drafts.clear(k) } else drafts.update(k, Draft(json.encodeToString(Words.serializer(), Words(x.id, x.words, sent))))
    }

    private fun key(x: PromptItem) = "${x.id} ${x.digest}"

    /** [x] is shown as [next] from now on: it counts as having just appeared. */
    private fun restart(p: Place, x: PromptItem, next: PromptItem) {
        val key = key(x)
        val under = p.shown == key
        for ((screen, k) in p.screens.toList()) if (k == key) p.screens[screen] = key(next)
        if (under) settle(p, key(next))
    }

    /** The prompt [key] came under the finger now. */
    private fun settle(p: Place, key: String) {
        p.since = ticks()
        p.settling?.cancel()
        p.settling = scope.launch {
            delay(SETTLE_MS)
            change(p, key) { it.copy(ready = true) }
        }
    }

    private fun change(p: Place, key: String, to: (PromptItem) -> PromptItem) {
        p.items = p.items.map { if (key(it) == key) to(it) else it }
        publish(p)
    }

    private fun online(p: Place) = live(p) != null

    private fun publish(p: Place) {
        val s = live(p) ?: row(p)
        // What one that is over asked isn't shown any more.
        p.items = p.items.map { if (it.step == PromptStep.Over && !it.bare) it.stripped() else it }
        p.ui.value = SessionPrompts(
            // One whose text isn't there yet can't be answered: it is being read.
            items = p.items.filterNot { it.bare && it.step == PromptStep.Open },
            taken = p.taken,
            left = p.left,
            // One whose answer was just taken may be listed a moment longer.
            stands = s != null && atPrompt(s) && if (s.promptHooks.isEmpty()) p.taken == null else s.promptHooks.any { it !in p.done },
            here = s != null && answerable(fleet.value.snapshot, s),
            failed = p.failed,
            offline = !online(p),
        )
    }

    /**
     * The prompt [id] with this [digest] is on [screen] from now on: its choices count [SETTLE_MS]
     * later. Two screens may show the same one for a moment: each is told apart by an object of its own.
     */
    fun shown(session: String, id: String, digest: String, screen: Any) {
        val p = places[session] ?: return
        val key = "$id $digest"
        p.screens.remove(screen)
        p.screens[screen] = key
        change(p, key) { it.copy(ready = false) }
        settle(p, key)
    }

    /** It isn't on [screen] any more. */
    fun hidden(session: String, screen: Any) {
        val p = places[session] ?: return
        val top = p.screens.keys.lastOrNull() === screen
        val key = p.screens.remove(screen) ?: return
        if (top) {
            p.settling?.cancel()
            change(p, key) { it.copy(ready = false) }
            p.shown?.let { settle(p, it) }
        }
        scope.launch {
            // The screen may only be laid out anew.
            delay(SETTLE_MS)
            if (key in p.screens.values) return@launch
            p.items = p.items.filterNot { key(it) == key && it.step == PromptStep.Over && it.words.isBlank() }
            publish(p)
        }
    }

    /** These [parts] of it (lines and the rest) were on screen, each to its end, and [all] is what there is to see. */
    fun saw(session: String, id: String, digest: String, parts: Collection<Long>, all: Collection<Long>) {
        val p = places[session] ?: return
        val key = "$id $digest"
        // With nothing to see, nothing was read.
        if (all.isEmpty()) return
        // Another screen may have had more to see than this one: here nothing is new then, and yet it is all.
        // What comes on screen later, a folder that goes without saying no more, is still taken down.
        if (p.items.any { x -> key(x) == key && !x.bare && (parts.any { !x.saw(it) } || (!x.readAll && all.all(x::saw))) }) change(p, key) { it.see(parts, all) }
    }

    /** Allow it, this once; false when that can't go: nothing was sent then, nor will be. */
    fun allow(session: String, id: String, digest: String): Boolean = answer(session, id, digest, null)

    /** Deny it, with [words] for the session if there are any. */
    fun deny(session: String, id: String, digest: String, words: String = ""): Boolean = answer(session, id, digest, words)

    private fun answer(session: String, id: String, digest: String, deny: String?): Boolean {
        val p = places[session] ?: return false
        val x = p.items.firstOrNull { it.id == id && it.digest == digest } ?: return false
        val s = live(p) ?: return false
        if (x.step != PromptStep.Open || !answerable(fleet.value.snapshot, s)) return false
        if (p.shown != key(x) || ticks() - p.since < SETTLE_MS) return false
        val allow = deny == null
        if (allow && (!x.prompt.allowable || !x.readAll || x.words.isNotBlank())) return false
        val words = deny?.trim().orEmpty()
        // A plain Deny would drop what they typed.
        if (tooLong(words) || (!allow && words.isEmpty() && x.words.isNotBlank())) return false
        val api = api() ?: return false
        if (words.isNotEmpty()) keep(p, x.copy(words = words), sent = true)
        // Should the app be stopped before a reply comes, this is all that is known.
        unknown(p, id, x.unknown + allow)
        drafts.flush()
        change(p, key(x)) { it.copy(step = PromptStep.Sending, note = null, sent = allow) }
        scope.launch {
            try {
                api.answerPrompt(session, id, digest, allow, words.ifEmpty { null })
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                failed(p, id, allow, e)
                return@launch
            }
            taken(p, id, Taken(allow, words.isNotEmpty(), ticks(), id))
        }
        return true
    }

    private fun taken(p: Place, id: String, t: Taken) {
        p.done += id
        p.items = p.items.filterNot { it.id == id }
        if (load(p.id).id == id) drafts.clear(DraftKeys.prompt(p.id))
        unknown(p, id, emptySet())
        p.taken = t
        p.clearing?.cancel()
        p.clearing = scope.launch {
            delay(TAKEN_MS)
            p.taken = null
            publish(p)
        }
        publish(p)
        // Nobody watches: nothing is left to show.
        if (p.watchers <= 0) clear(p)
    }

    private fun failed(p: Place, id: String, allow: Boolean, e: Exception) {
        val x = p.items.firstOrNull { it.id == id } ?: return
        val code = (e as? ApiError.Server)?.code
        val status = (e as? ApiError.Server)?.status
        fun back(note: PromptNote, step: PromptStep = PromptStep.Open) {
            keep(p, x, sent = false in x.unknown)
            // This one had no effect; what became of one before it is no better known than it was.
            unknown(p, id, x.unknown)
            // It may have gone while the answer was under way.
            val stands = live(p)?.promptHooks?.contains(id) != false
            change(p, key(x)) { it.copy(step = if (stands) step else PromptStep.Over, note = note) }
            if (step == PromptStep.Open && p.shown == key(x)) again(p, key(x))
        }
        when {
            code == "offline" -> back(PromptNote.MachineAway)
            code == "moving" -> back(PromptNote.Moving)
            code == "unsupported" -> back(PromptNote.Unsupported)
            code == "not_whole" -> back(PromptNote.NotWhole)
            code == "answered_first" -> back(PromptNote.AnsweredFirst, PromptStep.Over)
            code == "moved_on" -> back(PromptNote.MovedOn, PromptStep.Over)
            code == "no_hook" -> back(PromptNote.NoHook, PromptStep.Over)
            status == 404 -> back(PromptNote.Gone)
            status in 400..499 && code != "unsure" || e is ApiError.Unauthorized || e is ApiError.Forbidden || e is ApiError.VersionMismatch -> back(PromptNote.Refused)
            neverConnected(e) || e is ApiError.CertificateMismatch -> back(PromptNote.NotSent)
            // It may have arrived.
            else -> {
                change(p, key(x)) { it.copy(step = PromptStep.Checking, unknown = x.unknown + allow, note = null) }
                if (live(p)?.let { !answerable(fleet.value.snapshot, it) } == true) look(p) else load(p)
            }
        }
        if (p.watchers <= 0) {
            // Nobody watches: what became of it is kept for when they are back, what it asked isn't.
            p.loading?.cancel()
            p.items = p.items.map { if (it.id == id) it.stripped() else it }
            publish(p)
        } else if (code == "not_whole" || code == "moved_on" || code == "answered_first" || code == "no_hook") load(p)
    }

    /** Its choices are back under the finger: not at once. */
    private fun again(p: Place, key: String) {
        change(p, key) { it.copy(ready = false) }
        settle(p, key)
    }

    /** What is typed for a Deny of it: kept until the session has it. */
    fun type(session: String, id: String, words: String) {
        val p = places[session] ?: return
        val x = p.items.firstOrNull { it.id == id } ?: return
        if (x.step == PromptStep.Sending || x.step == PromptStep.Checking) return
        val next = x.copy(words = words)
        keep(p, next, sent = false in x.unknown)
        change(p, key(x)) { next }
    }

    /** Done with one that is over, or with the words left of one: the next comes. */
    fun close(session: String, id: String?) {
        val p = places[session] ?: return
        if (id != null) {
            if (p.items.none { it.id == id && it.step == PromptStep.Over }) return
            p.items = p.items.filterNot { it.id == id }
        }
        val w = load(session)
        if (id == null || w.id == id) drafts.clear(DraftKeys.prompt(session))
        p.left = null
        publish(p)
    }

    /** Ask again now what it wants. */
    fun retry(session: String) {
        val p = places[session] ?: return
        if (live(p) != null) load(p)
    }

    companion object {
        /** So long after a prompt appeared or changed, a finger was still meant for what stood there before. */
        const val SETTLE_MS = 500L

        /** So long after its screen was left, nothing of a prompt is in memory. */
        const val LEAVE_MS = 1_000L

        /** So long is said that an answer was taken. */
        const val TAKEN_MS = 6_000L

        /** Of so many answers of a session without a known end are the ids kept. */
        private const val MAX_WENT = 50

        /** The most characters that the words of a Deny may have. */
        const val MAX_WORDS = 2000

        fun tooLong(words: String): Boolean = codePoints(words.trim()).size > MAX_WORDS
    }
}
