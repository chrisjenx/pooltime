package dev.pooltime.core.vm

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pooltime.core.net.ApiError
import dev.pooltime.core.proto.ProjectWeight
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.Weights
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SessionsRepository
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class WeightsUi(
    /** The server lists [ServerCapability.WEIGHTS]; nothing is shown otherwise. */
    val available: Boolean = false,
    val weights: List<ProjectWeight> = emptyList(),
    /** This token may set weights (admin, and the server has a config to write): Apply shows. */
    val canApply: Boolean = false,
    val loaded: Boolean = false,
    val loading: Boolean = false,
    /** The project whose suggestion is being applied. */
    val applying: String? = null,
    val error: String? = null,
)

/** The settings' "Project weights": each project's weight, what it costs, and one-tap suggestions. */
class WeightsViewModel(
    private val connection: ConnectionRepository,
    sessions: SessionsRepository,
) : ViewModel() {
    private val local = MutableStateFlow(WeightsUi())

    val ui: StateFlow<WeightsUi> = combine(sessions.state, local) { s, l ->
        l.copy(available = s.snapshot?.serverCapabilities?.contains(ServerCapability.WEIGHTS) == true)
    }.stateIn(viewModelScope, SharingStarted.Eagerly, WeightsUi())

    /** Fetch the list (when the section shows, and on Try again). Never changes a weight. */
    fun refresh() {
        if (local.value.loading) return
        val api = connection.api() ?: return
        local.update { it.copy(loading = true, error = null) }
        viewModelScope.launch {
            val out = attempt { api.weights() }
            local.update { it.copy(loading = false) }
            out?.let(::show)
        }
    }

    /** Set [row]'s weight to its suggestion: only on a tap, only where the server allows it. */
    fun apply(row: ProjectWeight) {
        val l = local.value
        if (!l.canApply || l.applying != null) return
        val api = connection.api() ?: return
        val cls = row.suggestedClass?.takeIf { it in CLASSES }
        val number = row.suggested
        if (cls == null && number == null) return
        local.update { it.copy(applying = row.project, error = null) }
        viewModelScope.launch {
            val out = attempt { if (cls != null) api.setWeight(row.project, cls) else api.setWeight(row.project, number!!) }
            local.update { it.copy(applying = null) }
            out?.let(::show)
        }
    }

    private fun show(w: Weights) = local.update { it.copy(weights = w.weights, canApply = w.canApply, loaded = true, error = null) }

    private suspend fun <T> attempt(block: suspend () -> T): T? = try {
        block()
    } catch (e: CancellationException) {
        throw e
    } catch (e: ApiError) {
        local.update { it.copy(error = e.message) }
        null
    } catch (e: Exception) {
        local.update { it.copy(error = e.message ?: "something went wrong") }
        null
    }

    private companion object {
        val CLASSES = setOf("heavy", "medium", "light")
    }
}

/** A weight or cost in weight units, one decimal: `3.1`. */
fun weightText(w: Double): String {
    val tenths = kotlin.math.round(w * 10).toLong()
    val sign = if (tenths < 0) "-" else ""
    val a = kotlin.math.abs(tenths)
    return "$sign${a / 10}.${a % 10}"
}

/** How a row reads: `medium (2.0) · costs 3.1 · 9 sessions`. */
fun weightLine(w: ProjectWeight): String = buildList {
    val num = weightText(w.weight)
    add(if (w.weightClass.isBlank() || w.weightClass == num) num else "${w.weightClass} ($num)")
    if (!w.configured) add("default")
    w.observed?.let { add("costs ${weightText(it)}") }
    add(if (w.sessions == 1) "1 session" else "${w.sessions} sessions")
}.joinToString(" · ")

/** The suggestion in words: `heavy (3.0)`; null when there is none. */
fun suggestionText(w: ProjectWeight): String? {
    val s = w.suggested ?: return null
    val num = weightText(s)
    val cls = w.suggestedClass
    return if (cls.isNullOrBlank() || cls == num) num else "$cls ($num)"
}
