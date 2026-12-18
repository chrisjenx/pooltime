//! Managing a pool from another machine: the remote admin key.
//!
//! A pool's management API normally answers only callers holding `run/mgmt.key`, which the daemon
//! rewrites in its own data directory and which never leaves the machine. When the pool runs on
//! another machine (`connect --remote`), the machine the owner works on needs a credential of its
//! own. That is the remote admin key: **full admin** over the pool (accounts, sign-ins, weights,
//! the dashboard unlock), so it is distinct from the proxy key every client machine holds.
//!
//! Two files, both 0600 and written atomically:
//!
//! - On the pool's machine, `remote-admin.toml` ([`HostCfg`]): the key (32 random bytes, hex) and
//!   `allow_from`, the source addresses that may present it. `pooltime remote-admin enable`
//!   writes it, `disable` deletes it. The daemon reads it each time a bearer token is not the
//!   local management key, so enabling, rotating and disabling apply without a restart, and a
//!   pool without the file accepts no remote key at all. Loopback sources are always allowed (an
//!   SSH tunnel arrives from loopback); the default `allow_from` is `private` and `tailnet`.
//! - On the managing machine, `remote-pool.toml` ([`ClientCfg`]): the pool's root URL and its key.
//!   `pooltime pool use-remote` writes it, `pool forget-remote` deletes it.
//!
//! The key is compared in constant time ([`crate::server::auth::keys_match`]) and is never
//! printed to a terminal, logged or put in a URL; `pooltime remote-admin key` writes it only to a
//! pipe, for `ssh pool-host pooltime remote-admin key | pooltime pool use-remote URL --key-file -`.
//! It travels as `Authorization: Bearer` over plain HTTP like the proxy key, so use it on a LAN
//! or a tailnet you trust (a tailnet encrypts it).

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context};
use serde::{Deserialize, Serialize};

use crate::config::Paths;

/// The pool machine's file.
pub const HOST_FILE: &str = "remote-admin.toml";
/// The managing machine's file.
pub const CLIENT_FILE: &str = "remote-pool.toml";

/// `allow_from` when `enable` is given none.
pub const DEFAULT_ALLOW: &[&str] = &["private", "tailnet"];

/// `<home>/remote-admin.toml`.
pub fn host_path(paths: &Paths) -> PathBuf {
    paths.home.join(HOST_FILE)
}

/// `<home>/remote-pool.toml`.
pub fn client_path(paths: &Paths) -> PathBuf {
    paths.home.join(CLIENT_FILE)
}

/// Whether `k` has the shape of a key (64 hex characters).
pub fn is_valid_key(k: &str) -> bool {
    k.len() == 64 && k.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The pool machine's remote admin settings.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct HostCfg {
    pub key: String,
    #[serde(default = "default_allow")]
    pub allow_from: Vec<String>,
}

fn default_allow() -> Vec<String> {
    DEFAULT_ALLOW.iter().map(|s| s.to_string()).collect()
}

impl std::fmt::Debug for HostCfg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostCfg")
            .field("key", &"<redacted>")
            .field("allow_from", &self.allow_from)
            .finish()
    }
}

/// The managing machine's remote pool.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientCfg {
    /// The pool's root URL (`http://pool-host:3460`).
    pub url: String,
    pub key: String,
}

impl std::fmt::Debug for ClientCfg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientCfg")
            .field("url", &self.url)
            .field("key", &"<redacted>")
            .finish()
    }
}

fn read_toml<T: serde::de::DeserializeOwned>(path: &Path) -> anyhow::Result<Option<T>> {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text)
            .map(Some)
            // Never quote the file: it holds the key.
            .map_err(|_| anyhow!("{} is not valid; rewrite it", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow::Error::new(e).context(format!("reading {}", path.display()))),
    }
}

fn write_toml<T: Serialize>(paths: &Paths, path: &Path, v: &T) -> anyhow::Result<()> {
    crate::fsutil::create_private_dir(&paths.home)
        .with_context(|| format!("creating {}", paths.home.display()))?;
    let text = toml::to_string_pretty(v).context("serializing")?;
    crate::fsutil::atomic_write(path, text.as_bytes(), 0o600)
        .with_context(|| format!("writing {}", path.display()))
}

fn remove(path: &Path) -> anyhow::Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(anyhow::Error::new(e).context(format!("removing {}", path.display()))),
    }
}

/// The pool machine's settings; `None` when remote admin is off. A file whose key is malformed
/// is an error (a weak key is never used).
pub fn load_host(paths: &Paths) -> anyhow::Result<Option<HostCfg>> {
    let path = host_path(paths);
    let Some(cfg) = read_toml::<HostCfg>(&path)? else {
        return Ok(None);
    };
    if !is_valid_key(&cfg.key) {
        bail!(
            "{} holds a malformed key; run `pooltime remote-admin enable --rotate`",
            path.display()
        );
    }
    for rule in &cfg.allow_from {
        parse_rule(rule).with_context(|| format!("{}: allow_from", path.display()))?;
    }
    Ok(Some(cfg))
}

/// What `enable` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enabled {
    /// A new key was made.
    Created,
    /// The existing key was kept (only `allow_from` may have changed).
    Kept,
    /// The key was replaced (`--rotate`).
    Rotated,
}

/// Turn remote admin on: keep the existing key unless `rotate` (or there is none), and set
/// `allow_from` when given (else keep it, or the default for a new file). Every rule is checked
/// first.
pub fn enable(
    paths: &Paths,
    allow_from: Option<Vec<String>>,
    rotate: bool,
) -> anyhow::Result<(HostCfg, Enabled)> {
    if let Some(rules) = &allow_from {
        if rules.is_empty() {
            bail!("--allow-from needs at least one rule");
        }
        for r in rules {
            parse_rule(r)?;
        }
    }
    let _one = crate::config::config_write_lock();
    let existing = load_host(paths).ok().flatten();
    let (key, how) = match &existing {
        Some(c) if !rotate => (c.key.clone(), Enabled::Kept),
        Some(_) => (crate::util::random_hex(32), Enabled::Rotated),
        None => (crate::util::random_hex(32), Enabled::Created),
    };
    let allow_from = allow_from
        .or_else(|| existing.map(|c| c.allow_from))
        .unwrap_or_else(default_allow);
    let cfg = HostCfg { key, allow_from };
    write_toml(paths, &host_path(paths), &cfg)?;
    Ok((cfg, how))
}

/// Turn remote admin off; whether it was on.
pub fn disable(paths: &Paths) -> anyhow::Result<bool> {
    let _one = crate::config::config_write_lock();
    remove(&host_path(paths))
}

/// The managing machine's remote pool, if one is set up.
pub fn load_client(paths: &Paths) -> anyhow::Result<Option<ClientCfg>> {
    let path = client_path(paths);
    let Some(cfg) = read_toml::<ClientCfg>(&path)? else {
        return Ok(None);
    };
    if !is_valid_key(&cfg.key) {
        bail!(
            "{} holds a malformed key; run `pooltime pool use-remote` again",
            path.display()
        );
    }
    Ok(Some(cfg))
}

/// Record the remote pool this machine manages.
pub fn save_client(paths: &Paths, cfg: &ClientCfg) -> anyhow::Result<()> {
    write_toml(paths, &client_path(paths), cfg)
}

/// Forget the remote pool; whether one was set up.
pub fn forget_client(paths: &Paths) -> anyhow::Result<bool> {
    remove(&client_path(paths))
}

/// Whether the pool at `paths` takes `presented` as its remote admin key from `peer`: remote
/// admin is on, `peer` is loopback or allowed, and the key matches (constant time). An unknown
/// peer (an in-process call) is allowed only by `any`.
pub fn accepts(paths: &Paths, presented: &str, peer: Option<IpAddr>) -> bool {
    let cfg = match load_host(paths) {
        Ok(Some(c)) => c,
        Ok(None) => return false,
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "remote admin key not usable");
            return false;
        }
    };
    if !source_allowed(&cfg.allow_from, peer) {
        return false;
    }
    crate::server::auth::keys_match(presented, &cfg.key)
}

/// One `allow_from` rule.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Rule {
    Any,
    Net(IpAddr, u8),
}

/// The networks a keyword stands for.
fn keyword(word: &str) -> Option<Vec<(IpAddr, u8)>> {
    let net = |s: &str, p: u8| (s.parse::<IpAddr>().expect("valid literal"), p);
    Some(match word {
        // RFC 1918, link-local, and IPv6 unique-local / link-local.
        "private" | "lan" => vec![
            net("10.0.0.0", 8),
            net("172.16.0.0", 12),
            net("192.168.0.0", 16),
            net("169.254.0.0", 16),
            net("fc00::", 7),
            net("fe80::", 10),
        ],
        // Tailscale's address ranges (CGNAT space and its IPv6 ULA prefix).
        "tailnet" => vec![net("100.64.0.0", 10), net("fd7a:115c:a1e0::", 48)],
        "loopback" => vec![net("127.0.0.0", 8), net("::1", 128)],
        _ => return None,
    })
}

fn parse_rule(raw: &str) -> anyhow::Result<Vec<Rule>> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("any") {
        return Ok(vec![Rule::Any]);
    }
    if let Some(nets) = keyword(&s.to_ascii_lowercase()) {
        return Ok(nets.into_iter().map(|(ip, p)| Rule::Net(ip, p)).collect());
    }
    let (ip, prefix) = match s.split_once('/') {
        Some((ip, p)) => (ip, Some(p)),
        None => (s, None),
    };
    let ip: IpAddr = ip.parse().map_err(|_| {
        anyhow!(
            "{raw:?} is not an address, a network (192.168.1.0/24) or one of private, tailnet, \
             loopback, any"
        )
    })?;
    let max = if ip.is_ipv4() { 32 } else { 128 };
    let prefix = match prefix {
        None => max,
        Some(p) => p
            .parse::<u8>()
            .ok()
            .filter(|p| *p <= max)
            .ok_or_else(|| anyhow!("{raw:?}: the prefix length must be 0 to {max}"))?,
    };
    Ok(vec![Rule::Net(ip, prefix)])
}

fn in_net(ip: IpAddr, net: IpAddr, prefix: u8) -> bool {
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(n)) => {
            let mask = u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0);
            u32::from(a) & mask == u32::from(n) & mask
        }
        (IpAddr::V6(a), IpAddr::V6(n)) => {
            let mask = u128::MAX.checked_shl(128 - u32::from(prefix)).unwrap_or(0);
            u128::from(a) & mask == u128::from(n) & mask
        }
        _ => false,
    }
}

/// Whether `peer` may present the key under `rules`. Loopback always may; an unparsable rule
/// allows nothing (the file is checked when it is loaded).
pub fn source_allowed(rules: &[String], peer: Option<IpAddr>) -> bool {
    let rules: Vec<Rule> = rules
        .iter()
        .filter_map(|r| parse_rule(r).ok())
        .flatten()
        .collect();
    if rules.contains(&Rule::Any) {
        return true;
    }
    let Some(peer) = peer.map(|p| p.to_canonical()) else {
        return false;
    };
    peer.is_loopback()
        || rules
            .iter()
            .any(|r| matches!(r, Rule::Net(net, p) if in_net(peer, *net, *p)))
}

/// `allow_from` for people: `private LAN, tailnet, 203.0.113.0/24`.
pub fn describe_allow(rules: &[String]) -> String {
    rules
        .iter()
        .map(|r| match r.trim().to_ascii_lowercase().as_str() {
            "private" | "lan" => "private LAN addresses".to_string(),
            "tailnet" => "the tailnet (100.64.0.0/10)".to_string(),
            "any" => "ANY address".to_string(),
            "loopback" => "loopback".to_string(),
            _ => r.trim().to_string(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> Option<IpAddr> {
        Some(s.parse().unwrap())
    }

    fn rules(r: &[&str]) -> Vec<String> {
        r.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn sources() {
        let d = rules(DEFAULT_ALLOW);
        assert!(source_allowed(&d, ip("192.168.1.20")));
        assert!(source_allowed(&d, ip("10.1.2.3")));
        assert!(source_allowed(&d, ip("172.31.0.1")));
        assert!(!source_allowed(&d, ip("172.32.0.1")));
        assert!(source_allowed(&d, ip("100.101.102.103")));
        assert!(source_allowed(&d, ip("fd7a:115c:a1e0::1")));
        assert!(!source_allowed(&d, ip("203.0.113.9")));
        assert!(!source_allowed(&d, ip("2001:db8::1")));
        // Loopback always; an IPv4-mapped address is read as IPv4.
        assert!(source_allowed(&[], ip("127.0.0.1")));
        assert!(source_allowed(&[], ip("::1")));
        assert!(source_allowed(&d, ip("::ffff:192.168.1.20")));
        // An unknown peer only with `any`.
        assert!(!source_allowed(&d, None));
        assert!(source_allowed(&rules(&["any"]), None));
        let one = rules(&["203.0.113.0/24", "198.51.100.7"]);
        assert!(source_allowed(&one, ip("203.0.113.200")));
        assert!(source_allowed(&one, ip("198.51.100.7")));
        assert!(!source_allowed(&one, ip("198.51.100.8")));
        assert!(!source_allowed(&one, ip("192.168.1.1")));
        assert!(source_allowed(&rules(&["0.0.0.0/0"]), ip("8.8.8.8")));
    }

    #[test]
    fn rules_are_checked() {
        assert!(parse_rule("private").is_ok());
        assert!(parse_rule("10.0.0.0/8").is_ok());
        assert!(parse_rule("::1").is_ok());
        assert!(parse_rule("10.0.0.0/33").is_err());
        assert!(parse_rule("example.com").is_err());
        assert!(parse_rule("").is_err());
    }

    #[test]
    fn enable_keeps_rotates_and_disables() {
        let d = tempfile::tempdir().unwrap();
        let paths = Paths::under(d.path());
        assert!(load_host(&paths).unwrap().is_none());
        assert!(!accepts(&paths, "x", ip("127.0.0.1")), "off: nothing");

        let (a, how) = enable(&paths, None, false).unwrap();
        assert_eq!(how, Enabled::Created);
        assert!(is_valid_key(&a.key));
        assert_eq!(a.allow_from, rules(DEFAULT_ALLOW));
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(host_path(&paths))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);

        let (b, how) = enable(&paths, Some(rules(&["192.168.1.0/24"])), false).unwrap();
        assert_eq!(how, Enabled::Kept);
        assert_eq!(b.key, a.key);
        assert_eq!(b.allow_from, rules(&["192.168.1.0/24"]));

        assert!(accepts(&paths, &a.key, ip("192.168.1.9")));
        assert!(!accepts(&paths, &a.key, ip("192.168.2.9")), "not allowed");
        assert!(accepts(&paths, &a.key, ip("127.0.0.1")), "loopback");
        assert!(!accepts(&paths, &"0".repeat(64), ip("192.168.1.9")));

        let (c, how) = enable(&paths, None, true).unwrap();
        assert_eq!(how, Enabled::Rotated);
        assert_ne!(c.key, a.key);
        assert_eq!(c.allow_from, rules(&["192.168.1.0/24"]), "kept");
        assert!(!accepts(&paths, &a.key, ip("192.168.1.9")), "old key dead");

        assert!(enable(&paths, Some(rules(&["nope"])), false).is_err());
        assert!(enable(&paths, Some(vec![]), false).is_err());

        assert!(disable(&paths).unwrap());
        assert!(!disable(&paths).unwrap());
        assert!(!accepts(&paths, &c.key, ip("127.0.0.1")));
    }

    #[test]
    fn a_malformed_key_is_never_used() {
        let d = tempfile::tempdir().unwrap();
        let paths = Paths::under(d.path());
        std::fs::write(host_path(&paths), "key = \"short\"\n").unwrap();
        assert!(load_host(&paths).is_err());
        assert!(!accepts(&paths, "short", ip("127.0.0.1")));
    }

    #[test]
    fn client_file_roundtrip_and_debug_hides_the_key() {
        let d = tempfile::tempdir().unwrap();
        let paths = Paths::under(d.path());
        assert!(load_client(&paths).unwrap().is_none());
        let cfg = ClientCfg {
            url: "http://pool-host:3460".into(),
            key: "ab".repeat(32),
        };
        save_client(&paths, &cfg).unwrap();
        assert_eq!(load_client(&paths).unwrap(), Some(cfg.clone()));
        assert!(!format!("{cfg:?}").contains(&cfg.key));
        assert!(forget_client(&paths).unwrap());
        assert!(load_client(&paths).unwrap().is_none());
    }
}
