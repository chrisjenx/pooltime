package dev.pooltime.core.vm

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.tunnel.PortState
import dev.pooltime.core.tunnel.TunnelSession
import dev.pooltime.core.tunnel.TunnelSessionFactory
import dev.pooltime.core.tunnel.anyPortAllowed
import dev.pooltime.core.tunnel.browserUrl
import dev.pooltime.core.tunnel.loopbackSupported
import dev.pooltime.core.tunnel.machinePorts
import dev.pooltime.core.tunnel.tunnelsAvailable
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/** The in-app browser over port tunnels: what it shows, and why it can't when it can't. */
data class BrowserUi(
    val machine: String,
    /** The port the page is on (the one opened, or another opened from the screen). */
    val port: Int,
    val url: String = browserUrl(port),
    /** Every port forwarded for this screen, listening or not. */
    val states: Map<Int, PortState> = emptyMap(),
    /** Listening on [port]: the page can load. */
    val ready: Boolean = false,
    /** Why the page can't be shown (the port is taken on the phone, tunnels unavailable). */
    val error: String? = null,
    /** The machine opens ports no session owns: "Open another port…" is offered. */
    val anyPort: Boolean = false,
    /** Bumped to reload the page. */
    val reload: Int = 0,
    /** Stopped after a while in the background; opened again in the foreground. */
    val paused: Boolean = false,
    /** A one-off message (another port that could not be opened). */
    val notice: String? = null,
) {
    val title: String get() = "$machine · localhost:$port via pooltime"
}

/**
 * Owns the tunnels of one browser screen: listeners on the phone's loopback for every port the
 * machine's sessions own (pages call other local ports), started when the screen opens and
 * stopped when it closes or has been in the background for [backgroundLimit].
 */
class BrowserViewModel(
    machine: String,
    private val sessionId: String,
    port: Int,
    private val snapshots: Flow<Snapshot?>,
    private val tunnels: TunnelSessionFactory,
    /** Where the listeners are opened: off the main thread. */
    private val io: CoroutineDispatcher = Dispatchers.Default,
    private val backgroundLimit: Long = BACKGROUND_LIMIT,
    private val supported: Boolean = loopbackSupported,
) : ViewModel() {
    private val _ui = MutableStateFlow(BrowserUi(machine, port))
    val ui: StateFlow<BrowserUi> = _ui.asStateFlow()

    /** The listeners now; null while stopped. */
    var session: TunnelSession? = null
        private set
    private val primary = port

    /** Ports opened from the screen ("Open another port…"), forwarded again after a restart. */
    private val extra = mutableListOf<Int>()
    private var idle: Job? = null
    private var starting: Job? = null

    init {
        start()
    }

    private fun start() {
        starting = viewModelScope.launch {
            val machine = _ui.value.machine
            if (!supported) {
                _ui.update { it.copy(error = "Opening a machine's ports isn't available on this device yet.") }
                return@launch
            }
            val snap = withTimeoutOrNull(SNAPSHOT_WAIT) { snapshots.filterNotNull().first() }
            if (!tunnelsAvailable(snap, machine)) {
                _ui.update { it.copy(error = "Update pooltime on the fleet server and on $machine to open its ports here.") }
                return@launch
            }
            val owned = machinePorts(snap, machine)
            val s = tunnels.create(machine, sessionId, owned + extra, primary)
            session = s
            val states = try {
                withContext(io) { s.start() }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Throwable) {
                s.stop()
                mapOf(primary to PortState.Unavailable(e.message ?: "could not listen on port $primary"))
            }
            val shown = _ui.value.port
            val st = states[shown]
            _ui.update {
                it.copy(
                    states = states,
                    anyPort = anyPortAllowed(snap, machine),
                    ready = st == PortState.Listening,
                    error = (st as? PortState.Unavailable)?.reason,
                )
            }
        }
    }

    fun reload() = _ui.update { it.copy(reload = it.reload + 1) }

    /** Show [port] instead: forwarded already, or opened now (with `any_port` when no session owns it). */
    fun openPort(port: Int) {
        if (port !in 1..65535) {
            _ui.update { it.copy(notice = "$port is not a port number") }
            return
        }
        viewModelScope.launch {
            starting?.join()
            val s = session ?: return@launch
            val st = withContext(io) { s.add(port) }
            if (st == PortState.Listening && port !in extra) extra += port
            _ui.update {
                if (st is PortState.Unavailable) {
                    it.copy(states = it.states + (port to st), notice = st.reason)
                } else {
                    it.copy(states = it.states + (port to st), port = port, url = browserUrl(port), ready = true, error = null)
                }
            }
        }
    }

    fun noticeShown() = _ui.update { it.copy(notice = null) }

    /** The screen went to the background: stop the tunnels if it stays there. */
    fun background() {
        idle?.cancel()
        idle = viewModelScope.launch {
            delay(backgroundLimit)
            stopTunnels()
            _ui.update { it.copy(paused = true, ready = false) }
        }
    }

    /** The screen is shown again: open the tunnels again if they were stopped, and reload. */
    fun foreground() {
        idle?.cancel()
        idle = null
        if (!_ui.value.paused) return
        _ui.update { it.copy(paused = false, reload = it.reload + 1) }
        start()
    }

    private fun stopTunnels() {
        starting?.cancel()
        session?.stop()
        session = null
    }

    override fun onCleared() {
        stopTunnels()
    }

    companion object {
        /** Tunnels close after this long in the background. */
        const val BACKGROUND_LIMIT = 10 * 60_000L
        const val SNAPSHOT_WAIT = 10_000L
    }
}
