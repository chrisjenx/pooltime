package dev.pooltime.core.vm

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.transcript.FileKind
import dev.pooltime.core.transcript.fileKind
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch

sealed interface FileUi {
    data object Loading : FileUi
    data class Failed(val message: String) : FileUi
    class Loaded(val kind: FileKind, val bytes: ByteArray) : FileUi {
        /** Text files are shown up to this many characters. */
        val text: String by lazy { bytes.decodeToString().let { if (it.length > MAX_TEXT) it.take(MAX_TEXT) + "\n…" else it } }
    }

    companion object {
        const val MAX_TEXT = 200_000
    }
}

/** A file a transcript links to, fetched from the session's machine through the fleet server. */
class FileViewerViewModel(
    val machine: String,
    val path: String,
    private val connection: ConnectionRepository,
) : ViewModel() {
    private val _ui = MutableStateFlow<FileUi>(FileUi.Loading)
    val ui: StateFlow<FileUi> = _ui.asStateFlow()

    init {
        load()
    }

    fun load() {
        _ui.value = FileUi.Loading
        viewModelScope.launch {
            _ui.value = try {
                val api = connection.api() ?: error("not joined")
                FileUi.Loaded(fileKind(path), api.file(machine, path))
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                FileUi.Failed(e.message ?: "could not load the file")
            }
        }
    }
}
