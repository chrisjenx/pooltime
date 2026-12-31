package dev.pooltime.core.drafts

import dev.pooltime.core.transcript.Picks
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/**
 * What is picked on a session's open question card ([callId]: its `AskUserQuestion` tool call), and
 * the question tab shown ([page]). Kept in the [DraftStore] like the composer's draft (D53), so it
 * survives switching sessions, the app going to the background or being killed; one per session.
 */
data class QuestionDraft(val callId: String, val picks: Picks, val page: Int = 0) {
    /** Nothing is picked or typed. */
    val empty: Boolean
        get() = picks.chosen.values.all { it.isEmpty() } && picks.otherOn.isEmpty() && picks.other.values.all { it.isEmpty() }
}

@Serializable
private data class StoredQuestion(
    val call: String,
    val chosen: Map<Int, Set<String>> = emptyMap(),
    val otherOn: Set<Int> = emptySet(),
    val other: Map<Int, String> = emptyMap(),
    val page: Int = 0,
)

private val json = Json { ignoreUnknownKeys = true }

/** The picks saved for session [sessionId]'s question, or null. */
fun DraftStore.questionDraft(sessionId: String): QuestionDraft? {
    val text = load(DraftKeys.question(sessionId)).text.ifBlank { return null }
    val s = runCatching { json.decodeFromString(StoredQuestion.serializer(), text) }.getOrNull() ?: return null
    return QuestionDraft(s.call, Picks(s.chosen, s.otherOn, s.other), s.page)
}

/** Keep [draft] for session [sessionId] (debounced, as a composer draft); nothing picked keeps nothing. */
fun DraftStore.saveQuestionDraft(sessionId: String, draft: QuestionDraft) {
    val p = draft.picks
    if (draft.empty) {
        update(DraftKeys.question(sessionId), Draft())
        return
    }
    val s = StoredQuestion(draft.callId, p.chosen, p.otherOn, p.other, draft.page)
    update(DraftKeys.question(sessionId), Draft(json.encodeToString(StoredQuestion.serializer(), s)))
}

fun DraftStore.clearQuestionDraft(sessionId: String) = clear(DraftKeys.question(sessionId))

/**
 * Whether picks saved for question [saved] are done with, given the question the session has open
 * now ([open], null for none). [settled]: the transcript is the server's (loaded, not the device's
 * copy), so no open question means none is waiting (answered elsewhere, or the turn ended); before
 * that, no card yet says nothing.
 */
fun questionDraftStale(saved: String, open: String?, settled: Boolean): Boolean =
    if (open != null) open != saved else settled
