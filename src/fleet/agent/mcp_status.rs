//! What `pooltime agent doctor` and `pooltime agent mcp list` say about config sync, secrets,
//! the pool's MCP and MCP entries config sync keeps on this machine. Local files only: the
//! agent's settings and what its last pass wrote.

use std::path::Path;

use super::config::AgentConfig;
use super::doctor::{Check, Mark};
use crate::fleet::proto::MachineRole;

fn line(mark: Mark, text: impl Into<String>) -> Check {
    Check {
        mark,
        text: text.into(),
    }
}

/// The doctor's lines for the agent in `fleet_dir` serving the default profile `profile` (its
/// `.claude.json` at `claude_json`).
pub fn doctor_checks(
    cfg: &AgentConfig,
    profile: &str,
    claude_json: &Path,
    fleet_dir: &Path,
) -> Vec<Check> {
    let mut out = Vec::new();
    let heavy = cfg.role != MachineRole::Light;
    let share = &cfg.share;
    if share.server {
        out.push(line(Mark::Ok, "config sync: through the fleet server"));
    } else if !share.dir.as_os_str().is_empty() {
        out.push(line(
            Mark::Ok,
            format!("config sync: through the folder {}", share.dir.display()),
        ));
    } else if heavy {
        out.push(line(
            Mark::Warn,
            "config sync is off: this machine doesn't get the fleet's Claude settings, memory and MCP servers: pooltime agent share --server --join",
        ));
    }
    if share.secrets_profile.is_empty() {
        if heavy {
            out.push(line(
                Mark::Warn,
                format!("secrets delivery is off: the fleet server's secrets (pooltime server secret) don't reach this machine: pooltime agent share --secrets-profile {profile}"),
            ));
        }
    } else if share.secrets_profile != profile {
        out.push(line(
            Mark::Warn,
            format!(
                "secrets go to {}, which isn't the agent's default profile {profile}, so none are delivered: pooltime agent share --secrets-profile {profile}",
                share.secrets_profile
            ),
        ));
    } else {
        out.push(line(Mark::Ok, format!("secrets: delivered into {profile}")));
    }
    if cfg.mcp_broker.enabled(cfg.role) {
        out.push(pool_check(fleet_dir, profile));
    }
    if share.server || share.enabled() {
        if let Some(c) = held_check(claude_json) {
            out.push(c);
        }
    }
    out
}

/// The pool's MCP here, from what the agent's last pass left.
fn pool_check(fleet_dir: &Path, profile: &str) -> Check {
    let s = super::mcp::load_pool(fleet_dir, profile);
    if s.written.is_some() {
        return line(
            Mark::Ok,
            "pool MCP (pool_health, pool_usage…): through the fleet server",
        );
    }
    if s.released {
        return line(
            Mark::Warn,
            "pool MCP: the pooltime entry was changed on this machine, so the agent leaves it alone: pooltime agent mcp use takes it back",
        );
    }
    match s.why_not {
        Some(w) if w.contains("its own") => line(Mark::Ok, format!("pool MCP: {w}")),
        Some(w) => line(Mark::Warn, format!("pool MCP isn't available here: {w}")),
        None => line(
            Mark::Warn,
            "pool MCP isn't set up here yet: the agent writes it within a minute of starting, if the fleet server offers it (it runs inside the pool, on a current pooltime)",
        ),
    }
}

/// `!` naming the MCP entries kept on this machine for a credential written out in them.
fn held_check(claude_json: &Path) -> Option<Check> {
    let held = super::mcp::held_local(claude_json);
    if held.is_empty() {
        return None;
    }
    Some(line(
        Mark::Warn,
        format!(
            "MCP servers kept on this machine (a credential is written out in them): {}. To sync them, put the value in a ${{VAR}} reference and set it on the fleet server: pooltime server secret set VAR",
            names(&held)
        ),
    ))
}

fn names(held: &[(Option<String>, String)]) -> String {
    held.iter()
        .map(|(p, n)| match p {
            Some(p) => format!("{n} (project {p})"),
            None => n.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// `pooltime agent mcp list`'s lines about the pool's MCP (`offered`: the server offers it,
/// else `off` says why).
pub fn pool_lines(
    fleet_dir: &Path,
    profile: &str,
    offered: bool,
    off: Option<&str>,
) -> Vec<String> {
    let s = super::mcp::load_pool(fleet_dir, profile);
    let what = if s.written.is_some() {
        "used here through the fleet server".to_owned()
    } else if s.released {
        "not used here, its entry was changed on this machine (pooltime agent mcp use takes it back)".to_owned()
    } else if let Some(w) = s.why_not.as_deref().filter(|w| w.contains("its own")) {
        format!("not used here: {w}")
    } else if offered {
        "offered by the fleet server; the agent writes it within a minute".to_owned()
    } else {
        format!(
            "not offered by the fleet server ({})",
            off.unwrap_or("an older pooltime there")
        )
    };
    vec![format!("pool MCP (pooltime): {what}")]
}

/// `pooltime agent mcp list`'s lines about entries config sync keeps here for a credential.
pub fn held_lines(claude_json: &Path) -> Vec<String> {
    let held = super::mcp::held_local(claude_json);
    if held.is_empty() {
        return Vec::new();
    }
    vec![
        format!(
            "kept on this machine by config sync (a credential is written out in them): {}",
            names(&held)
        ),
        "  to sync one, put the value in a ${VAR} reference and set it on the fleet server: pooltime server secret set VAR".to_owned(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(role: MachineRole) -> AgentConfig {
        let mut c = AgentConfig::new(
            "https://fleet.example.com".into(),
            "t".into(),
            "mini-a".into(),
            "/c".into(),
        );
        c.role = role;
        c
    }

    fn texts(v: &[Check]) -> Vec<String> {
        v.iter().map(|c| c.to_string()).collect()
    }

    #[test]
    fn a_mini_without_sync_or_secrets_is_told_how_to_turn_them_on() {
        let d = tempfile::tempdir().unwrap();
        let cj = d.path().join(".claude.json");
        let got = texts(&doctor_checks(
            &cfg(MachineRole::Heavy),
            "claude-personal",
            &cj,
            d.path(),
        ));
        assert!(
            got.iter()
                .any(|l| l.starts_with("! config sync is off") && l.contains("--server --join")),
            "{got:?}"
        );
        assert!(
            got.iter()
                .any(|l| l.starts_with("! secrets delivery is off")
                    && l.contains("--secrets-profile claude-personal")),
            "{got:?}"
        );
        assert!(got.iter().any(|l| l.starts_with("! pool MCP")), "{got:?}");

        // A laptop: no nagging about sync or secrets, and no pool MCP (it has its own pool).
        let got = texts(&doctor_checks(
            &cfg(MachineRole::Light),
            "claude-personal",
            &cj,
            d.path(),
        ));
        assert!(got.is_empty(), "{got:?}");
    }

    #[test]
    fn held_entries_are_named_never_shown() {
        let d = tempfile::tempdir().unwrap();
        let cj = d.path().join(".claude.json");
        std::fs::write(
            &cj,
            r#"{"mcpServers": {
                "gh": {"command": "gh-mcp", "args": ["--token", "ghp_abcdefghijklmnopqrstuvwxyz0123456789"]},
                "ok": {"command": "x", "args": ["--token", "${GH_TOKEN}"]},
                "pooltime": {"type": "http", "url": "http://127.0.0.1:3460/mcp", "headers": {"Authorization": "Bearer abc"}}
            },
            "projects": {"/w/app": {"mcpServers": {"db": {"type": "http", "url": "https://u:hunter2secret@db.example.com/mcp"}}}}}"#,
        )
        .unwrap();
        let mut c = cfg(MachineRole::Heavy);
        c.share.server = true;
        let got = texts(&doctor_checks(&c, "claude-personal", &cj, d.path()));
        let held = got
            .iter()
            .find(|l| l.starts_with("! MCP servers kept on this machine"))
            .expect("a held line");
        assert!(held.contains("gh, db (project /w/app)"), "{held}");
        assert_eq!(
            crate::fleet::agent::mcp::held_local(&cj),
            vec![
                (None, "gh".to_owned()),
                (Some("/w/app".to_owned()), "db".to_owned())
            ],
            "a ${{VAR}} reference and the pooltime entry are not held"
        );
        assert!(
            !held.contains("ghp_") && !held.contains("hunter2"),
            "{held}"
        );
        assert!(held.contains("pooltime server secret set VAR"));
        let lines = held_lines(&cj);
        assert!(lines[0].contains("gh, db (project /w/app)"));
    }
}
