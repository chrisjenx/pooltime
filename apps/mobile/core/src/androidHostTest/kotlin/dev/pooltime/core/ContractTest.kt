package dev.pooltime.core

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
    )

    /** Read field by field, without a type. */
    private val untyped = setOf("list")

    /** What the app leaves out knowingly, as `Type.field`. */
    private val leftOut = setOf(
        // Put there by the example itself, as a newer agent would.
        "FleetSession.future_field",
        // For other views.
        "PushConfig.devices",
        "Resources.reclaimable_bytes",
        "UpdateProblem.reason",
        "UpdateProblem.waiting",
        "UsageGroup.age_secs",
        "UsageGroup.pid",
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

    private val strict = Json(FleetJson) {
        ignoreUnknownKeys = false
        coerceInputValues = false
    }

    private val examples: Map<String, String> = File("src/commonTest/fixtures").listFiles().orEmpty()
        .filter { it.extension == "json" }.associate { it.nameWithoutExtension to it.readText() }

    private val dropped = sortedSetOf<String>()

    @Test
    fun nothingInTheExamplesIsDroppedSilently() {
        assertEquals(emptySet(), examples.keys - types.keys - untyped, "examples without a type here")
        for ((name, type) in types) read(name, type, examples.getValue(name))
        assertEquals(emptyList(), (dropped - leftOut).toList(), "dropped by the app and not listed")
        assertEquals(emptySet(), leftOut - dropped, "listed, but in no example or read after all")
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
                val field = "${d.serialName.removeSuffix("?").substringAfterLast('.')}.$k"
                val i = d.getElementIndex(k)
                if (i < 0) {
                    dropped += field
                    null
                } else {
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
