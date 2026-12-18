//! Brokered MCP servers on this machine: for every name the fleet server signs in to
//! (`pooltime server mcp login`), the agent writes an `mcpServers` entry into its default
//! profile's `.claude.json` that points at the fleet server's proxy, and keeps the upstream
//! from being reached directly.
//!
//! - The entry is `{"type": "http", "url": "<server>/fleet/v1/mcp/<profile>/<name>",
//!   "headersHelper": "<pooltime> agent mcp header --fleet-dir <dir>"}`. Claude Code runs the
//!   helper on each connection and sends the `Authorization` it prints (this machine's fleet
//!   token), so the token is never written into `.claude.json`, and an `Authorization` from a
//!   helper means Claude Code never starts its own OAuth for the server.
//! - A plugin's server (Slack's, Linear's `.mcp.json`) is a different source: Claude Code keeps
//!   a user-scope server and a plugin server apart unless they point at the same URL, so the
//!   broker's entry doesn't shadow it. The agent adds `{"serverUrl": "<upstream>"}` to the
//!   profile's `settings.json` `deniedMcpServers` (honoured from user settings), which blocks
//!   whatever would talk to the upstream directly here, the plugin's copy included, and nothing
//!   else.
//! - What a name held before (an entry of the owner's own) is kept in
//!   `<fleet dir>/mcp-broker-<profile>.json` and put back when the name stops being brokered
//!   here (signed out on the server, `pooltime agent mcp use off`, skipped).
//! - Broker entries are machine-local for config sync (their URL names the proxy, and the
//!   laptop, which signs in itself, must not get them); so is `deniedMcpServers` while the agent
//!   has written to it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::fleet::proto::MachineRole;
use crate::fleet::server::mcp::{valid_name, PROXY_PREFIX};
use crate::fsutil::{atomic_write, WriteOutcome};

/// The `settings.json` key Claude Code reads MCP denials from.
pub const DENIED_KEY: &str = "deniedMcpServers";
const SERVERS_KEY: &str = "mcpServers";

/// `[mcp_broker]`: whether this machine uses the fleet server's brokered MCP servers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrokerConfig {
    /// `auto` (the default: on, unless this machine's role is `light`, a laptop that signs in
    /// by itself), `on` or `off`.
    #[serde(rename = "use")]
    pub mode: BrokerMode,
    /// Names this machine keeps signing in to by itself.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skip: Vec<String>,
}

impl BrokerConfig {
    pub fn is_default(&self) -> bool {
        *self == BrokerConfig::default()
    }

    /// Whether brokered names are used on a machine of `role`.
    pub fn enabled(&self, role: MachineRole) -> bool {
        match self.mode {
            BrokerMode::Auto => role != MachineRole::Light,
            BrokerMode::On => true,
            BrokerMode::Off => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum BrokerMode {
    #[default]
    Auto,
    On,
    Off,
}

/// The proxy URL of `profile`'s `name` on the fleet server at `server`.
pub fn broker_url(server: &str, profile: &str, name: &str) -> String {
    format!(
        "{}{PROXY_PREFIX}{profile}/{name}",
        server.trim_end_matches('/')
    )
}

/// Whether an `mcpServers` entry points at a fleet server's MCP proxy (on any machine).
pub fn is_broker_entry(v: &Value) -> bool {
    v.get("url")
        .and_then(Value::as_str)
        .is_some_and(|u| u.contains(PROXY_PREFIX))
        && v.get("headersHelper").is_some()
}

/// The `headersHelper` command: this machine's `pooltime`, told where the agent's config is.
pub fn header_command(bin: &Path, fleet_dir: &Path) -> String {
    format!(
        "{} agent mcp header --fleet-dir {}",
        crate::util::shell_quote(&bin.to_string_lossy()),
        crate::util::shell_quote(&fleet_dir.to_string_lossy())
    )
}

fn entry(url: &str, helper: &str) -> Value {
    json!({ "type": "http", "url": url, "headersHelper": helper })
}

/// What the agent wrote: the names it points at the broker, what each held before, the
/// entry it last wrote for each, the deny entries it added (never one the owner had), and the
/// names it let go because the owner changed their entry here.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Written {
    names: Vec<String>,
    prior: BTreeMap<String, Value>,
    denied: Vec<String>,
    written: BTreeMap<String, Value>,
    released: Vec<String>,
}

fn written_file(state_dir: &Path, profile: &str) -> PathBuf {
    state_dir.join(format!("mcp-broker-{profile}.json"))
}

fn load(state_dir: &Path, profile: &str) -> Written {
    std::fs::read(written_file(state_dir, profile))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save(state_dir: &Path, profile: &str, w: &Written) -> Result<()> {
    crate::fsutil::create_private_dir(state_dir)?;
    atomic_write(
        &written_file(state_dir, profile),
        &serde_json::to_vec_pretty(w)?,
        0o600,
    )?;
    Ok(())
}

/// The names the agent points at the broker in `profile` now.
pub fn brokered_here(state_dir: &Path, profile: &str) -> Vec<String> {
    load(state_dir, profile).names
}

/// The brokered names this machine let go because their entry was changed here.
pub fn released_here(state_dir: &Path, profile: &str) -> Vec<String> {
    load(state_dir, profile).released
}

/// Take the broker back for names let go after an edit here (`pooltime agent mcp use`).
pub fn clear_released(state_dir: &Path, profile: &str) -> Result<()> {
    let mut w = load(state_dir, profile);
    if w.released.is_empty() {
        return Ok(());
    }
    // The next pass brokers them afresh, keeping the entry the owner made as what to give back.
    let gone = std::mem::take(&mut w.released);
    w.names.retain(|n| !gone.contains(n));
    for n in &gone {
        w.written.remove(n);
        w.prior.remove(n);
    }
    save(state_dir, profile, &w)
}

/// Dotted settings keys config sync must keep on this machine: `deniedMcpServers` while the
/// agent has denied upstreams in it (they are this machine's choice, not the laptop's).
pub fn local_keys(state_dir: &Path, profile: &str) -> Vec<String> {
    if load(state_dir, profile).denied.is_empty() {
        Vec::new()
    } else {
        vec![DENIED_KEY.to_owned()]
    }
}

/// One brokered server as this machine uses it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wanted {
    pub name: String,
    /// The upstream's URL (denied here so nothing reaches it directly).
    pub upstream: String,
}

/// Where a profile's files are.
pub struct Place<'a> {
    pub claude_json: &'a Path,
    pub settings: &'a Path,
    pub state_dir: &'a Path,
    pub profile: &'a str,
}

/// What [`apply`] left: the names pointed at the broker, and those let go after an edit here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub names: Vec<String>,
    pub released: Vec<String>,
}

/// The deny entry for `upstream`: its normalised URL (Claude Code matches scheme, host case and
/// a trailing slash loosely, the host literally and a port-less pattern on the default port only).
pub fn deny_url(upstream: &str) -> Option<String> {
    crate::fleet::server::mcp::normalize_url(upstream)
}

/// Every deny entry written for `upstream`: the normalised URL with and without a trailing
/// slash (Claude Code's matching of a slash on one side only isn't proven both ways), and the
/// URL exactly as signed in when that differs (a query, upper case).
pub fn deny_urls(upstream: &str) -> Vec<String> {
    let Some(n) = deny_url(upstream) else {
        return Vec::new();
    };
    let mut v = vec![n.clone(), format!("{n}/")];
    if !v.iter().any(|x| x == upstream) {
        v.push(upstream.to_owned());
    }
    v
}

/// Whether a server at `url` is caught by the deny entries for `upstream` (the comparison
/// `pooltime agent mcp list` and the plugin warning use).
pub fn denied_by(url: &str, upstream: &str) -> bool {
    deny_url(url).is_some() && deny_url(url) == deny_url(upstream)
}

/// Point exactly `wanted` at the broker (`server`'s proxy, authenticated by `helper`) in the
/// profile at `place`, and give back names pointed there earlier and no longer wanted.
///
/// - A name given back takes the fleet's agreed entry when config sync has one (`agreed`: the
///   shared `mcpServers` as last agreed), with this machine's own fields from before; else what
///   it held before; else it goes. So un-brokering never deletes, nor rolls back, an entry the
///   other machines have.
/// - An entry the owner changed here while brokered (neither the one last written nor the one
///   to write) is never overwritten: the name is let go on this machine (`released`) until
///   `pooltime agent mcp use`.
/// - Deny entries are normalised; one the owner already had is never taken over or removed.
///
/// The state file is saved (old and new together) before any profile file changes.
pub fn apply(
    place: &Place,
    server: &str,
    helper: &str,
    wanted: &[Wanted],
    agreed: Option<&Map<String, Value>>,
) -> Result<Applied> {
    let before = load(place.state_dir, place.profile);
    let wanted: Vec<&Wanted> = wanted
        .iter()
        .filter(|w| {
            let ok = valid_name(&w.name) && deny_url(&w.upstream).is_some();
            if !ok {
                tracing::warn!(server = %w.name, "mcp broker: not used here, its name or URL can't be brokered safely");
            }
            ok
        })
        .collect();
    if wanted.is_empty() && before == Written::default() {
        return Ok(Applied::default());
    }
    let expect = |n: &str| entry(&broker_url(server, place.profile, n), helper);
    // A missing file has no entries (and nothing is taken for an owner's edit); one that exists
    // but doesn't parse (half-written by Claude Code) ends the pass with nothing changed.
    let exists = place.claude_json.exists();
    if exists {
        let bytes = std::fs::read(place.claude_json)?;
        anyhow::ensure!(
            serde_json::from_slice::<serde::de::IgnoredAny>(&bytes).is_ok(),
            "{} doesn't parse (being written?); brokered MCP servers left for the next pass",
            place.claude_json.display()
        );
    }
    let current: Map<String, Value> =
        crate::claude_code::read_top_key(place.claude_json, SERVERS_KEY)
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
    let ours = |n: &str, cur: Option<&Value>| match cur {
        Some(c) => before.written.get(n) == Some(c) || *c == expect(n),
        None => false,
    };
    // A release lasts while the name stays brokered.
    let mut released: Vec<String> = before
        .released
        .iter()
        .filter(|n| wanted.iter().any(|w| &w.name == *n))
        .cloned()
        .collect();
    for n in &before.names {
        // A name with no `written` entry was saved before a write that never happened (a crash
        // or a failed write): what is there is still the prior, not an owner's edit.
        if !exists
            || !before.written.contains_key(n)
            || released.contains(n)
            || !wanted.iter().any(|w| &w.name == n)
        {
            continue;
        }
        if !ours(n, current.get(n)) {
            tracing::warn!(server = %n, "mcp broker: its entry was changed here; this machine keeps that and stops using the broker for it (pooltime agent mcp use takes it back)");
            released.push(n.clone());
        }
    }
    let wanted: Vec<&Wanted> = wanted
        .into_iter()
        .filter(|w| !released.contains(&w.name))
        .collect();
    let names: Vec<String> = wanted.iter().map(|w| w.name.clone()).collect();
    let mut denied: Vec<String> = Vec::new();
    for w in &wanted {
        for u in deny_urls(&w.upstream) {
            if !denied.contains(&u) {
                denied.push(u);
            }
        }
    }
    // What each newly brokered name held, unless it was already the broker's.
    let mut prior = before.prior.clone();
    for n in names.iter().filter(|n| !before.names.contains(n)) {
        if let Some(x) = current.get(n) {
            if !is_broker_entry(x) {
                prior.insert(n.clone(), x.clone());
            }
        }
    }
    let mut during = Written {
        names: before.names.clone(),
        prior: prior.clone(),
        denied: before.denied.clone(),
        written: before.written.clone(),
        // New releases are saved only once the pass has written everything (below).
        released: before.released.clone(),
    };
    // `written` changes only once the write has happened (below): an entry recorded before it
    // would make a failed write look like the owner's edit on the next pass.
    for n in &names {
        if !during.names.contains(n) {
            during.names.push(n.clone());
        }
    }
    if during != before {
        save(place.state_dir, place.profile, &during)?;
    }

    let out =
        crate::claude_code::patch_json_keys(place.claude_json, 0o600, &[SERVERS_KEY], |top| {
            let servers = top
                .entry(SERVERS_KEY.to_owned())
                .or_insert_with(|| Value::Object(Map::new()));
            let Some(servers) = servers.as_object_mut() else {
                return false;
            };
            let mut changed = false;
            for n in before.names.iter().filter(|n| !names.contains(n)) {
                // Only an entry that is still ours; one the owner changed stays as it is.
                if released.contains(n) || !ours(n, servers.get(n)) {
                    continue;
                }
                match crate::fleet::agent::sync::unbroker_entry(n, prior.get(n), agreed) {
                    Some(x) => {
                        servers.insert(n.clone(), x);
                    }
                    None => {
                        servers.shift_remove(n);
                    }
                }
                changed = true;
            }
            for w in &wanted {
                let e = expect(&w.name);
                if servers.get(&w.name) != Some(&e) {
                    servers.insert(w.name.clone(), e);
                    changed = true;
                }
            }
            changed
        })?;
    anyhow::ensure!(
        out != WriteOutcome::GaveUp,
        ".claude.json kept changing; brokered MCP servers not written"
    );

    // Deny entries: ours are the ones this agent added; an identical one the owner had is theirs.
    let mut ours_now: Vec<String> = Vec::new();
    if place.settings.exists() || !denied.is_empty() {
        let out = crate::claude_code::patch_json(place.settings, |top| {
            ours_now.clear();
            let had_key = top.contains_key(DENIED_KEY);
            let list = top
                .entry(DENIED_KEY.to_owned())
                .or_insert_with(|| Value::Array(Vec::new()));
            let Some(list) = list.as_array_mut() else {
                return false;
            };
            let is = |v: &Value, u: &str| {
                v.as_object().is_some_and(|o| o.len() == 1)
                    && v.get("serverUrl").and_then(Value::as_str) == Some(u)
            };
            let n0 = list.len();
            list.retain(|v| {
                !before
                    .denied
                    .iter()
                    .any(|u| !denied.contains(u) && is(v, u))
            });
            let mut changed = list.len() != n0;
            for u in &denied {
                if list.iter().any(|v| is(v, u)) {
                    if before.denied.contains(u) {
                        ours_now.push(u.clone());
                    }
                } else {
                    list.push(json!({ "serverUrl": u }));
                    ours_now.push(u.clone());
                    changed = true;
                }
            }
            if list.is_empty() {
                top.shift_remove(DENIED_KEY);
                changed |= had_key && n0 > 0;
            }
            changed
        })?;
        anyhow::ensure!(
            out != WriteOutcome::GaveUp,
            "settings.json kept changing; MCP denials not written"
        );
    }

    prior.retain(|k, _| names.contains(k));
    let mut written = BTreeMap::new();
    for n in &names {
        written.insert(n.clone(), expect(n));
    }
    let after = Written {
        names: names.clone(),
        prior,
        denied: ours_now,
        written,
        released: released.clone(),
    };
    if after != during {
        save(place.state_dir, place.profile, &after)?;
    }
    Ok(Applied { names, released })
}

/// What `pooltime agent mcp header` prints for Claude Code: the fleet token as a bearer, but
/// only for a request to this agent's own fleet server's proxy (`server_url`, which Claude Code
/// puts in `CLAUDE_CODE_MCP_SERVER_URL`), so the helper can't be pointed elsewhere.
pub fn header_json(server: &str, token: &str, server_url: Option<&str>) -> Result<String> {
    let prefix = format!("{}{PROXY_PREFIX}", server.trim_end_matches('/'));
    match server_url {
        Some(u) if u.starts_with(&prefix) => {}
        Some(_) => anyhow::bail!("refused: CLAUDE_CODE_MCP_SERVER_URL is not this agent's fleet server proxy ({prefix}…)"),
        None => anyhow::bail!(
            "refused: CLAUDE_CODE_MCP_SERVER_URL is not set (this is Claude Code's headersHelper for brokered MCP servers)"
        ),
    }
    Ok(serde_json::to_string(
        &json!({ "Authorization": format!("Bearer {token}") }),
    )?)
}

/// The helper's refusals, for `pooltime agent mcp list` (Claude Code doesn't show them): one
/// line each, never a token, the file kept under [`HELPER_LOG_MAX`].
pub const HELPER_LOG: &str = "mcp-helper.log";
const HELPER_LOG_MAX: u64 = 64 << 10;

/// Append `reason` to the helper's log in `fleet_dir` (the older half dropped past the cap).
pub fn log_helper_refusal(fleet_dir: &Path, reason: &str) {
    use std::io::Write;
    let path = fleet_dir.join(HELPER_LOG);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > HELPER_LOG_MAX) {
        if let Ok(text) = std::fs::read_to_string(&path) {
            // The newer half of the lines (never cut inside a character).
            let lines: Vec<&str> = text.lines().collect();
            let mut keep = lines[lines.len() / 2..].join("\n");
            keep.push('\n');
            let _ = atomic_write(&path, keep.as_bytes(), 0o600);
        }
    }
    let line: String = reason
        .chars()
        .filter(|c| !c.is_control())
        .take(300)
        .collect();
    let when = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&path)
    {
        let _ = writeln!(f, "{when} {line}");
    }
}

use std::os::unix::fs::OpenOptionsExt;

/// The helper's last refusals (newest last), at most `n`.
pub fn helper_refusals(fleet_dir: &Path, n: usize) -> Vec<String> {
    let text = std::fs::read_to_string(fleet_dir.join(HELPER_LOG)).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..]
        .iter()
        .map(|l| (*l).to_owned())
        .collect()
}

/// Run an entry's `headersHelper` as Claude Code would (a shell, `CLAUDE_CODE_MCP_SERVER_URL`
/// set, stdout not a terminal) and say whether it gives an `Authorization` header. The header
/// itself is never returned or shown.
pub fn self_test(entry: &Value) -> std::result::Result<(), String> {
    let helper = entry
        .get("headersHelper")
        .and_then(Value::as_str)
        .ok_or("no headersHelper")?;
    let url = entry.get("url").and_then(Value::as_str).ok_or("no url")?;
    let out = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(helper)
        .env("CLAUDE_CODE_MCP_SERVER_URL", url)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("could not run it ({e})"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let last = err
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("");
        return Err(format!("it failed: {}", last.trim()));
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|_| "it printed no JSON")?;
    if v.get("Authorization")
        .and_then(Value::as_str)
        .is_some_and(|a| a.starts_with("Bearer "))
    {
        Ok(())
    } else {
        Err("it printed no Authorization header".into())
    }
}

/// The URLs installed plugins' MCP servers use (`plugins/cache/<market>/<plugin>/<version>/
/// .mcp.json`, either `{"mcpServers": {…}}` or the servers at the top), normalised, with the
/// plugin's name. A brokered URL none of them (nor the name's earlier entry) uses gets a
/// warning: its deny entry may not catch the server meant.
pub fn plugin_urls(config_dir: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let cache = config_dir.join("plugins").join("cache");
    let dirs = |p: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(p)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect()
    };
    for market in dirs(&cache) {
        for plugin in dirs(&market) {
            let name = plugin
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            for version in dirs(&plugin) {
                let Ok(b) = std::fs::read(version.join(".mcp.json")) else {
                    continue;
                };
                let Ok(v) = serde_json::from_slice::<Value>(&b) else {
                    continue;
                };
                let servers = v.get("mcpServers").unwrap_or(&v);
                for s in servers.as_object().into_iter().flat_map(|o| o.values()) {
                    if let Some(u) = s.get("url").and_then(Value::as_str).and_then(deny_url) {
                        let pair = (name.clone(), u);
                        if !out.contains(&pair) {
                            out.push(pair);
                        }
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place<'a>(d: &'a Path, cj: &'a Path, st: &'a Path) -> Place<'a> {
        Place {
            claude_json: cj,
            settings: st,
            state_dir: d,
            profile: "claude-personal",
        }
    }

    fn read(p: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
    }

    const HELPER: &str = "'/bin/pooltime' agent mcp header --fleet-dir '/f'";
    const SERVER: &str = "https://fleet.example.com";

    fn w(name: &str, upstream: &str) -> Wanted {
        Wanted {
            name: name.into(),
            upstream: upstream.into(),
        }
    }

    #[test]
    fn brokered_entries_replace_and_restore_and_deny_the_upstream() {
        let d = tempfile::tempdir().unwrap();
        let cj = d.path().join(".claude.json");
        let st = d.path().join("settings.json");
        let state = d.path().join("fleet");
        std::fs::write(
            &cj,
            r#"{"numStartups": 3, "mcpServers": {"ha": {"type": "http", "url": "https://ha.example.com/mcp"}, "other": {"command": "x"}}}"#,
        )
        .unwrap();
        std::fs::write(
            &st,
            r#"{"deniedMcpServers": [{"serverName": "mine"}], "model": "x"}"#,
        )
        .unwrap();
        let p = place(&state, &cj, &st);
        let wanted = vec![
            w("ha", "https://HA.example.com:443/mcp/"),
            w("slack", "https://mcp.slack.example/mcp"),
        ];
        let a = apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        assert_eq!(a.names, vec!["ha", "slack"]);
        let v = read(&cj);
        assert_eq!(v["numStartups"], 3, "the rest of the file is kept");
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        assert_eq!(
            v["mcpServers"]["ha"],
            json!({"type": "http", "url": "https://fleet.example.com/fleet/v1/mcp/claude-personal/ha", "headersHelper": HELPER})
        );
        assert!(is_broker_entry(&v["mcpServers"]["slack"]));
        assert!(
            !std::fs::read_to_string(&cj).unwrap().contains("Bearer"),
            "no token lands in .claude.json"
        );
        let s = read(&st);
        assert_eq!(
            s["deniedMcpServers"],
            json!([
                {"serverName": "mine"},
                {"serverUrl": "https://ha.example.com/mcp"},
                {"serverUrl": "https://ha.example.com/mcp/"},
                {"serverUrl": "https://HA.example.com:443/mcp/"},
                {"serverUrl": "https://mcp.slack.example/mcp"},
                {"serverUrl": "https://mcp.slack.example/mcp/"}
            ]),
            "normalised with and without a trailing slash, and as signed in"
        );
        assert_eq!(local_keys(&state, "claude-personal"), vec![DENIED_KEY]);

        // Idempotent.
        let before = std::fs::read(&cj).unwrap();
        apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        assert_eq!(std::fs::read(&cj).unwrap(), before);

        // ha stops being brokered (no sync opinion): its own entry comes back, its denial goes.
        apply(&p, SERVER, HELPER, &wanted[1..], None).unwrap();
        let v = read(&cj);
        assert_eq!(v["mcpServers"]["ha"]["url"], "https://ha.example.com/mcp");
        let s = read(&st);
        assert!(!s["deniedMcpServers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["serverUrl"].as_str().is_some_and(|u| u.contains("ha."))));

        // Nothing brokered: slack (which had no entry) goes; the owner's denial stays.
        assert!(apply(&p, SERVER, HELPER, &[], None)
            .unwrap()
            .names
            .is_empty());
        let v = read(&cj);
        assert!(v["mcpServers"].get("slack").is_none());
        assert_eq!(v["mcpServers"]["ha"]["url"], "https://ha.example.com/mcp");
        assert_eq!(
            read(&st)["deniedMcpServers"],
            json!([{"serverName": "mine"}])
        );
        assert!(local_keys(&state, "claude-personal").is_empty());
    }

    #[test]
    fn an_owners_identical_deny_entry_stays_theirs() {
        let d = tempfile::tempdir().unwrap();
        let (cj, st, state) = (
            d.path().join(".claude.json"),
            d.path().join("settings.json"),
            d.path().join("fleet"),
        );
        std::fs::write(
            &st,
            r#"{"deniedMcpServers": [{"serverUrl": "https://mcp.linear.example/mcp"}]}"#,
        )
        .unwrap();
        let p = place(&state, &cj, &st);
        let wanted = [w("linear", "https://mcp.linear.example/mcp")];
        apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        assert_eq!(
            read(&st)["deniedMcpServers"],
            json!([
                {"serverUrl": "https://mcp.linear.example/mcp"},
                {"serverUrl": "https://mcp.linear.example/mcp/"}
            ]),
            "not added twice"
        );
        apply(&p, SERVER, HELPER, &[], None).unwrap();
        assert_eq!(
            read(&st)["deniedMcpServers"],
            json!([{"serverUrl": "https://mcp.linear.example/mcp"}]),
            "the owner's own entry is never removed"
        );
    }

    #[test]
    fn an_owners_edit_while_brokered_is_kept_and_the_name_let_go() {
        let d = tempfile::tempdir().unwrap();
        let (cj, st, state) = (
            d.path().join(".claude.json"),
            d.path().join("settings.json"),
            d.path().join("fleet"),
        );
        let p = place(&state, &cj, &st);
        let wanted = [w("linear", "https://mcp.linear.example/mcp")];
        apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        let mine = json!({"type": "http", "url": "https://elsewhere.example/mcp", "timeout": 5});
        crate::claude_code::patch_json(&cj, |top| {
            top["mcpServers"]["linear"] = mine.clone();
            true
        })
        .unwrap();
        // Still brokered on the server: the edit stays, the name is let go here.
        let a = apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        assert!(a.names.is_empty());
        assert_eq!(a.released, vec!["linear"]);
        assert_eq!(read(&cj)["mcpServers"]["linear"], mine);
        assert!(read(&st).get(DENIED_KEY).is_none(), "its denial goes");
        // And stays let go on later passes.
        apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        assert_eq!(read(&cj)["mcpServers"]["linear"], mine);
        assert_eq!(released_here(&state, "claude-personal"), vec!["linear"]);

        // `agent mcp use` takes it back: the owner's entry becomes what is given back later.
        clear_released(&state, "claude-personal").unwrap();
        let a = apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        assert_eq!(a.names, vec!["linear"]);
        assert!(is_broker_entry(&read(&cj)["mcpServers"]["linear"]));
        apply(&p, SERVER, HELPER, &[], None).unwrap();
        assert_eq!(read(&cj)["mcpServers"]["linear"], mine);
    }

    #[test]
    fn a_new_helper_path_is_ours_not_an_owners_edit() {
        let d = tempfile::tempdir().unwrap();
        let (cj, st, state) = (
            d.path().join(".claude.json"),
            d.path().join("settings.json"),
            d.path().join("fleet"),
        );
        let p = place(&state, &cj, &st);
        let wanted = [w("linear", "https://mcp.linear.example/mcp")];
        apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        let a = apply(
            &p,
            SERVER,
            "'/other/pooltime' agent mcp header",
            &wanted,
            None,
        )
        .unwrap();
        assert_eq!(a.names, vec!["linear"]);
        assert!(a.released.is_empty());
    }

    #[test]
    fn a_url_that_cant_be_denied_exactly_is_not_brokered() {
        assert_eq!(deny_url("https://x.example/*"), None);
        assert_eq!(deny_url("http://x.example/mcp"), None);
        assert_eq!(
            deny_url("HTTPS://X.Example:443/mcp/?a=b#f"),
            None,
            "a fragment is refused"
        );
        assert_eq!(
            deny_url("HTTPS://X.Example:443/mcp/?a=b").as_deref(),
            Some("https://x.example/mcp")
        );
        let d = tempfile::tempdir().unwrap();
        let (cj, st, state) = (
            d.path().join(".claude.json"),
            d.path().join("settings.json"),
            d.path().join("fleet"),
        );
        let a = apply(
            &place(&state, &cj, &st),
            SERVER,
            HELPER,
            &[w("x", "https://x.example/*")],
            None,
        )
        .unwrap();
        assert!(a.names.is_empty());
    }

    #[test]
    fn the_header_is_only_given_for_this_fleet_servers_proxy() {
        let ok = header_json(
            "https://fleet.example.com/",
            "tok-1",
            Some("https://fleet.example.com/fleet/v1/mcp/claude-personal/slack"),
        )
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&ok).unwrap()["Authorization"],
            "Bearer tok-1"
        );
        let e = header_json(
            "https://fleet.example.com",
            "tok-1",
            Some("https://evil.example/fleet/v1/mcp/x/y"),
        )
        .unwrap_err();
        assert!(!format!("{e:#}").contains("tok-1"));
        assert!(header_json("https://fleet.example.com", "tok-1", None).is_err());
    }

    /// The state saved before the write names a new server; if that write then fails, the next
    /// pass brokers it instead of taking the prior entry for the owner's edit.
    #[cfg(unix)]
    #[test]
    fn a_failed_write_never_releases_a_new_name() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        std::fs::create_dir(&home).unwrap();
        let (cj, st, state) = (
            home.join(".claude.json"),
            home.join("settings.json"),
            d.path().join("fleet"),
        );
        std::fs::write(
            &cj,
            r#"{"mcpServers":{"linear":{"type":"http","url":"https://mcp.linear.example/mcp"}}}"#,
        )
        .unwrap();
        let p = place(&state, &cj, &st);
        let wanted = [w("linear", "https://mcp.linear.example/mcp")];
        // No temp file can be made beside .claude.json: the write fails after the pre-save.
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o500)).unwrap();
        let r = apply(&p, SERVER, HELPER, &wanted, None);
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        if r.is_ok() {
            return; // running as root: permissions don't stop the write
        }
        assert_eq!(
            read(&cj)["mcpServers"]["linear"]["url"],
            "https://mcp.linear.example/mcp"
        );

        let a = apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        assert!(a.released.is_empty());
        assert_eq!(a.names, vec!["linear"]);
        assert!(is_broker_entry(&read(&cj)["mcpServers"]["linear"]));
        // And the owner's entry is still what giving it back restores.
        apply(&p, SERVER, HELPER, &[], None).unwrap();
        assert_eq!(
            read(&cj)["mcpServers"]["linear"]["url"],
            "https://mcp.linear.example/mcp"
        );
    }

    #[test]
    fn the_same_deny_comparison_everywhere() {
        assert!(denied_by(
            "https://MCP.example.com:443/mcp/",
            "https://mcp.example.com/mcp"
        ));
        assert!(!denied_by(
            "https://mcp.example.com/other",
            "https://mcp.example.com/mcp"
        ));
        assert_eq!(
            deny_urls("https://x.example/mcp?t=1"),
            vec![
                "https://x.example/mcp",
                "https://x.example/mcp/",
                "https://x.example/mcp?t=1"
            ]
        );
        assert!(deny_urls("https://x.example/*").is_empty());
    }

    /// A pass that finds `.claude.json` half-written changes nothing and releases nothing; a
    /// missing one is just empty.
    #[test]
    fn an_unreadable_or_missing_claude_json_releases_nothing() {
        let d = tempfile::tempdir().unwrap();
        let (cj, st, state) = (
            d.path().join(".claude.json"),
            d.path().join("settings.json"),
            d.path().join("fleet"),
        );
        let p = place(&state, &cj, &st);
        let wanted = [
            w("linear", "https://mcp.linear.example/mcp"),
            w("slack", "https://mcp.slack.example/mcp"),
        ];
        apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        let state_before = std::fs::read(written_file(&state, "claude-personal")).unwrap();

        let whole = std::fs::read(&cj).unwrap();
        std::fs::write(&cj, &whole[..whole.len() / 2]).unwrap();
        assert!(apply(&p, SERVER, HELPER, &wanted, None).is_err());
        assert_eq!(
            std::fs::read(written_file(&state, "claude-personal")).unwrap(),
            state_before,
            "no state from a failed pass"
        );
        assert!(released_here(&state, "claude-personal").is_empty());

        std::fs::remove_file(&cj).unwrap();
        let a = apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        assert!(a.released.is_empty());
        assert_eq!(a.names, vec!["linear", "slack"]);
        assert!(is_broker_entry(&read(&cj)["mcpServers"]["slack"]));
        assert!(released_here(&state, "claude-personal").is_empty());
    }

    #[test]
    fn the_helper_log_is_trimmed_by_lines() {
        let d = tempfile::tempdir().unwrap();
        for i in 0..2000 {
            log_helper_refusal(d.path(), &format!("refusé: é{i}é ünïcode"));
        }
        let text = std::fs::read_to_string(d.path().join(HELPER_LOG)).unwrap();
        assert!(
            text.lines().all(|l| l.contains("refusé: é")),
            "whole lines only"
        );
        assert!(text.ends_with("é1999é ünïcode\n"));
    }

    #[test]
    fn helper_refusals_are_logged_capped_and_tokenless() {
        let d = tempfile::tempdir().unwrap();
        for i in 0..3000 {
            log_helper_refusal(d.path(), &format!("refused: reason {i}"));
        }
        let size = std::fs::metadata(d.path().join(HELPER_LOG)).unwrap().len();
        assert!(size <= HELPER_LOG_MAX + 200, "{size}");
        let last = helper_refusals(d.path(), 2);
        assert_eq!(last.len(), 2);
        assert!(last[1].ends_with("refused: reason 2999"));
    }

    #[test]
    fn self_test_runs_the_helper_as_claude_code_would() {
        let ok = json!({"url": "https://f.example/fleet/v1/mcp/p/n",
            "headersHelper": "test \"$CLAUDE_CODE_MCP_SERVER_URL\" = https://f.example/fleet/v1/mcp/p/n && echo '{\"Authorization\":\"Bearer x\"}'"});
        assert_eq!(self_test(&ok), Ok(()));
        let bad = json!({"url": "https://f.example/x", "headersHelper": "echo nope >&2; exit 1"});
        assert_eq!(self_test(&bad), Err("it failed: nope".into()));
    }

    #[test]
    fn plugin_urls_are_read_from_installed_plugins() {
        let d = tempfile::tempdir().unwrap();
        let v = d.path().join("plugins/cache/market/linear/abc");
        std::fs::create_dir_all(&v).unwrap();
        std::fs::write(
            v.join(".mcp.json"),
            r#"{"linear": {"type": "http", "url": "https://mcp.linear.example/mcp"}}"#,
        )
        .unwrap();
        let v = d.path().join("plugins/cache/market/slack/def");
        std::fs::create_dir_all(&v).unwrap();
        std::fs::write(
            v.join(".mcp.json"),
            r#"{"mcpServers": {"slack": {"type": "http", "url": "https://MCP.slack.example/mcp/"}}}"#,
        )
        .unwrap();
        let mut got = plugin_urls(d.path());
        got.sort();
        assert_eq!(
            got,
            vec![
                (
                    "linear".to_owned(),
                    "https://mcp.linear.example/mcp".to_owned()
                ),
                (
                    "slack".to_owned(),
                    "https://mcp.slack.example/mcp".to_owned()
                ),
            ]
        );
    }

    #[test]
    fn the_laptop_opts_out_by_default() {
        let c = BrokerConfig::default();
        assert!(c.enabled(MachineRole::Heavy));
        assert!(!c.enabled(MachineRole::Light));
        let on = BrokerConfig {
            mode: BrokerMode::On,
            ..Default::default()
        };
        assert!(on.enabled(MachineRole::Light));
    }
}
