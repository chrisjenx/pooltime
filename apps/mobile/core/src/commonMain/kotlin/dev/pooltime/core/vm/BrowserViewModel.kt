package dev.pooltime.core.vm

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pooltime.core.proto.PortInfo
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.tunnel.BrowserWebData
import dev.pooltime.core.tunnel.PortState
import dev.pooltime.core.tunnel.TunnelSession
import dev.pooltime.core.tunnel.TunnelSessionFactory
import dev.pooltime.core.tunnel.anyPortAllowed
import dev.pooltime.core.tunnel.browserUrl
import dev.pooltime.core.tunnel.loopbackSupported
import dev.pooltime.core.tunnel.machinePortInfos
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
    /** Ports the machine's sessions list that aren't forwarded here yet (offered to open). */
    val otherPorts: List<PortInfo> = emptyList(),
    /** Bumped to reload the page. */
    val reload: Int = 0,
    /** Stopped after a while in the background; opened again in the foreground. */
    val paused: Boolean = false,
    /** A one-off message (another port that could not be opened). */
    val notice: String? = null,
    /** The browser holds another machine's cookies and storage: clear them before loading. */
    val clearWebData: Boolean = false,
) {
    val title: String get() = "$machine · localhost:$port via pooltime"
}

/**
 * Owns the tunnels of one browser screen: listeners on the phone's loopback for the port opened
 * and any other the user opens from the screen (nothing else), started when the screen opens and
 * stopped when it closes or has been in the background for [backgroundLimit]; opened again, the
 * same ports are forwarded the same way.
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
    /** Whose web data the browser holds; null: never cleared (tests without a web view). */
    private val webData: BrowserWebData? = null,
) : ViewModel() {
    private val _ui = MutableStateFlow(BrowserUi(machine, port, clearWebData = webData?.needsClear(machine) == true))
    val ui: StateFlow<BrowserUi> = _ui.asStateFlow()

    /** The listeners now; null while stopped. */
    var session: TunnelSession? = null
        private set
    private val primary = port

    /**
     * Ports opened from the screen, each with whether it was asked for with `any_port`;
     * forwarded again, the same way, after a restart.
     */
    private val extra = linkedMapOf<Int, Boolean>()

    /** The ports the machine's sessions list, by the snapshot the screen started with. */
    private var listed: List<PortInfo> = emptyList()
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
            listed = machinePortInfos(snap, machine)
            val owned = listed.map { it.port }.toSet()
            val ports = linkedMapOf(primary to (primary !in owned))
            ports.putAll(extra)
            val s = tunnels.create(machine, sessionId, ports)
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
                    otherPorts = listed.filter { p -> p.port !in states },
                    ready = st == PortState.Listening,
                    error = (st as? PortState.Unavailable)?.reason,
                )
            }
        }
    }

    fun reload() = _ui.update { it.copy(reload = it.reload + 1) }

    /** The web view cleared the last machine's data: it is this machine's now. */
    fun webDataCleared() {
        webData?.cleared(_ui.value.machine)
        _ui.update { it.copy(clearWebData = false) }
    }

    /** Show [port] instead: forwarded already, or opened now (with `any_port` when no session owns it). */
    fun openPort(port: Int) {
        if (port !in 1..65535) {
            _ui.update { it.copy(notice = "$port is not a port number") }
            return
        }
        viewModelScope.launch {
            starting?.join()
            val s = session ?: return@launch
            // A port the machine's sessions list needs no `any_port`; any other does, now and
            // after a restart.
            val anyPort = extra[port] ?: (port != primary && listed.none { it.port == port })
            val st = withContext(io) { s.add(port, anyPort) }
            if (st == PortState.Listening && port != primary) extra[port] = anyPort
            _ui.update {
                val states = it.states + (port to st)
                val others = listed.filter { p -> p.port !in states }
                if (st is PortState.Unavailable) {
                    it.copy(states = states, otherPorts = others, notice = st.reason)
                } else {
                    it.copy(states = states, otherPorts = others, port = port, url = browserUrl(port), ready = true, error = null)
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
