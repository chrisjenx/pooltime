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

/// What the agent wrote: the names it points at the broker, what each held before, and the
/// upstream URLs it denied.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Written {
    names: Vec<String>,
    prior: BTreeMap<String, Value>,
    denied: Vec<String>,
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

/// Point exactly `wanted` at the broker (`server`'s proxy, authenticated by `helper`) in the
/// profile at `place`, and undo it for names pointed there earlier and no longer wanted. The
/// names now pointed at the broker. The state file is saved (old and new together) before any
/// profile file changes, so what an entry held before is never lost.
pub fn apply(place: &Place, server: &str, helper: &str, wanted: &[Wanted]) -> Result<Vec<String>> {
    let wanted: Vec<&Wanted> = wanted.iter().filter(|w| valid_name(&w.name)).collect();
    let before = load(place.state_dir, place.profile);
    if wanted.is_empty() && before == Written::default() {
        return Ok(Vec::new());
    }
    let names: Vec<String> = wanted.iter().map(|w| w.name.clone()).collect();
    let mut denied: Vec<String> = Vec::new();
    for w in &wanted {
        for u in deny_forms(&w.upstream) {
            if !denied.contains(&u) {
                denied.push(u);
            }
        }
    }
    // What each newly brokered name held, unless it was already the broker's.
    let current = crate::claude_code::read_top_key(place.claude_json, SERVERS_KEY);
    let mut prior = before.prior.clone();
    for n in names.iter().filter(|n| !before.names.contains(n)) {
        if let Some(x) = current.as_ref().and_then(|s| s.get(n)) {
            if !is_broker_entry(x) {
                prior.insert(n.clone(), x.clone());
            }
        }
    }
    let mut during = Written {
        names: before.names.clone(),
        prior: prior.clone(),
        denied: before.denied.clone(),
    };
    for n in &names {
        if !during.names.contains(n) {
            during.names.push(n.clone());
        }
    }
    for u in &denied {
        if !during.denied.contains(u) {
            during.denied.push(u.clone());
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
                // Only an entry that is still the broker's; one the owner changed stays.
                if servers.get(n).is_some_and(is_broker_entry) {
                    match prior.get(n) {
                        Some(x) => {
                            servers.insert(n.clone(), x.clone());
                        }
                        None => {
                            servers.shift_remove(n);
                        }
                    }
                    changed = true;
                }
            }
            for w in &wanted {
                let e = entry(&broker_url(server, place.profile, &w.name), helper);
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

    if place.settings.exists() || !denied.is_empty() {
        let out = crate::claude_code::patch_json(place.settings, |top| {
            let list = top
                .entry(DENIED_KEY.to_owned())
                .or_insert_with(|| Value::Array(Vec::new()));
            let Some(list) = list.as_array_mut() else {
                return false;
            };
            let n0 = list.len();
            let ours = |v: &Value, set: &[String]| {
                v.as_object().is_some_and(|o| o.len() == 1)
                    && v.get("serverUrl")
                        .and_then(Value::as_str)
                        .is_some_and(|u| set.iter().any(|d| d == u))
            };
            let stale: Vec<String> = before
                .denied
                .iter()
                .filter(|u| !denied.contains(u))
                .cloned()
                .collect();
            list.retain(|v| !ours(v, &stale));
            let mut changed = list.len() != n0;
            for u in &denied {
                if !list.iter().any(|v| ours(v, std::slice::from_ref(u))) {
                    list.push(json!({ "serverUrl": u }));
                    changed = true;
                }
            }
            if list.is_empty() {
                top.shift_remove(DENIED_KEY);
            }
            changed
        })?;
        anyhow::ensure!(
            out != WriteOutcome::GaveUp,
            "settings.json kept changing; MCP denials not written"
        );
    }

    prior.retain(|k, _| names.contains(k));
    let after = Written {
        names: names.clone(),
        prior,
        denied,
    };
    if after != during {
        save(place.state_dir, place.profile, &after)?;
    }
    Ok(names)
}

/// The spellings of `url` a deny entry lists: as given, and with or without a trailing slash
/// (Claude Code treats those as one endpoint; a deny entry matches the text).
fn deny_forms(url: &str) -> Vec<String> {
    let base = url.trim_end_matches('/');
    let mut v = vec![url.to_owned()];
    for f in [base.to_owned(), format!("{base}/")] {
        if !v.contains(&f) {
            v.push(f);
        }
    }
    v
}

/// What `pooltime agent mcp header` prints for Claude Code: the fleet token as a bearer, but
/// only for a request to this agent's own fleet server's proxy (`server_url`, which Claude Code
/// puts in `CLAUDE_CODE_MCP_SERVER_URL`), so the helper can't be pointed elsewhere.
pub fn header_json(server: &str, token: &str, server_url: Option<&str>) -> Result<String> {
    let prefix = format!("{}{PROXY_PREFIX}", server.trim_end_matches('/'));
    match server_url {
        Some(u) if u.starts_with(&prefix) => {}
        Some(_) => anyhow::bail!("this helper only answers for {prefix}…"),
        None => anyhow::bail!(
            "this is Claude Code's headersHelper for brokered MCP servers (CLAUDE_CODE_MCP_SERVER_URL is not set)"
        ),
    }
    Ok(serde_json::to_string(
        &json!({ "Authorization": format!("Bearer {token}") }),
    )?)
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
            Wanted {
                name: "ha".into(),
                upstream: "https://ha.example.com/mcp".into(),
            },
            Wanted {
                name: "slack".into(),
                upstream: "https://mcp.slack.example/mcp".into(),
            },
        ];
        let helper = "'/bin/pooltime' agent mcp header --fleet-dir '/f'";
        let names = apply(&p, "https://fleet.example.com", helper, &wanted).unwrap();
        assert_eq!(names, vec!["ha", "slack"]);
        let v = read(&cj);
        assert_eq!(v["numStartups"], 3, "the rest of the file is kept");
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        assert_eq!(
            v["mcpServers"]["ha"],
            json!({"type": "http", "url": "https://fleet.example.com/fleet/v1/mcp/claude-personal/ha", "headersHelper": helper})
        );
        assert!(is_broker_entry(&v["mcpServers"]["slack"]));
        let text = std::fs::read_to_string(&cj).unwrap();
        assert!(!text.contains("Bearer"), "no token lands in .claude.json");
        let s = read(&st);
        let denied = s["deniedMcpServers"].as_array().unwrap();
        assert!(denied.contains(&json!({"serverName": "mine"})));
        assert!(denied.contains(&json!({"serverUrl": "https://mcp.slack.example/mcp"})));
        assert!(denied.contains(&json!({"serverUrl": "https://ha.example.com/mcp/"})));
        assert_eq!(local_keys(&state, "claude-personal"), vec![DENIED_KEY]);

        // Idempotent.
        let before = std::fs::read(&cj).unwrap();
        apply(&p, "https://fleet.example.com", helper, &wanted).unwrap();
        assert_eq!(std::fs::read(&cj).unwrap(), before);

        // ha stops being brokered: its own entry comes back, its denial goes.
        apply(&p, "https://fleet.example.com", helper, &wanted[1..]).unwrap();
        let v = read(&cj);
        assert_eq!(v["mcpServers"]["ha"]["url"], "https://ha.example.com/mcp");
        let s = read(&st);
        let denied = s["deniedMcpServers"].as_array().unwrap();
        assert!(!denied
            .iter()
            .any(|d| d["serverUrl"].as_str().is_some_and(|u| u.contains("ha."))));

        // Nothing brokered: slack (which had no entry) goes; the owner's denial stays.
        assert!(apply(&p, "https://fleet.example.com", helper, &[])
            .unwrap()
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
    fn an_entry_the_owner_changed_is_left_alone() {
        let d = tempfile::tempdir().unwrap();
        let cj = d.path().join(".claude.json");
        let st = d.path().join("settings.json");
        let state = d.path().join("fleet");
        let p = place(&state, &cj, &st);
        let w = [Wanted {
            name: "linear".into(),
            upstream: "https://mcp.linear.example/mcp".into(),
        }];
        apply(&p, "https://f.example", "h", &w).unwrap();
        crate::claude_code::patch_json(&cj, |top| {
            top["mcpServers"]["linear"] =
                json!({"type": "http", "url": "https://elsewhere.example"});
            true
        })
        .unwrap();
        apply(&p, "https://f.example", "h", &[]).unwrap();
        assert_eq!(
            read(&cj)["mcpServers"]["linear"]["url"],
            "https://elsewhere.example"
        );
        assert!(!st.exists() || read(&st).get(DENIED_KEY).is_none());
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
        assert!(header_json(
            "https://fleet.example.com",
            "tok-1",
            Some("https://evil.example/fleet/v1/mcp/x/y")
        )
        .is_err());
        assert!(header_json("https://fleet.example.com", "tok-1", None).is_err());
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
