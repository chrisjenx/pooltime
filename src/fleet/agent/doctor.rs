//! `pooltime agent doctor`: is this machine ready to run the fleet's sessions? One line per check
//! (`✓` fine, `!` worth a look, `✗` broken), like `pooltime doctor`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use super::config::AgentConfig;
use super::trust;
use crate::claude_code::Profile;
use crate::fleet::proto::{PROTOCOL_VERSION, VERSION_HEADER};

const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Ok,
    Warn,
    Fail,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub mark: Mark,
    pub text: String,
}

impl Check {
    fn ok(text: impl Into<String>) -> Check {
        Check {
            mark: Mark::Ok,
            text: text.into(),
        }
    }
    fn warn(text: impl Into<String>) -> Check {
        Check {
            mark: Mark::Warn,
            text: text.into(),
        }
    }
    fn fail(text: impl Into<String>) -> Check {
        Check {
            mark: Mark::Fail,
            text: text.into(),
        }
    }
}

impl std::fmt::Display for Check {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mark = match self.mark {
            Mark::Ok => "✓",
            Mark::Warn => "!",
            Mark::Fail => "✗",
        };
        write!(f, "{mark} {}", self.text)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub lines: Vec<Check>,
}

impl Report {
    /// Any `✗`.
    pub fn failed(&self) -> bool {
        self.lines.iter().any(|c| c.mark == Mark::Fail)
    }
}

/// Every check, the network ones included (the fleet server, the inference endpoint).
pub async fn run(cfg: &AgentConfig) -> Report {
    let home = crate::config::home_dir().unwrap_or_default();
    let env_dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
    let mut lines = vec![Check::ok(format!(
        "agent.toml: machine {} of {}",
        cfg.machine, cfg.server
    ))];
    let fleet_profiles = match whoami(cfg).await {
        Ok((check, ids)) => {
            lines.push(check);
            ids
        }
        Err(check) => {
            lines.push(check);
            None
        }
    };
    lines.push(check_claude(&cfg.claude, std::env::var_os("PATH")));
    let dirs = cfg.profile_dirs(env_dir.clone());
    lines.extend(check_repos(cfg, &dirs, &home));
    let default_dir = dirs
        .first()
        .cloned()
        .unwrap_or_else(|| home.join(".claude"));
    lines.push(check_inference(&default_dir, &home).await);
    let id = Profile::from_dir(&default_dir, &home).id;
    if let Some(c) = check_profile(&id, fleet_profiles.as_deref().unwrap_or(&[])) {
        lines.push(c);
    }
    Report { lines }
}

/// `GET /fleet/v1/whoami` with the agent's token: the check, and the profile ids the other
/// machines serve.
async fn whoami(cfg: &AgentConfig) -> Result<(Check, Option<Vec<String>>), Check> {
    let http = crate::fleet::tls::client_for(cfg.trust, &cfg.cert)
        .map_err(|e| Check::fail(format!("fleet server: {e:#}")))?;
    let url = format!("{}/fleet/v1/whoami", cfg.server.trim_end_matches('/'));
    let resp = http
        .get(&url)
        .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
        .bearer_auth(&cfg.token)
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|_| Check::fail(format!("fleet server {} unreachable", cfg.server)))?;
    match resp.status().as_u16() {
        200 => {}
        401 => {
            return Err(Check::fail(
                "fleet server refuses this machine's token (revoked or replaced?): join again with a new code",
            ))
        }
        404 => {
            return Ok((
                Check::warn(format!(
                    "fleet server {} reachable, but too old to check the token (update it)",
                    cfg.server
                )),
                None,
            ))
        }
        s => return Err(Check::fail(format!("fleet server answered {s}"))),
    }
    let v: Value = match resp.bytes().await {
        Ok(b) => serde_json::from_slice(&b).unwrap_or(Value::Null),
        Err(_) => Value::Null,
    };
    let ids = v["fleet_profiles"].as_array().map(|a| {
        a.iter()
            .filter_map(|x| x.as_str().map(str::to_owned))
            .collect()
    });
    Ok((
        Check::ok(format!(
            "fleet server {} reachable, token valid ({} {})",
            cfg.server,
            v["role"].as_str().unwrap_or("?"),
            v["name"].as_str().unwrap_or("?")
        )),
        ids,
    ))
}

/// The program of a `claude` command line: past a leading `env` and its `VAR=value` words.
fn program(argv: &[String]) -> Option<&str> {
    let mut words = argv.iter().map(String::as_str);
    let first = words.next()?;
    if first.rsplit('/').next() != Some("env") {
        return Some(first);
    }
    words.find(|w| !w.contains('=') && !w.starts_with('-'))
}

fn executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Whether the agent's `claude` resolves. A bare name works only where its folder is on `PATH`,
/// which a launchd service's may not be (`~/.local/bin`): worth pinning to an absolute path.
pub fn check_claude(argv: &[String], path: Option<OsString>) -> Check {
    let Some(prog) = program(argv) else {
        return Check::fail("claude command is empty (pooltime agent set --claude ...)");
    };
    if prog.contains('/') {
        return if executable(Path::new(prog)) {
            Check::ok(format!("claude: {prog}"))
        } else {
            Check::fail(format!("claude: {prog} is not an executable file"))
        };
    }
    let found = path.as_ref().and_then(|p| {
        std::env::split_paths(p)
            .map(|d| d.join(prog))
            .find(|f| executable(f))
    });
    match found {
        Some(abs) => Check::warn(format!(
            "claude is the bare name `{prog}` (here {}); a service's PATH may not find it: pooltime agent set --claude \"$(command -v {prog})\"",
            abs.display()
        )),
        None => Check::fail(format!(
            "claude: `{prog}` is not on PATH; install Claude Code (curl -fsSL https://claude.ai/install.sh | bash)"
        )),
    }
}

/// Each named repo exists and is trusted in every served profile (`dirs`).
pub fn check_repos(cfg: &AgentConfig, dirs: &[PathBuf], home: &Path) -> Vec<Check> {
    let mut out = Vec::new();
    for dir in dirs {
        if !dir.is_dir() {
            out.push(Check::fail(format!(
                "profile {} is missing",
                trust::shown(dir, home)
            )));
        }
    }
    if cfg.repos.is_empty() {
        out.push(Check::warn(
            "no repos (pooltime agent set --repo NAME=PATH)",
        ));
    }
    for (name, path) in &cfg.repos {
        let path = super::config::expand_home(path);
        if !path.is_dir() {
            out.push(Check::fail(format!(
                "repo {name}: {} is missing",
                path.display()
            )));
            continue;
        }
        let untrusted: Vec<String> = dirs
            .iter()
            .filter(|d| !trust::is_trusted(&trust::claude_json(d, home), &path))
            .map(|d| trust::shown(d, home))
            .collect();
        if untrusted.is_empty() {
            out.push(Check::ok(format!(
                "repo {name}: {} (trusted)",
                path.display()
            )));
        } else {
            out.push(Check::fail(format!(
                "repo {name} not trusted in {}: pooltime agent trust {name}",
                untrusted.join(", ")
            )));
        }
    }
    out
}

/// `env.ANTHROPIC_BASE_URL` and `env.ANTHROPIC_AUTH_TOKEN` of a profile's `settings.json`.
pub fn inference_settings(settings: &Path) -> Option<(String, String)> {
    let v: Value = serde_json::from_slice(&std::fs::read(settings).ok()?).ok()?;
    let env = v.get("env")?;
    let get = |k: &str| {
        env.get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
    };
    Some((get("ANTHROPIC_BASE_URL")?, get("ANTHROPIC_AUTH_TOKEN")?))
}

/// The default profile reaches inference with its key (never printed).
async fn check_inference(dir: &Path, home: &Path) -> Check {
    let settings = dir.join("settings.json");
    let Some((base, token)) = inference_settings(&settings) else {
        return Check::fail(format!(
            "inference not configured in {}: run `pooltime agent setup --base-url URL --auth-token-file FILE --claude-config-dir {}`",
            trust::shown(&settings, home),
            trust::shown(dir, home)
        ));
    };
    let url = format!("{}/v1/models", base.trim_end_matches('/'));
    let http = match reqwest::Client::builder().timeout(TIMEOUT).build() {
        Ok(h) => h,
        Err(e) => return Check::fail(format!("inference: {e}")),
    };
    match http
        .get(&url)
        .bearer_auth(&token)
        .header("x-api-key", &token)
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => Check::ok(format!("inference: {base} answers")),
        Ok(r) if matches!(r.status().as_u16(), 401 | 403) => {
            Check::fail(format!("inference: {base} refused the key"))
        }
        Ok(r) => Check::fail(format!("inference: {base} answered {}", r.status())),
        Err(_) => Check::fail(format!("inference: {base} unreachable")),
    }
}

/// `!` when other machines serve profiles and none of them has this machine's default
/// profile's `id`: its sessions would show as a profile of their own.
pub fn check_profile(id: &str, fleet: &[String]) -> Option<Check> {
    if fleet.is_empty() {
        return None;
    }
    Some(if fleet.iter().any(|f| f == id) {
        Check::ok(format!("profile {id} matches the fleet"))
    } else {
        Check::warn(format!(
            "profile {id} is served by no other machine (they serve {}): its sessions show as a separate profile",
            fleet.join(", ")
        ))
    })
}

/// The agent's service (installed, running) and how many `pooltime agent run` processes there
/// are: checks on this machine only, no network.
pub fn local_checks(paths: &crate::config::Paths) -> Vec<Check> {
    use crate::fleet::service;
    let job = service::Job::new(service::Role::Agent);
    let log = paths.logs.join("fleet-agent.log");
    let mut lines = vec![match service::status(&job, paths) {
        Ok(s) => check_service(&s, &log),
        Err(e) => Check::warn(format!("agent service: couldn't tell ({e:#})")),
    }];
    let ps = std::process::Command::new("ps")
        .args(["-A", "-o", "pid=", "-o", "args="])
        .output();
    if let Some(out) = ps.ok().filter(|o| o.status.success()) {
        if let Some(c) = check_processes(&agent_processes(&String::from_utf8_lossy(&out.stdout))) {
            lines.push(c);
        }
    }
    lines
}

/// The service check: installed and running is fine; installed but stopped is broken; not
/// installed is worth a look (the agent may run in a terminal on purpose).
pub fn check_service(status: &crate::fleet::service::Status, log: &Path) -> Check {
    use crate::fleet::service::Status;
    match status {
        Status::NotInstalled => Check::warn(
            "agent service not installed: nothing runs the agent after a restart (pooltime agent service install --headless)",
        ),
        Status::Installed {
            kind,
            running: Some(true),
            ..
        } => Check::ok(format!("agent service running ({kind})")),
        Status::Installed {
            kind,
            at,
            running: Some(false),
        } => Check::fail(format!(
            "agent service installed ({kind}, {}) but not running: see {}",
            at.display(),
            log.display()
        )),
        Status::Installed {
            kind, running: None, ..
        } => Check::warn(format!(
            "agent service installed ({kind}); couldn't ask whether it runs"
        )),
    }
}

/// The pids of `pooltime agent run` processes in `ps -A -o pid= -o args=` output.
pub fn agent_processes(ps: &str) -> Vec<u32> {
    ps.lines()
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            let pid = words.next()?.parse().ok()?;
            let prog = words.next()?;
            let is_pooltime = prog.rsplit('/').next() == Some("pooltime");
            (is_pooltime && words.next() == Some("agent") && words.next() == Some("run"))
                .then_some(pid)
        })
        .collect()
}

/// More than one agent running: each would take the server's commands.
pub fn check_processes(pids: &[u32]) -> Option<Check> {
    (pids.len() > 1).then(|| {
        let list: Vec<String> = pids.iter().map(u32::to_string).collect();
        Check::warn(format!(
            "{} `pooltime agent run` processes are running (pids {}): one per POOLTIME_HOME is expected; a second copy (a service plus a foreground run, or a stale one) can run commands twice",
            pids.len(),
            list.join(", ")
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_service_and_extra_agents_are_checked() {
        use crate::fleet::service::Status;
        let log = Path::new("/Users/me/.pooltime/logs/fleet-agent.log");
        assert_eq!(check_service(&Status::NotInstalled, log).mark, Mark::Warn);
        let installed = |running| Status::Installed {
            kind: "headless launchd daemon",
            at: "/Library/LaunchDaemons/dev.pooltime.fleet-agent.plist".into(),
            running,
        };
        assert_eq!(check_service(&installed(Some(true)), log).mark, Mark::Ok);
        let stopped = check_service(&installed(Some(false)), log);
        assert_eq!(stopped.mark, Mark::Fail);
        assert!(stopped.text.contains("fleet-agent.log"), "{}", stopped.text);
        assert_eq!(check_service(&installed(None), log).mark, Mark::Warn);

        let ps = "  101 /opt/homebrew/bin/pooltime agent run\n  102 pooltime agent doctor\n  103 /Users/me/.local/bin/pooltime agent run\n  104 vim pooltime agent run\n  105 /bin/sh -c pooltime agent run\n";
        assert_eq!(agent_processes(ps), vec![101, 103]);
        assert_eq!(check_processes(&[101]), None);
        let two = check_processes(&[101, 103]).unwrap();
        assert_eq!(two.mark, Mark::Warn);
        assert!(two.text.contains("101, 103"), "{}", two.text);
    }

    fn exe(dir: &Path, name: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        std::fs::write(&p, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[test]
    fn claude_resolution() {
        let d = tempfile::tempdir().unwrap();
        let abs = exe(d.path(), "claude");
        let path = Some(OsString::from(d.path()));
        let s = |v: &[&str]| v.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        assert_eq!(
            check_claude(&s(&[abs.to_str().unwrap()]), None).mark,
            Mark::Ok
        );
        assert_eq!(
            check_claude(
                &s(&["env", "CLAUDE_CONFIG_DIR=/x", abs.to_str().unwrap()]),
                None
            )
            .mark,
            Mark::Ok
        );
        let bare = check_claude(&s(&["claude"]), path.clone());
        assert_eq!(bare.mark, Mark::Warn);
        assert!(bare.text.contains("pooltime agent set --claude"), "{bare}");
        assert_eq!(check_claude(&s(&["claude"]), None).mark, Mark::Fail);
        assert_eq!(check_claude(&s(&["/nope/claude"]), path).mark, Mark::Fail);
        std::fs::write(d.path().join("plain"), "").unwrap();
        let plain = d.path().join("plain").to_string_lossy().into_owned();
        assert_eq!(check_claude(&[plain], None).mark, Mark::Fail);
        assert_eq!(check_claude(&[], None).mark, Mark::Fail);
    }

    #[test]
    fn inference_settings_need_both_keys() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("settings.json");
        assert_eq!(inference_settings(&f), None);
        std::fs::write(
            &f,
            r#"{"env":{"ANTHROPIC_BASE_URL":"http://pool.example.lan:3460"}}"#,
        )
        .unwrap();
        assert_eq!(inference_settings(&f), None);
        std::fs::write(
            &f,
            r#"{"env":{"ANTHROPIC_BASE_URL":"http://pool.example.lan:3460","ANTHROPIC_AUTH_TOKEN":"k"}}"#,
        )
        .unwrap();
        assert_eq!(
            inference_settings(&f),
            Some(("http://pool.example.lan:3460".into(), "k".into()))
        );
    }

    #[test]
    fn repos_must_exist_and_be_trusted_in_every_profile() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let repo = home.join("git/app");
        std::fs::create_dir_all(&repo).unwrap();
        let a = home.join(".claude-a");
        let b = home.join(".claude-b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let mut cfg = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        cfg.repos
            .insert("app".into(), repo.to_string_lossy().into_owned());
        cfg.repos.insert("gone".into(), "/nope/gone".into());
        let dirs = vec![a.clone(), b.clone()];
        trust::trust(&trust::claude_json(&a, home), &repo).unwrap();
        let checks = check_repos(&cfg, &dirs, home);
        let app = checks.iter().find(|c| c.text.contains("repo app")).unwrap();
        assert_eq!(app.mark, Mark::Fail);
        assert!(app.text.contains("~/.claude-b"), "{app}");
        assert!(!app.text.contains("~/.claude-a"), "{app}");
        let gone = checks
            .iter()
            .find(|c| c.text.contains("repo gone"))
            .unwrap();
        assert_eq!(gone.mark, Mark::Fail);
        trust::trust(&trust::claude_json(&b, home), &repo).unwrap();
        let checks = check_repos(&cfg, &dirs, home);
        let app = checks.iter().find(|c| c.text.contains("repo app")).unwrap();
        assert_eq!(app.mark, Mark::Ok);
        // A served profile that isn't there.
        let checks = check_repos(&cfg, &[home.join(".claude-missing")], home);
        assert!(checks
            .iter()
            .any(|c| c.text.contains("profile ~/.claude-missing is missing")));
    }

    #[test]
    fn the_profile_is_checked_against_the_fleets() {
        let fleet = vec!["claude-personal".to_string(), "default".to_string()];
        assert_eq!(check_profile("x", &[]), None);
        assert_eq!(
            check_profile("claude-personal", &fleet).unwrap().mark,
            Mark::Ok
        );
        let w = check_profile("claude-fleet", &fleet).unwrap();
        assert_eq!(w.mark, Mark::Warn);
        assert!(w.text.contains("claude-personal, default"), "{w}");
    }

    #[test]
    fn report_fails_on_any_cross() {
        let mut r = Report::default();
        r.lines.push(Check::warn("w"));
        assert!(!r.failed());
        r.lines.push(Check::fail("f"));
        assert!(r.failed());
        assert_eq!(r.lines[1].to_string(), "✗ f");
    }
}
