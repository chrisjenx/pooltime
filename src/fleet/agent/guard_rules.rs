//! Which of the profiles this agent serves have their guard rules (`secrets::guard`) kept
//! current by updates, and what doctor says about it. The agent's pass itself is
//! `runner::keep_guard_rules`: [`guard::refresh_file`] on each profile that is [`kept`].

use std::path::{Path, PathBuf};

use super::config::AgentConfig;
use super::doctor::Check;
use super::profiles::{pool_endpoints, pooled};
use crate::secrets::guard;

/// Lines of what updates did that doctor shows.
const SHOWN: usize = 3;

/// The pools a profile can use: those the agent knows, and those `connect --remote` pointed a
/// profile here at.
pub fn endpoints(cfg: &AgentConfig, pooltime_home: &Path) -> Vec<String> {
    let remote = crate::claude_code::remote::records(&crate::config::Paths::under(pooltime_home));
    let mut all = pool_endpoints(cfg, pooltime_home);
    all.extend(remote.into_iter().map(|r| r.base_url));
    all
}

/// Whether pooltime's guard rules are this profile's business: the agent's default profile (the
/// one it writes to), or one that uses the pool (`endpoints`). A profile the agent only shows
/// gets nothing unasked, guard rules there or not.
pub fn kept(dir: &Path, default: bool, endpoints: &[String]) -> bool {
    default || pooled(&dir.join("settings.json"), endpoints)
}

/// The profiles the agent's service serves (`AgentConfig::profile_dirs`, never from the
/// caller's `CLAUDE_CONFIG_DIR`), each with whether it is [`kept`].
pub fn served(cfg: &AgentConfig, fleet_dir: &Path) -> Vec<(PathBuf, bool)> {
    // The fleet dir is `<pooltime home>/fleet`.
    let endpoints = endpoints(cfg, fleet_dir.parent().unwrap_or(fleet_dir));
    cfg.profile_dirs(None)
        .into_iter()
        .enumerate()
        .map(|(i, d)| {
            let k = kept(&d, i == 0, &endpoints);
            (d, k)
        })
        .collect()
}

/// Doctor's lines on what updates did in each served profile with the guard, and on the
/// profiles they leave alone.
/// Reads files only.
pub fn checks(served: &[(PathBuf, bool)]) -> Vec<Check> {
    let mut out = Vec::new();
    for (dir, kept) in served {
        let file = dir.join("settings.json");
        // Settings that can't be read are the guard rules' own check's to report.
        let Ok(top) = guard::read(&file).map(Option::unwrap_or_default) else {
            continue;
        };
        let none = guard::status(&top).have == 0;
        if !kept {
            out.push(Check::ok(format!(
                "deploy keys: {}guard rules in {}: left as they are (not the agent's default \
                 profile, and it doesn't use the pool)",
                if none { "no " } else { "" },
                file.display()
            )));
            continue;
        }
        if none {
            continue;
        }
        let at = format!("deploy keys: guard rules in {}", file.display());
        let said = guard::history(&top);
        for l in &said[said.len().saturating_sub(SHOWN)..] {
            out.push(Check::ok(format!("{at}: {l}")));
        }
        let gone = guard::removed(&top);
        if !gone.is_empty() {
            out.push(Check::ok(format!(
                "{at}: {} removed here, so updates leave them out (pooltime secrets guard puts \
                 them back): {}",
                gone.len(),
                gone.join(", ")
            )));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::doctor::Mark;
    use super::*;
    use crate::secrets::guard::tests::BY;
    use serde_json::{json, Value};

    const URL: &str = "http://127.0.0.1:3460";
    const NEWEST: &str = "pooltime agent set --fleet-login";

    fn edit(dir: &Path, f: impl FnOnce(&mut Value)) {
        let file = dir.join("settings.json");
        let mut v = Value::Object(guard::read(&file).unwrap().unwrap_or_default());
        f(&mut v);
        std::fs::write(&file, v.to_string()).unwrap();
    }

    fn drop_newest(dir: &Path) {
        edit(dir, |v| {
            let l = v["autoMode"]["soft_deny"].as_array_mut().unwrap();
            l.retain(|r| !r.as_str().unwrap().contains(NEWEST));
        });
    }

    #[test]
    fn only_the_default_profile_and_pooled_ones_are_kept_current() {
        let d = tempfile::tempdir().unwrap();
        guard::install(&d.path().join("settings.json")).unwrap();
        let ends = [URL.to_owned()];
        assert!(kept(d.path(), true, &ends));
        assert!(!kept(d.path(), false, &ends));
        edit(d.path(), |v| v["env"] = json!({"ANTHROPIC_BASE_URL": URL}));
        assert!(kept(d.path(), false, &ends));
    }

    #[test]
    fn doctor_says_what_was_added_and_what_stays_out() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("settings.json");
        let texts = |kept| -> Vec<String> {
            checks(&[(d.path().to_path_buf(), kept)])
                .into_iter()
                .inspect(|c| assert_eq!(c.mark, Mark::Ok))
                .map(|c| c.text)
                .collect()
        };
        assert!(texts(true).is_empty(), "no guard");
        assert!(texts(false)[0].contains("no guard rules in"));
        guard::install(&file).unwrap();
        drop_newest(d.path());
        // As a pooltime from before the note left it.
        edit(d.path(), |v| {
            v.as_object_mut().unwrap().remove(guard::RECORD);
        });
        assert!(texts(true).is_empty(), "nothing done yet");
        let left = texts(false);
        assert!(
            left.len() == 1 && left[0].contains("left as they are"),
            "{left:?}"
        );
        let said = guard::refresh_file(&file, &Default::default(), &BY)
            .unwrap()
            .said;
        let t = texts(true);
        assert!(t.len() == 1 && t[0].ends_with(&said.unwrap()), "{t:?}");
        drop_newest(d.path());
        let t = texts(true);
        assert_eq!(t.len(), 2, "{t:?}");
        assert!(
            t[1].contains("1 removed here") && t[1].contains(NEWEST),
            "{t:?}"
        );
    }

    /// `connect --remote` to a pool the agent doesn't know under that name is using the pool.
    #[test]
    fn a_profile_connected_to_a_remote_pool_is_kept() {
        let home = tempfile::tempdir().unwrap();
        let (a, b) = (home.path().join(".claude-a"), home.path().join(".claude-b"));
        let fleet = home.path().join(".pooltime/fleet");
        let mut cfg = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        cfg.claude_profiles = [&a, &b].map(|d| d.display().to_string()).to_vec();
        std::fs::create_dir_all(&b).unwrap();
        edit(&b, |v| {
            v["env"] = json!({"ANTHROPIC_BASE_URL": "https://pool.example"})
        });
        assert_eq!(
            served(&cfg, &fleet),
            [(a.clone(), true), (b.clone(), false)]
        );
        let r = crate::claude_code::remote::RemoteProfile {
            id: "claude-b".into(),
            settings_dir: b.clone(),
            base_url: "https://pool.example".into(),
        };
        let paths = crate::config::Paths::under(&home.path().join(".pooltime"));
        crate::claude_code::remote::record(&paths, r).unwrap();
        assert_eq!(served(&cfg, &fleet), [(a, true), (b, true)]);
    }
}
