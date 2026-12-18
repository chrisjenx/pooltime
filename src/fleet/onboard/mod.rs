//! `pooltime fleet onboard`: set a machine up as a fleet agent over SSH, from an admin view.
//!
//! A thin wrapper around the machine setup script ([`crate::fleet::setup`]), the same one the
//! `add-machine` one-liner runs: make a join code (and the script that carries it) through the
//! admin API, copy the script to a private temp file on the machine over SSH (on stdin, so the
//! code is never on a command line), run it there on the user's terminal (`ssh -t`, for sudo),
//! then wait for the machine to show online. The script checks before each step, so running
//! this again carries on where a failed run stopped.

pub mod remote;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use crate::fleet::proto::MachineInfo;
use crate::fleet::setup::{self, sh_quote, SetupOptions};
pub use remote::{Remote, RemoteOutput, Ssh};

/// What to onboard, and how.
#[derive(Clone, Debug)]
pub struct Plan {
    /// `[user@]host` to reach the machine; also what views attach with (`opts.ssh`).
    pub target: String,
    /// The machine's name in the fleet.
    pub name: String,
    pub opts: SetupOptions,
    /// Only check, and print the script that would run.
    pub dry_run: bool,
    /// How long to wait for the machine to show online, and how often to look.
    pub verify_wait: Duration,
    pub verify_every: Duration,
}

impl Plan {
    pub fn validate(&self) -> anyhow::Result<()> {
        remote::check_target(&self.target)?;
        if !crate::fleet::server::auth::valid_name(&self.name) {
            anyhow::bail!(
                "--name {:?}: 1-64 letters, digits, `-`, `_` or `.`",
                self.name
            );
        }
        self.opts.validate()
    }
}

/// A machine's setup script, carrying its join code: a secret, so its `Debug` hides it.
#[derive(Clone, PartialEq, Eq)]
pub struct SetupScript(pub String);

impl std::fmt::Debug for SetupScript {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SetupScript(<redacted>)")
    }
}

/// The fleet server, as an admin view reaches it.
#[allow(async_fn_in_trait)]
pub trait FleetApi {
    /// Fails, saying why, unless this view may make a join code for machine `name` with `opts`;
    /// else the server URL the code would carry.
    async fn check(&self, name: &str, opts: &SetupOptions) -> anyhow::Result<String>;
    /// A fresh single-use join code for machine `name` with `opts`, as the setup script the
    /// server renders for it.
    async fn setup_script(&self, name: &str, opts: &SetupOptions) -> anyhow::Result<SetupScript>;
    /// Every machine the server knows (offline ones too).
    async fn machines(&self) -> anyhow::Result<Vec<MachineInfo>>;
}

/// How a line of the checklist reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// A step's heading.
    Step,
    /// ✓ already so, or just done.
    Done,
    /// → being done now (or, in a dry run, what would be done).
    Doing,
    /// ! needs the user.
    Needs,
    /// More about the line before.
    Note,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub mark: Mark,
    pub text: String,
}

impl std::fmt::Display for Line {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.mark {
            Mark::Step => write!(f, "\n{}", self.text),
            Mark::Done => write!(f, "  ✓ {}", self.text),
            Mark::Doing => write!(f, "  → {}", self.text),
            Mark::Needs => write!(f, "  ! {}", self.text),
            Mark::Note => write!(f, "    {}", self.text),
        }
    }
}

/// How a run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Every step is done (or, in a dry run, was planned).
    Done,
    /// A step needs the user; fix what it says and run again to carry on from there.
    Stopped,
}

/// A Claude Code profile's id across machines: its settings dir's basename without leading
/// dots, `default` for `~/.claude` (as [`crate::claude_code::Profile::from_dir`] names it).
pub fn profile_id(dir: &str) -> String {
    let dir = dir.trim_end_matches('/');
    if dir == "~/.claude" || dir == "$HOME/.claude" {
        return "default".into();
    }
    let base = dir
        .rsplit('/')
        .next()
        .unwrap_or(dir)
        .trim_start_matches('.');
    if base.is_empty() {
        "profile".into()
    } else {
        base.into()
    }
}

/// The profile folder to use on the machine for `dir` given here: a folder in this computer's
/// `home` becomes the same folder in the machine's home (`~/…`), so `--profile
/// ~/.claude-personal` (which the shell expands to this home) means `~/.claude-personal` there.
pub fn remote_profile(dir: &str, home: &std::path::Path) -> String {
    let home = home.to_string_lossy();
    let home = home.trim_end_matches('/');
    if !home.is_empty() {
        if let Some(rest) = dir.strip_prefix(home).and_then(|r| r.strip_prefix('/')) {
            return format!("~/{}", rest.trim_end_matches('/'));
        }
    }
    dir.to_owned()
}

/// Whether `url`'s host is this host only (loopback), so no other machine could use it.
fn loopback(url: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(url) else {
        return false;
    };
    let Some(host) = u.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Copy stdin to a new private temp file and print its path.
pub const UPLOAD: &str = "umask 077; f=$(mktemp \"${TMPDIR:-/tmp}/pooltime-setup.XXXXXX\") && cat > \"$f\" && printf '%s\\n' \"$f\"";

/// The temp file [`UPLOAD`] printed, when it looks like one (so it is safe in a command).
fn upload_path(stdout: &str) -> Option<&str> {
    let path = stdout.lines().rev().find(|l| !l.trim().is_empty())?.trim();
    let name = path.rsplit('/').next()?;
    let ok = path.starts_with('/')
        && name.starts_with("pooltime-setup.")
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-'));
    ok.then_some(path)
}

/// One onboarding run.
struct Run<'a, R, A> {
    plan: &'a Plan,
    remote: &'a mut R,
    api: &'a A,
    say: &'a mut dyn FnMut(&Line),
}

impl<R: Remote, A: FleetApi> Run<'_, R, A> {
    fn line(&mut self, mark: Mark, text: impl Into<String>) {
        (self.say)(&Line {
            mark,
            text: text.into(),
        });
    }

    async fn run(mut self) -> anyhow::Result<Outcome> {
        if self.fleet_server().await? == Outcome::Stopped {
            return Ok(Outcome::Stopped);
        }
        if self.plan.dry_run {
            self.dry_run();
            return Ok(Outcome::Done);
        }
        if self.ssh()? == Outcome::Stopped || self.setup().await? == Outcome::Stopped {
            return Ok(Outcome::Stopped);
        }
        self.verify().await
    }

    async fn fleet_server(&mut self) -> anyhow::Result<Outcome> {
        let plan = self.plan;
        self.line(Mark::Step, "Fleet server");
        let url = match self.api.check(&plan.name, &plan.opts).await {
            Ok(url) => url,
            Err(e) => {
                self.line(Mark::Needs, format!("{e:#}"));
                return Ok(Outcome::Stopped);
            }
        };
        if loopback(&url) {
            self.line(
                Mark::Needs,
                format!("the machine's join code would send it to {url}, which only the server itself can reach"),
            );
            self.line(
                Mark::Note,
                "save the URL machines reach the server at: on the server, `pooltime server join-url URL` (add `--trust system` behind a proxy with a public certificate), or pass --server-url",
            );
            return Ok(Outcome::Stopped);
        }
        self.line(
            Mark::Done,
            format!(
                "this view may add {}; the machine will reach the fleet server at {url} (not through this computer)",
                plan.name
            ),
        );
        self.profile_check().await;
        Ok(Outcome::Done)
    }

    /// Warn when the machine's profile has an id ([`profile_id`]) no other machine serves: its
    /// sessions would show under a profile of their own in the app and the view.
    async fn profile_check(&mut self) {
        let plan = self.plan;
        let Ok(machines) = self.api.machines().await else {
            return;
        };
        let others: BTreeSet<String> = machines
            .iter()
            .filter(|m| m.name != plan.name)
            .flat_map(|m| m.profiles.iter().map(|p| p.id.clone()))
            .collect();
        let dir = plan.opts.profile();
        let id = profile_id(dir);
        if others.is_empty() || others.contains(&id) {
            return;
        }
        let known: Vec<&str> = others.iter().map(String::as_str).collect();
        self.line(
            Mark::Needs,
            format!(
                "profile {dir} has the id {id:?}, which no other machine serves (they serve {}): its sessions will show as a separate profile",
                known.join(", ")
            ),
        );
        self.line(
            Mark::Note,
            "to group them with the others, pass --profile with a folder of one of those names (~/.claude-NAME for NAME); carrying on",
        );
    }

    fn dry_run(&mut self) {
        let plan = self.plan;
        self.line(Mark::Step, "Dry run");
        self.line(
            Mark::Doing,
            format!(
                "would make a single-use join code for {} and run this setup script on {} over SSH (`ssh -t`: sudo asks for the machine user's password when it installs the service):",
                plan.name, plan.target
            ),
        );
        let script = setup::script(
            &plan.name,
            "<join code>",
            &plan.opts,
            &setup::Render::default(),
            None,
        );
        // The install.sh it inlines is long and always the same: show where it goes.
        let open = "sh <<'POOLTIME_INSTALL_SH'\n";
        let shown = match (script.find(open), script.find("\nPOOLTIME_INSTALL_SH\n")) {
            (Some(a), Some(b)) => format!(
                "{}{open}# (the project's install.sh)\n{}",
                &script[..a],
                &script[b + 1..]
            ),
            _ => script,
        };
        for l in shown.lines() {
            self.line(Mark::Note, l);
        }
    }

    fn ssh(&mut self) -> anyhow::Result<Outcome> {
        let plan = self.plan;
        self.line(Mark::Step, format!("SSH to {}", plan.target));
        let out = self.remote.run("true", None)?;
        if out.ok() {
            self.line(Mark::Done, "logs in without a password");
            return Ok(Outcome::Done);
        }
        let why = out
            .stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim()
            .to_string();
        self.line(
            Mark::Needs,
            format!(
                "SSH to {} without a password failed (exit {}: {why})",
                plan.target, out.status
            ),
        );
        self.line(
            Mark::Note,
            "at the machine's console: System Settings > General > Sharing > Remote Login: on, for its user",
        );
        self.line(
            Mark::Note,
            format!(
                "from here: `ssh-copy-id {t}`, then `ssh {t} true` must not ask for a password",
                t = plan.target
            ),
        );
        self.line(
            Mark::Note,
            "or skip SSH: run `pooltime server add-machine` on the fleet server and its one-liner at the machine",
        );
        Ok(Outcome::Stopped)
    }

    async fn setup(&mut self) -> anyhow::Result<Outcome> {
        let plan = self.plan;
        self.line(Mark::Step, "Setup script");
        let script = match self.api.setup_script(&plan.name, &plan.opts).await {
            Ok(s) => s,
            Err(e) => {
                self.line(Mark::Needs, format!("no join code: {e:#}"));
                return Ok(Outcome::Stopped);
            }
        };
        self.line(
            Mark::Done,
            format!(
                "made a single-use join code for {} (valid 10 minutes)",
                plan.name
            ),
        );
        // The script (and the code in it) travels on stdin, into a file only its user can read.
        let out = self.remote.run(UPLOAD, Some(script.0.as_bytes()))?;
        drop(script);
        let path = match upload_path(&out.stdout).filter(|_| out.ok()) {
            Some(p) => p.to_string(),
            None => {
                self.line(
                    Mark::Needs,
                    format!(
                        "copying the setup script to the machine failed (exit {})",
                        out.status
                    ),
                );
                return Ok(Outcome::Stopped);
            }
        };
        self.line(
            Mark::Doing,
            "run it there (it deletes its copy as it starts; sudo may ask for the machine user's password)",
        );
        let q = sh_quote(&path);
        let ran = self
            .remote
            .run_interactive(&format!("sh {q}; rc=$?; rm -f {q}; exit $rc"));
        // The script deletes its copy as it starts, and the command above after it; but if ssh
        // failed before either ran, the copy (with the code in it) would stay: remove it.
        if !matches!(ran, Ok(0)) {
            let _ = self.remote.run(&format!("rm -f {q}"), None);
        }
        let status = ran?;
        if status != 0 {
            self.line(
                Mark::Needs,
                format!("the setup script stopped (exit {status}): do what its ! says, then run this again; it carries on from there with a new code"),
            );
            return Ok(Outcome::Stopped);
        }
        Ok(Outcome::Done)
    }

    async fn verify(&mut self) -> anyhow::Result<Outcome> {
        let plan = self.plan;
        let name = plan.name.as_str();
        self.line(Mark::Step, "Verify");
        self.line(
            Mark::Doing,
            format!("wait for {name} to show online on the fleet server"),
        );
        let want: Vec<&str> = plan.opts.repos.iter().map(|r| r.name.as_str()).collect();
        let deadline = Instant::now() + plan.verify_wait;
        let mut last: Option<MachineInfo> = None;
        let mut error: Option<String>;
        loop {
            match self.api.machines().await {
                Ok(all) => {
                    last = all.into_iter().find(|m| m.name == name);
                    error = None;
                }
                Err(e) => error = Some(format!("{e:#}")),
            }
            if let Some(m) = &last {
                if m.online && want.iter().all(|r| m.repos.iter().any(|x| x.name == *r)) {
                    let m = m.clone();
                    self.summary(&m);
                    return Ok(Outcome::Done);
                }
            }
            if Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(plan.verify_every).await;
        }
        let problem = match (&last, error) {
            (_, Some(e)) => format!("the fleet server didn't answer: {e}"),
            (None, None) => format!("{name} hasn't reported to the fleet server"),
            (Some(m), None) if !m.online => format!("{name} is offline"),
            (Some(m), None) => {
                let missing: Vec<&str> = want
                    .iter()
                    .copied()
                    .filter(|r| !m.repos.iter().any(|x| x.name == *r))
                    .collect();
                format!("{name} is online but doesn't offer {}", missing.join(", "))
            }
        };
        self.line(Mark::Needs, problem);
        self.line(
            Mark::Note,
            format!(
                "on the machine (ssh {}): `pooltime agent doctor`, `tail ~/.pooltime/logs/fleet-agent.log`",
                plan.target
            ),
        );
        Ok(Outcome::Stopped)
    }

    fn summary(&mut self, m: &MachineInfo) {
        let repos: Vec<&str> = m.repos.iter().map(|r| r.name.as_str()).collect();
        let profiles: Vec<&str> = m.profiles.iter().map(|p| p.id.as_str()).collect();
        self.line(Mark::Done, format!("{} is online", m.name));
        let facts = [
            ("host", Some(m.host.clone())),
            ("pooltime", m.pooltime_version.clone()),
            ("Claude Code", m.cc_version.clone()),
            ("ssh", m.ssh.clone()),
            (
                "profiles",
                (!profiles.is_empty()).then(|| profiles.join(", ")),
            ),
            ("repos", (!repos.is_empty()).then(|| repos.join(", "))),
        ];
        for (k, v) in facts {
            if let Some(v) = v.filter(|v| !v.is_empty()) {
                self.line(Mark::Note, format!("{k}: {v}"));
            }
        }
    }
}

/// Onboard `plan.target` as machine `plan.name`: each step's lines go to `say` as they happen
/// (the setup script's own output goes straight to the terminal).
pub async fn onboard<R: Remote, A: FleetApi>(
    plan: &Plan,
    remote: &mut R,
    api: &A,
    say: &mut dyn FnMut(&Line),
) -> anyhow::Result<Outcome> {
    plan.validate()?;
    Run {
        plan,
        remote,
        api,
        say,
    }
    .run()
    .await
}
