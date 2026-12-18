//! Which loopback TCP ports this machine's sessions listen on.
//!
//! Listeners come from `lsof` (macOS) or `/proc/net/tcp{,6}` (Linux); only binds reachable on
//! loopback count (`127.0.0.1`, `::1`, `0.0.0.0`, `::`), each with the loopback address of its
//! own family (a wildcard covers only its family). A listener belongs to a session when its
//! process descends from the session's Claude Code process, or runs in a folder inside the
//! session's. A tunnel connects only to an address the owning process itself listens on.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::fleet::proto::{PortInfo, SessionInfo};

/// One process listening on a TCP port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listener {
    pub port: u16,
    pub pid: u32,
    /// The executable's base name (empty when unknown).
    pub process: String,
    /// The loopback addresses that reach this listener: `127.0.0.1` for a bind to it or to
    /// `0.0.0.0`, `::1` for `::1` or `::`. Empty when only other addresses reach it.
    pub addrs: Vec<IpAddr>,
}

impl Listener {
    /// A loopback address reaches it.
    pub fn loopback_reachable(&self) -> bool {
        !self.addrs.is_empty()
    }
}

const V4: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const V6: IpAddr = IpAddr::V6(Ipv6Addr::LOCALHOST);

/// The loopback address that reaches a socket bound to `ip`, if any: a wildcard covers only
/// its own family (an IPv6 wildcard may be dual-stack, but `127.0.0.1` might be another
/// process's).
fn reachable(ip: IpAddr) -> Option<IpAddr> {
    match ip {
        IpAddr::V4(v4) => (v4 == Ipv4Addr::LOCALHOST || v4.is_unspecified()).then_some(V4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => (v4 == Ipv4Addr::LOCALHOST || v4.is_unspecified()).then_some(V4),
            None => (v6 == Ipv6Addr::LOCALHOST || v6.is_unspecified()).then_some(V6),
        },
    }
}

/// Add `l` to `out`, merging the addresses of one process's listeners on one port.
fn merge(out: &mut Vec<Listener>, l: Listener) {
    match out.iter_mut().find(|o| o.pid == l.pid && o.port == l.port) {
        Some(o) => {
            for a in l.addrs {
                if !o.addrs.contains(&a) {
                    o.addrs.push(a);
                }
            }
        }
        None => out.push(l),
    }
}

/// `lsof -nP -iTCP -sTCP:LISTEN -Fpcnt` output: `p<pid>`, `c<command>`, then per socket
/// `f<fd>`, `t<IPv4|IPv6>` and `n<address>` lines (`127.0.0.1:5173`, `[::1]:5173`, `*:8000`;
/// a wildcard's family comes from its `t` line).
pub fn parse_lsof(text: &str) -> Vec<Listener> {
    let mut out: Vec<Listener> = Vec::new();
    let (mut pid, mut process) = (None::<u32>, String::new());
    let mut family = "";
    for line in text.lines() {
        let Some((tag, value)) = line.split_at_checked(1) else {
            continue;
        };
        match tag {
            "p" => {
                pid = value.trim().parse().ok();
                process.clear();
            }
            "c" => process = value.to_owned(),
            "f" => family = "",
            "t" => family = if value == "IPv6" { "IPv6" } else { "IPv4" },
            "n" => {
                let Some(pid) = pid else { continue };
                // A connection would read `a->b`; listeners never do, but skip them anyway.
                if value.contains("->") {
                    continue;
                }
                let Some((host, port)) = value.rsplit_once(':') else {
                    continue;
                };
                let Ok(port) = port.parse::<u16>() else {
                    continue;
                };
                let host = host.trim_start_matches('[').trim_end_matches(']');
                let addr = if host == "*" {
                    Some(if family == "IPv6" { V6 } else { V4 })
                } else {
                    host.split('%')
                        .next()
                        .and_then(|h| h.parse::<IpAddr>().ok())
                        .and_then(reachable)
                };
                merge(
                    &mut out,
                    Listener {
                        port,
                        pid,
                        process: base_name(&process),
                        addrs: addr.into_iter().collect(),
                    },
                );
            }
            _ => {}
        }
    }
    out
}

fn base_name(command: &str) -> String {
    command.rsplit('/').next().unwrap_or(command).to_owned()
}

/// `/proc/net/tcp` or `/proc/net/tcp6`: the sockets in state `0A` (listen), each matched to
/// its process through `inode_to_pid` (sockets of processes we can't see are skipped). The
/// process name is left empty.
pub fn parse_proc_net_tcp(text: &str, inode_to_pid: &HashMap<u64, u32>) -> Vec<Listener> {
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 10 || cols[3] != "0A" {
            continue;
        }
        let Some((addr, port)) = cols[1].split_once(':') else {
            continue;
        };
        let (Some(ip), Ok(port)) = (proc_addr(addr), u16::from_str_radix(port, 16)) else {
            continue;
        };
        let Some(&pid) = cols[9]
            .parse::<u64>()
            .ok()
            .and_then(|i| inode_to_pid.get(&i))
        else {
            continue;
        };
        merge(
            &mut out,
            Listener {
                port,
                pid,
                process: String::new(),
                addrs: reachable(ip).into_iter().collect(),
            },
        );
    }
    out
}

/// A `/proc/net/tcp{,6}` address: 8 or 32 hex digits, each 32-bit word in host (little-endian)
/// order.
fn proc_addr(hex: &str) -> Option<IpAddr> {
    let words = |hex: &str| -> Option<Vec<[u8; 4]>> {
        (0..hex.len() / 8)
            .map(|i| {
                u32::from_str_radix(&hex[i * 8..i * 8 + 8], 16)
                    .ok()
                    .map(u32::to_le_bytes)
            })
            .collect()
    };
    match hex.len() {
        8 => Some(IpAddr::V4(Ipv4Addr::from(words(hex)?[0]))),
        32 => {
            let mut b = [0u8; 16];
            for (i, w) in words(hex)?.into_iter().enumerate() {
                b[i * 4..i * 4 + 4].copy_from_slice(&w);
            }
            Some(IpAddr::V6(Ipv6Addr::from(b)))
        }
        _ => None,
    }
}

/// Parent of each process, from `ps -axo pid=,ppid=`.
#[derive(Clone, Debug, Default)]
pub struct ProcTree {
    parent: HashMap<u32, u32>,
}

impl ProcTree {
    pub fn parse(ps: &str) -> ProcTree {
        let parent = ps
            .lines()
            .filter_map(|l| {
                let mut it = l.split_whitespace();
                Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
            })
            .collect();
        ProcTree { parent }
    }

    /// `pid` is `ancestor` or runs under it.
    pub fn descends_from(&self, pid: u32, ancestor: u32) -> bool {
        let mut p = pid;
        // A bounded walk: a broken table can't loop forever.
        for _ in 0..256 {
            if p == ancestor {
                return true;
            }
            match self.parent.get(&p) {
                Some(&up) if up != p && up != 0 => p = up,
                _ => return false,
            }
        }
        false
    }
}

/// Executables whose ports are never a session's: Claude Code's and pooltime's own.
const NEVER_OWNED: [&str; 2] = ["claude", "pooltime"];

/// Whether a session (its Claude Code process `session_pid`, its folder `session_cwd`) owns
/// listener `l`: it runs in the session's process tree, or in a folder (`cwd_of`) inside the
/// session's. Never Claude Code itself (the session's process, or any `claude`), nor pooltime
/// (this agent, or any `pooltime`).
fn owns(
    l: &Listener,
    tree: &ProcTree,
    session_pid: Option<u32>,
    session_cwd: &Path,
    cwd_of: &impl Fn(u32) -> Option<PathBuf>,
) -> bool {
    if session_pid == Some(l.pid)
        || l.pid == std::process::id()
        || NEVER_OWNED.contains(&l.process.as_str())
    {
        return false;
    }
    // A session in `/` (or nowhere) would own every process's port by folder.
    let by_folder = session_cwd.is_absolute() && session_cwd.parent().is_some();
    l.loopback_reachable()
        && (session_pid.is_some_and(|sp| sp != 0 && tree.descends_from(l.pid, sp))
            || (by_folder && cwd_of(l.pid).is_some_and(|c| in_folder(&c, session_cwd))))
}

/// `dir` is `folder` or inside it, and not inside a worktree nested in it
/// (`.claude/worktrees/<name>`, `.worktrees/<name>`): that is another session's checkout, and
/// what runs there (often left behind by a finished agent) is not this session's.
fn in_folder(dir: &Path, folder: &Path) -> bool {
    let Ok(rel) = dir.strip_prefix(folder) else {
        return false;
    };
    let parts: Vec<_> = rel.components().map(|c| c.as_os_str()).collect();
    !parts.iter().enumerate().any(|(i, p)| {
        *p == ".worktrees"
            || (*p == ".claude" && parts.get(i + 1).is_some_and(|n| *n == "worktrees"))
    })
}

/// The ports among `listeners` a session owns ([`owns`]). Sorted, one entry per port.
pub fn owned_ports(
    listeners: &[Listener],
    tree: &ProcTree,
    session_pid: Option<u32>,
    session_cwd: &Path,
    cwd_of: impl Fn(u32) -> Option<PathBuf>,
) -> Vec<PortInfo> {
    let mut ports: BTreeMap<u16, String> = BTreeMap::new();
    for l in listeners {
        if !ports.contains_key(&l.port) && owns(l, tree, session_pid, session_cwd, &cwd_of) {
            ports.insert(l.port, l.process.clone());
        }
    }
    ports
        .into_iter()
        .map(|(port, process)| PortInfo { port, process })
        .collect()
}

/// The ports the sessions own, each with the loopback addresses a tunnel may connect to: those
/// an owned listener is reached on, less any another (unowned) process also listens on.
pub type Owned = BTreeMap<u16, Vec<IpAddr>>;

const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

async fn run(program: &str, args: &[&str]) -> Option<String> {
    let out = tokio::time::timeout(
        PROBE_TIMEOUT,
        tokio::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    // `lsof` exits 1 when one of several selections matched nothing; its output still counts.
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// This user's TCP listeners on this machine.
pub async fn listeners() -> Vec<Listener> {
    if cfg!(target_os = "linux") {
        tokio::task::spawn_blocking(proc_listeners)
            .await
            .unwrap_or_default()
    } else {
        run(
            "lsof",
            &["-nP", "-iTCP", "-sTCP:LISTEN", "-Fpcnt", "+c", "0"],
        )
        .await
        .map(|t| parse_lsof(&t))
        .unwrap_or_default()
    }
}

fn proc_listeners() -> Vec<Listener> {
    let mut inodes = HashMap::new();
    if let Ok(procs) = std::fs::read_dir("/proc") {
        for p in procs.flatten() {
            let Some(pid) = p.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
                continue;
            };
            let Ok(fds) = std::fs::read_dir(p.path().join("fd")) else {
                continue;
            };
            for fd in fds.flatten() {
                let Ok(target) = std::fs::read_link(fd.path()) else {
                    continue;
                };
                let t = target.to_string_lossy();
                if let Some(inode) = t
                    .strip_prefix("socket:[")
                    .and_then(|r| r.strip_suffix(']'))
                    .and_then(|i| i.parse::<u64>().ok())
                {
                    inodes.insert(inode, pid);
                }
            }
        }
    }
    let mut out = Vec::new();
    for f in ["/proc/net/tcp", "/proc/net/tcp6"] {
        if let Ok(text) = std::fs::read_to_string(f) {
            out.extend(parse_proc_net_tcp(&text, &inodes));
        }
    }
    for l in &mut out {
        l.process = std::fs::read_to_string(format!("/proc/{}/comm", l.pid))
            .map(|c| c.trim().to_owned())
            .unwrap_or_default();
    }
    out
}

/// The process tree now.
pub async fn proc_tree() -> ProcTree {
    run("ps", &["-axo", "pid=,ppid="])
        .await
        .map(|t| ProcTree::parse(&t))
        .unwrap_or_default()
}

/// The working folder of each of `pids`.
pub async fn cwds(pids: &[u32]) -> HashMap<u32, PathBuf> {
    if pids.is_empty() {
        return HashMap::new();
    }
    if cfg!(target_os = "linux") {
        return pids
            .iter()
            .filter_map(|p| Some((*p, std::fs::read_link(format!("/proc/{p}/cwd")).ok()?)))
            .collect();
    }
    let list = pids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let Some(text) = run("lsof", &["-a", "-nP", "-d", "cwd", "-Fpn", "-p", &list]).await else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    let mut pid = None;
    for line in text.lines() {
        match line.split_at_checked(1) {
            Some(("p", v)) => pid = v.parse::<u32>().ok(),
            Some(("n", v)) => {
                if let Some(p) = pid {
                    out.insert(p, PathBuf::from(v));
                }
            }
            _ => {}
        }
    }
    out
}

/// Where a session runs, for ownership by folder: its folder, unless that is `home` or above
/// it (every process the user runs would match).
fn session_folder<'a>(s: &'a SessionInfo, home: &Path) -> Option<&'a Path> {
    let dir = if s.cwd.is_empty() {
        &s.project_dir
    } else {
        &s.cwd
    };
    let p = Path::new(dir.as_str());
    (!dir.is_empty() && !home.starts_with(p)).then_some(p)
}

/// What a discovery pass found, enough to assign ports to sessions.
#[derive(Clone, Debug, Default)]
pub struct Scan {
    pub listeners: Vec<Listener>,
    pub tree: ProcTree,
    pub cwds: HashMap<u32, PathBuf>,
}

impl Scan {
    /// Listeners, process tree and the listeners' folders, now.
    pub async fn now() -> Scan {
        let listeners: Vec<Listener> = listeners()
            .await
            .into_iter()
            .filter(Listener::loopback_reachable)
            .collect();
        if listeners.is_empty() {
            return Scan::default();
        }
        let mut pids: Vec<u32> = listeners.iter().map(|l| l.pid).collect();
        pids.sort_unstable();
        pids.dedup();
        let (tree, cwds) = tokio::join!(proc_tree(), cwds(&pids));
        Scan {
            listeners,
            tree,
            cwds,
        }
    }

    /// The ports `session` owns.
    pub fn ports_of(&self, session: &SessionInfo, home: &Path) -> Vec<PortInfo> {
        let folder = session_folder(session, home).unwrap_or(Path::new(""));
        owned_ports(&self.listeners, &self.tree, session.pid, folder, |p| {
            self.cwds.get(&p).cloned()
        })
    }

    /// Where tunnels to the ports `sessions` own may connect ([`Owned`]).
    pub fn owned(&self, sessions: &[SessionInfo], home: &Path) -> Owned {
        let cwd_of = |p: u32| self.cwds.get(&p).cloned();
        let mut owned = Owned::new();
        let mut others: Vec<&Listener> = Vec::new();
        for l in &self.listeners {
            let mine = sessions.iter().any(|s| {
                let folder = session_folder(s, home).unwrap_or(Path::new(""));
                owns(l, &self.tree, s.pid, folder, &cwd_of)
            });
            if mine {
                let addrs = owned.entry(l.port).or_default();
                for a in &l.addrs {
                    if !addrs.contains(a) {
                        addrs.push(*a);
                    }
                }
            } else {
                others.push(l);
            }
        }
        // An address another process also listens on could reach that process instead.
        for l in others {
            if let Some(addrs) = owned.get_mut(&l.port) {
                addrs.retain(|a| !l.addrs.contains(a));
            }
        }
        owned.retain(|_, addrs| !addrs.is_empty());
        owned
    }

    /// Fill in every session's ports.
    pub fn assign(&self, sessions: &mut [SessionInfo], home: &Path) {
        for s in sessions {
            s.ports = self.ports_of(s, home);
        }
    }
}

/// The shortest time between two scans for reports (a burst of session changes reports often).
const SCAN_GAP: Duration = Duration::from_secs(2);

/// The agent's view of its sessions' ports: what the last listing said about each session (its
/// process and folder) and the last scan.
#[derive(Default)]
pub struct PortWatch {
    inner: std::sync::Mutex<WatchState>,
    /// One scan for tunnels at a time; the others wait and use it.
    scanning: tokio::sync::Mutex<()>,
    /// Scans made for tunnels.
    scans: std::sync::atomic::AtomicU64,
}

#[derive(Default)]
struct WatchState {
    /// Only `pid`, `cwd` and `project_dir` are kept.
    sessions: Vec<SessionInfo>,
    scan: Option<(std::time::Instant, Scan)>,
}

impl PortWatch {
    fn state(&self) -> std::sync::MutexGuard<'_, WatchState> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Fill in the listed sessions' ports (from a scan at most [`SCAN_GAP`] old) and remember
    /// the sessions for [`PortWatch::owned_now`].
    pub async fn fill(&self, sessions: &mut [SessionInfo], home: &Path) {
        let kept = sessions
            .iter()
            .map(|s| SessionInfo {
                session_id: s.session_id.clone(),
                pid: s.pid,
                cwd: s.cwd.clone(),
                project_dir: s.project_dir.clone(),
                ..Default::default()
            })
            .collect();
        let recent = {
            let mut st = self.state();
            st.sessions = kept;
            st.scan
                .as_ref()
                .filter(|(at, _)| at.elapsed() < SCAN_GAP)
                .map(|(_, s)| s.clone())
        };
        let scan = match recent {
            Some(s) => s,
            None if sessions.is_empty() => return,
            None => {
                let s = Scan::now().await;
                self.state().scan = Some((std::time::Instant::now(), s.clone()));
                s
            }
        };
        scan.assign(sessions, home);
    }

    /// The ports the last listed sessions own and where to reach them, by a scan at most
    /// [`SCAN_GAP`] old (a page opens many connections at once; they share one scan).
    pub async fn owned_now(&self, home: &Path) -> Owned {
        let sessions = self.state().sessions.clone();
        if sessions.is_empty() {
            return Owned::new();
        }
        let _one = self.scanning.lock().await;
        let recent = self
            .state()
            .scan
            .as_ref()
            .filter(|(at, _)| at.elapsed() < SCAN_GAP)
            .map(|(_, s)| s.clone());
        let scan = match recent {
            Some(s) => s,
            None => {
                let s = Scan::now().await;
                self.scans
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.state().scan = Some((std::time::Instant::now(), s.clone()));
                s
            }
        };
        scan.owned(&sessions, home)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LSOF: &str = include_str!("../../../tests/fixtures/tunnel/lsof.txt");
    const TCP: &str = include_str!("../../../tests/fixtures/tunnel/proc_net_tcp.txt");
    const TCP6: &str = include_str!("../../../tests/fixtures/tunnel/proc_net_tcp6.txt");

    fn l(port: u16, pid: u32, process: &str) -> Listener {
        Listener {
            port,
            pid,
            process: process.into(),
            addrs: vec![V4],
        }
    }

    #[test]
    fn lsof_lines_parse_to_listeners() {
        let got = parse_lsof(LSOF);
        let reachable: Vec<(u16, u32, &str)> = got
            .iter()
            .filter(|l| l.loopback_reachable())
            .map(|l| (l.port, l.pid, l.process.as_str()))
            .collect();
        assert_eq!(
            reachable,
            [
                (5173, 4101, "node"),
                (8000, 4102, "python3"),
                (5432, 4104, "postgres"),
                (24678, 4105, "vite dev"),
                (3000, 4106, "ruby"),
            ]
        );
        // `127.0.0.1:5173` and `[::1]:5173` of one process are one listener.
        assert_eq!(got.iter().filter(|l| l.port == 5173).count(), 1);
    }

    #[test]
    fn wildcards_and_loopbacks_keep_their_family() {
        let got = parse_lsof(LSOF);
        let addrs = |port: u16| {
            got.iter()
                .find(|l| l.port == port)
                .map(|l| l.addrs.clone())
                .unwrap()
        };
        // One process on both loopbacks: both, merged into one listener.
        assert_eq!(addrs(5173), [V4, V6]);
        // `*` as IPv6, and `[::]`: only `::1` (`127.0.0.1` may be another process's).
        assert_eq!(addrs(8000), [V6]);
        assert_eq!(addrs(5432), [V6]);
        // `0.0.0.0`, and `*` as IPv4: only `127.0.0.1`.
        assert_eq!(addrs(24678), [V4]);
        assert_eq!(addrs(3000), [V4]);
    }

    #[test]
    fn a_tunnel_goes_only_where_the_owned_process_listens() {
        // claude (100) runs node (101); 200 is someone else's.
        let tree = ProcTree::parse("100 1\n101 100\n200 1\n");
        let on = |port: u16, pid: u32, addrs: Vec<IpAddr>| Listener {
            port,
            pid,
            process: "node".into(),
            addrs,
        };
        let session = SessionInfo {
            cwd: "/w/app".into(),
            pid: Some(100),
            ..Default::default()
        };
        let owned = |listeners: Vec<Listener>| {
            Scan {
                listeners,
                tree: tree.clone(),
                cwds: HashMap::new(),
            }
            .owned(std::slice::from_ref(&session), Path::new("/home/u"))
        };
        // The session's server on [::1]:5173, another process on 127.0.0.1:5173: only ::1.
        let got = owned(vec![on(5173, 101, vec![V6]), on(5173, 200, vec![V4])]);
        assert_eq!(got, Owned::from([(5173, vec![V6])]));
        // The session's server on 0.0.0.0:3000 and another process on 127.0.0.1:3000 (the
        // more specific bind wins there): nowhere is the session's for sure.
        let got = owned(vec![on(3000, 101, vec![V4]), on(3000, 200, vec![V4])]);
        assert!(got.is_empty(), "{got:?}");
        // Both families its own: both.
        let got = owned(vec![on(8080, 101, vec![V4, V6])]);
        assert_eq!(got, Owned::from([(8080, vec![V4, V6])]));
    }

    #[test]
    fn proc_net_tcp_parses_loopback_and_any() {
        let inodes: HashMap<u64, u32> = [
            (50001, 10),
            (50002, 11),
            (50003, 12),
            (50004, 10),
            (60001, 20),
            (60002, 21),
            (60003, 22),
            (60004, 23),
        ]
        .into_iter()
        .collect();
        let v4 = parse_proc_net_tcp(TCP, &inodes);
        // The established connection (state 01) and the socket of an unseen process are left
        // out.
        assert_eq!(
            v4.iter()
                .map(|l| (l.port, l.pid, l.loopback_reachable()))
                .collect::<Vec<_>>(),
            [(5173, 10, true), (8000, 11, true), (48000, 12, false)]
        );
        let v6 = parse_proc_net_tcp(TCP6, &inodes);
        assert_eq!(
            v6.iter()
                .map(|l| (l.port, l.pid, l.loopback_reachable()))
                .collect::<Vec<_>>(),
            [
                (5173, 20, true),
                (5432, 21, true),
                (80, 22, true),
                (10000, 23, false)
            ]
        );
    }

    #[test]
    fn remote_only_binds_are_ignored() {
        let got = parse_lsof(LSOF);
        let remote: Vec<u16> = got
            .iter()
            .filter(|l| !l.loopback_reachable())
            .map(|l| l.port)
            .collect();
        assert_eq!(remote, [49152, 49153]);
        // The remote-only listener runs in the session's own tree, and still isn't offered.
        let tree = ProcTree::parse("4103 1\n");
        let owned = owned_ports(&got, &tree, Some(4103), Path::new("/w"), |_| None);
        assert!(owned.is_empty(), "{owned:?}");
    }

    #[test]
    fn descendant_process_owns_its_port() {
        // claude (100) → sh (101) → npm (102) → node (103).
        let tree = ProcTree::parse("  100     1\n101 100\n102 101\n103 102\n200 1\n");
        let listeners = [l(5173, 103, "node"), l(6006, 200, "storybook")];
        let owned = owned_ports(&listeners, &tree, Some(100), Path::new("/w/app"), |_| {
            Some(PathBuf::from("/elsewhere"))
        });
        assert_eq!(
            owned,
            [PortInfo {
                port: 5173,
                process: "node".into()
            }]
        );
        // No session process (it finished): the tree says nothing.
        assert!(owned_ports(&listeners, &tree, None, Path::new("/w/app"), |_| None).is_empty());
    }

    #[test]
    fn cwd_inside_session_folder_owns_port() {
        let tree = ProcTree::parse("300 1\n301 1\n");
        let listeners = [l(3000, 300, "node"), l(3001, 301, "node")];
        let cwd = |p: u32| {
            Some(PathBuf::from(match p {
                300 => "/w/app/server",
                _ => "/w/application",
            }))
        };
        let owned = owned_ports(&listeners, &tree, None, Path::new("/w/app"), cwd);
        assert_eq!(owned.iter().map(|p| p.port).collect::<Vec<_>>(), [3000]);
        // A session in `/` owns nothing by folder.
        assert!(owned_ports(&listeners, &tree, None, Path::new("/"), cwd).is_empty());
    }

    #[test]
    fn a_worktree_nested_in_the_session_folder_is_not_its() {
        // A finished agent's servers, left running in its worktree inside the repo.
        let tree = ProcTree::parse(
            "300 1
301 1
302 1
",
        );
        let listeners = [
            l(9100, 300, "minio"),
            l(8181, 301, "java"),
            l(3000, 302, "node"),
        ];
        let cwd = |p: u32| {
            Some(PathBuf::from(match p {
                300 => "/w/app/.claude/worktrees/agent-1/build",
                301 => "/w/app/.worktrees/feature",
                _ => "/w/app/web",
            }))
        };
        let owned = owned_ports(&listeners, &tree, None, Path::new("/w/app"), cwd);
        assert_eq!(owned.iter().map(|p| p.port).collect::<Vec<_>>(), [3000]);
        // The session in that worktree still owns them.
        let wt = Path::new("/w/app/.claude/worktrees/agent-1");
        let owned = owned_ports(&listeners, &tree, None, wt, cwd);
        assert_eq!(owned.iter().map(|p| p.port).collect::<Vec<_>>(), [9100]);
    }

    #[test]
    fn unrelated_port_is_not_owned() {
        let tree = ProcTree::parse("100 1\n500 1\n501 500\n");
        let listeners = [l(5432, 501, "postgres")];
        let owned = owned_ports(&listeners, &tree, Some(100), Path::new("/w/app"), |_| {
            Some(PathBuf::from("/var/db"))
        });
        assert!(owned.is_empty());
        // A session in the home folder doesn't own everything run from there.
        let home = Path::new("/home/u");
        let scan = Scan {
            listeners: vec![l(5432, 501, "postgres")],
            tree,
            cwds: [(501, PathBuf::from("/home/u/db"))].into_iter().collect(),
        };
        let s = SessionInfo {
            cwd: "/home/u".into(),
            pid: Some(100),
            ..Default::default()
        };
        assert!(scan.ports_of(&s, home).is_empty());
        let s = SessionInfo {
            cwd: "/home/u/db".into(),
            ..s
        };
        assert_eq!(scan.ports_of(&s, home)[0].port, 5432);
    }

    #[tokio::test]
    async fn tunnels_opened_together_share_one_recent_scan() {
        let watch = std::sync::Arc::new(PortWatch::default());
        watch.state().sessions = vec![SessionInfo {
            cwd: "/nonexistent/app".into(),
            pid: Some(std::process::id()),
            ..Default::default()
        }];
        let home = Path::new("/nonexistent/home");
        let calls = (0..8).map(|_| {
            let w = watch.clone();
            async move { w.owned_now(home).await }
        });
        futures_util::future::join_all(calls).await;
        let scans = || watch.scans.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(scans(), 1);
        watch.owned_now(home).await;
        assert_eq!(scans(), 1, "a scan under {SCAN_GAP:?} old is used again");
        // Older than that: a new one.
        if let Some((at, _)) = watch.state().scan.as_mut() {
            *at = std::time::Instant::now() - SCAN_GAP - Duration::from_millis(1);
        }
        watch.owned_now(home).await;
        assert_eq!(scans(), 2);
    }

    #[test]
    fn claude_code_and_pooltime_never_own_a_port() {
        // claude (100) runs node (101), a pooltime (102) and another claude (103); the agent
        // itself (this process) also runs under it here.
        let me = std::process::id();
        let tree = ProcTree::parse(&format!("100 1\n101 100\n102 100\n103 100\n{me} 100\n"));
        let listeners = [
            l(9000, 100, "2.1.99"),
            l(5173, 101, "node"),
            l(3470, 102, "pooltime"),
            l(7000, 103, "claude"),
            l(4000, me, "it"),
        ];
        let owned = owned_ports(&listeners, &tree, Some(100), Path::new("/w/app"), |_| {
            Some(PathBuf::from("/w/app"))
        });
        assert_eq!(owned.iter().map(|p| p.port).collect::<Vec<_>>(), [5173]);
    }

    #[test]
    fn a_session_in_home_or_above_owns_nothing_by_folder() {
        let home = Path::new("/home/u");
        let scan = Scan {
            listeners: vec![l(5432, 501, "postgres"), l(5173, 502, "node")],
            tree: ProcTree::parse("501 1\n502 1\n"),
            cwds: [
                (501, PathBuf::from("/home/u/db")),
                (502, PathBuf::from("/home/u/app/web")),
            ]
            .into_iter()
            .collect(),
        };
        let at = |cwd: &str| {
            let s = SessionInfo {
                cwd: cwd.into(),
                ..Default::default()
            };
            scan.ports_of(&s, home)
                .iter()
                .map(|p| p.port)
                .collect::<Vec<_>>()
        };
        assert!(at("/home/u").is_empty(), "home itself");
        assert!(at("/home").is_empty(), "above home");
        assert_eq!(at("/home/u/app"), [5173]);
    }

    #[test]
    fn a_tree_with_a_loop_ends() {
        let tree = ProcTree::parse("1 2\n2 1\n");
        assert!(!tree.descends_from(1, 3));
        assert!(tree.descends_from(1, 1));
    }

    #[tokio::test]
    async fn our_own_loopback_listener_is_found() {
        let sock = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = sock.local_addr().unwrap().port();
        let me = std::process::id();
        let found = listeners().await;
        assert!(
            found
                .iter()
                .any(|l| l.port == port && l.pid == me && l.addrs.contains(&V4)),
            "port {port} not among {} listeners",
            found.len()
        );
    }
}
