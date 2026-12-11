//! Choosing and opening the session source (D4).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;

use super::fleet::FleetSource;
use super::local::{LocalSetup, LocalSource};
use super::Source;
use crate::config::Paths;
use crate::fleet::server::auth::{FleetAuth, JoinCode, Role};
use crate::fleet::view::client::{Client, ViewConfig};
use crate::plugins::config::SourceKind;

/// A fleet server this host may mint itself a view token for: the one in this daemon, or (for
/// `pooltime plugin run`) the one this machine's daemon runs.
#[derive(Clone)]
pub struct FleetServerRef {
    pub auth: FleetAuth,
    pub addr: SocketAddr,
    /// Its certificate (`fleet/tls/cert.pem`).
    pub cert: PathBuf,
}

impl FleetServerRef {
    /// The fleet server of this daemon.
    pub fn hosted(h: &crate::fleet::server::Hosted, fleet_dir: &Path) -> FleetServerRef {
        FleetServerRef {
            auth: h.auth.clone(),
            addr: h.addr,
            cert: fleet_dir.join("tls").join("cert.pem"),
        }
    }

    /// The fleet server `config.toml` enables on this machine, when its files exist.
    pub fn configured(paths: &Paths, cfg: &crate::config::Config) -> Option<FleetServerRef> {
        let dir = paths.fleet_dir();
        let (db, cert) = (dir.join("fleet.db"), dir.join("tls").join("cert.pem"));
        if !cfg.fleet.enabled || !db.is_file() || !cert.is_file() {
            return None;
        }
        Some(FleetServerRef {
            auth: FleetAuth::open(&db).ok()?,
            addr: SocketAddr::new(cfg.fleet.bind, cfg.fleet.port),
            cert,
        })
    }

    /// The URL this machine reaches the server at: loopback unless it binds one other address.
    fn url(&self) -> String {
        let ip = match self.addr.ip() {
            ip if ip.is_unspecified() || ip.is_loopback() => IpAddr::V4(Ipv4Addr::LOCALHOST),
            ip => ip,
        };
        format!("https://{}", SocketAddr::new(ip, self.addr.port()))
    }

    /// Revoke the view token named `name` and mint a new one (held only in memory).
    fn mint(&self, name: &str) -> anyhow::Result<String> {
        self.auth.revoke_roles(name, Some(Role::View))?;
        let code = self.auth.create_join_code(
            Role::View,
            name,
            Duration::from_secs(60),
            &self.url(),
            "",
        )?;
        let (token, _) = self.auth.redeem(&JoinCode::decode(&code)?.code)?;
        Ok(token)
    }

    /// A source on this server under a fresh view token named `name`.
    pub fn open(&self, name: &str, machine: Option<String>) -> anyhow::Result<FleetSource> {
        let token = self
            .mint(name)
            .context("mint the plugin host's view token")?;
        let client = Client::new(&ViewConfig {
            server: self.url(),
            token,
            name: name.to_owned(),
            cert: self.cert.clone(),
        })?;
        Ok(FleetSource::new(client, "fleet-server", machine))
    }
}

/// The source opened, and the kind it is.
pub struct Opened {
    pub source: Arc<dyn Source>,
    pub kind: &'static str,
}

/// Open the source `kind` asks for. `auto`: the fleet server (`server`) when there is one, else
/// the fleet this machine joined as a view, else this machine alone. `token_name` names the
/// view token minted on `server`.
pub fn open(
    kind: SourceKind,
    paths: &Paths,
    server: Option<&FleetServerRef>,
    token_name: &str,
) -> anyhow::Result<Opened> {
    let fleet_dir = paths.fleet_dir();
    let view_cfg = ViewConfig::path(&fleet_dir);
    let machine = crate::fleet::agent::config::AgentConfig::load(&fleet_dir)
        .ok()
        .map(|a| a.machine);
    let pick = match kind {
        SourceKind::Auto if server.is_some() => SourceKind::FleetServer,
        SourceKind::Auto if view_cfg.is_file() => SourceKind::View,
        SourceKind::Auto => SourceKind::Local,
        k => k,
    };
    let source: Arc<dyn Source> = match pick {
        SourceKind::FleetServer => {
            let s = server.context(
                "plugins.source is \"fleet-server\" but no fleet server runs here ([fleet] enabled)",
            )?;
            Arc::new(s.open(token_name, machine)?)
        }
        SourceKind::View => {
            let cfg = ViewConfig::load(&fleet_dir)?;
            Arc::new(FleetSource::new(Client::new(&cfg)?, "view", machine))
        }
        SourceKind::Local | SourceKind::Auto => {
            Arc::new(LocalSource::new(LocalSetup::detect(&fleet_dir)))
        }
    };
    let kind = source.kind();
    Ok(Opened { source, kind })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FleetCfg;
    use crate::fleet::proto::{
        MachineReport, SessionInfo, SessionState, PROTOCOL_VERSION, VERSION_HEADER,
    };
    use crate::fleet::server::Hosted;
    use crate::plugins::source::{NotFound, SourceState};

    /// A fleet server on loopback with machine `mini-1` reporting one blocked session; its agent
    /// predates `peek`.
    async fn fleet() -> (
        tempfile::TempDir,
        FleetServerRef,
        tokio::task::JoinHandle<()>,
    ) {
        let d = tempfile::tempdir().unwrap();
        let fleet_dir = d.path().join("fleet");
        let hosted = Hosted::open(&fleet_dir, &FleetCfg::default()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut server = FleetServerRef::hosted(&hosted, &fleet_dir);
        server.addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let _ = hosted.serve_on(listener).await;
        });
        let code = server
            .auth
            .create_join_code(Role::Machine, "mini-1", Duration::from_secs(60), "", "")
            .unwrap();
        let (token, _) = server
            .auth
            .redeem(&JoinCode::decode(&code).unwrap().code)
            .unwrap();
        let pem = std::fs::read_to_string(&server.cert).unwrap();
        let http = crate::fleet::tls::pinned_client(&pem).unwrap();
        let report = MachineReport {
            protocol: PROTOCOL_VERSION,
            machine: "mini-1".into(),
            capabilities: vec!["stop".into()],
            sessions: vec![SessionInfo {
                session_id: "s1".into(),
                job_id: "j1".into(),
                state: SessionState::Blocked,
                needs: Some("pick one".into()),
                ..SessionInfo::default()
            }],
            ..MachineReport::default()
        };
        let r = http
            .post(format!("{}/fleet/v1/report", server.url()))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(token)
            .json(&report)
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success(), "{}", r.status());
        (d, server, task)
    }

    #[tokio::test]
    async fn the_in_daemon_fleet_server_is_followed_with_a_minted_view_token() {
        let (_d, server, task) = fleet().await;
        let src = server.open("plugins", Some("host".into())).unwrap();
        assert_eq!(src.kind(), "fleet-server");
        assert_eq!(src.machine().as_deref(), Some("host"));
        let mut rx = src.subscribe();
        let snap = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let SourceState::Up(s) = &*rx.borrow_and_update() {
                    break s.clone();
                }
                rx.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        let s = snap.session("s1").unwrap();
        assert_eq!((s.machine.as_str(), s.waiting()), ("mini-1", true));
        // The agent cannot peek: the plugin gets a peek without a transcript, not an error.
        let p = src.peek("s1", None).await.unwrap();
        assert!(!p.transcript);
        assert_eq!(p.machine, "mini-1");
        let e = src.peek("nope", None).await.unwrap_err();
        assert!(e.downcast_ref::<NotFound>().is_some());
        // A second start revokes the first token: exactly one live `plugins` view token.
        let _again = server.open("plugins", None).unwrap();
        let live = server
            .auth
            .list()
            .unwrap()
            .into_iter()
            .filter(|t| t.name == "plugins" && t.revoked_at.is_none())
            .count();
        assert_eq!(live, 1);
        task.abort();
    }

    #[tokio::test]
    async fn auto_falls_back_to_this_machine_without_a_fleet() {
        let d = tempfile::tempdir().unwrap();
        let paths = Paths::under(d.path());
        // Dropped before it first polls, so no real `claude` runs.
        let o = open(SourceKind::Auto, &paths, None, "plugins").unwrap();
        assert_eq!(o.kind, "local");
        drop(o);
        let e = open(SourceKind::FleetServer, &paths, None, "plugins")
            .err()
            .unwrap();
        assert!(format!("{e:#}").contains("no fleet server"), "{e:#}");
        let e = open(SourceKind::View, &paths, None, "plugins")
            .err()
            .unwrap();
        assert!(format!("{e:#}").contains("view join"), "{e:#}");
    }

    #[test]
    fn the_url_is_loopback_unless_bound_elsewhere() {
        let d = tempfile::tempdir().unwrap();
        let auth = FleetAuth::open(&d.path().join("fleet.db")).unwrap();
        let mut s = FleetServerRef {
            auth,
            addr: "0.0.0.0:3470".parse().unwrap(),
            cert: PathBuf::new(),
        };
        assert_eq!(s.url(), "https://127.0.0.1:3470");
        s.addr = "192.0.2.7:3470".parse().unwrap();
        assert_eq!(s.url(), "https://192.0.2.7:3470");
    }
}
