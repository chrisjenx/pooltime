package dev.pooltime.core.vm

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pooltime.core.net.ApiError
import dev.pooltime.core.pool.PoolBurn
import dev.pooltime.core.pool.PoolStatus
import dev.pooltime.core.pool.PoolSummary
import dev.pooltime.core.pool.parseRfc3339
import dev.pooltime.core.pool.summarize
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.util.nowMs
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class PoolUi(
    val summary: PoolSummary? = null,
    val loading: Boolean = false,
    /** Why there is nothing to show (or why the shown data is old), in words. */
    val error: String? = null,
    /** Set when the problem is not transient (no admin role, no pool): no retry button. */
    val unavailable: Boolean = false,
    val updatedAt: Long? = null,
)

/**
 * The Pool tab. The pool has no push stream for its status, so it is fetched when the tab is shown,
 * when the app comes back to the foreground on it, and on pull to refresh; never on a timer.
 */
class PoolViewModel(private val connection: ConnectionRepository) : ViewModel() {
    private val _ui = MutableStateFlow(PoolUi())
    val ui: StateFlow<PoolUi> = _ui.asStateFlow()
    private var job: Job? = null

    fun refresh() {
        if (job?.isActive == true) return
        val creds = connection.credentials.value
        if (creds?.isAdmin != true) {
            _ui.value = PoolUi(
                error = "Pool status needs an admin code: on the server, run `pooltime server add-view phone --admin --qr` and join again.",
                unavailable = true,
            )
            return
        }
        val api = connection.api() ?: return
        _ui.update { it.copy(loading = true) }
        job = viewModelScope.launch {
            try {
                val (status, burn) = coroutineScope {
                    val s = async { FleetJson.decodeFromString(PoolStatus.serializer(), api.poolGet("api/v1/status")) }
                    // The forecast is a nicety: the accounts still show if it fails.
                    val b = async {
                        runCatching { FleetJson.decodeFromString(PoolBurn.serializer(), api.poolGet("api/v1/analytics/burn?weeks=8")) }
                            .onFailure { if (it is CancellationException) throw it }.getOrNull()
                    }
                    s.await() to b.await()
                }
                // Times read against the pool's own clock (its `now`), so a phone with a skewed clock
                // still says "resets in 3 h" correctly.
                val serverNow = status.now?.let(::parseRfc3339) ?: nowMs()
                _ui.value = PoolUi(summary = summarize(status, burn, serverNow), updatedAt = nowMs())
            } catch (e: CancellationException) {
                throw e
            } catch (e: ApiError.NoPool) {
                _ui.value = PoolUi(error = e.message, unavailable = true)
            } catch (e: ApiError) {
                _ui.update { it.copy(loading = false, error = e.message) }
            } catch (e: Exception) {
                _ui.update { it.copy(loading = false, error = ApiError.Decode(e).message) }
            }
        }
    }
}
