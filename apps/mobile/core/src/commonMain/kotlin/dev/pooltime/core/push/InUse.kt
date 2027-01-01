package dev.pooltime.core.push

import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.notify.AppForeground
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.repo.SessionsState
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlin.random.Random

/**
 * Tells the fleet server while the app is open on its screen, and when it was left, so that an
 * assistant's alert waits until its owner doesn't seem to look: a push that comes while the app is
 * open is not shown ([AppForeground]). An app that is killed or offline only stops saying so, which
 * counts as left.
 */
class InUse(
    private val fleet: Flow<SessionsState>,
    private val scope: CoroutineScope,
    private val foreground: StateFlow<Boolean> = AppForeground.visible,
    private val api: () -> FleetApi?,
) {
    /** This run of the app. */
    private val id = "app-" + Random.nextLong().toULong().toString(16)
    private var job: Job? = null

    fun start() {
        if (job != null) return
        job = scope.launch {
            val takes = fleet.map { ServerCapability.APP_PRESENCE in it.snapshot?.serverCapabilities.orEmpty() }
            var said = false
            var beat: Job? = null
            combine(takes, foreground) { t, f -> t && f }.distinctUntilChanged().collect { open ->
                beat?.cancel()
                if (open) {
                    said = true
                    beat = launch {
                        while (true) {
                            say(true)
                            delay(EVERY_MS)
                        }
                    }
                } else if (said) {
                    said = false
                    say(false)
                }
            }
        }
    }

    private suspend fun say(open: Boolean) {
        try {
            api()?.inUse(id, open)
        } catch (e: CancellationException) {
            throw e
        } catch (_: Exception) {
            // The next one tells it.
        }
    }

    companion object {
        /** As often as `pooltime view` does. */
        const val EVERY_MS = 30_000L
    }
}
