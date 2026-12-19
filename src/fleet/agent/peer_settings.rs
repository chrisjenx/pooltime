//! `"crossSessionInbound": "accept"` in the default profile's `settings.json` while peers are on.
//!
//! Claude Code holds a cross-session message whose sender's permission mode differs from the
//! receiver's, unless the profile's settings say `accept`. Only our own sessions message each
//! other through the fleet, and the owner chose `accept`. Like `sync::apply_secrets`, what we do
//! is recorded in a state file before the settings change, and undone (only if the value is still
//! ours) when peers go off. A different value the owner set is never touched.

use std::path::Path;

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::fsutil::{atomic_write, WriteOutcome};

/// The settings key; machine-local for config sync while peers are on.
pub const LOCAL_KEY: &str = "crossSessionInbound";
const ACCEPT: &str = "accept";

/// What [`apply`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsOutcome {
    /// The key now says `accept` (we wrote it).
    Written,
    /// Nothing to do (already `accept`, or off and nothing of ours to undo).
    Unchanged,
    /// Peers are off: the prior value is back (or the key is gone).
    Restored,
    /// The owner set another value; it stays. Carries the value as text.
    OwnerValueKept(String),
}

/// What we recorded before writing: that we wrote `accept`, and the value it replaced.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Recorded {
    wrote: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prior: Option<Value>,
}

fn load(state: &Path) -> Recorded {
    std::fs::read(state)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save(state: &Path, r: &Recorded) -> Result<()> {
    if let Some(dir) = state.parent() {
        crate::fsutil::create_private_dir(dir)?;
    }
    atomic_write(state, &serde_json::to_vec(r)?, 0o600)?;
    Ok(())
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn is_accept(v: &Value) -> bool {
    v.as_str() == Some(ACCEPT)
}

/// Set `"crossSessionInbound": "accept"` in the default profile's settings.json when `on`, with
/// the prior value recorded in `state` (`<fleet dir>/peer-settings-<profile>.json`) before the
/// write. When off: restore the recorded prior value (or remove the key) only if the current
/// value is still `accept` and we wrote it. An owner-set different value is left alone.
pub fn apply(settings: &Path, state: &Path, on: bool) -> Result<SettingsOutcome> {
    // A file we can't read is an error, never taken for empty.
    let current = crate::claude_code::read_top_key_checked(settings, LOCAL_KEY)?;
    let rec = load(state);
    if on {
        match current {
            Some(v) if is_accept(&v) => Ok(SettingsOutcome::Unchanged),
            Some(v) => {
                // Whatever we wrote is gone: the owner's value stands, and is not ours to undo.
                if rec.wrote {
                    save(state, &Recorded::default())?;
                }
                Ok(SettingsOutcome::OwnerValueKept(text(&v)))
            }
            None => {
                save(
                    state,
                    &Recorded {
                        wrote: true,
                        prior: None,
                    },
                )?;
                write_key(settings, Some(Value::String(ACCEPT.into())))?;
                Ok(SettingsOutcome::Written)
            }
        }
    } else {
        if !rec.wrote {
            return Ok(SettingsOutcome::Unchanged);
        }
        let outcome = match current {
            Some(v) if is_accept(&v) => {
                write_key(settings, rec.prior.clone())?;
                SettingsOutcome::Restored
            }
            Some(v) => SettingsOutcome::OwnerValueKept(text(&v)),
            None => SettingsOutcome::Unchanged,
        };
        save(state, &Recorded::default())?;
        Ok(outcome)
    }
}

/// Set the key to `value`, or remove it for `None`.
fn write_key(settings: &Path, value: Option<Value>) -> Result<()> {
    let out = crate::claude_code::patch_json(settings, |top| match &value {
        Some(v) => {
            if top.get(LOCAL_KEY) == Some(v) {
                false
            } else {
                top.insert(LOCAL_KEY.to_owned(), v.clone());
                true
            }
        }
        None => top.shift_remove(LOCAL_KEY).is_some(),
    })?;
    ensure!(
        out != WriteOutcome::GaveUp,
        "settings.json kept changing; {LOCAL_KEY} not updated"
    );
    Ok(())
}

/// The dotted settings keys config sync keeps on this machine because of this module.
pub fn local_keys(on: bool) -> Vec<String> {
    if on {
        vec![LOCAL_KEY.to_owned()]
    } else {
        Vec::new()
    }
}

/// Whether the key is written here: `[peers]` on, the profile among the peered ones, macOS.
pub fn wanted(peers: &super::config::PeersConfig, profile: &str, os: &str) -> bool {
    peers.enabled && os == "macos" && peers.wants_profile(profile)
}

/// The `agent doctor` line for the key (read only): what the settings hold and what the agent
/// will do.
pub fn describe(settings: &Path) -> String {
    match crate::claude_code::read_top_key_checked(settings, LOCAL_KEY) {
        Ok(Some(v)) if is_accept(&v) => format!("{LOCAL_KEY}: accept"),
        Ok(Some(v)) => format!("{LOCAL_KEY}: owner value kept: {}", text(&v)),
        Ok(None) => format!("{LOCAL_KEY}: not set yet (the agent writes accept)"),
        Err(e) => format!("{LOCAL_KEY}: settings unreadable: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fx {
        _t: tempfile::TempDir,
        settings: std::path::PathBuf,
        state: std::path::PathBuf,
    }

    fn fx(settings: Option<&str>) -> Fx {
        let t = tempfile::tempdir().unwrap();
        let settings_path = t.path().join(".claude-personal/settings.json");
        std::fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
        if let Some(s) = settings {
            std::fs::write(&settings_path, s).unwrap();
        }
        Fx {
            state: t.path().join("fleet/peer-settings-claude-personal.json"),
            settings: settings_path,
            _t: t,
        }
    }

    fn json(p: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
    }

    #[test]
    fn writes_accept_and_records_absent_prior() {
        let f = fx(Some(r#"{"theme":"dark"}"#));
        assert_eq!(
            apply(&f.settings, &f.state, true).unwrap(),
            SettingsOutcome::Written
        );
        assert_eq!(json(&f.settings)["crossSessionInbound"], "accept");
        let rec = load(&f.state);
        assert!(rec.wrote && rec.prior.is_none());
        assert_eq!(
            apply(&f.settings, &f.state, true).unwrap(),
            SettingsOutcome::Unchanged
        );
        // No settings file at all: created.
        let g = fx(None);
        assert_eq!(
            apply(&g.settings, &g.state, true).unwrap(),
            SettingsOutcome::Written
        );
        assert_eq!(json(&g.settings)["crossSessionInbound"], "accept");
    }

    #[test]
    fn restores_prior_value_when_turned_off() {
        let f = fx(Some(r#"{"theme":"dark"}"#));
        apply(&f.settings, &f.state, true).unwrap();
        assert_eq!(
            apply(&f.settings, &f.state, false).unwrap(),
            SettingsOutcome::Restored
        );
        assert_eq!(json(&f.settings), serde_json::json!({"theme": "dark"}));
        assert!(!load(&f.state).wrote);
        assert_eq!(
            apply(&f.settings, &f.state, false).unwrap(),
            SettingsOutcome::Unchanged
        );
        // A recorded prior value comes back.
        let g = fx(Some(r#"{"crossSessionInbound":"accept"}"#));
        save(
            &g.state,
            &Recorded {
                wrote: true,
                prior: Some("ask".into()),
            },
        )
        .unwrap();
        assert_eq!(
            apply(&g.settings, &g.state, false).unwrap(),
            SettingsOutcome::Restored
        );
        assert_eq!(json(&g.settings)["crossSessionInbound"], "ask");
        // An accept the owner set themselves is not ours to remove.
        let h = fx(Some(r#"{"crossSessionInbound":"accept"}"#));
        assert_eq!(
            apply(&h.settings, &h.state, true).unwrap(),
            SettingsOutcome::Unchanged
        );
        assert_eq!(
            apply(&h.settings, &h.state, false).unwrap(),
            SettingsOutcome::Unchanged
        );
        assert_eq!(json(&h.settings)["crossSessionInbound"], "accept");
    }

    #[test]
    fn leaves_owner_value_alone() {
        let f = fx(Some(r#"{"crossSessionInbound":"hold"}"#));
        let before = std::fs::read(&f.settings).unwrap();
        assert_eq!(
            apply(&f.settings, &f.state, true).unwrap(),
            SettingsOutcome::OwnerValueKept("hold".into())
        );
        assert_eq!(std::fs::read(&f.settings).unwrap(), before);
        assert!(!load(&f.state).wrote);
        assert_eq!(
            apply(&f.settings, &f.state, false).unwrap(),
            SettingsOutcome::Unchanged
        );
        assert_eq!(std::fs::read(&f.settings).unwrap(), before);
        // The owner changes the value after we wrote ours: it stays through turning off.
        let g = fx(Some("{}"));
        apply(&g.settings, &g.state, true).unwrap();
        std::fs::write(&g.settings, r#"{"crossSessionInbound":"hold"}"#).unwrap();
        assert_eq!(
            apply(&g.settings, &g.state, false).unwrap(),
            SettingsOutcome::OwnerValueKept("hold".into())
        );
        assert_eq!(json(&g.settings)["crossSessionInbound"], "hold");
        assert!(!load(&g.state).wrote);
    }

    #[test]
    fn keeps_other_keys_and_order() {
        let f = fx(Some(r#"{"z":1,"theme":"dark","env":{"A":"1"},"a":[1,2]}"#));
        apply(&f.settings, &f.state, true).unwrap();
        let t = std::fs::read_to_string(&f.settings).unwrap();
        let keys: Vec<String> = json(&f.settings)
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys, ["z", "theme", "env", "a", "crossSessionInbound"]);
        assert!(t.ends_with("}\n"));
        apply(&f.settings, &f.state, false).unwrap();
        let keys: Vec<String> = json(&f.settings)
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys, ["z", "theme", "env", "a"]);
        assert_eq!(json(&f.settings)["env"]["A"], "1");
    }

    #[test]
    fn a_broken_settings_file_is_an_error_and_untouched() {
        let f = fx(Some("{not json"));
        assert!(apply(&f.settings, &f.state, true).is_err());
        assert_eq!(std::fs::read_to_string(&f.settings).unwrap(), "{not json");
    }

    #[test]
    fn wanted_follows_the_peers_filter_and_os() {
        let mut p = crate::fleet::agent::config::PeersConfig::default();
        assert!(wanted(&p, "claude-personal", "macos"));
        assert!(!wanted(&p, "claude-personal", "linux"));
        p.profiles = vec!["claude-work".into()];
        assert!(!wanted(&p, "claude-personal", "macos"));
        p.profiles.clear();
        p.enabled = false;
        assert!(!wanted(&p, "claude-personal", "macos"));
    }

    #[test]
    fn describe_names_what_the_settings_hold() {
        let f = fx(Some("{}"));
        assert!(describe(&f.settings).contains("not set yet"));
        apply(&f.settings, &f.state, true).unwrap();
        assert_eq!(describe(&f.settings), "crossSessionInbound: accept");
        let g = fx(Some(r#"{"crossSessionInbound":"hold"}"#));
        assert_eq!(
            describe(&g.settings),
            "crossSessionInbound: owner value kept: hold"
        );
    }
}
