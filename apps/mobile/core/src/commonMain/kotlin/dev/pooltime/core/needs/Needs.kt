package dev.pooltime.core.needs

/*
 * What a session that an assistant looks after waits with, as its assistant's page shows it and takes the
 * answer there. Whether it waits is the server's to say ([dev.pooltime.core.lists.Assistant.others]); here is
 * only which of its waits that is, what of it there is to read, and what may answer it. The rules are
 * `pooltime view`'s (`src/fleet/view/page/need.rs`). All of it is a session's own word.
 */

import dev.pooltime.core.markdown.withoutMarks
import dev.pooltime.core.notify.waitsFor
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.Peek
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.ShownFile
import dev.pooltime.core.outbox.ShownOption
import dev.pooltime.core.outbox.ShownQuestion
import dev.pooltime.core.prompt.atPrompt
import dev.pooltime.core.sessions.asks
import dev.pooltime.core.transcript.ToolCall
import dev.pooltime.core.transcript.callOf
import kotlinx.serialization.Serializable

/** The one choice under a flag. */
const val DONE = "Done"

/** The yes to a plan as it stands on the page. */
const val YES = "Yes, do it like this"

/** What a session waits with, so that an answer never goes to the next thing. */
@Serializable
sealed interface Need {
    /** What it asks in its text. */
    @Serializable
    data object Text : Need

    /** Its flag, by when that was raised. */
    @Serializable
    data class Flag(val since: Long) : Need

    /** Its plan, by the id of the call. */
    @Serializable
    data class Plan(val id: String) : Need

    /** Its open question dialog, by the id of the call. */
    @Serializable
    data class Dialog(val id: String) : Need

    /** A permission prompt: shown and answered by [dev.pooltime.core.prompt.Prompts] alone. */
    @Serializable
    data object Prompt : Need
}

/** What [s] waits with; null where that is nothing of the sort, or only the session itself shows it. */
fun needOf(s: FleetSession): Need? {
    s.plan?.let { if (s.promptHooks.isEmpty()) return Need.Plan(it.id) }
    if (atPrompt(s)) return Need.Prompt
    if (s.dialogs || s.dialogEnded) return null
    (s.dialog ?: s.dialogHook)?.let { return Need.Dialog(it) }
    s.needsYou?.takeIf { !it.ended }?.let { return Need.Flag(it.since) }
    // At a dialog that isn't known yet it waits too.
    return Need.Text.takeIf { asks(s) && s.status != SessionStatus.Waiting }
}

/** Whether [s] still waits with [need]. A flag also while its script has ended: that may be started again in a moment. */
fun stillNeeds(s: FleetSession, need: Need): Boolean = when (need) {
    Need.Text -> needOf(s.copy(needsYou = null)) == need
    is Need.Flag -> needOf(s.copy(needsYou = s.needsYou?.copy(ended = false))) == need
    else -> needOf(s) == need
}

/** Whether the page can open [need] itself: an older server or machine keeps the link to the session. */
fun opens(snap: dev.pooltime.core.proto.Snapshot, s: FleetSession, need: Need): Boolean {
    val machine = snap.machines.firstOrNull { it.name == s.machine }?.capabilities.orEmpty()
    fun both(server: String, its: String) = server in snap.serverCapabilities && its in machine
    return when (need) {
        // Prompts are as old as their own capability, which [dev.pooltime.core.prompt.Prompts] sees to.
        Need.Prompt -> s.promptHooks.isNotEmpty()
        is Need.Dialog -> both(ServerCapability.PEEK_WROTE, Capability.PEEK_WROTE) && both(Capability.REPLY_ONCE, Capability.REPLY_ONCE) && both(Capability.REPLY_AS_SHOWN, Capability.SHOWN_ANSWERS)
        else -> both(ServerCapability.PEEK_WROTE, Capability.PEEK_WROTE) && both(Capability.REPLY_ONCE, Capability.REPLY_ONCE)
    }
}

/** A picture on the session's machine. */
data class NeedPicture(val path: String, val caption: String)

/** What was read of a [need]: what the owner sees of it, and what its answer is held against. */
data class NeedRead(
    val need: Need,
    val title: String,
    /** What the session wrote: markdown, never the owner's words. */
    val wrote: String = "",
    /** The choices, as the session wrote them; none where only words fit. */
    val options: List<String> = emptyList(),
    val pictures: List<NeedPicture> = emptyList(),
    /** The id of the session's last message, and the line of it that asks, where an answer can quote one. */
    val last: String? = null,
    val line: String? = null,
    /** [Peek.heardAt] then. */
    val heard: Long? = null,
    /** What it asks in its own words: what an answer names where it can't quote. */
    val about: String? = null,
    /** An open dialog, as its card takes it, and what its answer is held against. */
    val call: ToolCall? = null,
    val shown: List<ShownQuestion> = emptyList(),
    /** Why nothing takes an answer from here. */
    val shut: String? = null,
)

private val PICTURE = Regex("""\.(png|jpe?g|gif|webp)$""", RegexOption.IGNORE_CASE)

private fun pictures(shown: List<ShownFile>) = shown
    .filter { (it.target.startsWith('/') || it.target.startsWith("~/")) && PICTURE.containsMatchIn(it.target) }
    .map { NeedPicture(it.target, it.label) }

private const val ONLY_THERE = "It can’t be answered here:"

/** So much of what a session wrote shows before "Show all". */
const val END = 300

/** The end of [text] that shows at first, by whole paragraphs where one fits, and whether that cuts. */
fun endOf(text: String): Pair<String, Boolean> {
    val all = text.trim()
    if (all.length <= END) return all to false
    val parts = all.split("\n\n")
    var kept = ""
    for (part in parts.asReversed()) {
        val more = if (kept.isEmpty()) part else "$part\n\n$kept"
        if (more.length > END) break
        kept = more
    }
    if (kept.isEmpty()) kept = parts.last().takeLast(END).substringAfter(' ')
    return "… $kept" to true
}

/** [need] of [s] with what its machine showed of it. */
fun readNeed(s: FleetSession, need: Need, peek: Peek): NeedRead {
    val last = peek.last?.takeIf { it.id.isNotEmpty() }
    val said = peek.last?.text ?: peek.lastText.orEmpty()
    val read = when (need) {
        Need.Text -> {
            val w = peek.wrote
            NeedRead(
                need, w?.asks?.let(::withoutMarks) ?: waitsFor(s), w?.rest ?: said, w?.choices.orEmpty(), pictures(peek.last?.shown.orEmpty()),
                last = last?.id.takeIf { peek.question == null }, line = w?.line, heard = peek.heardAt, about = w?.asks,
            ).let {
                if (w != null && it.last != null) it
                else it.copy(options = emptyList(), shut = "$ONLY_THERE it wrote more than can be shown here.")
            }
        }
        is Need.Flag -> {
            val what = s.needsYou?.what.orEmpty()
            NeedRead(need, "Needs you: $what", said, listOf(DONE), pictures(peek.last?.shown.orEmpty()), about = what)
        }
        is Need.Plan -> {
            val listed = s.plan?.takeIf { it.id == need.id }
            val whole = peek.plan?.takeIf { it.id == need.id }
            val plan = if (listed?.cut == false) listed else whole ?: listed
            NeedRead(
                need, "Go ahead with this plan?", plan?.text.orEmpty(),
                // What isn't all there to read gets no yes.
                if (plan == null || plan.cut) emptyList() else listOf(YES),
            )
        }
        is Need.Dialog -> {
            val q = peek.question?.takeIf { it.toolUseId == need.id && it.questions.isNotEmpty() }
            val belongs = peek.belongs.firstOrNull()
            if (q == null) NeedRead(need, "A question", shut = "$ONLY_THERE its question can't be read here.")
            else if (q.questions.any { one -> one.options.any { !it.preview.isNullOrEmpty() } }) {
                NeedRead(need, withoutMarks(q.questions.first().question), shut = "$ONLY_THERE its choices come with previews that only the session can show.")
            } else NeedRead(
                need, withoutMarks(q.questions.first().question), belongs?.said.orEmpty(), pictures = pictures(belongs?.shown.orEmpty()), call = callOf(q),
                shown = q.questions.map { one -> ShownQuestion(one.question, one.options.map { ShownOption(it.label, it.description) }) },
            )
        }
        Need.Prompt -> NeedRead(need, "Asks for your permission")
    }
    val away = when {
        s.offlineSince != null -> "${s.machine} is offline. You can answer here once it is back."
        s.moving != null -> "Its session is moving to another machine. You can answer here once it is there."
        else -> null
    }
    return if (away == null) read else read.copy(shut = away)
}

/** [read] of the session [session] named [name], as a screen has it; null while it is being read. */
data class NeedShown(val session: String, val name: String, val need: Need, val read: NeedRead?)

/** What names the wait [need] of [s] on a screen: another wait has another name. */
fun itemOf(s: FleetSession, need: Need): String = "@${s.sessionId}:" + when (need) {
    Need.Text -> "text:${s.alertsWith?.since ?: 0}"
    is Need.Flag -> "flag:${need.since}"
    is Need.Plan -> "plan:${need.id}"
    is Need.Dialog -> "dialog:${need.id}"
    Need.Prompt -> "prompt"
}
