package dev.pooltime.core

import dev.pooltime.core.chat.ModelList
import dev.pooltime.core.net.PromptTaken
import dev.pooltime.core.proto.FileList
import dev.pooltime.core.proto.ListChanged
import dev.pooltime.core.proto.MoveRecord
import dev.pooltime.core.proto.MoveStarted
import dev.pooltime.core.proto.PromptList
import dev.pooltime.core.proto.TunnelGrant
import dev.pooltime.core.proto.UploadStatus
import dev.pooltime.core.update.AppAnswer
import dev.pooltime.core.pool.PoolBurn
import dev.pooltime.core.pool.PoolStatus
import dev.pooltime.core.proto.CommandOutcome
import dev.pooltime.core.proto.ErrorBody
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.JoinCode
import dev.pooltime.core.proto.JoinResponse
import dev.pooltime.core.proto.RewindPoints
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.TranscriptPage
import dev.pooltime.core.proto.TranscriptPush
import dev.pooltime.core.proto.Weights
import dev.pooltime.core.push.PushConfig
import kotlinx.serialization.KSerializer
import kotlinx.serialization.descriptors.SerialDescriptor
import kotlinx.serialization.descriptors.StructureKind
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import java.io.File
import kotlin.test.Test
import kotlin.test.assertEquals

/**
 * The server's examples, read strictly with the app's own types: nothing in them is dropped without
 * being listed here (`docs/mobile.md`, The messages).
 */
class ContractTest {
    private val types: Map<String, KSerializer<*>> = mapOf(
        "command_error" to ErrorBody.serializer(),
        "command_outcome" to CommandOutcome.serializer(),
        "dispatch_outcome" to CommandOutcome.serializer(),
        "join_code" to JoinCode.serializer(),
        "join_response" to JoinResponse.serializer(),
        "model_outcome" to CommandOutcome.serializer(),
        "pool_burn" to PoolBurn.serializer(),
        "pool_status" to PoolStatus.serializer(),
        "push_config" to PushConfig.serializer(),
        "rewind_dry_run" to CommandOutcome.serializer(),
        "rewind_error" to CommandOutcome.serializer(),
        "rewind_outcome" to CommandOutcome.serializer(),
        "rewind_points" to RewindPoints.serializer(),
        "rewind_points_unsupported" to RewindPoints.serializer(),
        "snapshot" to Snapshot.serializer(),
        "transcript_page" to TranscriptPage.serializer(),
        "transcript_push" to TranscriptPush.serializer(),
        "transcript_queued_compact" to TranscriptPage.serializer(),
        "weights" to Weights.serializer(),
        "app_offer" to AppAnswer.serializer(),
        "file_list" to FileList.serializer(),
        "list_changed" to ListChanged.serializer(),
        "models" to ModelList.serializer(),
        "move_record" to MoveRecord.serializer(),
        "move_started" to MoveStarted.serializer(),
        "prompt_list" to PromptList.serializer(),
        "prompt_taken" to PromptTaken.serializer(),
        "tunnel_grant" to TunnelGrant.serializer(),
        "upload_status" to UploadStatus.serializer(),
        "error_coded" to ErrorBody.serializer(),
        "join_code_system" to JoinCode.serializer(),
        "peek_outcome" to CommandOutcome.serializer(),
        "rewind_outcome_cut" to CommandOutcome.serializer(),
        "snapshot_full" to Snapshot.serializer(),
        "transcript_page_full" to TranscriptPage.serializer(),
    )

    /** Read field by field, without a type. */
    private val untyped = setOf("list", "list_setup", "list_heads", "assistant_check", "assistant_started", "list_turned", "push_registered")

    /** What the app leaves out knowingly, as `Type.field`. */
    private val leftOut = setOf(
        // Put there by the example itself, as a newer agent would.
        "FleetSession.future_field",
        // Where it was said, which the phone doesn't show.
        "ShownFile.from",
        // For other views.
        "PushConfig.devices",
        "Resources.reclaimable_bytes",
        "UpdateProblem.reason",
        "UpdateProblem.waiting",
        "UsageGroup.age_secs",
        "UsageGroup.pid",
        // The server's whole record of a move, and all of a session's peek.
        "MoveRecord.committed_at",
        "MoveRecord.created_at",
        "MoveRecord.force",
        "MoveRecord.name",
        "MoveRecord.source_done",
        "MoveRecord.source_sent_at",
        "MoveRecord.target_done",
        "MoveRecord.target_sent_at",
        "MoveRecord.target_started",
        "MoveRecord.updated_at",
        "MoveRecord.uploaded_at",
        "Peek.attached",
        "Peek.images",
        "Peek.machine",
        "Peek.said",
        "Peek.session_id",
        "Peek.suggested_reply",
        "Peek.tools",
        "Peek.transcript",
        // The pool's, which the phone shows only in part.
        "BurnWeek.per_account",
        "PoolAccount.counters",
        "PoolAccount.effective_weight",
        "PoolAccount.identity",
        "PoolAccount.last_error",
        "PoolAccount.priority",
        "PoolAccount.sessions",
        "PoolAccount.seven_day_left",
        "PoolAccount.status_since",
        "PoolAccount.tier",
        "PoolAccount.unified_status",
        "PoolAccount.usage_check",
        "PoolAccount.usage_updated_at",
        "PoolAccount.weight",
        "PoolAccount.weight_override",
        "PoolBurn.idle_accounts",
        "PoolStatus.expiry_warn_secs",
        "PoolStatus.mapping",
        "PoolStatus.tuning",
        "Runway.headroom",
        "Runway.rate_per_hour",
        "Runway.rate_window_hours",
        "Runway.warn_hours",
    )

    /** The app reads these, and the server never sends them: each has an issue, which is to take it out again. */
    private val notSent = setOf(
        "NeedsYou.ended", // https://github.com/chrisjenx/pooltime/issues/993
    )

    /** What an answer must have. A new one here is read by no app against a server from before it. */
    private val required = sortedSetOf(
        "AndroidFirebase.api_key",
        "AndroidFirebase.app_id",
        "AndroidFirebase.project_id",
        "AndroidFirebase.sender_id",
        "AppRelease.code",
        "AppRelease.signer",
        "AppRelease.size",
        "AppRelease.version",
        "BurnWeek.week",
        "Forecast.week",
        "JoinCode.code",
        "JoinCode.url",
        "JoinResponse.name",
        "JoinResponse.role",
        "JoinResponse.token",
        "ModelInfo.id",
        "PoolAccount.id",
        "UsageWindow.key",
    )

    private val needed = sortedSetOf<String>()

    private val strict = Json(FleetJson) {
        ignoreUnknownKeys = false
        coerceInputValues = false
    }

    private val examples: Map<String, String> = File("src/commonTest/fixtures").listFiles().orEmpty()
        .filter { it.extension == "json" }.associate { it.nameWithoutExtension to it.readText() }

    private val dropped = sortedSetOf<String>()
    private val seen = mutableSetOf<String>()

    @Test
    fun nothingInTheExamplesIsDroppedSilently() {
        assertEquals(emptySet(), examples.keys - types.keys - untyped, "examples without a type here")
        for ((name, type) in types) read(name, type, examples.getValue(name))
        assertEquals(emptyList(), (dropped - leftOut).toList(), "dropped by the app and not listed")
        assertEquals(emptySet(), leftOut - dropped, "listed, but in no example or read after all")
    }

    @Test
    fun everyFieldTheAppReadsIsInAnExample() {
        for ((name, type) in types) examples[name]?.let { known(type.descriptor, FleetJson.parseToJsonElement(it)) }
        val all = sortedSetOf<String>()
        types.values.forEach { fields(it.descriptor, mutableSetOf(), all) }
        assertEquals(notSent.toList(), (all - seen).toList(), "the app reads these, and no example has them")
        // Whatever the server's answers are decoded to belongs to `types`.
        val decoded = Regex("""decode(?:Quietly)?\(.*?\b(\w+)\.serializer\(\)""")
            .findAll(source("net/FleetApi.kt")).map { it.groupValues[1] }.toSet()
        assertEquals(emptySet(), decoded - types.values.map { name(it.descriptor) }.toSet(), "decoded, without an example")
        // A field without a default is one an older server's answer may not have: the app then reads none of it.
        assertEquals(required, needed, "fields without a default")
        // The lists have no types: the names they are read by must be in their examples.
        val keys = mutableSetOf<String>()
        untyped.forEach { n -> examples[n]?.let { keys(FleetJson.parseToJsonElement(it), keys) } }
        val byName = Regex("""(?:\.(?:text|long|bool|list|numbered)\(|\w\[)"(\w+)"|"(\w+)" to (?:TEXT|FLAG|MANY)""")
        val read = listOf("OwnerList", "SetUp", "SetUps", "Turns").flatMap { byName.findAll(source("lists/$it.kt")) }
            .map { m -> m.groupValues[1].ifEmpty { m.groupValues[2] } }.toSortedSet()
        assertEquals(emptyList(), (read - keys).toList(), "a list is read by these, and no example has them")
    }

    private fun source(path: String) = File("src/commonMain/kotlin/dev/pooltime/core/$path").readText()

    private fun name(d: SerialDescriptor) = d.serialName.removeSuffix("?").substringAfterLast('.')

    private fun fields(d: SerialDescriptor, done: MutableSet<String>, out: MutableSet<String>) {
        if (d.kind == StructureKind.CLASS && done.add(d.serialName.removeSuffix("?"))) {
            for (i in 0 until d.elementsCount) {
                out += "${name(d)}.${d.getElementName(i)}"
                if (!d.isElementOptional(i)) needed += "${name(d)}.${d.getElementName(i)}"
                fields(d.getElementDescriptor(i), done, out)
            }
        }
        if (d.kind == StructureKind.LIST) fields(d.getElementDescriptor(0), done, out)
        if (d.kind == StructureKind.MAP) fields(d.getElementDescriptor(1), done, out)
    }

    private fun keys(e: JsonElement, out: MutableSet<String>) {
        if (e is JsonObject) e.forEach { (k, v) -> out += k; keys(v, out) }
        if (e is JsonArray) e.forEach { keys(it, out) }
    }

    private fun <T> read(name: String, type: KSerializer<T>, text: String) {
        val kept = known(type.descriptor, FleetJson.parseToJsonElement(text))
        val back = try {
            strict.encodeToJsonElement(type, strict.decodeFromJsonElement(type, kept))
        } catch (e: IllegalArgumentException) {
            throw AssertionError("$name.json: ${e.message}", e)
        }
        // A kind of value this build doesn't know reads as `unknown` also when strict.
        same(name, kept, back)
    }

    /** [e] without the fields that [d] has no place for; those go to [dropped]. */
    private fun known(d: SerialDescriptor, e: JsonElement): JsonElement = when {
        e is JsonObject && d.kind == StructureKind.CLASS -> JsonObject(
            e.mapNotNull { (k, v) ->
                val field = "${name(d)}.$k"
                val i = d.getElementIndex(k)
                if (i < 0) {
                    dropped += field
                    null
                } else {
                    seen += field
                    k to known(d.getElementDescriptor(i), v)
                }
            }.toMap(),
        )
        e is JsonObject && d.kind == StructureKind.MAP -> JsonObject(e.mapValues { known(d.getElementDescriptor(1), it.value) })
        e is JsonArray && d.kind == StructureKind.LIST -> JsonArray(e.map { known(d.getElementDescriptor(0), it) })
        else -> e
    }

    private fun same(at: String, sent: JsonElement, read: JsonElement?) {
        when {
            sent is JsonNull -> {}
            sent is JsonObject && read is JsonObject -> sent.forEach { (k, v) -> same("$at.$k", v, read[k]) }
            sent is JsonArray && read is JsonArray && sent.size == read.size -> sent.forEachIndexed { i, v -> same("$at[$i]", v, read[i]) }
            else -> assertEquals(sent, read, at)
        }
    }
}
