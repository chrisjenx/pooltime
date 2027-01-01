package dev.pooltime.core

import dev.pooltime.core.outbox.Outbox
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.transcript.ToolCall
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.serialization.json.JsonObject

/** An outbox that sends through [repo], for tests whose server has no live list of sessions: it takes session [id] as live, at question [asks] if any. */
fun liveOutbox(repo: SessionsRepository, scope: CoroutineScope, id: String = "s1", asks: String? = null): Outbox {
    val live = Snapshot(listOf(MachineInfo("mini-1", online = true)), listOf(FleetSession(sessionId = id, machine = "mini-1", dialogHook = asks)))
    return Outbox(testDriver(), MutableStateFlow(SessionsState(live, Link.Live)), scope) { m, images, ago ->
        repo.reply(m.session, m.text, images, m.id, ago, m.dialog, m.answers.ifEmpty { null }, m.shown.ifEmpty { null })
    }
}

/** The card of question [id], or of a plan where it says so. */
fun cardOf(id: String) = ToolCall(id, if (id.startsWith("plan")) "ExitPlanMode" else "AskUserQuestion", JsonObject(emptyMap()), null)
