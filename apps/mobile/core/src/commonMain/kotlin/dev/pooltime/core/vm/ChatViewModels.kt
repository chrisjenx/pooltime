package dev.pooltime.core.vm

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pooltime.core.chat.ChatImage
import dev.pooltime.core.chat.ChatMessage
import dev.pooltime.core.chat.ChatRepository
import dev.pooltime.core.chat.Conversation
import dev.pooltime.core.chat.ModelInfo
import dev.pooltime.core.chat.Streaming
import dev.pooltime.core.chat.defaultModel
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftImage
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.flowOn
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** Chat needs an admin token and a server inside a pool; why not, in words. */
sealed interface ChatAccess {
    data object Ok : ChatAccess
    data class Unavailable(val reason: String) : ChatAccess
}

data class ModelsUi(val models: List<ModelInfo> = emptyList(), val error: String? = null, val loading: Boolean = false)

class ChatListViewModel(
    private val chat: ChatRepository,
    connection: ConnectionRepository,
) : ViewModel() {
    val access: StateFlow<ChatAccess> = connection.credentials.map { c ->
        if (c?.isAdmin == true) ChatAccess.Ok
        else ChatAccess.Unavailable("Chat goes through the fleet server's pool, which needs an admin code: on the server, run `pooltime server add-view phone --admin --qr` and join again.")
    }.stateIn(viewModelScope, SharingStarted.Eagerly, ChatAccess.Ok)

    private val _query = MutableStateFlow("")
    val query: StateFlow<String> = _query.asStateFlow()
    fun setQuery(q: String) {
        _query.value = q
    }

    /** The list, or with a search the conversations whose title or messages match (pinned first). */
    val conversations: StateFlow<List<Conversation>> =
        kotlinx.coroutines.flow.combine(chat.conversations, _query) { all, q -> if (q.isBlank()) all else chat.search(q) }
            .flowOn(kotlinx.coroutines.Dispatchers.Default)
            .stateIn(viewModelScope, SharingStarted.Eagerly, emptyList())

    fun setPinned(id: String, pinned: Boolean) = chat.setPinned(id, pinned)

    private val _models = MutableStateFlow(ModelsUi())
    val models: StateFlow<ModelsUi> = _models.asStateFlow()

    fun loadModels() {
        if (_models.value.loading || _models.value.models.isNotEmpty()) return
        _models.value = ModelsUi(loading = true)
        viewModelScope.launch {
            _models.value = try {
                ModelsUi(chat.models())
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                ModelsUi(error = e.message)
            }
        }
    }

    /** A new conversation with the last model used (or a sensible default); its id. */
    fun newConversation(): String {
        val model = chat.lastModel ?: defaultModel(_models.value.models) ?: "claude-sonnet-4-5"
        return chat.newConversation(model)
    }

    fun delete(id: String) = chat.delete(id)
    fun rename(id: String, title: String) = chat.rename(id, title)
}

data class ChatUi(
    val conversation: Conversation? = null,
    val messages: List<ChatMessage> = emptyList(),
    val streaming: Streaming? = null,
    val draft: String = "",
    val images: List<ChatImage> = emptyList(),
    /** Editing the last user message instead of sending a new one. */
    val editing: Boolean = false,
)

class ChatViewModel(
    private val conversationId: String,
    private val chat: ChatRepository,
    private val drafts: DraftStore,
) : ViewModel() {
    private val draftKey = DraftKeys.chat(conversationId)
    private val local = MutableStateFlow(
        drafts.load(draftKey).let { d -> ChatUi(draft = d.text, images = d.images.map { ChatImage(it.type, it.data) }) },
    )

    private fun saveDraft() {
        val l = local.value
        // An edit of the last message is not a draft: it is the message, still in the conversation.
        if (l.editing) return
        drafts.update(draftKey, Draft(l.draft, l.images.mapIndexed { i, img -> DraftImage(i + 1, img.mediaType, img.data) }))
    }

    override fun onCleared() {
        drafts.flush()
    }

    val messages: StateFlow<List<ChatMessage>> = chat.messages(conversationId).stateIn(viewModelScope, SharingStarted.Eagerly, emptyList())

    /** Only the answer being written; collected separately so a token never re-renders the list. */
    val streaming: StateFlow<Streaming?> = chat.streaming.map { it[conversationId] }.stateIn(viewModelScope, SharingStarted.Eagerly, null)

    val draft: StateFlow<ChatUi> = local.asStateFlow()

    val conversation: StateFlow<Conversation?> = chat.conversations.map { list -> list.firstOrNull { it.id == conversationId } }
        .stateIn(viewModelScope, SharingStarted.Eagerly, chat.conversation(conversationId))

    private val _models = MutableStateFlow(ModelsUi())
    val models: StateFlow<ModelsUi> = _models.asStateFlow()

    fun loadModels() {
        if (_models.value.loading || _models.value.models.isNotEmpty()) return
        _models.value = ModelsUi(loading = true)
        viewModelScope.launch {
            _models.value = try {
                ModelsUi(chat.models())
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                ModelsUi(error = e.message)
            }
        }
    }

    fun setDraft(text: String) {
        local.update { it.copy(draft = text) }
        saveDraft()
    }

    fun addImage(base64: String) {
        local.update { it.copy(images = it.images + ChatImage("image/jpeg", base64)) }
        saveDraft()
    }

    fun removeImage(index: Int) {
        local.update { it.copy(images = it.images.filterIndexed { i, _ -> i != index }) }
        saveDraft()
    }

    fun send() {
        val l = local.value
        if (l.draft.isBlank() && l.images.isEmpty()) return
        if (l.editing) {
            chat.editLast(conversationId, l.draft, l.images)
            // Back to the draft that was put aside for the edit, if any.
            val d = drafts.load(draftKey)
            local.value = ChatUi(draft = d.text, images = d.images.map { ChatImage(it.type, it.data) })
        } else {
            // The message is stored in the conversation now; its draft is done.
            chat.send(conversationId, l.draft, l.images)
            local.value = ChatUi()
            drafts.clear(draftKey)
        }
    }

    fun stop() = chat.stop(conversationId)
    fun regenerate() = chat.regenerate(conversationId)
    fun setModel(id: String) = chat.setModel(conversationId, id)

    /** Put the last user message back in the box to edit and resend. */
    fun editLast() {
        val last = messages.value.lastOrNull { it.role == "user" } ?: return
        drafts.flush()
        local.value = ChatUi(draft = last.text, images = last.images, editing = true)
    }

    /** Stop editing: the draft that was there before comes back. */
    fun cancelEdit() {
        val d = drafts.load(draftKey)
        local.value = ChatUi(draft = d.text, images = d.images.map { ChatImage(it.type, it.data) })
    }
}
