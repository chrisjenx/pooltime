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
    let adopted = super::adopt::adopted(fleet_dir, profile);
    if !adopted.is_empty() {
        let names = adopted
            .iter()
            .map(super::adopt::AdoptedName::label)
            .collect::<Vec<_>>()
            .join(", ");
        out.push(line(
            Mark::Ok,
            format!("MCP sign-ins moved from here to the broker (used here through it): {names}"),
        ));
    }
    for l in super::adopt::held_lines(fleet_dir, profile, crate::util::now_ms()) {
        out.push(line(Mark::Warn, format!("MCP sign-in {l}")));
    }
    if cfg.mcp_broker.adopt {
        out.push(line(
            Mark::Ok,
            "new MCP sign-ins made here move to the broker every minute (pooltime agent mcp adopt --auto off)",
        ));
    }
    if share.server || share.enabled() {
        out.extend(held_checks(claude_json));
    }
    let blocked = super::mcp::denied_project_servers(fleet_dir, profile, &cfg.sync_folders().0);
    if !blocked.is_empty() {
        let list = blocked
            .iter()
            .map(|(dir, n)| format!("{n} ({}/.mcp.json)", dir.display()))
            .collect::<Vec<_>>()
            .join(", ");
        out.push(line(
            Mark::Warn,
            format!("the deny the agent writes for brokered servers also drops these project servers here, without a word from Claude Code: {list}. A sign-in bound to that repo (pooltime server mcp login NAME --url URL --repo …) gives it a working entry"),
        ));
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

/// The advice for a user-scope entry held for a credential (config sync shares that scope).
const HELD_FIX: &str = "put the value in a ${VAR} reference and set it on the fleet server: pooltime server secret set VAR";

/// The MCP entries kept on this machine for a credential written out in them: user-scope ones
/// and, apart, project (local-scope) ones, which config sync shares too for a repo it syncs
/// (through the fleet server): the same fix makes either sync.
fn held_split(claude_json: &Path) -> (Vec<String>, Vec<(Option<String>, String)>) {
    let (user, projects): (Vec<_>, Vec<_>) = super::mcp::held_local(claude_json)
        .into_iter()
        .partition(|(p, _)| p.is_none());
    (user.into_iter().map(|(_, n)| n).collect(), projects)
}

fn held_checks(claude_json: &Path) -> Vec<Check> {
    let (user, projects) = held_split(claude_json);
    let mut out = Vec::new();
    if !user.is_empty() {
        out.push(line(
            Mark::Warn,
            format!(
                "MCP servers kept on this machine (a credential is written out in them): {}. To sync them, {HELD_FIX}",
                user.join(", ")
            ),
        ));
    }
    if !projects.is_empty() {
        out.push(line(
            Mark::Ok,
            format!(
                "project MCP servers kept on this machine (a credential is written out in them): {}. To sync one of a repo config sync shares, {HELD_FIX}",
                names(&projects)
            ),
        ));
    }
    out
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
    let (user, projects) = held_split(claude_json);
    let mut out = Vec::new();
    if !user.is_empty() {
        out.push(format!(
            "kept on this machine by config sync (a credential is written out in them): {}",
            user.join(", ")
        ));
        out.push(format!("  to sync one, {HELD_FIX}"));
    }
    if !projects.is_empty() {
        out.push(format!(
            "project servers kept on this machine by config sync (a credential is written out in them): {}",
            names(&projects)
        ));
        out.push(format!(
            "  to sync one of a repo config sync shares, {HELD_FIX}"
        ));
    }
    out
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
    fn moved_sign_ins_and_the_auto_mode_are_named() {
        let d = tempfile::tempdir().unwrap();
        let cj = d.path().join(".claude.json");
        std::fs::write(
            d.path().join("mcp-adopted-claude-personal.json"),
            r#"{"adopted": [{"name": "chat", "url": "https://chat.example.com/mcp", "source": "plugin chat", "at_ms": 1},
                            {"name": "errors", "repo": "git__example.com__acme__app", "url": "https://errors.example.com/mcp", "source": "project", "at_ms": 1}]}"#,
        )
        .unwrap();
        let mut c = cfg(MachineRole::Light);
        c.mcp_broker.adopt = true;
        let got = texts(&doctor_checks(&c, "claude-personal", &cj, d.path()));
        assert!(
            got.iter().any(|l| l.contains(
                "moved from here to the broker (used here through it): chat, errors (repo git__example.com__acme__app)"
            )),
            "{got:?}"
        );
        assert!(got.iter().any(|l| l.contains("--auto off")), "{got:?}");
        assert_eq!(
            crate::fleet::agent::adopt::lines(d.path(), "claude-personal").len(),
            2
        );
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
        assert!(held.contains(": gh."), "{held}");
        // A project's entry gets the same advice: config sync shares a synced repo's local scope.
        let project = got
            .iter()
            .find(|l| l.contains("project MCP servers"))
            .expect("a project line");
        assert!(project.contains("db (project /w/app)"), "{project}");
        assert!(project.contains("secret set"), "{project}");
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
        assert!(lines[0].ends_with(": gh"), "{lines:?}");
        assert!(lines[1].contains("${VAR}"), "{lines:?}");
        assert!(
            lines[2].contains("db (project /w/app)") && !lines[2].contains("VAR"),
            "{lines:?}"
        );
        assert!(lines[3].contains("${VAR}"), "{lines:?}");
    }

    /// A repo's `.mcp.json` server at an upstream the agent denies is named: Claude Code drops
    /// it silently.
    #[test]
    fn project_servers_the_deny_drops_are_named() {
        let d = tempfile::tempdir().unwrap();
        let (cj, st, state) = (
            d.path().join(".claude.json"),
            d.path().join("settings.json"),
            d.path().join("fleet"),
        );
        let app = d.path().join("app");
        std::fs::create_dir(&app).unwrap();
        std::fs::write(
            app.join(".mcp.json"),
            r#"{"mcpServers": {"errors": {"type": "http", "url": "https://MCP.sentry.example/mcp/"},
                               "sentry": {"type": "http", "url": "https://mcp.sentry.example/mcp"},
                               "other": {"type": "http", "url": "https://other.example/mcp"}}}"#,
        )
        .unwrap();
        let place = crate::fleet::agent::mcp::Place {
            claude_json: &cj,
            settings: &st,
            state_dir: &state,
            profile: "claude-personal",
            keep_denied: &[],
            busy: crate::fsutil::Busy::LATER,
        };
        crate::fleet::agent::mcp::apply(
            &place,
            "https://fleet.example.com",
            "pooltime agent mcp header",
            &[crate::fleet::agent::mcp::Wanted {
                name: "sentry".into(),
                upstream: "https://mcp.sentry.example/mcp".into(),
            }],
            None,
        )
        .unwrap();
        let mut c = cfg(MachineRole::Heavy);
        c.repos
            .insert("app".into(), app.to_string_lossy().into_owned());
        let got = texts(&doctor_checks(&c, "claude-personal", &cj, &state));
        let l = got
            .iter()
            .find(|l| l.contains("also drops these project servers"))
            .unwrap_or_else(|| panic!("{got:?}"));
        assert!(l.contains("errors (") && !l.contains("other ("), "{l}");
        // The broker serves `sentry` itself (user scope, which outranks .mcp.json): not lost.
        assert!(!l.contains("sentry ("), "{l}");

        // Nor a name the broker serves in that folder's local scope.
        let app_key = std::fs::canonicalize(&app).unwrap();
        crate::fleet::agent::mcp::apply_all(
            &place,
            "https://fleet.example.com",
            "pooltime agent mcp header",
            &[crate::fleet::agent::mcp::Wanted {
                name: "sentry".into(),
                upstream: "https://mcp.sentry.example/mcp".into(),
            }],
            &[crate::fleet::agent::mcp::RepoWanted {
                name: "errors".into(),
                upstream: "https://mcp.sentry.example/mcp".into(),
                repo: "path__app".into(),
                roots: vec![app_key],
            }],
            crate::fleet::agent::mcp::Agreed::default(),
        )
        .unwrap();
        let got = texts(&doctor_checks(&c, "claude-personal", &cj, &state));
        assert!(
            !got.iter()
                .any(|l| l.contains("also drops these project servers")),
            "{got:?}"
        );
    }
}
