package dev.pooltime.core.chat

import dev.pooltime.core.net.SseEvent
import dev.pooltime.core.proto.FleetJson
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.addJsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import kotlinx.serialization.json.putJsonObject

/** Anthropic Messages API version the app speaks (plain requests; it is not Claude Code). */
const val ANTHROPIC_VERSION = "2023-06-01"
const val MAX_TOKENS = 8192

@Serializable
data class ChatImage(
    @kotlinx.serialization.SerialName("media_type") val mediaType: String,
    val data: String,
)

/** One turn as the API wants it. */
data class Turn(val role: String, val text: String, val images: List<ChatImage> = emptyList())

/** The streaming `POST /v1/messages` body for [turns]. */
fun messagesRequest(model: String, turns: List<Turn>, system: String? = null): String = buildJsonObject {
    put("model", model)
    put("max_tokens", MAX_TOKENS)
    put("stream", true)
    system?.let { put("system", it) }
    putJsonArray("messages") {
        for (t in turns) addJsonObject {
            put("role", t.role)
            putJsonArray("content") {
                for (img in t.images) addJsonObject {
                    put("type", "image")
                    putJsonObject("source") {
                        put("type", "base64")
                        put("media_type", img.mediaType)
                        put("data", img.data)
                    }
                }
                if (t.text.isNotEmpty() || t.images.isEmpty()) addJsonObject {
                    put("type", "text")
                    put("text", t.text)
                }
            }
        }
    }
}.toString()

/**
 * Folds Anthropic's streaming events into the answer so far: text (and thinking) are appended as
 * deltas arrive, never rebuilt; [stopReason] or [error] end it.
 */
class StreamAssembly {
    private val textBuf = StringBuilder()
    private val thinkingBuf = StringBuilder()
    val text: String get() = textBuf.toString()
    val thinking: String get() = thinkingBuf.toString()
    var model: String? = null
        private set
    var stopReason: String? = null
        private set
    var error: String? = null
        private set
    var outputTokens: Int = 0
        private set
    val done: Boolean get() = stopReason != null || error != null || stopped
    private var stopped = false

    /** Apply one SSE event; true when the visible answer changed. */
    fun apply(ev: SseEvent): Boolean {
        val data = runCatching { FleetJson.parseToJsonElement(ev.data).jsonObject }.getOrNull() ?: return false
        fun JsonObject.str(k: String) = (this[k] as? JsonPrimitive)?.contentOrNull
        return when (data.str("type") ?: ev.event) {
            "message_start" -> {
                model = (data["message"] as? JsonObject)?.str("model")
                false
            }
            "content_block_delta" -> {
                val d = data["delta"] as? JsonObject ?: return false
                when (d.str("type")) {
                    "text_delta" -> { textBuf.append(d.str("text").orEmpty()); true }
                    "thinking_delta" -> { thinkingBuf.append(d.str("thinking").orEmpty()); true }
                    else -> false
                }
            }
            "message_delta" -> {
                (data["delta"] as? JsonObject)?.str("stop_reason")?.let { stopReason = it }
                ((data["usage"] as? JsonObject)?.get("output_tokens") as? JsonPrimitive)?.intOrNull?.let { outputTokens = it }
                false
            }
            "message_stop" -> {
                if (stopReason == null) stopReason = "end_turn"
                true
            }
            "error" -> {
                val e = data["error"] as? JsonObject
                error = e?.str("message") ?: e?.str("type") ?: "the pool returned an error"
                true
            }
            else -> false
        }
    }

    /** The connection ended without `message_stop`. */
    fun interrupted(reason: String) {
        if (!done) error = reason
    }

    fun stop() {
        stopped = true
    }
}

@Serializable
data class ModelInfo(val id: String, @kotlinx.serialization.SerialName("display_name") val displayName: String = "")

@Serializable
internal data class ModelList(val data: List<ModelInfo> = emptyList())

fun parseModels(json: String): List<ModelInfo> =
    runCatching { FleetJson.decodeFromString(ModelList.serializer(), json).data }.getOrDefault(emptyList())

/** A reasonable default: the newest Sonnet, else the first listed. */
fun defaultModel(models: List<ModelInfo>): String? =
    models.firstOrNull { "sonnet" in it.id } ?.id ?: models.firstOrNull()?.id

/** A conversation title from its first message: the first six words. */
fun titleOf(text: String): String =
    text.trim().split(Regex("\\s+")).filter { it.isNotEmpty() }.take(6).joinToString(" ").take(60).ifBlank { "New chat" }
