package dev.pooltime.core.vm

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.PastedImage
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsRepository
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class SessionDetailUi(
    val session: FleetSession? = null,
    val machine: MachineInfo? = null,
    /** The session left the fleet (removed, or its machine went offline). */
    val gone: Boolean = false,
    val link: Link = Link.Idle,
    val reply: String = "",
    val images: List<PastedImage> = emptyList(),
    val busy: Boolean = false,
)

class SessionDetailViewModel(
    private val sessionId: String,
    private val repo: SessionsRepository,
) : ViewModel() {
    private val local = MutableStateFlow(SessionDetailUi())
    private val _messages = MutableSharedFlow<String>(extraBufferCapacity = 4)
    val messages: SharedFlow<String> = _messages
    private val _closed = MutableSharedFlow<Unit>(extraBufferCapacity = 1)

    /** Emits once the session was removed from here, so the screen can go back. */
    val closed: SharedFlow<Unit> = _closed

    val ui: StateFlow<SessionDetailUi> = combine(repo.state, local) { s, l ->
        val session = s.snapshot?.sessions?.firstOrNull { it.sessionId == sessionId }
        l.copy(
            session = session ?: l.session,
            machine = session?.let { ss -> s.snapshot.machines.firstOrNull { it.name == ss.machine } },
            gone = s.snapshot != null && session == null,
            link = s.link,
        )
    }.stateIn(viewModelScope, SharingStarted.Eagerly, SessionDetailUi())

    fun setReply(text: String) = local.update { it.copy(reply = text) }

    /** Attach an image; its `[Image #n]` tag goes at the end of the reply. */
    fun addImage(ext: String, base64: String) = local.update {
        val id = (it.images.maxOfOrNull { i -> i.id } ?: 0) + 1
        it.copy(images = it.images + PastedImage(id, ext, base64), reply = (it.reply.trimEnd() + " [Image #$id]").trimStart())
    }

    fun removeImage(id: Int) = local.update {
        it.copy(images = it.images.filterNot { i -> i.id == id }, reply = it.reply.replace("[Image #$id]", "").trim())
    }

    private fun act(done: String?, after: (() -> Unit)? = null, block: suspend () -> Unit) {
        if (local.value.busy) return
        local.update { it.copy(busy = true) }
        viewModelScope.launch {
            try {
                block()
                done?.let { _messages.tryEmit(it) }
                after?.invoke()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _messages.tryEmit(e.message ?: "failed")
            } finally {
                local.update { it.copy(busy = false) }
            }
        }
    }

    fun sendReply() {
        val l = local.value
        if (l.reply.isBlank()) return
        act("Reply sent", after = { local.update { it.copy(reply = "", images = emptyList()) } }) {
            repo.reply(sessionId, l.reply.trim(), l.images)
        }
    }

    fun togglePin() {
        val s = ui.value.session ?: return
        act(if (s.pinned) "Unpinned" else "Pinned") { repo.pin(sessionId, !s.pinned) }
    }

    fun rename(name: String) = act("Renamed") { repo.rename(sessionId, name) }
    fun stop() = act("Stopped") { repo.stopSession(sessionId) }
    fun remove() = act("Removed", after = { _closed.tryEmit(Unit) }) { repo.removeSession(sessionId) }
}
