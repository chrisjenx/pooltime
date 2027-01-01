package dev.pooltime.core.lists

import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.util.nowMs
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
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
    val failed: Map<String, String> = emptyMap(),
    /** By list. */
    val pages: Map<String, OnPage> = emptyMap(),
    val saying: Map<String, Says> = emptyMap(),
    /** Why what they said last wasn't taken. */
    val refused: Map<String, String> = emptyMap(),
    /** The page of each list whose owner had all of it on the screen that a yes needs. */
    val seen: Map<String, JsonObject> = emptyMap(),
) {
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
        start(Begun(l.list.project, l.list.profile, "", clock())) { put("again", true) }
        return true
    }

    private fun start(b: Begun, more: JsonObjectBuilder.() -> Unit) {
        _state.update { it.copy(begun = it.begun + (b.project to b), failed = it.failed - b.project) }
        scope.launch {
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
                if (why == null) put(b.copy(lost = clock())) else fail(b.project, why)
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

    private fun fail(project: String, why: String) = _state.update { it.copy(begun = it.begun - project, failed = it.failed + (project to why.trimEnd('.'))) }

    /** A start whose end nobody knows is looked for in the lists. */
    private fun look() {
        if (looking?.isActive == true) return
        looking = scope.launch {
            while (_state.value.begun.values.any { it.lost != null }) {
                delay(Lists.OFTEN_MS)
                _state.value.begun.values.filter { it.lost != null && clock() - it.lost > LOST_MS }.forEach { fail(it.project, "the fleet server didn't say whether it did. Look again in a while") }
                lists.reload()
            }
        }
    }

    /** The owner had all of the page on the screen that a yes needs: how work gets done, and every level. */
    fun saw(list: String, page: SetUpPage) = _state.update { it.copy(seen = it.seen + (list to page.raw)) }

    /** Put [pick]'s area at [level]: that counts with the yes, and not before. */
    fun set(list: String, pick: Pick, level: Level) = change(list) { p ->
        p.copy(levels = if (level == pick.level) p.levels - pick.area.id else p.levels + (pick.area.id to Chosen(level.id, level.does)))
    }

    fun type(list: String, words: String) = change(list) { it.copy(wrong = words) }

    /** The owner's yes to [page]. False when it isn't one: not all of it was on the screen. */
    fun approve(list: String, page: SetUpPage): Boolean {
        if (!_state.value.hasSeen(list, page) || list in _state.value.saying) return false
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
        scope.launch {
            try {
                val to = api() ?: throw IllegalStateException("not connected yet")
                val rev = root(to.setUp(list, path, body)).long("rev") ?: 0
                if (what == Says.Wrong) change(list) { it.copy(wrong = if (it.wrong.trim() == it.sent) "" else it.wrong, sent = null, sentId = null) }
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
            same && if (b.session != null) l.assistant == b.session else b.lost != null && !l.assistant.isNullOrEmpty() && l.setUp?.state != SetUpState.Failed
        }
        // The list that stopped, or whose set-up is over, needs none of this any more.
        val open = by.filterValues { it.running == Running.SettingUp && it.setUp?.state != SetUpState.Approved }.keys + s.old
        _state.update { now ->
            now.copy(
                begun = now.begun.filterValues { !there(it) },
                saying = now.saying.filter { (list, _) -> list in open && until[list]?.let { rev -> (by[list]?.rev ?: 0) < rev } != false },
                refused = now.refused.filterKeys { it in open },
                seen = now.seen.filterKeys { it in open },
            )
        }
        if (_state.value.saying.isEmpty()) until.clear()
        pages { all -> all.filterKeys { it in open } }
    }

    /** Why it was refused; null where nobody knows whether it arrived. */
    private fun refusal(e: Exception, start: Boolean): String? = when (e) {
        // A gateway's own page says nothing of a start; the server's does, with the same status.
        is ApiError.Server -> e.message?.takeIf { e.status in 400..499 && e.status != 408 || start && !it.startsWith("<") && !it.startsWith("HTTP ") }
        is ApiError.Unauthorized, is ApiError.Forbidden, is ApiError.VersionMismatch, is ApiError.CertificateMismatch, is IllegalStateException -> e.message
        else -> null
    }

    /** Leaving the fleet forgets it all; the drafts go with theirs. */
    fun clearAll() {
        looking?.cancel()
        until.clear()
        _state.value = SetUpsState()
    }

    companion object {
        /** How long a start whose answer was lost may still show up. */
        const val LOST_MS = 6 * 60_000L
        private const val SOON_MS = 1_500L
    }
}
