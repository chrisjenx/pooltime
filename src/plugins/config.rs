//! `[plugins]` in `config.toml`: the session source, and one table per plugin with the host's
//! keys (`enabled`, `path`, `grant`, `secrets`, `restart`) and the plugin's own settings (every
//! other key, handed to the plugin in `initialize.config`).
//!
//! Rejected at load: bad names, unknown capabilities, secrets that are not references, and
//! settings that look like credentials (D9).

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Where the host gets sessions from (D4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SourceKind {
    /// The fleet server in this daemon, else the joined fleet, else local.
    #[default]
    Auto,
    FleetServer,
    View,
    Local,
}

impl SourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SourceKind::Auto => "auto",
            SourceKind::FleetServer => "fleet-server",
            SourceKind::View => "view",
            SourceKind::Local => "local",
        }
    }

    fn parse(s: &str) -> Result<SourceKind, String> {
        Ok(match s {
            "auto" => SourceKind::Auto,
            "fleet-server" => SourceKind::FleetServer,
            "view" => SourceKind::View,
            "local" => SourceKind::Local,
            _ => {
                return Err(format!(
                    "plugins.source must be \"auto\", \"fleet-server\", \"view\" or \"local\", not {s:?}"
                ))
            }
        })
    }
}

/// A secret by reference only: a file, or a macOS Keychain item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretRef {
    File(String),
    Keychain { service: String, account: String },
}

impl SecretRef {
    fn to_toml(&self) -> toml::Value {
        let mut t = toml::Table::new();
        match self {
            SecretRef::File(f) => {
                t.insert("file".into(), toml::Value::String(f.clone()));
            }
            SecretRef::Keychain { service, account } => {
                let mut k = toml::Table::new();
                k.insert("service".into(), toml::Value::String(service.clone()));
                k.insert("account".into(), toml::Value::String(account.clone()));
                t.insert("keychain".into(), toml::Value::Table(k));
            }
        }
        toml::Value::Table(t)
    }

    fn from_toml(plugin: &str, name: &str, v: &toml::Value) -> Result<SecretRef, String> {
        let not_ref = || {
            format!(
                "plugins.{plugin}.secrets.{name}: secrets must be references, \
                 `{{ file = \"~/path\" }}` or `{{ keychain = {{ service = \"…\", account = \"…\" }} }}`, \
                 never the value itself"
            )
        };
        let t = v.as_table().ok_or_else(not_ref)?;
        let s = |t: &toml::Table, k: &str| {
            t.get(k)
                .and_then(toml::Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
        };
        match (t.len(), t.get("file"), t.get("keychain")) {
            (1, Some(_), None) => s(t, "file").map(SecretRef::File).ok_or_else(not_ref),
            (1, None, Some(k)) => {
                let k = k.as_table().ok_or_else(not_ref)?;
                match (s(k, "service"), s(k, "account"), k.len()) {
                    (Some(service), Some(account), 2) => {
                        Ok(SecretRef::Keychain { service, account })
                    }
                    _ => Err(not_ref()),
                }
            }
            _ => Err(not_ref()),
        }
    }
}

/// One `[plugins.<name>]` table.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PluginEntry {
    pub enabled: bool,
    /// The directory with `plugin.toml`; `None` for a built-in.
    pub path: Option<PathBuf>,
    pub grant: Vec<String>,
    pub secrets: BTreeMap<String, SecretRef>,
    /// Reserved for the host; changing it restarts the plugin.
    pub restart: Option<toml::Value>,
    /// Everything else: the plugin's settings.
    pub settings: toml::Table,
}

impl PluginEntry {
    /// The settings as the JSON object `initialize.config` carries.
    pub fn settings_json(&self) -> Map<String, Value> {
        match serde_json::to_value(&self.settings) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        }
    }
}

/// `[plugins]`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "toml::Table", into = "toml::Table")]
pub struct PluginsCfg {
    pub source: SourceKind,
    pub entries: BTreeMap<String, PluginEntry>,
}

impl PluginsCfg {
    /// Nothing configured: `config.toml` gets no `[plugins]` table.
    pub fn is_empty(&self) -> bool {
        self.source == SourceKind::Auto && self.entries.is_empty()
    }

    /// The enabled plugins.
    pub fn enabled(&self) -> impl Iterator<Item = (&String, &PluginEntry)> {
        self.entries.iter().filter(|(_, e)| e.enabled)
    }
}

/// Prefixes of credentials that must never sit in a settings value.
const TOKEN_PREFIXES: &[&str] = &[
    "xoxb-",
    "xoxp-",
    "xapp-",
    "sk-",
    "ghp_",
    "github_pat_",
    "Bearer ",
];

fn looks_like_credential(s: &str) -> bool {
    let s = s.trim_start();
    TOKEN_PREFIXES.iter().any(|p| s.starts_with(p))
}

/// The first settings value (by dotted key) that looks like a credential.
fn credential_in(prefix: &str, v: &toml::Value) -> Option<String> {
    match v {
        toml::Value::String(s) if looks_like_credential(s) => Some(prefix.to_owned()),
        toml::Value::Array(a) => a
            .iter()
            .enumerate()
            .find_map(|(i, v)| credential_in(&format!("{prefix}[{i}]"), v)),
        toml::Value::Table(t) => t
            .iter()
            .find_map(|(k, v)| credential_in(&format!("{prefix}.{k}"), v)),
        _ => None,
    }
}

fn parse_entry(name: &str, t: toml::Table) -> Result<PluginEntry, String> {
    if !super::valid_name(name) || name == "source" {
        return Err(format!(
            "plugin name {name:?} is invalid: use 1-32 characters of a-z, 0-9 and `-`"
        ));
    }
    let mut e = PluginEntry::default();
    for (k, v) in t {
        let wrong = |what: &str| format!("plugins.{name}.{k} must be {what}");
        match k.as_str() {
            "enabled" => e.enabled = v.as_bool().ok_or_else(|| wrong("true or false"))?,
            "path" => {
                let p = v.as_str().ok_or_else(|| wrong("a directory"))?;
                e.path = Some(PathBuf::from(p));
            }
            "grant" => {
                let a = v
                    .as_array()
                    .ok_or_else(|| wrong("a list of capabilities"))?;
                for c in a {
                    let c = c.as_str().ok_or_else(|| wrong("a list of capabilities"))?;
                    if !pooltime_plugin::caps::ALL.contains(&c) {
                        return Err(format!(
                            "plugins.{name}.grant: unknown capability {c:?} (known: {})",
                            pooltime_plugin::caps::ALL.join(", ")
                        ));
                    }
                    if !e.grant.iter().any(|g| g == c) {
                        e.grant.push(c.to_owned());
                    }
                }
            }
            "secrets" => {
                let s = v
                    .as_table()
                    .ok_or_else(|| wrong("a table of secret references"))?;
                for (sn, sv) in s {
                    e.secrets
                        .insert(sn.clone(), SecretRef::from_toml(name, sn, sv)?);
                }
            }
            "restart" => e.restart = Some(v),
            _ => {
                if let Some(at) = credential_in(&k, &v) {
                    return Err(format!(
                        "plugins.{name}.{at} looks like a credential: put it in a file or the \
                         Keychain and reference it under [plugins.{name}.secrets]"
                    ));
                }
                e.settings.insert(k, v);
            }
        }
    }
    Ok(e)
}

impl TryFrom<toml::Table> for PluginsCfg {
    type Error = String;

    fn try_from(t: toml::Table) -> Result<Self, String> {
        let mut cfg = PluginsCfg::default();
        for (k, v) in t {
            if k == "source" {
                let s = v
                    .as_str()
                    .ok_or("plugins.source must be a string".to_owned())?;
                cfg.source = SourceKind::parse(s)?;
                continue;
            }
            let toml::Value::Table(entry) = v else {
                return Err(format!(
                    "plugins.{k} must be a table ([plugins.{k}]); plugin settings go inside it"
                ));
            };
            cfg.entries.insert(k.clone(), parse_entry(&k, entry)?);
        }
        Ok(cfg)
    }
}

impl From<PluginsCfg> for toml::Table {
    fn from(cfg: PluginsCfg) -> toml::Table {
        let mut t = toml::Table::new();
        if cfg.source != SourceKind::Auto {
            t.insert("source".into(), cfg.source.as_str().into());
        }
        for (name, e) in cfg.entries {
            let mut p = toml::Table::new();
            p.insert("enabled".into(), e.enabled.into());
            if let Some(path) = e.path {
                p.insert(
                    "path".into(),
                    toml::Value::String(path.to_string_lossy().into_owned()),
                );
            }
            p.insert(
                "grant".into(),
                toml::Value::Array(e.grant.into_iter().map(toml::Value::String).collect()),
            );
            if let Some(r) = e.restart {
                p.insert("restart".into(), r);
            }
            for (k, v) in e.settings {
                p.insert(k, v);
            }
            if !e.secrets.is_empty() {
                let s: toml::Table = e
                    .secrets
                    .iter()
                    .map(|(k, r)| (k.clone(), r.to_toml()))
                    .collect();
                p.insert("secrets".into(), toml::Value::Table(s));
            }
            t.insert(name, toml::Value::Table(p));
        }
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Paths};

    fn parse(s: &str) -> Result<PluginsCfg, String> {
        let t: toml::Table = toml::from_str(s).map_err(|e| e.to_string())?;
        PluginsCfg::try_from(t)
    }

    const FULL: &str = r#"
source = "local"

[session-log]
enabled = true
path = "/Users/me/plugins/session-log"
grant = ["sessions:read", "sessions:peek"]
some_setting = "passed on"
limits = { max = 3, names = ["a", "b"] }

[session-log.secrets]
api_key = { file = "~/.config/session-log/key" }
other = { keychain = { service = "session-log", account = "api" } }
"#;

    #[test]
    fn parses_host_keys_settings_and_secret_refs() {
        let cfg = parse(FULL).unwrap();
        assert_eq!(cfg.source, SourceKind::Local);
        let e = &cfg.entries["session-log"];
        assert!(e.enabled);
        assert_eq!(
            e.path.as_deref(),
            Some(std::path::Path::new("/Users/me/plugins/session-log"))
        );
        assert_eq!(e.grant, ["sessions:read", "sessions:peek"]);
        assert_eq!(
            e.secrets["api_key"],
            SecretRef::File("~/.config/session-log/key".into())
        );
        assert_eq!(
            e.secrets["other"],
            SecretRef::Keychain {
                service: "session-log".into(),
                account: "api".into()
            }
        );
        let s = e.settings_json();
        let mut keys: Vec<_> = s.keys().collect();
        keys.sort();
        assert_eq!(keys, ["limits", "some_setting"]);
        assert_eq!(s["limits"]["names"][1], "b");
    }

    #[test]
    fn round_trips_through_config_toml() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let text = format!("[plugins]\n{}", FULL.replace("\n[", "\n[plugins."));
        std::fs::write(&paths.config, text).unwrap();
        let cfg = Config::load_file(&paths).unwrap();
        assert_eq!(cfg.plugins, parse(FULL).unwrap());
        cfg.save(&paths).unwrap();
        assert_eq!(Config::load_file(&paths).unwrap(), cfg);
    }

    #[test]
    fn nothing_configured_writes_no_plugins_table() {
        let s = toml::to_string_pretty(&Config::default()).unwrap();
        assert!(!s.contains("[plugins"), "{s}");
        let c: Config = toml::from_str("port = 4000").unwrap();
        assert!(c.plugins.is_empty());
    }

    #[test]
    fn debug_keeps_working() {
        let c = Config {
            plugins: parse(FULL).unwrap(),
            ..Config::default()
        };
        let d = format!("{c:?}");
        assert!(d.contains("session-log"), "{d}");
    }

    #[test]
    fn rejects_bad_names_and_unknown_capabilities() {
        for (bad, want) in [
            ("[Slack]\nenabled = true", "invalid"),
            ("[a_b]\nenabled = true", "invalid"),
            (
                "[x]\ngrant = [\"sessions:everything\"]",
                "unknown capability",
            ),
            ("source = \"cloud\"", "plugins.source"),
            ("x = 1", "must be a table"),
            ("[x]\nenabled = \"yes\"", "true or false"),
        ] {
            let e = parse(bad).unwrap_err();
            assert!(e.contains(want), "{bad}: {e}");
        }
    }

    #[test]
    fn secrets_must_be_references() {
        for bad in [
            "[x.secrets]\ntoken = \"xoxb-FAKE\"",
            "[x.secrets]\ntoken = \"plain words\"",
            "[x.secrets]\ntoken = { value = \"v\" }",
            "[x.secrets]\ntoken = { file = \"\" }",
            "[x.secrets]\ntoken = { file = \"/a\", keychain = { service = \"s\", account = \"a\" } }",
            "[x.secrets]\ntoken = { keychain = { service = \"s\" } }",
        ] {
            let e = parse(bad).unwrap_err();
            assert!(e.contains("must be references"), "{bad}: {e}");
            assert!(!e.contains("FAKE"), "the value is not echoed: {e}");
        }
    }

    #[test]
    fn settings_that_look_like_credentials_are_rejected() {
        for bad in [
            "[x]\ntoken = \"xoxb-FAKE\"",
            "[x]\nkey = \"sk-FAKE\"",
            "[x]\ngh = \"ghp_FAKE\"",
            "[x]\ngh = \"github_pat_FAKE\"",
            "[x]\napp = \"xapp-FAKE\"",
            "[x]\nuser = \"xoxp-FAKE\"",
            "[x]\nauth = \"Bearer FAKE\"",
            "[x]\nnested = { deep = [\"ok\", \"xoxb-FAKE\"] }",
        ] {
            let e = parse(bad).unwrap_err();
            assert!(e.contains("looks like a credential"), "{bad}: {e}");
            assert!(!e.contains("FAKE"), "the value is not echoed: {e}");
        }
        assert!(parse("[x]\nname = \"task-runner\"\nnote = \"ask- me\"").is_ok());
    }

    #[test]
    fn a_bad_plugins_table_fails_config_load_with_its_reason() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        std::fs::write(&paths.config, "[plugins.x]\ntoken = \"xoxb-FAKE\"\n").unwrap();
        let e = format!("{:#}", Config::load_file(&paths).unwrap_err());
        assert!(e.contains("looks like a credential"), "{e}");
    }
}
