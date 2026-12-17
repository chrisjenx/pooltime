//! Tunnel pairing: a view asks for a tunnel to a machine's port (`POST /fleet/v1/tunnels`),
//! connects its websocket (`/view`), the server queues [`Command::OpenTunnel`] to the machine,
//! and the agent connects the other websocket (`/agent`). The server then splices the two
//! ([`crate::fleet::tunnel::splice`]). Ids are random, single-use and pair within
//! [`PAIR_WITHIN`]. Nothing of what goes through is logged; only open and close, with the
//! machine, port and byte counts.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::Json;
use futures_util::SinkExt;
use tokio::sync::oneshot;

use super::auth::Role;
use super::registry::TunnelRefusal;
use super::routes::{authorize, ApiError};
use super::FleetState;
use crate::fleet::proto::{Command, CommandResult, TunnelGrant, TunnelRequest};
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
/// What the view hears when the agent never connects.
pub const NO_ANSWER: &str = "the machine didn't answer";

enum Stage {
    /// Granted; the view hasn't connected.
    Granted,
    /// The view is connected and waits for the agent's half.
    Waiting(Option<oneshot::Sender<WebSocket>>),
    /// Spliced.
    Open,
}

struct Tunnel {
    machine: String,
    port: u16,
    any_port: bool,
    view: String,
    /// When it was granted, or when its view connected once it has.
    since: Instant,
    stage: Stage,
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
    pub port: u16,
    pub any_port: bool,
    pub agent: oneshot::Receiver<WebSocket>,
}

/// The in-memory pairing table.
#[derive(Default)]
pub struct Tunnels {
    map: HashMap<String, Tunnel>,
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

    /// A new single-use id for `view`'s tunnel to `port` on `machine`.
    pub fn grant(
        &mut self,
        view: &str,
        machine: &str,
        port: u16,
        any_port: bool,
        now: Instant,
    ) -> Result<String, Limit> {
        self.purge(now);
        if self.map.values().filter(|t| t.view == view).count() >= PER_VIEW {
            return Err(Limit::View);
        }
        if self.map.values().filter(|t| t.machine == machine).count() >= PER_MACHINE {
            return Err(Limit::Machine);
        }
        let id = new_id();
        self.map.insert(
            id.clone(),
            Tunnel {
                machine: machine.into(),
                port,
                any_port,
                view: view.into(),
                since: now,
                stage: Stage::Granted,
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
            port: t.port,
            any_port: t.any_port,
            agent: rx,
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

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Wait for the agent's half: it arrives, or the agent answers the command with an error (its
/// message), or nothing happens within `wait`.
pub async fn await_agent(
    agent: oneshot::Receiver<WebSocket>,
    result: oneshot::Receiver<CommandResult>,
    wait: Duration,
) -> Result<WebSocket, String> {
    let deadline = tokio::time::Instant::now() + wait;
    let mut agent = std::pin::pin!(agent);
    tokio::select! {
        ws = &mut agent => return ws.map_err(|_| NO_ANSWER.to_owned()),
        r = result => match r {
            Ok(r) if !r.ok => {
                return Err(r.error.unwrap_or_else(|| "the machine refused the tunnel".into()))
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

fn refused(r: Refused) -> ApiError {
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
                TunnelRefusal::Offline(_) | TunnelRefusal::NoTunnels(_) => StatusCode::CONFLICT,
                TunnelRefusal::NoAnyPort(_) | TunnelRefusal::NotOwned(..) => StatusCode::FORBIDDEN,
            };
            ApiError::new(status, e.to_string())
        })?;
    let id = state
        .tunnels()
        .grant(&p.name, &req.machine, req.port, req.any_port, now)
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
    state: Arc<FleetState>,
    id: String,
    command: Option<String>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        self.state.tunnels().remove(&self.id);
        if let Some(c) = self.command.take() {
            self.state.registry().cancel(&c);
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

/// `GET /fleet/v1/tunnels/{id}/view` (view, websocket).
pub async fn view(
    State(state): State<Arc<FleetState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let p = authorize(&state, &headers, Role::View)?;
    let claimed = state
        .tunnels()
        .claim_view(&id, &p.name, Instant::now())
        .map_err(refused)?;
    let ws = ws.max_message_size(FRAME_LIMIT).max_frame_size(FRAME_LIMIT);
    Ok(ws.on_upgrade(move |socket| view_side(state, id, claimed, socket)))
}

async fn view_side(state: Arc<FleetState>, id: String, claimed: Claimed, socket: WebSocket) {
    let Claimed {
        machine,
        port,
        any_port,
        agent,
    } = claimed;
    let mut cleanup = Cleanup {
        state: state.clone(),
        id: id.clone(),
        command: None,
    };
    let command = Command::OpenTunnel {
        id: id.clone(),
        port,
        any_port,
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
    let agent = match await_agent(agent, result, PAIR_WITHIN).await {
        Ok(a) => a,
        Err(reason) => {
            tracing::info!(%machine, port, reason = %reason, "tunnel not opened");
            close_with(socket, axum::extract::ws::close_code::ERROR, &reason).await;
            return;
        }
    };
    tracing::info!(%machine, port, "tunnel open");
    let stats = splice(socket, agent, PING, DEAD_AFTER).await;
    let end = match stats.end {
        End::AClosed(_) => "view closed",
        End::BClosed(_) => "machine closed",
        End::ADead => "view stopped answering",
        End::BDead => "machine stopped answering",
    };
    tracing::info!(
        %machine,
        port,
        up = stats.a_to_b,
        down = stats.b_to_a,
        end,
        "tunnel closed"
    );
    drop(cleanup);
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

    #[test]
    fn ids_are_random_128_bit_hex() {
        let (a, b) = (new_id(), new_id());
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn unknown_or_used_id_is_refused() {
        let t0 = Instant::now();
        let mut t = Tunnels::default();
        let id = t.grant("phone", "laptop", 5173, false, t0).unwrap();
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
        assert_eq!(
            (c.machine.as_str(), c.port, c.any_port),
            ("laptop", 5173, false)
        );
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
    fn an_unused_grant_expires_after_30s() {
        let t0 = Instant::now();
        let mut t = Tunnels::default();
        let id = t.grant("phone", "laptop", 5173, false, t0).unwrap();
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
            t.grant("phone", "laptop", 5173, false, t0).unwrap();
        }
        assert_eq!(
            t.grant("phone", "laptop", 5173, false, t0).unwrap_err(),
            Limit::View
        );
        for _ in PER_VIEW..PER_MACHINE {
            t.grant("tablet", "laptop", 5173, false, t0).unwrap();
        }
        assert_eq!(
            t.grant("other", "laptop", 5173, false, t0).unwrap_err(),
            Limit::Machine
        );
        assert!(t.grant("other", "mini", 5173, false, t0).is_ok());
        // Expired grants free their places.
        let late = t0 + PAIR_WITHIN;
        assert!(t.grant("phone", "laptop", 5173, false, late).is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn unpaired_view_closes_after_30s() {
        let (_agent_tx, agent_rx) = oneshot::channel::<WebSocket>();
        let (_result_tx, result_rx) = oneshot::channel::<CommandResult>();
        let t0 = tokio::time::Instant::now();
        let err = await_agent(agent_rx, result_rx, PAIR_WITHIN)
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
            await_agent(agent_rx, result_rx, PAIR_WITHIN)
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
            await_agent(agent_rx, result_rx, PAIR_WITHIN)
                .await
                .unwrap_err(),
            "nothing is listening on 5173 on laptop"
        );
        assert!(t0.elapsed() < Duration::from_secs(1));
    }
}
