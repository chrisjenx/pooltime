package dev.pooltime.core.outbox

import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.KeptUi

/** [messages] as the rows after the conversation; [at] says where each is. */
fun keptItems(messages: List<OutMessage>, machine: String, at: (OutMessage) -> Delivery): List<Item.UserText> {
    val places = messages.map(at)
    var run = 0
    return messages.mapIndexed { i, m ->
        val d = places[i]
        run++
        // What needs the owner says so by itself; the rest once for a run of them.
        val more = !d.stuck && places.getOrNull(i + 1) == d
        val count = if (more) 0 else if (d.stuck) 1 else run
        if (!more) run = 0
        Item.UserText(
            "pending:${m.id}", m.text.trim(), m.images, null, pending = true,
            kept = KeptUi(m.id, d, answer = m.card != null, plan = m.plan, count = count, machine = machine, session = m.name, command = isCommand(m.text)),
        )
    }
}

/** What the session list says of a session's kept messages: the worst of them, and how many are. */
data class KeptNote(val kind: Kind, val count: Int, val session: String, val name: String) {
    enum class Kind { NotDelivered, Unsure, Answer, Waiting }

    /** It needs the owner. */
    val stuck: Boolean get() = kind == Kind.NotDelivered || kind == Kind.Unsure
}

/** The note of each session of [messages] that has one; those just sent, or with the session, need none. */
fun keptNotes(messages: List<OutMessage>): Map<String, KeptNote> = messages.groupBy { it.session }.mapNotNull { (session, of) ->
    fun note(kind: KeptNote.Kind, which: (OutMessage) -> Boolean) =
        of.count(which).takeIf { it > 0 }?.let { KeptNote(kind, it, session, of.last().name) }
    (
        note(KeptNote.Kind.NotDelivered) { it.state == OutState.Refused && !(it.why == Outbox.GONE && it.maybe) }
            ?: note(KeptNote.Kind.Unsure) { it.state == OutState.Unsure || it.state == OutState.Refused || (it.state == OutState.Taken && it.why == Outbox.UNSEEN) }
            ?: note(KeptNote.Kind.Answer) { it.state == OutState.Waiting && it.card != null }
            ?: note(KeptNote.Kind.Waiting) { it.state == OutState.Waiting }
        )?.let { session to it }
}.toMap()
