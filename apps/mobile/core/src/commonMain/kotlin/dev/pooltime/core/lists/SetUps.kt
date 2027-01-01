package dev.pooltime.core.lists

import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.util.nowMs
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonObjectBuilder
import kotlinx.serialization.json.addJsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import kotlin.uuid.ExperimentalUuidApi
import kotlin.uuid.Uuid

/** A start of an assistant on its way. */
data class Begun(
    val project: String,
    val profile: String,
    val machine: String,
    /** By this phone's clock (Unix ms). */
    val since: Long,
    /** The repository is brought to the machine first. */
    val gets: Boolean = false,
    /** Its session, once the server answered: it is over when the list has that. */
    val session: String? = null,
    /** The answer got lost, and when: the lists say whether it is there. */
    val lost: Long? = null,
)

/** Why one didn't start. */
data class NotStarted(val why: String, val profile: String, /** Nobody knows whether it did. */ val unsure: Boolean = false)

/** What its owner said to the page of a list that the list doesn't show yet. */
enum class Says { Yes, Wrong, Stop }

/** A level the owner set on the page, with what it lets the assistant do as they were shown it. */
@Serializable
data class Chosen(val level: String, val does: String)

/** What they changed and wrote on a page. It stays when the page is left. */
@Serializable
data class OnPage(
    /** By area. */
    val levels: Map<String, Chosen> = emptyMap(),
    /** What is wrong with it. */
    val wrong: String = "",
    /** Words that may have arrived, and the id they went under. */
    val sent: String? = null,
    val sentId: String? = null,
)

data class SetUpsState(
    /** By repository. */
    val begun: Map<String, Begun> = emptyMap(),
    /** Why one didn't start, by repository, until it is tried again. */
    val failed: Map<String, NotStarted> = emptyMap(),
    /** By list. */
    val pages: Map<String, OnPage> = emptyMap(),
    val saying: Map<String, Says> = emptyMap(),
    /** Why what they said last wasn't taken. */
    val refused: Map<String, String> = emptyMap(),
    /** The page of each list whose owner had all of it on the screen that a yes needs. */
    val seen: Map<String, JsonObject> = emptyMap(),
    /** The page of each list that its owner knows they are reading. */
    val reads: Map<String, JsonObject> = emptyMap(),
    /** The lists whose page they said something is wrong with. */
    val corrects: Set<String> = emptySet(),
) {
    /** Another page took the place of the one they were reading. */
    fun changed(list: String, page: SetUpPage): Boolean = reads[list].let { it != null && it != page.raw }

    fun hasSeen(list: String, page: SetUpPage): Boolean = seen[list] == page.raw

    /** The level of [pick]'s area that a yes sets, and whether the owner changed it. */
    fun level(list: String, pick: Pick): Pair<Level, Boolean> {
        val set = pages[list]?.levels?.get(pick.area.id)?.let { c -> pick.area.at(c.level)?.takeIf { it.does == c.does } }
        return if (set == null || set == pick.level) pick.level to false else set to true
    }
}

/**
 * Setting assistants up from here: starting one, and what its owner says to its page. It outlives the
 * screens: a start can take minutes, and goes on at the server whatever becomes of this phone. Nothing
 * waits here to be sent later: a yes goes at once to the page on the screen, or doesn't.
 *
 * On the main thread, as [Lists].
 */
@OptIn(ExperimentalUuidApi::class)
class SetUps(
    private val lists: Lists,
    private val drafts: DraftStore,
    private val scope: CoroutineScope,
    private val clock: () -> Long = ::nowMs,
    private val api: suspend () -> FleetApi?,
) {
    private val json = Json { ignoreUnknownKeys = true }
    private val _state = MutableStateFlow(SetUpsState(pages = load()))
    val state: StateFlow<SetUpsState> = _state.asStateFlow()

    /** The list has what was said once it is at this `rev`. */
    private val until = HashMap<String, Long>()
    private var looking: Job? = null

    /** What is under way at the server. */
    private val going = mutableSetOf<Job>()

    private fun go(what: suspend () -> Unit) {
        val job = scope.launch(start = CoroutineStart.LAZY) { what() }
        going += job
        job.invokeOnCompletion { going -= job }
        job.start()
    }

    init {
        scope.launch { lists.state.collect(::settle) }
    }

    private fun load(): Map<String, OnPage> = drafts.load(DraftKeys.SET_UP).text.takeIf { it.isNotBlank() }?.let { runCatching { json.decodeFromString<Map<String, OnPage>>(it) }.getOrNull() }.orEmpty()

    private fun change(list: String, f: (OnPage) -> OnPage) = pages { all -> (all + (list to f(all[list] ?: OnPage()))).filterValues { it != OnPage() } }

    private fun pages(f: (Map<String, OnPage>) -> Map<String, OnPage>) {
        val next = f(_state.value.pages)
        if (next == _state.value.pages) return
        _state.update { it.copy(pages = next) }
        if (next.isEmpty()) drafts.clear(DraftKeys.SET_UP) else drafts.update(DraftKeys.SET_UP, Draft(json.encodeToString(next)))
    }

    /** What is missing for an assistant of [project], and what a start would do. */
    suspend fun check(project: String, profile: String?, machine: String?): Checked {
        val to = api() ?: throw IllegalStateException("not connected yet")
        return parseChecked(to.checkAssistant(buildJsonObject {
            put("project", project)
            profile?.let { put("profile", it) }
            machine?.let { put("machine", it) }
        }))
    }

    /** Start one as [c] said it would. [keep]: whether the list goes on that one had which was turned off. */
    fun begin(project: String, c: Checked, keep: Boolean?): Boolean {
        val profile = c.profile ?: return false
        val machine = c.machine ?: return false
        if (c.stop != null || project in _state.value.begun) return false
        start(Begun(project, profile, machine, clock(), c.gets)) {
            put("machine", machine)
            c.prepare?.let { put("prepare", it) }
            keep?.let { put("keep", it) }
        }
        return true
    }

    /** Start the one of [l] again, which failed. */
    fun again(l: SettingUp): Boolean {
        if (l.setUp.state != SetUpState.Failed || l.list.project in _state.value.begun) return false
        // Its first page is a new one, not another than the one they read.
        _state.update { it.copy(seen = it.seen - l.list.id, reads = it.reads - l.list.id, corrects = it.corrects - l.list.id) }
        start(Begun(l.list.project, l.list.profile, "", clock())) { put("again", true) }
        return true
    }

    private fun start(b: Begun, more: JsonObjectBuilder.() -> Unit) {
        _state.update { it.copy(begun = it.begun + (b.project to b), failed = it.failed - b.project) }
        go {
            try {
                val to = api() ?: throw IllegalStateException("not connected yet")
                val out = root(to.startAssistant(buildJsonObject {
                    put("profile", b.profile)
                    put("project", b.project)
                    more()
                }))
                // Without a session's id the lists say which.
                put(b.copy(session = out.text("session"), lost = clock()))
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                val why = refusal(e, start = true)
                if (why == null) put(b.copy(lost = clock())) else fail(b, why)
            }
            lists.reload()
            look()
        }
        // The list is there long before the session is.
        scope.launch {
            delay(SOON_MS)
            lists.reload()
        }
    }

    private fun put(b: Begun) = _state.update { if (b.project in it.begun) it.copy(begun = it.begun + (b.project to b)) else it }

    private fun fail(b: Begun, why: String, unsure: Boolean = false) = _state.update { it.copy(begun = it.begun - b.project, failed = it.failed + (b.project to NotStarted(why.trimEnd('.'), b.profile, unsure))) }

    /** A start whose end nobody knows is looked for in the lists. */
    private fun look() {
        if (looking?.isActive == true) return
        looking = scope.launch {
            while (_state.value.begun.values.any { it.lost != null }) {
                delay(Lists.OFTEN_MS)
                lists.reload()
                // Only once the lists were read after all that time: without a connection nobody looked.
                val now = lists.state.value.takeIf { it.error == null || it.old.isNotEmpty() } ?: continue
                val read = now.at ?: continue
                // One list that can't be read says nothing of the others.
                fun unread(b: Begun) = now.lists.any { it.id in now.old && it.project.equals(b.project, ignoreCase = true) && it.profile == b.profile }
                _state.value.begun.values.filter { it.lost != null && read - it.lost > LOST_MS && !unread(it) }.forEach { fail(it, "the fleet server didn't say whether it did", unsure = true) }
            }
        }
    }

    /** The owner had all of the page on the screen that a yes needs: how work gets done, and every level. */
    fun saw(list: String, page: SetUpPage) = _state.update { if (it.changed(list, page)) it else it.copy(seen = it.seen + (list to page.raw)) }

    /** They read [page] from now on: the first one, or they were told that it is another. */
    fun reads(list: String, page: SetUpPage) = _state.update { it.copy(reads = it.reads + (list to page.raw), corrects = it.corrects - list) }

    /** Put [pick]'s area at [level]: that counts with the yes, and not before. */
    fun set(list: String, pick: Pick, level: Level) = change(list) { p ->
        p.copy(levels = if (level == pick.level) p.levels - pick.area.id else p.levels + (pick.area.id to Chosen(level.id, level.does)))
    }

    fun type(list: String, words: String) = change(list) { it.copy(wrong = words) }

    /** The owner's yes to [page]. False when it isn't one: not all of it was on the screen. */
    fun approve(list: String, page: SetUpPage): Boolean {
        if (!_state.value.hasSeen(list, page) || _state.value.changed(list, page) || list in _state.value.saying) return false
        val now = _state.value
        val set = page.picks.mapNotNull { p -> now.level(list, p).takeIf { it.second }?.let { p.area.id to it.first } }
        say(list, Says.Yes, "/setup/approve", buildJsonObject {
            put("shown", page.raw)
            putJsonArray("levels") {
                set.forEach { (area, level) ->
                    addJsonObject {
                        put("area", area)
                        put("level", level.id)
                        put("does", level.does)
                    }
                }
            }
        })
        return true
    }

    /** Tell the assistant what they wrote is wrong with the page; it corrects it. */
    fun wrong(list: String): Boolean {
        val p = _state.value.pages[list] ?: return false
        val text = p.wrong.trim().ifEmpty { return false }
        if (list in _state.value.saying) return false
        // Words that may have arrived go under the id they had: they are kept once.
        val id = p.sentId?.takeIf { p.sent == text } ?: Uuid.random().toString()
        change(list) { it.copy(sent = text, sentId = id) }
        drafts.flush()
        say(list, Says.Wrong, "/setup/wrong", buildJsonObject {
            put("text", text)
            put("send_id", id)
        })
        return true
    }

    /** Give up the one of [list], which isn't approved: its session and what it read go. */
    fun stop(list: String): Boolean {
        if (list in _state.value.saying) return false
        say(list, Says.Stop, "", buildJsonObject {
            put("running", "off")
            // One that was approved meanwhile goes on.
            put("unapproved", true)
        })
        return true
    }

    private fun say(list: String, what: Says, path: String, body: JsonObject) {
        until -= list
        _state.update { it.copy(saying = it.saying + (list to what), refused = it.refused - list) }
        go {
            try {
                val to = api() ?: throw IllegalStateException("not connected yet")
                val rev = root(to.setUp(list, path, body)).long("rev") ?: 0
                if (what == Says.Wrong) arrived(list)
                until[list] = rev
                settle(lists.state.value)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                refuse(list, what, e)
            }
            lists.reload()
        }
    }

    /** The words that went are there; those typed since stay. */
    private fun arrived(list: String) {
        _state.update { it.copy(corrects = it.corrects + list) }
        change(list) { it.copy(wrong = if (it.wrong.trim() == it.sent) "" else it.wrong, sent = null, sentId = null) }
    }

    private fun refuse(list: String, what: Says, e: Exception) {
        val not = when (what) {
            Says.Yes -> "Not approved"
            Says.Wrong -> "Not sent"
            Says.Stop -> "Not stopped"
        }
        val why = refusal(e, start = false)
        val text = when {
            why == null -> "Not confirmed: the fleet server doesn't answer. Try again."
            what == Says.Yes && (e as? ApiError.Server)?.status == 409 -> "$not: the page changed meanwhile. Look at it again."
            else -> "$not: ${why.trimEnd('.')}."
        }
        if (why != null && what == Says.Wrong) change(list) { it.copy(sent = null, sentId = null) }
        _state.update { it.copy(saying = it.saying - list, refused = it.refused + (list to text)) }
    }

    /** What the lists say now ends what was on its way. */
    private fun settle(s: ListsState) {
        if (!s.loaded || (s.error != null && s.old.isEmpty())) return
        val by = s.lists.associateBy { it.id }
        fun there(b: Begun) = s.lists.any { l ->
            val same = l.project.equals(b.project, ignoreCase = true) && l.profile == b.profile && l.running != Running.Off && l.id !in s.old
            same && b.lost != null && (b.session != null && l.assistant == b.session || !l.assistant.isNullOrEmpty() && l.setUp?.state != SetUpState.Failed)
        }
        // It did, as it turns out.
        fun started(project: String, n: NotStarted) = s.lists.any { l ->
            l.project.equals(project, ignoreCase = true) && l.profile == n.profile && l.running != Running.Off && l.id !in s.old && !l.assistant.isNullOrEmpty() && l.setUp?.state != SetUpState.Failed
        }
        // Nor was the answer to what they wrote needed: the list has it, perhaps with a page that was corrected since.
        fun has(list: String, p: OnPage) = by[list]?.setUp?.let { up -> up.said?.trim() == p.sent || p.sentId != null && up.told.any { it.endsWith(":${p.sentId}") } } == true
        for ((list, p) in _state.value.pages) if (p.sent != null && list !in _state.value.saying && has(list, p)) {
            arrived(list)
            _state.update { it.copy(refused = it.refused - list) }
        }
        // The list that stopped, or whose set-up is over, needs none of this any more.
        val open = by.filterValues { it.running == Running.SettingUp && it.setUp?.state != SetUpState.Approved }.keys + s.old
        _state.update { now ->
            now.copy(
                begun = now.begun.filterValues { !there(it) },
                failed = now.failed.filter { (project, n) -> !started(project, n) },
                saying = now.saying.filter { (list, _) -> list in open && until[list]?.let { rev -> (by[list]?.rev ?: 0) < rev } != false },
                refused = now.refused.filterKeys { it in open },
                seen = now.seen.filterKeys { it in open },
                reads = now.reads.filterKeys { it in open },
                corrects = now.corrects.filterTo(HashSet()) { it in open },
            )
        }
        if (_state.value.saying.isEmpty()) until.clear()
        pages { all -> all.filterKeys { it in open } }
    }

    /** Why it was refused; null where nobody knows whether it arrived. */
    private fun refusal(e: Exception, start: Boolean): String? = when (e) {
        // What a gateway says tells nothing of a start; the server's words do, with the same status, but for a machine that it waited for in vain.
        is ApiError.Server -> e.message?.takeIf { e.status in 400..499 && e.status != 408 || start && e.own && e.status != 504 }
        is ApiError.Unauthorized, is ApiError.Forbidden, is ApiError.VersionMismatch, is ApiError.CertificateMismatch, is IllegalStateException -> e.message
        else -> null
    }

    /** Leaving the fleet forgets it all; the drafts go with theirs. */
    fun clearAll() {
        looking?.cancel()
        going.toList().forEach { it.cancel() }
        until.clear()
        _state.value = SetUpsState()
    }

    companion object {
        /** How long a start whose answer was lost may still show up. */
        const val LOST_MS = 6 * 60_000L
        private const val SOON_MS = 1_500L
    }
}
