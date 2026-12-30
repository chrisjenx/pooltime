//! Tunnel pairing: a view asks for a tunnel to a machine's port (`POST /fleet/v1/tunnels`),
//! connects its websocket (`/view`), the server queues [`Command::OpenTunnel`] to the machine,
//! and the agent connects the other websocket (`/agent`). The server then splices the two
//! ([`crate::fleet::tunnel::splice`]). Ids are random, single-use and pair within
//! [`PAIR_WITHIN`]. Nothing of what goes through is logged; only open and close, with the
//! machine, port and byte counts.
//!
//! Attach streams (a terminal into a session, `POST /fleet/v1/attach`) pair the same way, with
//! [`Command::OpenAttach`], tighter limits and a shorter ping, and are logged with the view, the
//! machine and byte counts (never the session or any bytes).
//!
//! A joined pairing needs nothing of the server but its two sockets: it holds no [`FleetState`],
//! so a pool generation that handed off can carry it on ([`super::Hosted::linger`]) without
//! keeping the rest of its fleet server alive.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::Json;
use futures_util::SinkExt;
use tokio::sync::{oneshot, watch};

use super::auth::Role;
use super::registry::TunnelRefusal;
use super::routes::{authorize, ApiError};
use super::FleetState;
use crate::fleet::proto::{AttachRequest, Command, CommandResult, TunnelGrant, TunnelRequest};
use crate::fleet::tunnel::splice::{close_reason, splice, End};

/// A grant not connected by its view within this long is void; a view not joined by its agent
/// within this long is closed.
pub const PAIR_WITHIN: Duration = Duration::from_secs(30);
/// Concurrent tunnels (granted or open) one view may have.
pub const PER_VIEW: usize = 32;
/// Concurrent tunnels (granted or open) to one machine.
pub const PER_MACHINE: usize = 64;
/// Both halves are pinged this often (proxies close idle connections).
pub const PING: Duration = Duration::from_secs(20);
/// A half heard nothing from (not even a pong) for this long is closed.
pub const DEAD_AFTER: Duration = Duration::from_secs(60);
/// The largest websocket frame or message either half may send; the splice holds at most one
/// per direction.
pub const FRAME_LIMIT: usize = 1 << 20;
/// Concurrent attach streams (granted or open) one view token may have: every view window on
/// its computer shares it, each with a spare per machine and the sessions it watches. Counted
/// apart from port tunnels, so spares never starve a browser.
pub const ATTACH_PER_VIEW: usize = 64;
/// Concurrent attach streams (granted or open) to one machine.
pub const ATTACH_PER_MACHINE: usize = 32;
/// Attach halves are pinged this often: a terminal should notice a dead link quickly.
pub const ATTACH_PING: Duration = Duration::from_secs(5);
/// An attach half heard nothing from for this long is closed.
pub const ATTACH_DEAD_AFTER: Duration = Duration::from_secs(15);
/// Concurrent SSH connections (granted or open) one asker (a machine or the admin's view) may
/// have.
pub const SSH_PER_ASKER: usize = 16;
/// Concurrent SSH connections (granted or open) to one machine.
pub const SSH_PER_MACHINE: usize = 16;
/// What the view hears when the agent never connects.
pub const NO_ANSWER: &str = "the machine didn't answer";
/// Why a pairing closed when a token behind it was revoked.
pub const REVOKED: &str = "a token behind this connection was revoked";

enum Stage {
    /// Granted; the view hasn't connected.
    Granted,
    /// The view is connected and waits for the agent's half.
    Waiting(Option<oneshot::Sender<WebSocket>>),
    /// Spliced.
    Open,
}

/// What a pairing is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A TCP connection to a port on the machine.
    Port { port: u16, any_port: bool },
    /// A terminal into one of the machine's sessions.
    Attach,
    /// An SSH connection to the machine's agent (`pooltime ssh`).
    Ssh,
}

impl Kind {
    /// What the view hears when the machine refuses this kind of stream without saying why.
    pub fn refused(self) -> &'static str {
        match self {
            Kind::Port { .. } => "the machine refused the tunnel",
            Kind::Attach => "the machine refused to open the session",
            Kind::Ssh => "the machine refused the shell",
        }
    }

    fn same_as(self, other: Kind) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }

    /// (per view, per machine) concurrent grants of this kind.
    fn limits(self) -> (usize, usize) {
        match self {
            Kind::Port { .. } => (PER_VIEW, PER_MACHINE),
            Kind::Attach => (ATTACH_PER_VIEW, ATTACH_PER_MACHINE),
            Kind::Ssh => (SSH_PER_ASKER, SSH_PER_MACHINE),
        }
    }
}

struct Tunnel {
    machine: String,
    kind: Kind,
    view: String,
    /// When it was granted, or when its view connected once it has.
    since: Instant,
    stage: Stage,
    /// Set to true when the asker's or the machine's token is revoked: the pairing closes.
    kill: watch::Sender<bool>,
}

/// Who still holds a live token, for [`Tunnels::close_revoked`].
#[derive(Clone, Debug, Default)]
pub struct LiveNames {
    /// Machines with a live machine token.
    pub machines: std::collections::HashSet<String>,
    /// Views with a live admin token.
    pub admins: std::collections::HashSet<String>,
    /// Every name with a live token of any role.
    pub any: std::collections::HashSet<String>,
}

impl LiveNames {
    /// Whether `t`'s machine and asker both still hold their tokens. An SSH asker is a label
    /// (`machine NAME`, `view NAME`) and needs that very role.
    fn keeps(&self, t: &Tunnel) -> bool {
        if !self.machines.contains(&t.machine) {
            return false;
        }
        match t.kind {
            Kind::Ssh => {
                if let Some(m) = t.view.strip_prefix("machine ") {
                    self.machines.contains(m)
                } else if let Some(v) = t.view.strip_prefix("view ") {
                    self.admins.contains(v)
                } else {
                    false
                }
            }
            _ => self.any.contains(&t.view),
        }
    }
}

/// Why a tunnel id is refused.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// Unknown, used or expired.
    Unknown,
    /// Another view's, or another machine's.
    NotYours,
}

/// A grant's limit is reached.
#[derive(Debug, PartialEq, Eq)]
pub enum Limit {
    View,
    Machine,
}

/// What the view half needs once it is claimed.
#[derive(Debug)]
pub struct Claimed {
    pub machine: String,
    pub view: String,
    pub kind: Kind,
    pub agent: oneshot::Receiver<WebSocket>,
    /// Becomes true when a token behind the pairing is revoked.
    pub killed: watch::Receiver<bool>,
}

/// The in-memory pairing table.
#[derive(Default)]
pub struct Tunnels {
    map: HashMap<String, Tunnel>,
}

/// The pairing table, shared by a server's state and whoever outlives it
/// ([`super::Hosted::linger`]).
#[derive(Clone, Default)]
pub struct Pairings {
    table: Arc<Mutex<Tunnels>>,
    /// A restart of this server keeps what [`Pairings::carried`] counts.
    outlast: Arc<AtomicBool>,
}

impl std::fmt::Debug for Pairings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pairings")
            .field("open", &self.lock().open_count())
            .finish()
    }
}

impl Pairings {
    pub(super) fn lock(&self) -> MutexGuard<'_, Tunnels> {
        self.table.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The SSH connections and port tunnels joined now: what a generation that handed off stays
    /// for. Not attach streams: views open them again by themselves, and keep spare ones open.
    pub fn carried(&self) -> usize {
        self.lock()
            .map
            .values()
            .filter(|t| matches!(t.stage, Stage::Open) && !matches!(t.kind, Kind::Attach))
            .count()
    }

    /// This server is a supervised pool's: its restarts keep what is joined.
    pub fn outlast_restarts(&self) {
        self.outlast.store(true, Ordering::Relaxed);
    }

    /// Whether a restart keeps the joined SSH connections and port tunnels.
    pub fn outlasts_restarts(&self) -> bool {
        self.outlast.load(Ordering::Relaxed)
    }

    /// Close every pairing whose machine or asker lost its token in `auth`, on both sides. How
    /// many.
    pub fn close_revoked(&self, auth: &super::auth::FleetAuth) -> usize {
        let names = |role| auth.active_names(role);
        let (Ok(mut machines), Ok(admins), Ok(views), Ok(former)) = (
            names(Role::Machine),
            names(Role::Admin),
            names(Role::View),
            auth.former_names(),
        ) else {
            tracing::warn!("listing live tokens failed; pairings left open");
            return 0;
        };
        // A pool that handed over doesn't hear of a rename, and keeps its connections open.
        machines.extend(former);
        let mut any = views;
        any.extend(admins.iter().cloned());
        any.extend(machines.iter().cloned());
        let live = LiveNames {
            machines,
            admins,
            any,
        };
        let n = self.lock().close_revoked(&live);
        if n > 0 {
            tracing::info!(closed = n, "closed connections of revoked tokens");
        }
        n
    }
}

/// A random 128-bit id, hex.
fn new_id() -> String {
    hex::encode(rand::random::<[u8; 16]>())
}

impl Tunnels {
    /// Forget grants never connected and pairings that never completed (their task is gone).
    fn purge(&mut self, now: Instant) {
        self.map.retain(|_, t| match t.stage {
            Stage::Granted => now.saturating_duration_since(t.since) < PAIR_WITHIN,
            // The view's task ends these itself; this only catches an upgrade that failed.
            Stage::Waiting(_) => now.saturating_duration_since(t.since) < PAIR_WITHIN * 2,
            Stage::Open => true,
        });
    }

    /// A new single-use id for `view`'s pairing of `kind` with `machine`. Limits count only
    /// grants of the same kind.
    pub fn grant(
        &mut self,
        view: &str,
        machine: &str,
        kind: Kind,
        now: Instant,
    ) -> Result<String, Limit> {
        self.purge(now);
        let (per_view, per_machine) = kind.limits();
        let same = |t: &&Tunnel| t.kind.same_as(kind);
        if self
            .map
            .values()
            .filter(same)
            .filter(|t| t.view == view)
            .count()
            >= per_view
        {
            return Err(Limit::View);
        }
        if self
            .map
            .values()
            .filter(same)
            .filter(|t| t.machine == machine)
            .count()
            >= per_machine
        {
            return Err(Limit::Machine);
        }
        let id = new_id();
        self.map.insert(
            id.clone(),
            Tunnel {
                machine: machine.into(),
                kind,
                view: view.into(),
                since: now,
                stage: Stage::Granted,
                kill: watch::channel(false).0,
            },
        );
        Ok(id)
    }

    /// The view connects `id`: once, by the view it was granted to, within [`PAIR_WITHIN`].
    pub fn claim_view(&mut self, id: &str, view: &str, now: Instant) -> Result<Claimed, Refused> {
        self.purge(now);
        let t = self.map.get_mut(id).ok_or(Refused::Unknown)?;
        if t.view != view {
            return Err(Refused::NotYours);
        }
        if !matches!(t.stage, Stage::Granted) {
            return Err(Refused::Unknown);
        }
        let (tx, rx) = oneshot::channel();
        t.stage = Stage::Waiting(Some(tx));
        t.since = now;
        Ok(Claimed {
            machine: t.machine.clone(),
            view: t.view.clone(),
            kind: t.kind,
            agent: rx,
            killed: t.kill.subscribe(),
        })
    }

    /// The agent of `machine` connects `id`: once, after its view.
    pub fn claim_agent(
        &mut self,
        id: &str,
        machine: &str,
    ) -> Result<oneshot::Sender<WebSocket>, Refused> {
        let t = self.map.get_mut(id).ok_or(Refused::Unknown)?;
        if t.machine != machine {
            return Err(Refused::NotYours);
        }
        match &mut t.stage {
            Stage::Waiting(tx) => {
                let tx = tx.take().ok_or(Refused::Unknown)?;
                t.stage = Stage::Open;
                Ok(tx)
            }
            _ => Err(Refused::Unknown),
        }
    }

    pub fn remove(&mut self, id: &str) {
        self.map.remove(id);
    }

    /// Machine `old` is `new` now: what is open to it and from it stays open.
    pub fn rename_machine(&mut self, old: &str, new: &str) {
        use crate::fleet::ssh::machine_label;
        for t in self.map.values_mut() {
            if t.machine == old {
                t.machine = new.to_owned();
            }
            if matches!(t.kind, Kind::Ssh) && t.view == machine_label(old) {
                t.view = machine_label(new);
            }
        }
    }

    /// Close every pairing (port tunnel, attach stream, SSH connection) whose machine or asker
    /// lost its token: unused grants go, connected ones are told to close. How many.
    pub fn close_revoked(&mut self, live: &LiveNames) -> usize {
        let mut n = 0;
        self.map.retain(|_, t| {
            if live.keeps(t) {
                return true;
            }
            n += 1;
            let _ = t.kill.send(true);
            // Connected ones leave the table when their task ends.
            !matches!(t.stage, Stage::Granted)
        });
        n
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Those whose two halves are joined (spliced).
    pub fn open_count(&self) -> usize {
        self.map
            .values()
            .filter(|t| matches!(t.stage, Stage::Open))
            .count()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Wait for the agent's half: it arrives, or the agent answers the command with an error (its
/// message, else `refused`), or nothing happens within `wait` ([`NO_ANSWER`]).
pub async fn await_agent(
    agent: oneshot::Receiver<WebSocket>,
    result: oneshot::Receiver<CommandResult>,
    wait: Duration,
    refused: &str,
) -> Result<WebSocket, String> {
    let deadline = tokio::time::Instant::now() + wait;
    let mut agent = std::pin::pin!(agent);
    tokio::select! {
        ws = &mut agent => return ws.map_err(|_| NO_ANSWER.to_owned()),
        r = result => match r {
            Ok(r) if !r.ok => {
                return Err(r.error.unwrap_or_else(|| refused.to_owned()))
            }
            // Answered ok (it dialed already, or is about to), or the command was dropped.
            _ => {}
        },
        _ = tokio::time::sleep_until(deadline) => return Err(NO_ANSWER.to_owned()),
    }
    match tokio::time::timeout_at(deadline, agent).await {
        Ok(Ok(ws)) => Ok(ws),
        _ => Err(NO_ANSWER.to_owned()),
    }
}

pub(super) fn refused(r: Refused) -> ApiError {
    match r {
        Refused::Unknown => ApiError::new(
            StatusCode::NOT_FOUND,
            "no such tunnel (unknown, already used or expired)",
        ),
        Refused::NotYours => ApiError::new(StatusCode::FORBIDDEN, "this tunnel is not yours"),
    }
}

/// `POST /fleet/v1/tunnels` (view): a grant for one tunnel.
pub async fn create(
    State(state): State<Arc<FleetState>>,
    headers: HeaderMap,
    Json(req): Json<TunnelRequest>,
) -> Result<Json<TunnelGrant>, ApiError> {
    let p = authorize(&state, &headers, Role::View)?;
    // A tunnel reaches into a machine: only a view someone joined opens one.
    if p.is_internal() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "port tunnels need a joined view's token",
        ));
    }
    let now = Instant::now();
    state
        .registry()
        .tunnel_allowed(&req.machine, req.port, req.any_port, now)
        .map_err(|e| {
            let status = match e {
                TunnelRefusal::UnknownMachine(_) => StatusCode::NOT_FOUND,
                TunnelRefusal::Offline(_)
                | TunnelRefusal::NoTunnels(_)
                | TunnelRefusal::NoAttach(_)
                | TunnelRefusal::NoShell(_)
                | TunnelRefusal::AskerNoShell(_) => StatusCode::CONFLICT,
                TunnelRefusal::NoAnyPort(_)
                | TunnelRefusal::NotOwned(..)
                | TunnelRefusal::ShellNotAllowed(..) => StatusCode::FORBIDDEN,
            };
            ApiError::new(status, e.to_string())
        })?;
    let id = state
        .tunnels()
        .grant(
            &p.name,
            &req.machine,
            Kind::Port {
                port: req.port,
                any_port: req.any_port,
            },
            now,
        )
        .map_err(|l| {
            let what = match l {
                Limit::View => format!("{PER_VIEW} tunnels are open for this view"),
                Limit::Machine => format!("{PER_MACHINE} tunnels are open to {}", req.machine),
            };
            ApiError::new(StatusCode::TOO_MANY_REQUESTS, format!("{what}; try again"))
        })?;
    Ok(Json(TunnelGrant {
        id,
        expires_in: PAIR_WITHIN.as_secs(),
    }))
}

/// Removes the tunnel (and its command, if nobody answered it) however its task ends.
struct Cleanup {
    pairings: Pairings,
    state: Weak<FleetState>,
    id: String,
    command: Option<String>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        self.pairings.lock().remove(&self.id);
        if let (Some(c), Some(state)) = (self.command.take(), self.state.upgrade()) {
            state.registry().cancel(&c);
        }
    }
}

async fn close_with(mut ws: WebSocket, code: u16, reason: &str) {
    let frame = Message::Close(Some(CloseFrame {
        code,
        reason: close_reason(reason).into(),
    }));
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        let _ = ws.send(frame).await;
        let _ = ws.close().await;
    })
    .await;
}

/// `POST /fleet/v1/attach` (view): a grant for one attach stream.
pub async fn attach_create(
    State(state): State<Arc<FleetState>>,
    headers: HeaderMap,
    Json(req): Json<AttachRequest>,
) -> Result<Json<TunnelGrant>, ApiError> {
    let p = authorize(&state, &headers, Role::View)?;
    // An attach drives a session as the agent's user: only a view someone joined opens one.
    if p.is_internal() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "attaching to sessions needs a joined view's token",
        ));
    }
    let now = Instant::now();
    state
        .registry()
        .attach_allowed(&req.machine, now)
        .map_err(|e| {
            let status = match e {
                TunnelRefusal::UnknownMachine(_) => StatusCode::NOT_FOUND,
                _ => StatusCode::CONFLICT,
            };
            ApiError::new(status, e.to_string())
        })?;
    let id = state
        .tunnels()
        .grant(&p.name, &req.machine, Kind::Attach, now)
        .map_err(|l| {
            let what = match l {
                Limit::View => format!("{ATTACH_PER_VIEW} attach streams are open for this view"),
                Limit::Machine => {
                    format!(
                        "{ATTACH_PER_MACHINE} attach streams are open to {}",
                        req.machine
                    )
                }
            };
            ApiError::new(StatusCode::TOO_MANY_REQUESTS, format!("{what}; try again"))
        })?;
    Ok(Json(TunnelGrant {
        id,
        expires_in: PAIR_WITHIN.as_secs(),
    }))
}

/// `GET /fleet/v1/tunnels/{id}/view` (view, websocket).
pub async fn view(
    state: State<Arc<FleetState>>,
    headers: HeaderMap,
    id: Path<String>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    view_for(state, headers, id, ws, Route::Tunnel).await
}

/// `GET /fleet/v1/attach/{id}/view` (view, websocket).
pub async fn attach_view(
    state: State<Arc<FleetState>>,
    headers: HeaderMap,
    id: Path<String>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    view_for(state, headers, id, ws, Route::Attach).await
}

/// Which `/view` route a grant is connected on: a grant of one kind is only for its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Tunnel,
    Attach,
    Ssh,
}

impl Route {
    fn of(kind: Kind) -> Route {
        match kind {
            Kind::Port { .. } => Route::Tunnel,
            Kind::Attach => Route::Attach,
            Kind::Ssh => Route::Ssh,
        }
    }
}

async fn view_for(
    State(state): State<Arc<FleetState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    ws: WebSocketUpgrade,
    route: Route,
) -> Result<Response, ApiError> {
    let p = authorize(&state, &headers, Role::View)?;
    upgrade_claimed(state, &p.name, id, ws, route)
}

/// Claim grant `id` for `asker` (as it was granted to) on `route`, and pair it once upgraded.
pub fn upgrade_claimed(
    state: Arc<FleetState>,
    asker: &str,
    id: String,
    ws: WebSocketUpgrade,
    route: Route,
) -> Result<Response, ApiError> {
    let claimed = state
        .tunnels()
        .claim_view(&id, asker, Instant::now())
        .map_err(refused)?;
    // A grant of one kind is not for another's route; it is spent either way.
    if Route::of(claimed.kind) != route {
        state.tunnels().remove(&id);
        return Err(refused(Refused::Unknown));
    }
    let ws = ws.max_message_size(FRAME_LIMIT).max_frame_size(FRAME_LIMIT);
    Ok(ws.on_upgrade(move |socket| pair(state, id, claimed, socket)))
}

/// The view half is connected: queue the command to the machine, wait for its half, splice
/// the two, and log the open and the close (never what went through).
async fn pair(state: Arc<FleetState>, id: String, claimed: Claimed, socket: WebSocket) {
    let Claimed {
        machine,
        view,
        kind,
        agent,
        mut killed,
    } = claimed;
    // What differs between the kinds: the command, the log label and the splice's timing.
    let (command, label, port, ping, dead) = match kind {
        Kind::Port { port, any_port } => (
            Command::OpenTunnel {
                id: id.clone(),
                port,
                any_port,
            },
            "tunnel",
            Some(port),
            PING,
            DEAD_AFTER,
        ),
        Kind::Attach => (
            Command::OpenAttach { id: id.clone() },
            "attach",
            None,
            ATTACH_PING,
            ATTACH_DEAD_AFTER,
        ),
        Kind::Ssh => (
            Command::OpenShell {
                id: id.clone(),
                from: view.clone(),
            },
            "ssh",
            None,
            PING,
            DEAD_AFTER,
        ),
    };
    let mut cleanup = Cleanup {
        pairings: state.settings.pairings.clone(),
        state: Arc::downgrade(&state),
        id: id.clone(),
        command: None,
    };
    let queued = state.registry().enqueue(&machine, command, Instant::now());
    let result = match queued {
        Ok((cid, rx)) => {
            cleanup.command = Some(cid);
            rx
        }
        Err(e) => {
            close_with(socket, axum::extract::ws::close_code::ERROR, &e.to_string()).await;
            return;
        }
    };
    let waited = tokio::select! {
        a = await_agent(agent, result, PAIR_WITHIN, kind.refused()) => a,
        _ = killed.wait_for(|k| *k) => Err(REVOKED.to_owned()),
    };
    let agent = match waited {
        Ok(a) => a,
        Err(reason) => {
            tracing::info!(%view, %machine, port, reason = %reason, "{label} not opened");
            close_with(socket, axum::extract::ws::close_code::ERROR, &reason).await;
            return;
        }
    };
    tracing::info!(%view, %machine, port, "{label} open");
    let _shown = (kind == Kind::Ssh).then(|| super::ssh::Shown::new(&state, &id, &machine, &view));
    // From here on this server's state isn't needed: see the module docs.
    drop(state);
    // Dropping the splice drops both sockets: a revoked token ends the pairing at once.
    let stats = tokio::select! {
        s = splice(socket, agent, ping, dead) => Some(s),
        _ = killed.wait_for(|k| *k) => None,
    };
    let Some(stats) = stats else {
        tracing::info!(%view, %machine, port, "{label} closed: {REVOKED}");
        drop(cleanup);
        return;
    };
    let end = match stats.end {
        End::AClosed(_) => "view closed",
        End::BClosed(_) => "machine closed",
        End::ADead => "view stopped answering",
        End::BDead => "machine stopped answering",
    };
    tracing::info!(
        %view,
        %machine,
        port,
        up = stats.a_to_b,
        down = stats.b_to_a,
        end,
        "{label} closed"
    );
    drop(cleanup);
}

/// `GET /fleet/v1/attach/{id}/agent` (the named machine's token, websocket).
pub async fn attach_agent(
    state: State<Arc<FleetState>>,
    headers: HeaderMap,
    id: Path<String>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    agent(state, headers, id, ws).await
}

/// `GET /fleet/v1/tunnels/{id}/agent` (the named machine's token, websocket).
pub async fn agent(
    State(state): State<Arc<FleetState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let p = authorize(&state, &headers, Role::Machine)?;
    let tx = state.tunnels().claim_agent(&id, &p.name).map_err(refused)?;
    let ws = ws.max_message_size(FRAME_LIMIT).max_frame_size(FRAME_LIMIT);
    Ok(ws.on_upgrade(move |socket| async move {
        // The view gave up meanwhile: dropping the socket closes it.
        let _ = tx.send(socket);
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORT: Kind = Kind::Port {
        port: 5173,
        any_port: false,
    };

    #[test]
    fn ids_are_random_128_bit_hex() {
        let (a, b) = (new_id(), new_id());
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn only_joined_pairs_count_as_open() {
        let t0 = Instant::now();
        let mut t = Tunnels::default();
        let id = t.grant("phone", "laptop", PORT, t0).unwrap();
        assert_eq!(t.open_count(), 0);
        let _c = t.claim_view(&id, "phone", t0).unwrap();
        assert_eq!((t.len(), t.open_count()), (1, 0));
        let _tx = t.claim_agent(&id, "laptop").unwrap();
        assert_eq!(t.open_count(), 1);
    }

    #[test]
    fn unknown_or_used_id_is_refused() {
        let t0 = Instant::now();
        let mut t = Tunnels::default();
        let id = t.grant("phone", "laptop", PORT, t0).unwrap();
        assert_eq!(
            t.claim_view("nope", "phone", t0).unwrap_err(),
            Refused::Unknown
        );
        // Another view can't use it, and the agent can't come first.
        assert_eq!(
            t.claim_view(&id, "tablet", t0).unwrap_err(),
            Refused::NotYours
        );
        assert_eq!(t.claim_agent(&id, "laptop").unwrap_err(), Refused::Unknown);
        let c = t.claim_view(&id, "phone", t0).unwrap();
        assert_eq!(c.machine, "laptop");
        assert_eq!(c.kind, PORT);
        // Single use.
        assert_eq!(
            t.claim_view(&id, "phone", t0).unwrap_err(),
            Refused::Unknown
        );
        assert_eq!(t.claim_agent(&id, "mini").unwrap_err(), Refused::NotYours);
        t.claim_agent(&id, "laptop").unwrap();
        assert_eq!(t.claim_agent(&id, "laptop").unwrap_err(), Refused::Unknown);
        t.remove(&id);
        assert!(t.is_empty());
    }

    #[test]
    fn a_revoked_token_closes_its_pairings_on_both_sides() {
        let t0 = Instant::now();
        let names = |m: &[&str], a: &[&str], any: &[&str]| LiveNames {
            machines: m.iter().map(|s| s.to_string()).collect(),
            admins: a.iter().map(|s| s.to_string()).collect(),
            any: any.iter().map(|s| s.to_string()).collect(),
        };
        let all = names(
            &["laptop", "mini"],
            &["owner"],
            &["laptop", "mini", "owner", "phone"],
        );
        let mut t = Tunnels::default();
        let ssh = t.grant("machine laptop", "mini", Kind::Ssh, t0).unwrap();
        let c = t.claim_view(&ssh, "machine laptop", t0).unwrap();
        let view = t.grant("view owner", "mini", Kind::Ssh, t0).unwrap();
        let v = t.claim_view(&view, "view owner", t0).unwrap();
        let port = t.grant("phone", "laptop", PORT, t0).unwrap();
        let p = t.claim_view(&port, "phone", t0).unwrap();
        let unused = t.grant("machine mini", "laptop", Kind::Ssh, t0).unwrap();
        assert_eq!(t.close_revoked(&all), 0);
        assert!(!*c.killed.borrow() && !*v.killed.borrow() && !*p.killed.borrow());
        // The asker's machine token goes: its shell, and its unused grant, close.
        let no_laptop = names(&["mini"], &["owner"], &["mini", "owner", "phone"]);
        assert_eq!(t.close_revoked(&no_laptop), 3);
        assert!(*c.killed.borrow(), "the asker side");
        assert!(*p.killed.borrow(), "a tunnel to the revoked machine");
        assert!(!*v.killed.borrow());
        assert!(t.claim_view(&unused, "machine mini", t0).is_err());
        // The target's goes: the admin's shell to it closes too.
        let no_mini = names(&["laptop"], &["owner"], &["laptop", "owner", "phone"]);
        assert_eq!(t.close_revoked(&no_mini), 2);
        assert!(*v.killed.borrow(), "the target side");
        // A view label never passes for a machine, nor a machine's name for the admin.
        let mut t = Tunnels::default();
        let id = t.grant("view mini", "laptop", Kind::Ssh, t0).unwrap();
        let c = t.claim_view(&id, "view mini", t0).unwrap();
        t.close_revoked(&names(&["laptop", "mini"], &[], &["laptop", "mini"]));
        assert!(*c.killed.borrow());
    }

    #[test]
    fn an_unused_grant_expires_after_30s() {
        let t0 = Instant::now();
        let mut t = Tunnels::default();
        let id = t.grant("phone", "laptop", PORT, t0).unwrap();
        let late = t0 + PAIR_WITHIN + Duration::from_secs(1);
        assert_eq!(
            t.claim_view(&id, "phone", late).unwrap_err(),
            Refused::Unknown
        );
        assert!(t.is_empty());
    }

    #[test]
    fn limits_return_429() {
        let t0 = Instant::now();
        let mut t = Tunnels::default();
        for _ in 0..PER_VIEW {
            t.grant("phone", "laptop", PORT, t0).unwrap();
        }
        assert_eq!(
            t.grant("phone", "laptop", PORT, t0).unwrap_err(),
            Limit::View
        );
        for _ in PER_VIEW..PER_MACHINE {
            t.grant("tablet", "laptop", PORT, t0).unwrap();
        }
        assert_eq!(
            t.grant("other", "laptop", PORT, t0).unwrap_err(),
            Limit::Machine
        );
        assert!(t.grant("other", "mini", PORT, t0).is_ok());
        // Expired grants free their places.
        let late = t0 + PAIR_WITHIN;
        assert!(t.grant("phone", "laptop", PORT, late).is_ok());
    }

    #[test]
    fn attach_limits_are_separate_from_port_tunnels() {
        let t0 = Instant::now();
        let mut t = Tunnels::default();
        for _ in 0..PER_VIEW {
            t.grant("phone", "laptop", PORT, t0).unwrap();
        }
        assert_eq!(t.grant("phone", "laptop", PORT, t0), Err(Limit::View));
        // Port tunnels at their limit don't starve attach (spread over machines, each under
        // its own limit).
        for i in 0..ATTACH_PER_VIEW {
            let machine = format!("mini-{}", i % 4);
            t.grant("phone", &machine, Kind::Attach, t0).unwrap();
        }
        assert_eq!(
            t.grant("phone", "mini-9", Kind::Attach, t0),
            Err(Limit::View)
        );
        // Attach streams count per machine among attach streams only: whichever views hold
        // them, laptop takes no more than its own limit.
        let mut t = Tunnels::default();
        for i in 0..ATTACH_PER_MACHINE {
            let view = if i % 2 == 0 { "phone" } else { "tablet" };
            t.grant(view, "laptop", Kind::Attach, t0).unwrap();
        }
        assert_eq!(
            t.grant("other", "laptop", Kind::Attach, t0),
            Err(Limit::Machine)
        );
        assert!(t.grant("other", "mini", Kind::Attach, t0).is_ok());
    }

    /// One view token serves every view window on its computer, each keeping a spare per
    /// machine besides the sessions it has open: four windows over three machines fit.
    #[test]
    fn several_view_windows_on_one_token_fit() {
        let t0 = Instant::now();
        let mut t = Tunnels::default();
        for _window in 0..4 {
            for m in ["mini-1", "mini-2", "mini-3"] {
                // Its spare there, and a session open there.
                t.grant("laptop", m, Kind::Attach, t0).unwrap();
                t.grant("laptop", m, Kind::Attach, t0).unwrap();
            }
        }
    }

    #[test]
    fn claim_reports_kind() {
        let t0 = Instant::now();
        let mut t = Tunnels::default();
        let id = t.grant("phone", "laptop", Kind::Attach, t0).unwrap();
        let c = t.claim_view(&id, "phone", t0).unwrap();
        assert_eq!(c.kind, Kind::Attach);
        assert_eq!((c.machine.as_str(), c.view.as_str()), ("laptop", "phone"));
    }

    #[tokio::test(start_paused = true)]
    async fn unpaired_view_closes_after_30s() {
        let (_agent_tx, agent_rx) = oneshot::channel::<WebSocket>();
        let (_result_tx, result_rx) = oneshot::channel::<CommandResult>();
        let t0 = tokio::time::Instant::now();
        let err = await_agent(agent_rx, result_rx, PAIR_WITHIN, PORT.refused())
            .await
            .unwrap_err();
        assert_eq!(err, NO_ANSWER);
        assert_eq!(t0.elapsed(), PAIR_WITHIN);
        // An ok answer without the agent's half still times out.
        let (_agent_tx, agent_rx) = oneshot::channel::<WebSocket>();
        let (result_tx, result_rx) = oneshot::channel::<CommandResult>();
        result_tx
            .send(CommandResult {
                ok: true,
                ..Default::default()
            })
            .unwrap();
        let t0 = tokio::time::Instant::now();
        assert_eq!(
            await_agent(agent_rx, result_rx, PAIR_WITHIN, PORT.refused())
                .await
                .unwrap_err(),
            NO_ANSWER
        );
        assert_eq!(t0.elapsed(), PAIR_WITHIN);
    }

    #[tokio::test(start_paused = true)]
    async fn an_agent_refusal_reaches_the_view_at_once() {
        let (_agent_tx, agent_rx) = oneshot::channel::<WebSocket>();
        let (result_tx, result_rx) = oneshot::channel::<CommandResult>();
        result_tx
            .send(CommandResult::err("nothing is listening on 5173 on laptop"))
            .unwrap();
        let t0 = tokio::time::Instant::now();
        assert_eq!(
            await_agent(agent_rx, result_rx, PAIR_WITHIN, PORT.refused())
                .await
                .unwrap_err(),
            "nothing is listening on 5173 on laptop"
        );
        assert!(t0.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_refusal_without_a_reason_is_said_for_its_kind() {
        for (kind, said) in [
            (PORT, "the machine refused the tunnel"),
            (Kind::Attach, "the machine refused to open the session"),
        ] {
            let (_agent_tx, agent_rx) = oneshot::channel::<WebSocket>();
            let (result_tx, result_rx) = oneshot::channel::<CommandResult>();
            result_tx
                .send(CommandResult {
                    ok: false,
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(
                await_agent(agent_rx, result_rx, PAIR_WITHIN, kind.refused())
                    .await
                    .unwrap_err(),
                said
            );
        }
    }
}
