package dev.pooltime.core.vm

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pooltime.core.DeepLinks
import dev.pooltime.core.proto.JoinCode
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SessionsRepository
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class OnboardingState(
    val code: String = "",
    /** What the code decodes to, shown before joining. */
    val preview: JoinCode? = null,
    /** Why the text is not a usable code (only once something was entered). */
    val codeError: String? = null,
    val joining: Boolean = false,
    val error: String? = null,
)

class OnboardingViewModel(
    private val connection: ConnectionRepository,
    private val sessions: SessionsRepository,
) : ViewModel() {
    private val _state = MutableStateFlow(OnboardingState())
    val state: StateFlow<OnboardingState> = _state.asStateFlow()

    init {
        viewModelScope.launch {
            DeepLinks.joinCode.collect { code ->
                if (code != null) {
                    setCode(code)
                    DeepLinks.consume()
                }
            }
        }
    }

    fun setCode(text: String) {
        val trimmed = text.trim()
        val decoded = if (trimmed.isEmpty()) null else runCatching { JoinCode.decode(trimmed) }
        _state.update {
            it.copy(
                code = text,
                preview = decoded?.getOrNull(),
                codeError = decoded?.exceptionOrNull()?.message,
                error = null,
            )
        }
    }

    fun join() {
        val s = _state.value
        if (s.preview == null || s.joining) return
        _state.update { it.copy(joining = true, error = null) }
        viewModelScope.launch {
            try {
                connection.join(s.code)
                sessions.reset()
                sessions.start()
                _state.value = OnboardingState()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _state.update { it.copy(joining = false, error = e.message ?: "joining failed") }
            }
        }
    }
}
