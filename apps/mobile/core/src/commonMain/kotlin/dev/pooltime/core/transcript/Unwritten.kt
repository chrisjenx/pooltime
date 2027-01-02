package dev.pooltime.core.transcript

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.OpenQuestion
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import kotlinx.serialization.json.add

/** Whether [id] is one of pooltime's own, for a question dialog that is not in its session's conversation (`unwritten.rs`). */
fun standsIn(id: String?): Boolean = id?.startsWith("unwritten:") == true

/** The question [s] waits at: its session's own word where the conversation [items] doesn't have it, else [openQuestion]. */
fun questionNow(s: FleetSession?, items: List<Item>): ToolCall? =
    s?.question?.takeUnless { shows(items, it) }?.let(::callOf) ?: openQuestion(items)

/** Whether [question] takes no message as its answer: that would close it with the others unanswered. */
fun takesNoText(question: ToolCall?): Boolean = question != null && standsIn(question.id) && questionsOf(question.input).size > 1

/** Whether [question] takes its answer only in the session: nothing there takes the picks of each. */
fun onlyInSession(s: FleetSession?, question: ToolCall?): Boolean = takesNoText(question) && s?.dialogHook != question?.id

/** The conversation has it by now, open or answered; the same asked before doesn't count. */
private fun shows(items: List<Item>, q: OpenQuestion): Boolean {
    val asked = q.questions.map { it.question }
    return items.any { i ->
        i is Item.Tool && i.call.kind == ToolKind.AskUserQuestion && questionsOf(i.call.input).map { it.question } == asked &&
            (i.call.running || q.at == null || isoMs(i.call.endedAt)?.let { it >= q.at } != false)
    }
}

/** As the conversation would have it. */
internal fun callOf(q: OpenQuestion): ToolCall {
    val input: JsonObject = buildJsonObject {
        putJsonArray("questions") {
            for (one in q.questions) add(
                buildJsonObject {
                    put("question", one.question)
                    one.header?.let { put("header", it) }
                    put("multiSelect", JsonPrimitive(one.multiSelect))
                    put("options", buildJsonArray {
                        for (o in one.options) add(
                            buildJsonObject {
                                put("label", o.label)
                                o.description?.let { put("description", it) }
                            },
                        )
                    })
                },
            )
        }
    }
    return ToolCall(q.toolUseId, "AskUserQuestion", input, null)
}
