package dev.pooltime.core.chat

import app.cash.sqldelight.coroutines.asFlow
import app.cash.sqldelight.coroutines.mapToList
import app.cash.sqldelight.db.SqlDriver
import dev.pooltime.core.db.PooltimeDb
import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.net.SseParser
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.store.Preferences
import dev.pooltime.core.util.nowMs
import io.ktor.client.statement.bodyAsChannel
import io.ktor.utils.io.readUTF8Line
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.serialization.builtins.ListSerializer
import kotlin.random.Random

data class Conversation(val id: String, val title: String, val model: String, val updatedAt: Long, val pinned: Boolean = false)

enum class MessageStatus { Done, Streaming, Stopped, Error }

data class ChatMessage(
    val id: String,
    val seq: Long,
    val role: String,
    val text: String,
    val images: List<ChatImage>,
    val status: MessageStatus,
    val error: String?,
)

/** The answer being written right now (kept in memory; the database gets it when it ends). */
data class Streaming(val messageId: String, val text: String, val thinking: String)

/**
 * Chat through the fleet server's pool passthrough (admin tokens): conversations in SQLite on the
 * device, answers streamed over SSE. While streaming, the text grows in memory and is published at
 * most every [publishEveryMs] (about frame rate), so the UI appends instead of re-rendering per
 * token; the database is written when the answer ends or is stopped.
 */
class ChatRepository(
    driver: SqlDriver,
    private val connection: ConnectionRepository,
    private val prefs: Preferences,
    private val scope: CoroutineScope,
    private val clock: () -> Long = ::nowMs,
    private val publishEveryMs: Long = 32,
    private val newId: () -> String = { Random.nextLong().toULong().toString(16) + clock().toString(16) },
) {
    private val db = PooltimeDb(driver)
    private val q = db.chatQueries
    private val imagesSer = ListSerializer(ChatImage.serializer())
    private val _streaming = MutableStateFlow<Map<String, Streaming>>(emptyMap())
    val streaming: StateFlow<Map<String, Streaming>> = _streaming.asStateFlow()
    private val jobs = HashMap<String, Job>()

    init {
        // A stream cut by the app being killed is not coming back.
        q.interrupted()
    }

    val conversations: Flow<List<Conversation>> = q.conversations().asFlow().mapToList(Dispatchers.Default).map { rows ->
        rows.map { Conversation(it.id, it.title, it.model, it.updated_at, it.pinned != 0L) }
    }

    fun messages(conversationId: String): Flow<List<ChatMessage>> =
        q.messages(conversationId).asFlow().mapToList(Dispatchers.Default).map { rows ->
            rows.map {
                ChatMessage(
                    it.id, it.seq, it.role, it.text,
                    runCatching { FleetJson.decodeFromString(imagesSer, it.images) }.getOrDefault(emptyList()),
                    when (it.status) {
                        "streaming" -> MessageStatus.Streaming
                        "stopped" -> MessageStatus.Stopped
                        "error" -> MessageStatus.Error
                        else -> MessageStatus.Done
                    },
                    it.error,
                )
            }
        }

    fun conversation(id: String): Conversation? =
        q.conversation(id).executeAsOneOrNull()?.let { Conversation(it.id, it.title, it.model, it.updated_at, it.pinned != 0L) }

    var lastModel: String?
        get() = prefs.get("chat.model")
        set(v) = prefs.set("chat.model", v)

    suspend fun models(): List<ModelInfo> {
        val api = connection.api() ?: return emptyList()
        return parseModels(api.poolGet("v1/models"))
    }

    /**
     * A new conversation, or the newest untouched one (nothing sent, not renamed), brought to the
     * top: tapping "New chat" or the shortcut again does not pile up empty chats.
     */
    fun newConversation(model: String): String {
        val now = clock()
        q.untouchedConversation(NEW_TITLE).executeAsOneOrNull()?.let { id ->
            q.setModel(model, id)
            q.touchConversation(now, id)
            return id
        }
        val id = newId()
        q.insertConversation(id, NEW_TITLE, model, now, now)
        return id
    }

    fun setModel(conversationId: String, model: String) {
        q.setModel(model, conversationId)
        lastModel = model
    }

    fun rename(conversationId: String, title: String) = q.renameConversation(title.trim(), conversationId)

    fun setPinned(conversationId: String, pinned: Boolean) = q.setPinned(if (pinned) 1L else 0L, conversationId)

    /** Conversations whose title or any message contains [query] (case-insensitive for ASCII), pinned first. */
    fun search(query: String): List<Conversation> {
        val escaped = query.trim().replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_")
        if (escaped.isEmpty()) return emptyList()
        return q.searchConversations(escaped).executeAsList().map { Conversation(it.id, it.title, it.model, it.updated_at, it.pinned != 0L) }
    }

    fun delete(conversationId: String) {
        stop(conversationId)
        q.deleteConversation(conversationId)
    }

    /** Add the user's message and stream the answer. */
    fun send(conversationId: String, text: String, images: List<ChatImage> = emptyList()) {
        if (text.isBlank() && images.isEmpty()) return
        val seq = q.nextSeq(conversationId).executeAsOne()
        if (seq == 0L) q.renameConversation(titleOf(text), conversationId)
        q.insertMessage(newId(), conversationId, seq, "user", text.trim(), FleetJson.encodeToString(imagesSer, images), "done", null)
        answer(conversationId)
    }

    /** Ask again for the last answer. */
    fun regenerate(conversationId: String) {
        val last = messagesNow(conversationId).lastOrNull() ?: return
        if (last.role == "assistant") q.deleteFrom(conversationId, last.seq)
        answer(conversationId)
    }

    /** Replace the last user message (and what followed it) and ask again. */
    fun editLast(conversationId: String, text: String, images: List<ChatImage>) {
        // Nothing to send in its place: it stays.
        if (text.isBlank() && images.isEmpty()) return
        val msgs = messagesNow(conversationId)
        val lastUser = msgs.lastOrNull { it.role == "user" } ?: return
        stop(conversationId)
        q.deleteFrom(conversationId, lastUser.seq)
        send(conversationId, text, images)
    }

    fun stop(conversationId: String) {
        jobs.remove(conversationId)?.cancel()
    }

    /** Leaving the fleet: stop every answer and delete every conversation on this device. */
    fun clearAll() {
        jobs.values.forEach { it.cancel() }
        jobs.clear()
        _streaming.value = emptyMap()
        q.transaction {
            q.deleteAllMessages()
            q.deleteAllConversations()
        }
        lastModel = null
    }

    fun isStreaming(conversationId: String): Boolean = jobs[conversationId]?.isActive == true

    private fun messagesNow(conversationId: String) = q.messages(conversationId).executeAsList().map {
        ChatMessage(it.id, it.seq, it.role, it.text, runCatching { FleetJson.decodeFromString(imagesSer, it.images) }.getOrDefault(emptyList()), MessageStatus.Done, it.error)
    }

    private fun answer(conversationId: String) {
        stop(conversationId)
        val conv = conversation(conversationId) ?: return
        // Failed or empty answers are not sent back as context.
        val turns = messagesNow(conversationId)
            .filter { it.text.isNotBlank() || it.images.isNotEmpty() }
            .map { Turn(it.role, it.text, it.images) }
        val id = newId()
        val seq = q.nextSeq(conversationId).executeAsOne()
        q.insertMessage(id, conversationId, seq, "assistant", "", "[]", "streaming", null)
        q.touchConversation(clock(), conversationId)
        _streaming.update { it + (conversationId to Streaming(id, "", "")) }
        jobs[conversationId] = scope.launch {
            val asm = StreamAssembly()
            var lastPublish = 0L
            fun publish(force: Boolean) {
                val now = clock()
                if (!force && now - lastPublish < publishEveryMs) return
                lastPublish = now
                _streaming.update { it + (conversationId to Streaming(id, asm.text, asm.thinking)) }
            }
            var status = "done"
            var error: String? = null
            try {
                val api = connection.api() ?: throw ApiError.Unauthorized("not joined")
                api.poolStream("v1/messages", messagesRequest(conv.model, turns), mapOf("anthropic-version" to ANTHROPIC_VERSION)) { resp ->
                    val ch = resp.bodyAsChannel()
                    val parser = SseParser()
                    while (!asm.done) {
                        val line = ch.readUTF8Line() ?: break
                        for (ev in parser.push(line + "\n")) if (asm.apply(ev)) publish(force = false)
                    }
                }
                asm.interrupted("the connection closed before the answer finished")
                if (asm.error != null) {
                    status = "error"
                    error = asm.error
                }
            } catch (e: CancellationException) {
                status = "stopped"
            } catch (e: ApiError) {
                status = "error"
                error = e.message
            } catch (e: Exception) {
                status = "error"
                error = FleetApi.mapNetworkError(e).message
            } finally {
                q.updateMessage(asm.text, status, error, id)
                q.touchConversation(clock(), conversationId)
                // A newer answer (regenerate) may already own these slots.
                _streaming.update { m -> if (m[conversationId]?.messageId == id) m - conversationId else m }
                val me = currentCoroutineContext()[Job]
                if (jobs[conversationId] === me) jobs.remove(conversationId)
            }
        }
    }

    private companion object {
        const val NEW_TITLE = "New chat"
    }
}
