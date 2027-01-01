package dev.pooltime.core.drafts

import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/**
 * What is being written about a session's open plan ([callId]: its `ExitPlanMode` tool call), and
 * whether the dialog it is written in is [open]. Kept as a question's picks are ([QuestionDraft]).
 */
@Serializable
data class PlanDraft(val callId: String, val text: String = "", val open: Boolean = false)

private val json = Json { ignoreUnknownKeys = true }

/** What was written about session [sessionId]'s plan, or null. */
fun DraftStore.planDraft(sessionId: String): PlanDraft? =
    load(DraftKeys.plan(sessionId)).text.ifBlank { null }?.let { runCatching { json.decodeFromString(PlanDraft.serializer(), it) }.getOrNull() }

/** Keep [draft] for session [sessionId] (debounced, as a composer draft); nothing written keeps nothing. */
fun DraftStore.savePlanDraft(sessionId: String, draft: PlanDraft) =
    update(DraftKeys.plan(sessionId), if (draft.text.isEmpty() && !draft.open) Draft() else Draft(json.encodeToString(PlanDraft.serializer(), draft)))

fun DraftStore.clearPlanDraft(sessionId: String) = clear(DraftKeys.plan(sessionId))
