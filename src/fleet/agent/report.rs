//! Building and diffing machine reports.

use std::time::{Duration, Instant};

use super::config::AgentConfig;
use crate::fleet::proto::{
    capability, Load, MachineReport, Repo, Resources, SessionInfo, PROTOCOL_VERSION,
};

/// Resend an unchanged report at least this often so the server sees a heartbeat.
pub const HEARTBEAT: Duration = Duration::from_secs(10);

pub struct Identity {
    pub host: String,
    pub user: String,
}

pub fn build(
    cfg: &AgentConfig,
    id: &Identity,
    cc_version: Option<String>,
    load: Load,
    sessions: Vec<SessionInfo>,
    resources: Resources,
) -> MachineReport {
    let capacity = cfg.capacity_for(load_cores(), resources.mem_total_bytes);
    MachineReport {
        protocol: PROTOCOL_VERSION,
        machine: cfg.machine.clone(),
        host: id.host.clone(),
        user: id.user.clone(),
        cc_version: cc_version.clone(),
        ssh: cfg.ssh.clone(),
        claude_cmd: Some(cfg.attach_cmd()),
        capabilities: capabilities(cfg, cc_version.as_deref()),
        repos: cfg
            .all_repos()
            .iter()
            .filter(|(_, path)| std::path::Path::new(path).is_dir())
            .map(|(name, path)| Repo {
                name: name.clone(),
                path: path.clone(),
                project: crate::fleet::claude::prs::origin_cached(path),
            })
            .collect(),
        load,
        sessions,
        resources,
        pooltime_version: Some(env!("CARGO_PKG_VERSION").to_owned()),
        // Older servers read `max_sessions` as the capacity.
        max_sessions: Some(capacity),
        profiles: Vec::new(),
        role: Some(cfg.role),
        location: cfg.location,
        capacity: Some(capacity),
        update: None,
        moves: Vec::new(),
        peers: Vec::new(),
        peers_rev: None,
        local_views: Vec::new(),
    }
}

/// This machine's cores (the load is sampled only when a report is sent, so its `cores` may
/// still be zero when the report is built).
fn load_cores() -> u32 {
    std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(0)
}

/// The command kinds this agent runs; tunnels, uploads, attach and serving fetches as its
/// `[tunnel]`, `[uploads]`, `[attach]` and `[actions]` allow (receiving a fetch always), and
/// moves only on a Claude Code version they are tested with (the rewind range, or any with
/// `[rewind] any_claude_version`; turning rewind off does not turn moves off).
fn capabilities(cfg: &AgentConfig, cc_version: Option<&str>) -> Vec<String> {
    let mut caps: Vec<String> = [
        capability::DISPATCH,
        capability::STOP,
        capability::REMOVE,
        capability::PIN,
        capability::RENAME,
        capability::ORDER,
        capability::REPLY,
        capability::FILES,
        capability::IMAGES,
        capability::PEEK,
        capability::MODEL,
        capability::TRANSCRIPT,
        capability::LIST_FILES,
        capability::REWIND,
        capability::PROFILES,
        capability::JUDGE,
        capability::CLONE,
        capability::HOME_FOLDER,
        capability::SESSION_MODEL,
    ]
    .map(String::from)
    .to_vec();
    if cfg.tunnel.enabled {
        caps.push(capability::TUNNEL.into());
        if cfg.tunnel.any_port {
            caps.push(capability::TUNNEL_ANY_PORT.into());
        }
    }
    if cfg.uploads.enabled {
        caps.push(capability::UPLOADS.into());
    }
    if cfg.attach.enabled {
        caps.push(capability::ATTACH.into());
    }
    if cfg.actions.fetch {
        caps.push(capability::ACTIONS_FETCH.into());
        if cfg.actions.fetch_approvals {
            caps.push(capability::ACTIONS_FETCH_APPROVAL.into());
        }
    }
    caps.push(capability::ACTIONS_RECEIVE.into());
    caps.push(capability::ACTIONS_SEND.into());
    if cfg.actions.show_apps {
        caps.push(capability::ACTIONS_SHOW_APP.into());
    }
    let move_gate = crate::fleet::claude::rewind::Gate {
        enabled: true,
        ..cfg.rewind.gate()
    };
    if crate::fleet::claude::rewind::supported(cc_version, &move_gate).is_ok() {
        caps.push(capability::MOVE.into());
    }
    caps
}

/// The moves part of a report: every move held here, and the `move` capability kept while one
/// is unfinished (`unfinished`), whatever the Claude Code version: an update of Claude Code
/// mid-move must not cut the move's later commands off. The server still checks both machines'
/// versions before it starts a new move.
pub fn add_moves(
    report: &mut MachineReport,
    moves: Vec<crate::fleet::proto::MoveProgress>,
    unfinished: bool,
) {
    report.moves = moves;
    if unfinished && !report.capabilities.iter().any(|c| c == capability::MOVE) {
        report.capabilities.push(capability::MOVE.into());
    }
}

/// The profiles part of a report: each profile (the default first), and the machine-level
/// attach command older views use, which is the default profile's.
pub fn add_profiles(
    report: &mut MachineReport,
    set: &super::profiles::ProfileSet,
    infos: Vec<crate::fleet::proto::ProfileInfo>,
) {
    report.claude_cmd = Some(set.default().attach_cmd.clone());
    report.profiles = infos;
}

/// What the peer manager adds to a report when at least one profile passed the version gate.
#[derive(Clone, Debug, Default)]
pub struct Peers {
    /// [`super::peers::PeerManager::export`].
    pub entries: Vec<crate::fleet::proto::PeerEntry>,
    /// [`super::peers::PeerManager::applied_rev`].
    pub rev: Option<String>,
}

/// The peers part of a report: the exported sessions, the applied snapshot's rev and the peer
/// capabilities; nothing when `peers` is None (off here, or no profile passes the gate).
pub fn add_peers(
    report: &mut MachineReport,
    cfg: &super::config::PeersConfig,
    peers: Option<Peers>,
) {
    let Some(p) = peers else {
        report.peers = Vec::new();
        report.peers_rev = None;
        return;
    };
    report.capabilities.push(capability::PEERS.into());
    if cfg.inbound {
        report.capabilities.push(capability::PEERS_INBOUND.into());
    }
    if cfg.accept_starts {
        report.capabilities.push(capability::PEERS_STARTS.into());
    }
    report.peers = p.entries;
    report.peers_rev = p.rev;
}

/// The names of the views joined in `fleet_dir` (its `view.toml`, when there is one), for
/// [`MachineReport::local_views`]. Only the name is read; nothing is logged.
pub fn local_views(fleet_dir: &std::path::Path) -> Vec<String> {
    #[derive(serde::Deserialize)]
    struct Named {
        name: String,
    }
    std::fs::read_to_string(fleet_dir.join("view.toml"))
        .ok()
        .and_then(|t| toml::from_str::<Named>(&t).ok())
        .map(|n| n.name)
        .filter(|n| !n.trim().is_empty())
        .into_iter()
        .collect()
}

/// Whether `a` and `b` differ only in the parts of a report that do not on their own make it
/// due: the load, and resources except the cleanup log and which worktrees exist.
fn same_ignoring_jitter(a: &MachineReport, b: &MachineReport) -> bool {
    // Destructured so a new field has to be placed on one side or the other.
    let MachineReport {
        protocol,
        machine,
        host,
        user,
        cc_version,
        ssh,
        claude_cmd,
        capabilities,
        repos,
        load: _,
        sessions,
        resources,
        pooltime_version,
        max_sessions,
        profiles,
        role,
        location,
        capacity,
        update,
        moves,
        peers,
        peers_rev,
        local_views,
    } = a;
    *protocol == b.protocol
        && *machine == b.machine
        && *host == b.host
        && *user == b.user
        && *cc_version == b.cc_version
        && *ssh == b.ssh
        && *claude_cmd == b.claude_cmd
        && *capabilities == b.capabilities
        && *repos == b.repos
        && *sessions == b.sessions
        && *pooltime_version == b.pooltime_version
        && *max_sessions == b.max_sessions
        && *profiles == b.profiles
        && *role == b.role
        && *location == b.location
        && *capacity == b.capacity
        && *update == b.update
        && *moves == b.moves
        && *peers == b.peers
        && *peers_rev == b.peers_rev
        && *local_views == b.local_views
        && same_worktrees_and_cleanups(resources, &b.resources)
}

fn same_worktrees_and_cleanups(a: &Resources, b: &Resources) -> bool {
    a.cleaned == b.cleaned
        && a.worktrees.len() == b.worktrees.len()
        && a.worktrees
            .iter()
            .zip(&b.worktrees)
            .all(|(x, y)| x.repo == y.repo && x.path == y.path && x.branch == y.branch)
}

/// What the server last heard.
pub struct Sent {
    report: MachineReport,
    at: Instant,
}

impl Sent {
    pub fn new(report: MachineReport, at: Instant) -> Sent {
        Sent { report, at }
    }
}

/// A report is due when anything but the load and resource readings changed, or the heartbeat
/// interval has passed.
pub fn due(last: Option<&Sent>, report: &MachineReport, now: Instant) -> bool {
    let Some(last) = last else { return true };
    if now.duration_since(last.at) >= HEARTBEAT {
        return true;
    }
    !same_ignoring_jitter(report, &last.report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{SessionState, WorktreeInfo};

    fn cfg() -> AgentConfig {
        let mut c = AgentConfig::new("s".into(), "t".into(), "mini".into(), "/c".into());
        c.claude = vec!["env".into(), "X=1".into(), "claude".into()];
        c
    }

    #[test]
    fn disabled_tunnel_config_advertises_nothing() {
        let has = |c: &AgentConfig, cap: &str| {
            build(
                c,
                &id(),
                None,
                Load::default(),
                vec![],
                Resources::default(),
            )
            .capabilities
            .iter()
            .any(|x| x == cap)
        };
        let mut c = cfg();
        assert!(has(&c, "tunnel") && !has(&c, "tunnel_any_port"));
        c.tunnel.any_port = true;
        assert!(has(&c, "tunnel") && has(&c, "tunnel_any_port"));
        c.tunnel.enabled = false;
        assert!(!has(&c, "tunnel") && !has(&c, "tunnel_any_port"));
        assert!(has(&c, "attach"));
        c.attach.enabled = false;
        assert!(!has(&c, "attach"));
    }

    #[test]
    fn move_is_advertised_only_on_a_tested_claude_code() {
        let has_move = |c: &AgentConfig, v: Option<&str>| {
            build(
                c,
                &id(),
                v.map(String::from),
                Load::default(),
                vec![],
                Resources::default(),
            )
            .capabilities
            .iter()
            .any(|x| x == "move")
        };
        let (a, b, c) = crate::fleet::claude::rewind::TESTED_FROM;
        let tested = format!("{a}.{b}.{c}");
        let mut cfg = cfg();
        assert!(has_move(&cfg, Some(&tested)));
        assert!(!has_move(&cfg, Some("2.0.1")));
        assert!(!has_move(&cfg, Some("99.0.0")));
        assert!(!has_move(&cfg, None));
        cfg.rewind.any_claude_version = true;
        assert!(has_move(&cfg, None));
        // Turning rewind off leaves moves on.
        cfg.rewind.enabled = false;
        assert!(has_move(&cfg, None));
        cfg.rewind.any_claude_version = false;
        assert!(has_move(&cfg, Some(&tested)));
        assert!(!has_move(&cfg, Some("99.0.0")));
    }

    #[test]
    fn move_capability_stays_while_a_move_is_unfinished() {
        let caps = |unfinished: bool, v: &str| {
            let mut r = build(
                &cfg(),
                &id(),
                Some(v.into()),
                Load::default(),
                vec![],
                Resources::default(),
            );
            add_moves(&mut r, Vec::new(), unfinished);
            r.capabilities.iter().filter(|c| *c == "move").count()
        };
        let (a, b, c) = crate::fleet::claude::rewind::TESTED_FROM;
        let tested = format!("{a}.{b}.{c}");
        // Claude Code updated past the tested range mid-move: still listed, once.
        assert_eq!(caps(true, "99.0.0"), 1);
        assert_eq!(caps(true, &tested), 1);
        // No move under way: the version decides.
        assert_eq!(caps(false, "99.0.0"), 0);
        assert_eq!(caps(false, &tested), 1);
    }

    fn id() -> Identity {
        Identity {
            host: "h".into(),
            user: "u".into(),
        }
    }

    #[test]
    fn report_carries_identity_capabilities_and_joined_command() {
        let r = build(
            &cfg(),
            &id(),
            Some("2.1.0".into()),
            Load::default(),
            vec![],
            Resources::default(),
        );
        assert_eq!(r.machine, "mini");
        // The agent's environment may add its config dir and resolve `env` to a full path.
        assert!(r
            .claude_cmd
            .as_deref()
            .is_some_and(|c| c.ends_with("env X=1 claude")));
        let mut want = vec![
            "dispatch",
            "stop",
            "remove",
            "pin",
            "rename",
            "order",
            "reply",
            "files",
            "images",
            "peek",
            "model",
            "transcript",
            "list_files",
            "rewind",
            "profiles",
            "judge",
            "clone",
            "home_folder",
            "session_model",
            "tunnel",
            "uploads",
            "attach",
            "actions.fetch",
            "actions.fetch_approval",
            "actions.receive",
            "actions.send",
        ];
        // `[actions] show_apps` is on by default on macOS only.
        if cfg!(target_os = "macos") {
            want.push("actions.show_app");
        }
        assert_eq!(r.capabilities, want);
        assert_eq!(r.protocol, PROTOCOL_VERSION);
    }

    #[test]
    fn local_views_are_the_view_toml_name_only() {
        let d = tempfile::tempdir().unwrap();
        assert!(local_views(d.path()).is_empty());
        std::fs::write(
            d.path().join("view.toml"),
            "server = \"https://fleet.example\"\ntoken = \"t\"\nname = \"laptop-view\"\ncert = \"c\"\n",
        )
        .unwrap();
        assert_eq!(local_views(d.path()), ["laptop-view"]);
    }

    #[test]
    fn capabilities_advertise_actions() {
        let caps = |c: &AgentConfig| {
            build(
                c,
                &id(),
                None,
                Load::default(),
                vec![],
                Resources::default(),
            )
            .capabilities
        };
        let mut c = cfg();
        let on = caps(&c);
        assert!(on.iter().any(|x| x == "actions.fetch"), "{on:?}");
        assert!(on.iter().any(|x| x == "actions.receive"), "{on:?}");
        assert!(on.iter().any(|x| x == "actions.send"), "{on:?}");
        assert!(on.iter().any(|x| x == "actions.fetch_approval"), "{on:?}");
        c.actions.fetch_approvals = false;
        let no_asks = caps(&c);
        assert!(no_asks.iter().any(|x| x == "actions.fetch"), "{no_asks:?}");
        assert!(!no_asks.iter().any(|x| x == "actions.fetch_approval"));
        c.actions.fetch_approvals = true;
        c.actions.show_apps = true;
        assert!(caps(&c).iter().any(|x| x == "actions.show_app"));
        c.actions.fetch = false;
        c.actions.show_apps = false;
        let off = caps(&c);
        assert!(!off.iter().any(|x| x == "actions.fetch"), "{off:?}");
        assert!(
            !off.iter().any(|x| x == "actions.fetch_approval"),
            "{off:?}"
        );
        assert!(!off.iter().any(|x| x == "actions.show_app"), "{off:?}");
        assert!(off.iter().any(|x| x == "actions.receive"), "{off:?}");
        assert!(off.iter().any(|x| x == "actions.send"), "{off:?}");
    }

    #[test]
    fn uploads_turned_off_are_not_advertised() {
        let mut c = cfg();
        c.uploads.enabled = false;
        let r = build(
            &c,
            &id(),
            None,
            Load::default(),
            vec![],
            Resources::default(),
        );
        assert!(!r.capabilities.iter().any(|x| x == "uploads"));
        assert!(r.capabilities.iter().any(|x| x == "dispatch"));
    }

    #[test]
    fn only_existing_repo_paths_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = cfg();
        c.repos
            .insert("here".into(), dir.path().to_string_lossy().into());
        c.repos.insert("gone".into(), "/nonexistent/zz".into());
        let r = build(
            &c,
            &id(),
            None,
            Load::default(),
            vec![],
            Resources::default(),
        );
        assert_eq!(r.repos.len(), 1);
        assert_eq!(r.repos[0].name, "here");
    }

    #[test]
    fn load_jitter_does_not_trigger_a_send_but_sessions_and_time_do() {
        let t0 = Instant::now();
        let base = build(
            &cfg(),
            &id(),
            None,
            Load::default(),
            vec![],
            Resources::default(),
        );
        let sent = Sent::new(base.clone(), t0);
        assert!(due(None, &base, t0));

        let mut jitter = base.clone();
        jitter.load.load1 = Some(3.0);
        assert!(!due(Some(&sent), &jitter, t0 + Duration::from_secs(2)));

        let mut changed = base.clone();
        changed.sessions.push(SessionInfo {
            session_id: "s".into(),
            state: SessionState::Working,
            ..Default::default()
        });
        assert!(due(Some(&sent), &changed, t0 + Duration::from_secs(2)));
        assert!(due(Some(&sent), &base, t0 + HEARTBEAT));
    }

    #[test]
    fn resource_readings_wait_for_the_heartbeat_but_cleanups_and_new_worktrees_do_not() {
        use crate::fleet::proto::Cleanup;
        let t0 = Instant::now();
        let soon = t0 + Duration::from_secs(2);
        let mut base = build(
            &cfg(),
            &id(),
            None,
            Load::default(),
            vec![],
            Resources::default(),
        );
        base.resources.worktrees.push(WorktreeInfo {
            repo: "app".into(),
            path: "/r/a".into(),
            idle_secs: Some(10),
            ..Default::default()
        });
        let sent = Sent::new(base.clone(), t0);

        let mut jitter = base.clone();
        jitter.resources.disk_free_bytes = Some(1 << 30);
        jitter.resources.reclaimable_bytes = Some(5);
        jitter.resources.worktrees[0].idle_secs = Some(12);
        jitter.resources.worktrees[0].bytes = Some(4096);
        jitter.resources.worktrees[0].removable = true;
        jitter.resources.mem_total_bytes = Some(8 << 30);
        jitter.resources.share = Some(Default::default());
        jitter.load.mem_free = Some(0.5);
        assert!(!due(Some(&sent), &jitter, soon));

        let mut renamed = base.clone();
        renamed.resources.worktrees[0].branch = Some("b".into());
        assert!(due(Some(&sent), &renamed, soon));
        let mut versioned = base.clone();
        versioned.cc_version = Some("9".into());
        assert!(due(Some(&sent), &versioned, soon));

        let mut cleaned = base.clone();
        cleaned.resources.cleaned.push(Cleanup {
            path: "/r/b".into(),
            ..Default::default()
        });
        assert!(due(Some(&sent), &cleaned, soon));

        let mut added = base.clone();
        added.resources.worktrees.push(WorktreeInfo {
            path: "/r/c".into(),
            ..Default::default()
        });
        assert!(due(Some(&sent), &added, soon));
    }

    #[test]
    fn report_carries_peers_and_rev_and_capabilities() {
        use crate::fleet::proto::PeerEntry;
        let caps = |r: &MachineReport| -> Vec<String> {
            r.capabilities
                .iter()
                .filter(|c| c.starts_with("peers"))
                .cloned()
                .collect()
        };
        let base = || {
            build(
                &cfg(),
                &id(),
                None,
                Load::default(),
                vec![],
                Resources::default(),
            )
        };
        let entry = PeerEntry {
            profile: "default".into(),
            session_id: "s-1".into(),
            ..Default::default()
        };
        let mut c = cfg();
        // Gate on.
        let mut r = base();
        add_peers(
            &mut r,
            &c.peers,
            Some(Peers {
                entries: vec![entry.clone()],
                rev: Some("r1".into()),
            }),
        );
        assert_eq!(caps(&r), ["peers", "peers_inbound", "peers_starts"]);
        assert_eq!(r.peers, std::slice::from_ref(&entry));
        assert_eq!(r.peers_rev.as_deref(), Some("r1"));
        // Inbound and starts turned off: only `peers`.
        c.peers.inbound = false;
        c.peers.accept_starts = false;
        let mut r = base();
        add_peers(
            &mut r,
            &c.peers,
            Some(Peers {
                entries: vec![entry],
                rev: None,
            }),
        );
        assert_eq!(caps(&r), ["peers"]);
        assert_eq!(r.peers_rev, None);
        // Gate off (or peers off): nothing at all.
        let mut r = base();
        add_peers(&mut r, &cfg().peers, None);
        assert!(caps(&r).is_empty() && r.peers.is_empty() && r.peers_rev.is_none());
    }

    #[test]
    fn report_names_the_pooltime_version() {
        let r = build(
            &cfg(),
            &id(),
            None,
            Load::default(),
            vec![],
            Resources::default(),
        );
        assert_eq!(
            r.pooltime_version.as_deref(),
            Some(env!("CARGO_PKG_VERSION"))
        );
    }
}
