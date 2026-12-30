//! SSH connections through the fleet server (`pooltime ssh`): a joined machine or the admin's
//! view asks for one (`POST /fleet/v1/ssh`), connects its half (`/client`), the server queues
//! [`Command::OpenShell`] to the machine, whose agent dials the other half (`/agent`) and runs
//! its SSH server on it; the halves are spliced as port tunnels are
//! ([`super::tunnel`]). Only SSH's own encrypted bytes go through; nothing of them is logged.
//!
//! [`Command::OpenShell`]: crate::fleet::proto::Command::OpenShell

use std::sync::{Arc, Weak};
use std::time::Instant;

use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::Json;

use super::auth::{Principal, Role};
use super::registry::TunnelRefusal;
use super::routes::{authenticate, ApiError};
use super::tunnel::{self, Kind, Limit, Route, PAIR_WITHIN, SSH_PER_ASKER, SSH_PER_MACHINE};
use super::FleetState;
use crate::fleet::proto::{SshHosts, SshRequest, SshSessionInfo, TunnelGrant};
use crate::fleet::ssh::{machine_label, view_label};

/// Who is asking: a joined machine or the admin's view. Plain views (a phone) and this
/// process's own tokens may not open shells.
pub fn asker(p: &Principal) -> Result<Asker, ApiError> {
    let refuse = || {
        ApiError::new(
            StatusCode::FORBIDDEN,
            "shells need a joined machine's token or the admin's view",
        )
    };
    if p.is_internal() {
        return Err(refuse());
    }
    match p.role {
        Role::Machine => Ok(Asker::Machine(p.name.clone())),
        Role::Admin => Ok(Asker::Admin(p.name.clone())),
        Role::View => Err(refuse()),
    }
}

/// [`asker`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asker {
    Machine(String),
    Admin(String),
}

impl Asker {
    /// How grants and the target's log name it (`machine <name>`, `view <name>`): machines and
    /// views may share a name, these never do.
    pub fn label(&self) -> String {
        match self {
            Asker::Machine(m) => machine_label(m),
            Asker::Admin(v) => view_label(v),
        }
    }

    fn machine(&self) -> Option<&str> {
        match self {
            Asker::Machine(m) => Some(m),
            Asker::Admin(_) => None,
        }
    }
}

fn status_of(e: &TunnelRefusal) -> StatusCode {
    match e {
        TunnelRefusal::UnknownMachine(_) => StatusCode::NOT_FOUND,
        TunnelRefusal::ShellNotAllowed(..) => StatusCode::FORBIDDEN,
        _ => StatusCode::CONFLICT,
    }
}

/// `POST /fleet/v1/ssh`: a grant for one SSH connection.
pub async fn create(
    State(state): State<Arc<FleetState>>,
    headers: HeaderMap,
    Json(req): Json<SshRequest>,
) -> Result<Json<TunnelGrant>, ApiError> {
    let a = asker(&authenticate(&state, &headers)?)?;
    if a.machine() == Some(req.machine.as_str()) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "a machine can't open a shell to itself through the fleet server",
        ));
    }
    let now = Instant::now();
    state
        .registry()
        .ssh_allowed(&req.machine, a.machine(), &a.label(), now)
        .map_err(|e| ApiError::new(status_of(&e), e.to_string()))?;
    let id = state
        .tunnels()
        .grant(&a.label(), &req.machine, Kind::Ssh, now)
        .map_err(|l| {
            let what = match l {
                Limit::View => format!("{SSH_PER_ASKER} shells are open from here"),
                Limit::Machine => format!("{SSH_PER_MACHINE} shells are open to {}", req.machine),
            };
            ApiError::new(StatusCode::TOO_MANY_REQUESTS, format!("{what}; try again"))
        })?;
    Ok(Json(TunnelGrant {
        id,
        expires_in: PAIR_WITHIN.as_secs(),
    }))
}

/// `GET /fleet/v1/ssh/{id}/client` (the asker's token, websocket).
pub async fn client(
    State(state): State<Arc<FleetState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let a = asker(&authenticate(&state, &headers)?)?;
    tunnel::upgrade_claimed(state, &a.label(), id, ws, Route::Ssh)
}

/// `GET /fleet/v1/ssh/{id}/agent` (the named machine's token, websocket).
pub async fn agent(
    state: State<Arc<FleetState>>,
    headers: HeaderMap,
    id: Path<String>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    tunnel::agent(state, headers, id, ws).await
}

/// `GET /fleet/v1/ssh/hosts`: the machines a shell can be opened on, with their host keys.
pub async fn hosts(
    State(state): State<Arc<FleetState>>,
    headers: HeaderMap,
) -> Result<Json<SshHosts>, ApiError> {
    let a = asker(&authenticate(&state, &headers)?)?;
    let me = a.machine().map(str::to_owned);
    let registry = state.registry();
    let hosts = registry.ssh_hosts(me.as_deref(), Instant::now());
    let me_location = me.as_deref().and_then(|m| registry.location(m));
    Ok(Json(SshHosts {
        me,
        me_location,
        locations: true,
        hosts,
    }))
}

/// An SSH connection shown in snapshots while this lives.
pub struct Shown {
    state: Weak<FleetState>,
    id: String,
}

impl Shown {
    pub fn new(state: &Arc<FleetState>, id: &str, machine: &str, from: &str) -> Shown {
        state.registry().ssh_opened(
            id,
            SshSessionInfo {
                machine: machine.to_owned(),
                from: from.to_owned(),
                since_ms: crate::util::now_ms(),
            },
        );
        Shown {
            state: Arc::downgrade(state),
            id: id.to_owned(),
        }
    }
}

impl Drop for Shown {
    fn drop(&mut self) {
        if let Some(state) = self.state.upgrade() {
            state.registry().ssh_closed(&self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(role: Role, name: &str) -> Principal {
        Principal {
            role,
            name: name.into(),
        }
    }

    #[test]
    fn only_machines_and_the_admin_ask() {
        assert_eq!(
            asker(&p(Role::Machine, "mini")).ok(),
            Some(Asker::Machine("mini".into()))
        );
        assert_eq!(
            asker(&p(Role::Admin, "laptop")).ok(),
            Some(Asker::Admin("laptop".into()))
        );
        assert!(asker(&p(Role::View, "phone")).is_err());
        assert!(asker(&p(Role::Admin, "plugins:daemon")).is_err());
        assert!(asker(&p(Role::Machine, "x:internal")).is_err());
    }

    #[test]
    fn labels_never_mix_machines_and_views() {
        let m = Asker::Machine("laptop".into()).label();
        let v = Asker::Admin("laptop".into()).label();
        assert_ne!(m, v);
        assert_eq!(m, "machine laptop");
        assert_eq!(v, "view laptop");
    }
}
