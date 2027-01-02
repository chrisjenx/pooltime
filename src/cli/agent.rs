//! `pooltime agent`: join a fleet server, run the agent, and edit its settings.

use std::path::PathBuf;

use anyhow::{bail, Context};
use clap::{ArgGroup, Subcommand};

use crate::config::Paths;
use crate::fleet::agent::{self, AgentConfig};
use crate::fleet::claude::resolve_config_dir;
use crate::fleet::service;

#[derive(Debug, Subcommand)]
pub enum AgentCmd {
    /// Join a fleet server with a code from `pooltime server add-machine`.
    Join {
        #[arg(required_unless_present = "code_file", conflicts_with = "code_file")]
        code: Option<String>,
        /// Read the code from this file (`-`: stdin) instead, so it never shows in a process
        /// list (what `pooltime fleet onboard` does).
        #[arg(long, value_name = "FILE")]
        code_file: Option<PathBuf>,
        /// Join even though agent.toml already names another fleet server: this machine moves
        /// to the code's fleet, which then gets its logins.
        #[arg(long)]
        force: bool,
    },
    /// What Claude Code runs beside a question dialog (the pooltime plugin's hook), so that a view
    /// can answer it question by question. Not for you to run.
    #[command(hide = true)]
    DialogHook {
        /// Beside a permission prompt, for Allow or Deny from a view. (A pooltime from before that
        /// refuses it, and so holds no prompt up.)
        #[arg(long)]
        prompts: bool,
    },
    /// Run the agent in the foreground: report this machine and run the server's commands.
    Run {
        /// The launcher's socket (set by the launcher).
        #[arg(long, value_name = "FD", hide = true)]
        control_fd: Option<i32>,
    },
    /// Run the agent, and the version before it when a new one fails (what the service starts).
    Launch {
        /// Where pooltime is installed.
        #[arg(long, value_name = "FILE")]
        command: Option<PathBuf>,
    },
    /// Restart the agent's service, also after an update or when launchd refuses to start it
    /// (`EX_CONFIG`). Works over `pooltime ssh` too: it finishes although the connection ends.
    Restart {
        /// The suffix the service was installed with.
        #[arg(long, value_name = "NAME", value_parser = service::parse_name)]
        name: Option<String>,
        /// Do it in this process (what the command starts for itself).
        #[arg(long, hide = true)]
        here: bool,
    },
    /// Share Claude Code's own files (settings, CLAUDE.md, skills, rules, hooks, project memory,
    /// user and repo MCP servers, the status line and its scripts, and each repo's .local files)
    /// with the other machines, through the fleet server (--server) or a mounted shared folder
    /// (--dir). The seed's copies win the first time; joining machines keep a backup of what they
    /// had.
    #[command(group(ArgGroup::new("what").required(true).multiple(true).args(["dir", "server", "off", "confirm_deletes", "secrets_profile", "adopt_memory"])))]
    Share {
        /// The mounted shared folder (the same share on every machine).
        #[arg(long, value_name = "DIR", conflicts_with = "server")]
        dir: Option<PathBuf>,
        /// Sync through the fleet server instead of a folder: works with the other machines off.
        #[arg(long)]
        server: bool,
        /// This machine's files are the starting point (the machine the fleet was set up from).
        #[arg(long, conflicts_with = "join")]
        seed: bool,
        /// Take the shared files, keeping a backup of this machine's own.
        #[arg(long)]
        join: bool,
        /// Stop sharing. Links stay unless --restore is given too.
        #[arg(long, conflicts_with_all = ["dir", "seed", "join"])]
        off: bool,
        /// With --off: turn each linked folder back into a real folder holding the share's
        /// current content.
        #[arg(long, requires = "off")]
        restore: bool,
        /// Let the next sync pass spread the deletions it held back (many files, a big part of
        /// a folder, or a whole folder emptied) and settings or MCP servers that lost most of
        /// their keys.
        #[arg(long, conflicts_with_all = ["dir", "server", "seed", "join", "off"])]
        confirm_deletes: bool,
        /// Put the fleet server's secrets (`pooltime server secret`) into this profile's
        /// settings `env`: its id, e.g. `claude-personal`, which must be the agent's default
        /// profile. `""` turns delivery off and takes the values out again. Off by default.
        #[arg(long, value_name = "ID", conflicts_with_all = ["dir", "server", "seed", "join", "off"])]
        secrets_profile: Option<String>,
        /// Merge an orphaned Claude memory folder (its project folder is gone, e.g. a moved repo;
        /// `pooltime agent doctor` lists them) into REPO's memory in the default profile: files
        /// it lacks are added, missing index lines appended, the live copy kept where both
        /// differ. The orphan folder is moved under `~/.pooltime/fleet/memory-adopted/`. Run it
        /// before seeding. SLUG_OR_DIR: a slug, its folder, or the project's old path.
        #[arg(long, num_args = 2, allow_hyphen_values = true, value_names = ["SLUG_OR_DIR", "REPO"], conflicts_with_all = ["dir", "server", "seed", "join", "off", "confirm_deletes", "secrets_profile"])]
        adopt_memory: Option<Vec<String>>,
    },
    /// Change this machine's agent settings (applied the next time the agent starts, but
    /// `--own-worktrees` and `--prompt-answers off` count from the next prompt on, and
    /// `--fleet-login` within a minute).
    Set {
        /// Command that runs Claude Code here, as one quoted string split on whitespace, e.g.
        /// `--claude "env CLAUDE_CONFIG_DIR=/x claude"`.
        #[arg(long, value_name = "CMD")]
        claude: Option<String>,
        /// Claude Code config dir when it isn't `~/.claude` (set as `CLAUDE_CONFIG_DIR` for every
        /// `claude` the agent or a view runs here); `""` clears it.
        #[arg(long, value_name = "DIR", value_parser = crate::cli::path_or_empty())]
        claude_config_dir: Option<PathBuf>,
        /// `[user@]host` a view uses to attach to this machine.
        #[arg(long, value_name = "TARGET")]
        ssh: Option<String>,
        /// A repo sessions can be dispatched to (repeatable); replaces the list.
        #[arg(long = "repo", value_name = "NAME=PATH", value_parser = parse_repo)]
        repos: Vec<(String, String)>,
        /// A folder whose subfolders are offered too, git repos or not; hidden ones aren't
        /// (repeatable; replaces the list). Only `--repo` repos are cleaned up automatically.
        #[arg(long = "repo-root", value_name = "DIR")]
        repo_roots: Vec<String>,
        /// Command whose stdout is one number (lower = more room), used for placement; one quoted
        /// string split on whitespace.
        #[arg(long, value_name = "CMD")]
        probe: Option<String>,
        /// A Claude Code profile (settings dir, e.g. `~/.claude-work`) the agent serves
        /// (repeatable; replaces the list; the first is the default and the only one the agent
        /// writes to). `""` clears it: the one `--claude-config-dir` names.
        #[arg(long = "profile", value_name = "DIR")]
        profiles: Vec<String>,
        /// A hidden folder directly in home, e.g. `~/.mytool`, whose files a session's
        /// references open (and where a session's work tree is a root) as if it weren't hidden
        /// (repeatable; replaces the list). `""` clears it. Credentials and settings folders
        /// (`.ssh`, `.config`, `.claude*`, …) are refused.
        #[arg(long = "share-hidden", value_name = "DIR")]
        share_hidden: Vec<String>,
        /// The colour new sessions in a project (git worktrees included) get when they have none,
        /// e.g. `--project-color ~/git/example-app=green`: red, blue, green, yellow, purple,
        /// orange, pink or cyan, as `/color` takes them. A repo, given by its folder or its
        /// remote (`github.com/acme/app`), is known by its remote, so wherever another machine
        /// keeps it; any other folder by its path. The deepest match wins; a colour a session
        /// already has, or that its user reset, is left alone. Repeatable; replaces the list.
        /// `""` clears it.
        #[arg(long = "project-color", value_name = "PROJECT=COLOR")]
        project_colors: Vec<String>,
        /// What this machine is for: `heavy` (the default: a desktop or mini) or `light` (too
        /// little memory for builds: sessions that build go elsewhere, automated ones and
        /// assistants go there while it has room; give it a `--capacity` of its own).
        #[arg(long, value_name = "ROLE", value_parser = parse_role)]
        role: Option<crate::fleet::proto::MachineRole>,
        /// Where this machine sits: `local` (the one you work at: a laptop) or `remote` (one
        /// you reach over the network). Unset counts as `remote`; `agent service install
        /// --headless` sets `remote` when unset. `@local` and `@remote` target by it.
        #[arg(long, value_name = "LOCATION", value_parser = parse_location)]
        location: Option<crate::fleet::proto::MachineLocation>,
        /// Project weight units this machine carries (heavy project 3, medium 2, light 1);
        /// `auto` derives it from the hardware: min(cores / 1.5, memory GB / 5), halved for
        /// `--role light`.
        #[arg(long, value_name = "N|auto", value_parser = parse_capacity)]
        capacity: Option<Capacity>,
        /// Also mark the `--repo` repos trusted in Claude Code (as `pooltime agent trust`).
        #[arg(long, requires = "repos")]
        trust: bool,
        /// Keep pooltime on the fleet server's version by itself (`on`, the default) or not
        /// (`off`): see `pooltime agent doctor` for where it stands.
        #[arg(long, value_name = "on|off", value_parser = parse_on_off)]
        auto_update: Option<bool>,
        /// Restart idle sessions on a newly installed Claude Code by itself (`on`, the default)
        /// or not (`off`: only when asked, with `pooltime fleet respawn`).
        #[arg(long, value_name = "on|off", value_parser = parse_on_off)]
        auto_respawn: Option<bool>,
        /// Let sessions go on with what they were doing after this machine was restarted or lost
        /// its power (`on`, the default), or leave them asleep (`off`).
        #[arg(long, value_name = "on|off", value_parser = parse_on_off)]
        auto_resume: Option<bool>,
        /// List the sessions on the other machines as local peers here, so `SendMessage`
        /// reaches them (`on`, the default; macOS only), or not (`off`). See `[peers]` in
        /// docs/fleet.md.
        #[arg(long, value_name = "on|off", value_parser = parse_on_off)]
        peers: Option<bool>,
        /// Answer yes by itself when a session or its subagent enters a worktree of its own
        /// project: `off`, `all` (every project on this machine) or GitHub projects,
        /// `OWNER/REPO[,OWNER/REPO...]` (replaces the list). Counts from the next prompt on,
        /// with no restart. See "Entering a worktree without asking" in docs/fleet.md.
        #[arg(long, value_name = "off|all|OWNER/REPO[,...]", value_parser = parse_own_worktrees)]
        own_worktrees: Option<crate::fleet::agent::config::OwnWorktrees>,
        /// Let a view allow or deny a permission prompt (`on`) or not (`off`, the default). Off
        /// counts from the next prompt on, and lets one that waits go within 3 s. On counts at
        /// once if the agent was started with it on, otherwise after the agent restarts. See
        /// "Allow and Deny from a view" in docs/fleet.md.
        #[arg(long, value_name = "on|off", value_parser = parse_on_off)]
        prompt_answers: Option<bool>,
        /// Take the fleet server's Bitwarden login, which `pooltime secrets` needs here (`on`; it
        /// replaces one typed here),
        /// or keep the one this machine has (`off`). `auto` (the default) takes it on every Mac
        /// but a `--role light` one and one set up without secrets. macOS only; counts within a
        /// minute, with no restart. See docs/secrets.md.
        #[arg(long, value_name = "on|off|auto", value_parser = parse_fleet_login)]
        fleet_login: Option<FleetLogin>,
    },
    /// MCP servers the fleet server signs in to once for every machine (`pooltime server mcp`):
    /// sign one in again from here, list them, or choose whether this machine uses them
    /// (by default every machine but a `light` one, the laptop that signs in itself).
    #[command(subcommand)]
    Mcp(AgentMcpCmd),
    /// Command-line sign-ins made on this machine (gh, and the tools `[[credentials.tools]]` in
    /// agent.toml names) published to every fleet machine as secrets, so those tools work in
    /// every session with no sign-in there. For the machine you sign in on (the seed).
    #[command(subcommand)]
    Credentials(AgentCredentialsCmd),
    /// The stand-in process of one remote Claude Code session (spawned by the agent, which
    /// speaks JSON lines to it on stdin/stdout; see `fleet::peers::standin`).
    #[command(hide = true)]
    Peer {
        /// The profile's `sessions/` folder to publish the peer entry in.
        #[arg(long)]
        sessions_dir: PathBuf,
        /// Where to bind the peer's socket.
        #[arg(long)]
        sock_dir: PathBuf,
    },
    /// Make the inbox a moving session's files are copied into with rsync over fleet SSH
    /// (`<agent folder>/moves/<MOVE_ID>.in`) and print its path. Run by the source's agent
    /// through `pooltime ssh`.
    #[command(hide = true)]
    MoveInbox {
        #[arg(value_name = "MOVE_ID")]
        move_id: String,
    },
    /// Serve git for a moving session's commits over fleet SSH: `upload-pack` (the source, a
    /// fetch of the move's pinned ref and branch only), `receive-pack` (the target, a push into
    /// the move's own refs of repo `--repo`), or `probe`. Run by the other machine's agent
    /// through `pooltime ssh`, git appending the move id.
    #[command(hide = true)]
    MoveGit {
        #[arg(value_name = "ACTION")]
        action: String,
        /// The target's repo a push goes into (`receive-pack`).
        #[arg(long)]
        repo: Option<String>,
        #[arg(value_name = "MOVE_ID")]
        move_id: Option<String>,
    },
    /// Claude Code's `PostToolUse` hook for `PushNotification` (the pooltime plugin's): hands the
    /// message in the hook's JSON on stdin to the fleet server, which pushes it to the owner's
    /// phone. Always exits 0, silent unless it is delivered.
    #[command(hide = true)]
    NotifyHook,
    /// Mark repos trusted in Claude Code, in every profile the agent serves: a session refuses
    /// to start in a folder whose trust prompt nobody accepted.
    #[command(group(ArgGroup::new("which").required(true).args(["repos", "all"])))]
    Trust {
        /// Repo names (from `agent set --repo` or a repo root) or folders.
        repos: Vec<String>,
        /// Every repo the agent offers by name (`--repo`).
        #[arg(long)]
        all: bool,
    },
    /// Check this machine's agent: its settings, the fleet server and its token, `claude`, each
    /// repo's trust, inference, and the profile against the fleet's. Exit 1 on any ✗.
    Doctor {
        /// Then offer, profile by profile, to add what is missing: the guard rules that keep
        /// Claude sessions away from the Bitwarden login (`pooltime secrets guard`).
        #[arg(long)]
        fix: bool,
    },
    /// Run the cleanup once, now: worktrees by their removal tiers (merged ones after
    /// `[cleanup] worktree_idle_hours`), build output, caches over their cap, and the folders of
    /// sessions with no project.
    Cleanup {
        /// Only print what would be removed and why.
        #[arg(long)]
        dry_run: bool,
        /// Print every decision as JSON instead.
        #[arg(long)]
        json: bool,
        /// Print the cleanup log (what earlier passes removed) instead of running a pass.
        #[arg(long)]
        log: bool,
    },
    /// Point a Claude Code config dir at an Anthropic-compatible endpoint (writes its settings.json
    /// `env`).
    Setup {
        #[arg(long)]
        base_url: String,
        /// File holding the auth token; the token is never printed.
        #[arg(long)]
        auth_token_file: PathBuf,
        /// Claude Code config dir (default: CLAUDE_CONFIG_DIR or ~/.claude).
        #[arg(long)]
        claude_config_dir: Option<PathBuf>,
    },
    /// Run the agent as a background service (launchd or systemd) that starts at login.
    #[command(subcommand)]
    Service(ServiceCmd),
}

#[derive(Debug, Subcommand)]
pub enum ServiceCmd {
    /// Install (or replace) the service and start it.
    Install {
        /// Run from boot without anyone logging in (a headless machine): on macOS a launchd
        /// daemon in /Library/LaunchDaemons running as you (installed through sudo); on Linux
        /// the user unit with `loginctl enable-linger`.
        #[arg(long)]
        headless: bool,
        /// Suffix for the service's name, so a second agent (with its own POOLTIME_HOME) can
        /// run beside the default one, e.g. `--name sandbox`.
        #[arg(long, value_name = "NAME", value_parser = service::parse_name)]
        name: Option<String>,
        /// With --headless: don't run sudo; print the root steps to run instead.
        #[arg(long, requires = "headless")]
        print: bool,
        /// Without a terminal, run sudo anyway as `sudo -n` (only works where sudo needs no
        /// password). Without this, sudo is never run without a terminal to ask on.
        #[arg(long, conflicts_with = "print")]
        yes: bool,
    },
    /// Have the launcher run the installed service (the agent starts this itself, once).
    #[command(hide = true)]
    UseLauncher {
        #[arg(long, value_name = "NAME", value_parser = service::parse_name)]
        name: Option<String>,
    },
    /// Stop the service and remove it.
    Uninstall {
        /// The suffix it was installed with.
        #[arg(long, value_name = "NAME", value_parser = service::parse_name)]
        name: Option<String>,
        /// Don't run sudo for a headless service; print the root steps to run instead.
        #[arg(long)]
        print: bool,
        /// Without a terminal, run sudo anyway as `sudo -n` (see `install --yes`).
        #[arg(long, conflicts_with = "print")]
        yes: bool,
    },
}

/// What a user types at `ask_share` to sync through the fleet server.
const SHARE_VIA_SERVER: &str = "server";

/// On the seed syncing through the server: make the default profile's `rules` folder when it
/// has none, so the agent can add the fleet rule (it only writes into a folder already there,
/// leaving sync's view of a missing folder alone). Claude Code reads the folder as is.
fn seed_rules_dir(cfg: &AgentConfig) {
    if !(cfg.share.server && cfg.share.seed) {
        return;
    }
    let Some(profile) = cfg
        .profile_dirs(Some(cfg.claude_cli().resolved_config_dir()))
        .into_iter()
        .next()
    else {
        return;
    };
    if profile.is_dir() {
        if let Err(e) = std::fs::create_dir_all(profile.join("rules")) {
            eprintln!("could not make {}: {e}", profile.join("rules").display());
        }
    }
}

/// At join, on a terminal: share Claude files, and is this machine the seed?
fn ask_share() -> anyhow::Result<Option<(PathBuf, bool)>> {
    use std::io::{BufRead, IsTerminal, Write};
    if !std::io::stdin().is_terminal() {
        return Ok(None);
    }
    let ask = |q: &str| -> anyhow::Result<String> {
        print!("{q}");
        std::io::stdout().flush()?;
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        Ok(line.trim().to_owned())
    };
    let share = ask(
        "Share Claude files (settings, skills, memory…): `server` to sync through the fleet server, a mounted folder, or empty to skip: ",
    )?;
    if share.is_empty() {
        return Ok(None);
    }
    let share = PathBuf::from(share);
    if share.as_os_str() != SHARE_VIA_SERVER && !share.is_dir() {
        bail!("{} is not a mounted folder", share.display());
    }
    let seed = ask("Is this the first machine, whose Claude files everyone starts from? [y/N] ")?;
    Ok(Some((share, matches!(seed.as_str(), "y" | "Y" | "yes"))))
}

/// At join, on a terminal with more than one Claude Code profile here: which to serve?
fn ask_profiles(cfg: &AgentConfig) -> anyhow::Result<Option<Vec<String>>> {
    use std::io::{BufRead, IsTerminal, Write};
    if !std::io::stdin().is_terminal() || !cfg.claude_profiles.is_empty() {
        return Ok(None);
    }
    let Some(home) = crate::config::home_dir() else {
        return Ok(None);
    };
    let found = crate::claude_code::discover(&home);
    if found.len() < 2 {
        return Ok(None);
    }
    println!("Claude Code profiles here:");
    let shown = |p: &crate::claude_code::Profile| match p.settings_dir.strip_prefix(&home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.settings_dir.display().to_string(),
    };
    for (i, p) in found.iter().enumerate() {
        println!("  {}) {}", i + 1, shown(p));
    }
    print!("Serve which (e.g. 1,2; the first is the default and the only one written to), empty for one: ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    let mut picked = Vec::new();
    for w in line.split([',', ' ']).filter(|w| !w.trim().is_empty()) {
        let n: usize = w
            .trim()
            .parse()
            .map_err(|_| anyhow::anyhow!("not a number: {w}"))?;
        let p = found
            .get(n.wrapping_sub(1))
            .ok_or_else(|| anyhow::anyhow!("no profile {n}"))?;
        let s = shown(p);
        if !picked.contains(&s) {
            picked.push(s);
        }
    }
    Ok((!picked.is_empty()).then_some(picked))
}

/// Serve the profiles `dirs` (replacing the list; a single `""` clears it). Refused, leaving
/// `cfg` as it was, when the agent couldn't serve them: two with the same id, a dir with spaces,
/// or a wrapper `claude` command with more than one. Returns notes (folders not there yet).
fn set_profiles(
    cfg: &mut AgentConfig,
    dirs: Vec<String>,
    home: &std::path::Path,
) -> anyhow::Result<Vec<String>> {
    if dirs.len() == 1 && dirs[0].is_empty() {
        cfg.claude_profiles.clear();
        return Ok(Vec::new());
    }
    if let Some(d) = dirs
        .iter()
        .find(|d| d.is_empty() || d.contains(char::is_whitespace))
    {
        bail!("--profile {d:?}: a profile folder must be named, without spaces");
    }
    let mut next = cfg.clone();
    next.claude_profiles = dirs;
    let set = agent::profiles::ProfileSet::new(&next, &next.claude_cli(), home)?;
    let notes = set
        .all()
        .iter()
        .filter(|p| !p.dir.is_dir())
        .map(|p| {
            format!(
                "note: {} isn't there yet; the agent reports it missing until it is",
                p.dir.display()
            )
        })
        .collect();
    *cfg = next;
    Ok(notes)
}

/// Share the hidden folders `dirs` (replacing the list; a single `""` clears it), each checked
/// against `home` ([`agent::files::shareable_hidden`]). Refused, leaving `cfg` as it was, when
/// one can't be shared.
fn set_share_hidden(
    cfg: &mut AgentConfig,
    dirs: Vec<String>,
    home: &std::path::Path,
) -> anyhow::Result<()> {
    if dirs.len() == 1 && dirs[0].is_empty() {
        cfg.share_hidden.clear();
        return Ok(());
    }
    let mut list: Vec<PathBuf> = Vec::new();
    for d in dirs {
        if d.is_empty() {
            bail!("--share-hidden \"\": name a folder (a single \"\" clears the list)");
        }
        agent::files::shareable_hidden(std::path::Path::new(&d), home)
            .map_err(|e| anyhow::anyhow!("--share-hidden {d}: {e}"))?;
        let d = PathBuf::from(d);
        if !list.contains(&d) {
            list.push(d);
        }
    }
    cfg.share_hidden = list;
    Ok(())
}

/// Colour sessions by project: `PROJECT=COLOR` entries (replacing the list; a single `""` clears
/// it), each a repo by its remote or a folder resolved, and each colour checked. Refused, leaving `cfg` as
/// it was, when one is not valid.
fn set_project_colors(cfg: &mut AgentConfig, entries: Vec<String>) -> anyhow::Result<()> {
    if entries.len() == 1 && entries[0].is_empty() {
        cfg.colors.clear();
        return Ok(());
    }
    let mut colors = std::collections::BTreeMap::new();
    for e in entries {
        let (dir, color) = agent::colors::parse_project_color(&e)?;
        if colors.get(&dir).is_some_and(|c| c != color) {
            anyhow::bail!("--project-color: two colours for {dir}");
        }
        colors.insert(dir, color.to_owned());
    }
    cfg.colors = colors;
    Ok(())
}

/// One line saying which projects colour their sessions.
fn describe_project_colors(cfg: &AgentConfig) -> String {
    if cfg.colors.is_empty() {
        return "no default session colours".into();
    }
    let pairs: Vec<String> = cfg
        .colors
        .iter()
        .map(|(d, c)| format!("{d} = {c}"))
        .collect();
    format!("default session colours: {}", pairs.join(", "))
}

/// After `claude` ran with the lock let go: what was checked is what is saved only if `agent.toml` is as it was
/// when `before` was read. Not counting `colors`, which the running agent writes by itself: the file's go into
/// `cfg`, so that saving doesn't bring back the old ones.
fn ensure_unchanged_since(
    dir: &std::path::Path,
    before: &AgentConfig,
    cfg: &mut AgentConfig,
) -> anyhow::Result<()> {
    let mut now = AgentConfig::load(dir)?;
    let colors = std::mem::take(&mut now.colors);
    let mut was = before.clone();
    was.colors.clear();
    anyhow::ensure!(
        now == was,
        "agent.toml changed while the profiles were checked; nothing was changed: run it again"
    );
    cfg.colors = colors;
    Ok(())
}

/// What `agent join` saves after asking which profiles to serve: the list, onto the file as it is now (not as it
/// was when the questions began: `agent set` may have changed other things meanwhile).
fn save_join_profiles(dir: &std::path::Path, serving: Vec<String>) -> anyhow::Result<AgentConfig> {
    AgentConfig::update(dir, |c| {
        c.claude_profiles = serving;
        Ok(())
    })
}

/// What `agent join` saves after asking whether to share Claude files: `share.*`, onto the file as it is now.
fn save_join_share(
    dir: &std::path::Path,
    share: PathBuf,
    seed: bool,
) -> anyhow::Result<AgentConfig> {
    AgentConfig::update(dir, |c| {
        if share.as_os_str() == SHARE_VIA_SERVER {
            c.share.server = true;
        } else {
            c.share.dir = share;
        }
        c.share.seed = seed;
        Ok(())
    })
}

/// Run each profile's `claude` once to check it lists from its own folder
/// ([`agent::profiles::ProfileSet::verify`]); the agent makes the same check when it starts.
async fn verify_profiles(cfg: &AgentConfig) -> anyhow::Result<()> {
    let home = crate::config::home_dir().unwrap_or_default();
    agent::profiles::ProfileSet::new(cfg, &cfg.claude_cli(), &home)?
        .verify()
        .await
}

/// One line saying which hidden folders sessions' references open.
fn describe_share_hidden(cfg: &AgentConfig) -> String {
    if cfg.share_hidden.is_empty() {
        return "sharing no hidden folders".into();
    }
    let dirs: Vec<String> = cfg
        .share_hidden
        .iter()
        .map(|d| d.display().to_string())
        .collect();
    format!("sharing hidden folders: {}", dirs.join(", "))
}

/// What to do after a join: add repos when there are none yet (a first join), else start (or
/// restart) the agent.
fn join_next_step(cfg: &AgentConfig) -> &'static str {
    if cfg.repos.is_empty() && cfg.repo_roots.is_empty() {
        "next: pooltime agent set --repo NAME=PATH ..., then pooltime agent run"
    } else {
        "next: pooltime agent run (or restart the agent service)"
    }
}

/// `--capacity`: a number of weight units, or derived from the hardware.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capacity {
    Auto,
    Units(u32),
}

fn parse_on_off(s: &str) -> Result<bool, String> {
    match s {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err("expected on or off".into()),
    }
}

/// `--own-worktrees`: `off`, `all` or a list of GitHub projects (`OWNER/REPO`, comma-separated).
fn parse_own_worktrees(s: &str) -> Result<crate::fleet::agent::config::OwnWorktrees, String> {
    use crate::fleet::agent::config::OwnWorktrees;
    match s.trim().to_ascii_lowercase().as_str() {
        "off" => return Ok(OwnWorktrees::All(false)),
        "all" => return Ok(OwnWorktrees::All(true)),
        _ => {}
    }
    let mut projects: Vec<String> = Vec::new();
    for p in s.split(',').map(str::trim) {
        if !crate::fleet::proto::valid_github_project(p) {
            return Err(if p.is_empty() {
                "name `off`, `all` or GitHub projects as OWNER/REPO, separated by commas".into()
            } else {
                format!(
                    "`{p}` is no GitHub project: write OWNER/REPO (a name that starts with a dot \
                     can't be listed), or `off` or `all`"
                )
            });
        }
        if !projects.iter().any(|q| q.eq_ignore_ascii_case(p)) {
            projects.push(p.to_owned());
        }
    }
    Ok(OwnWorktrees::Of(projects))
}

/// What `agent set --own-worktrees` says it did.
fn describe_own_worktrees(on: &crate::fleet::agent::config::OwnWorktrees) -> String {
    use crate::fleet::agent::config::OwnWorktrees;
    let counts = "counts from the next prompt on, no restart needed";
    match on {
        OwnWorktrees::All(false) => {
            format!("own worktrees off: Claude Code's question to enter one reaches you again ({counts})")
        }
        OwnWorktrees::All(true) => format!(
            "own worktrees on in every project on this machine ({counts})\n\
             warning: a worktree holding somebody else's pull request is the project's own, too: a session \
             enters it without asking you and loads its CLAUDE.md, settings and hooks"
        ),
        OwnWorktrees::Of(projects) => format!(
            "own worktrees on in {} ({counts})",
            projects.join(", ")
        ),
        OwnWorktrees::Unknown(_) => String::new(),
    }
}

fn parse_role(s: &str) -> Result<crate::fleet::proto::MachineRole, String> {
    use crate::fleet::proto::MachineRole;
    match s {
        "heavy" => Ok(MachineRole::Heavy),
        "light" => Ok(MachineRole::Light),
        _ => Err("expected heavy or light".into()),
    }
}

/// `--fleet-login`: `[secrets] fleet_login`, unset for `auto`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FleetLogin(Option<bool>);

fn parse_fleet_login(s: &str) -> Result<FleetLogin, String> {
    match s {
        "on" => Ok(FleetLogin(Some(true))),
        "off" => Ok(FleetLogin(Some(false))),
        "auto" => Ok(FleetLogin(None)),
        _ => Err("expected on, off or auto".into()),
    }
}

/// What `agent set --fleet-login` says it did (`cfg` as saved).
fn describe_fleet_login(cfg: &AgentConfig, os: &str, fleet_dir: &std::path::Path) -> &'static str {
    if os != "macos" {
        "the fleet's Bitwarden login doesn't come here: pooltime secrets works on macOS only"
    } else if cfg.takes_secrets_login(os, fleet_dir) {
        "the fleet's Bitwarden login comes here: within a minute, no restart needed, once the \
         fleet server has one"
    } else {
        "the fleet's Bitwarden login doesn't come here (a copy already saved stays, no longer \
         updated)"
    }
}

fn parse_location(s: &str) -> Result<crate::fleet::proto::MachineLocation, String> {
    use crate::fleet::proto::MachineLocation;
    match s {
        "local" => Ok(MachineLocation::Local),
        "remote" => Ok(MachineLocation::Remote),
        _ => Err("expected local or remote".into()),
    }
}

/// A headless service install marks the machine `remote`, unless it already has a location
/// (the owner may have set `local`). Returns whether `cfg` changed.
fn apply_headless_location(cfg: &mut AgentConfig, headless: bool) -> bool {
    if headless && cfg.location.is_none() {
        cfg.location = Some(crate::fleet::proto::MachineLocation::Remote);
        return true;
    }
    false
}

fn parse_capacity(s: &str) -> Result<Capacity, String> {
    if s == "auto" {
        return Ok(Capacity::Auto);
    }
    match s.parse::<u32>() {
        Ok(n) if n > 0 => Ok(Capacity::Units(n)),
        _ => Err("expected a whole number of weight units (1 or more) or auto".into()),
    }
}

/// One line saying what this machine reports for placement.
fn describe_placement(cfg: &AgentConfig) -> String {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(0);
    let cap = cfg.capacity_for(cores, agent::resources::mem_total());
    let how = if cfg.capacity.is_some() {
        "set"
    } else if cfg.max_sessions != agent::config::DEFAULT_MAX_SESSIONS {
        "from max_sessions"
    } else {
        "derived from this machine's cores and memory"
    };
    format!(
        "role {}, location {}, capacity {cap} weight units ({how})",
        cfg.role.as_str(),
        cfg.location.unwrap_or_default().as_str()
    )
}

/// The join code in `path` (`-`: stdin), trimmed.
fn read_code_file(path: &std::path::Path) -> anyhow::Result<String> {
    use std::io::Read;
    let mut text = String::new();
    if path.as_os_str() == "-" {
        std::io::stdin()
            .take(64 << 10)
            .read_to_string(&mut text)
            .context("read the join code from stdin")?;
    } else {
        text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    }
    let code = text.trim();
    if code.is_empty() {
        bail!("no join code in {}", path.display());
    }
    Ok(code.to_owned())
}

fn split_command(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_owned).collect()
}

fn parse_repo(s: &str) -> Result<(String, String), String> {
    match s.split_once('=') {
        Some((n, p)) if !n.is_empty() && !p.is_empty() => Ok((n.into(), p.into())),
        _ => Err("expected NAME=PATH".into()),
    }
}

#[derive(Debug, Subcommand)]
pub enum AgentCredentialsCmd {
    /// The tools whose sign-ins this machine can publish: their command, the variables each
    /// goes into, whether it is signed in here and when it was last published (never a value).
    List,
    /// Publish the tools' current sign-ins now (the fleet server must allow this machine:
    /// `pooltime server secret allow-adopt MACHINE` there).
    Adopt {
        /// The tools to publish; with none, every one signed in here.
        tools: Vec<String>,
        /// Only show what would be published.
        #[arg(long)]
        dry_run: bool,
        /// Also publish new sign-ins every minute (`on`), or stop (`off`; what was published
        /// stays until `pooltime server secret rm`).
        #[arg(long, value_parser = ["on", "off"])]
        auto: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum AgentMcpCmd {
    /// Sign the fleet server in to NAME, as Claude Code signs in to it here: run it on the
    /// machine with the browser. Any remote MCP server this profile uses: a plugin's, the user
    /// scope's, a project's `.mcp.json` or local scope (bound to that repo: inside a repo that
    /// defines NAME, that repo's). The browser comes back to this machine
    /// (`http://localhost:PORT/callback`), which hands the sign-in to the fleet server: a
    /// server's `oauth` block (Slack's plugin) gives the client id and port, so no app of yours;
    /// any other registers a client dynamically, on a free port. A name the broker has is signed
    /// in again at its URL; a new one needs this machine allowed to add names
    /// (`pooltime server secret allow-adopt MACHINE`). Pointing a name at another URL is done on
    /// the fleet server (`pooltime server mcp login`).
    Login {
        #[arg(required_unless_present = "all")]
        name: Option<String>,
        /// Every remote server this profile and its projects use, one browser sign-in at a
        /// time, except ones the broker has and that work, and names kept here
        /// (`agent mcp use --skip`).
        #[arg(long, conflicts_with_all = ["name", "url", "repo", "client_id", "client_secret", "callback_port"])]
        all: bool,
        /// With --all: only list what would be signed in, and what is left and why.
        #[arg(long, requires = "all")]
        dry_run: bool,
        /// The URL (default: the broker's for NAME, else the configured one); another URL than
        /// the broker's is refused.
        #[arg(long)]
        url: Option<String>,
        /// The profile id it is brokered for (default: this agent's default profile).
        #[arg(long)]
        profile: Option<String>,
        /// The repo a project's sign-in is bound to (its git remote, `github.com/OWNER/REPO`,
        /// or its config sync key). Default: the current repo, when it defines NAME (or the
        /// broker has NAME for it).
        #[arg(long, value_name = "REPO")]
        repo: Option<String>,
        /// A client id registered with the server, for servers without dynamic client
        /// registration (its redirect URL: `http://localhost:PORT/callback` with
        /// --callback-port, else `pooltime server mcp callback-url`). Default: the server's
        /// `oauth.clientId` in its config (a plugin's .mcp.json).
        #[arg(long)]
        client_id: Option<String>,
        /// Also read a client secret for --client-id from stdin (a terminal gets a hidden
        /// prompt).
        #[arg(long, requires = "client_id")]
        client_secret: bool,
        /// OAuth scopes to ask for (space-separated); default: what the server advertises.
        #[arg(long)]
        scope: Option<String>,
        /// The localhost port the browser comes back to (default: the config's
        /// `oauth.callbackPort`, else a free one).
        #[arg(long, value_name = "PORT")]
        callback_port: Option<u16>,
        /// Don't wait for the browser here, only print the link (to open on another device;
        /// the default in an SSH session): with a config's localhost callback, finish with
        /// `pbpaste | pooltime agent mcp finish` and the address the browser ended on copied;
        /// without one, the browser comes back to the fleet server's public URL.
        #[arg(long)]
        no_listen: bool,
        /// Sign in a server Claude Code doesn't use here (a rejected or unapproved `.mcp.json`
        /// server, one turned off) without asking; without a terminal, it is refused otherwise.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Finish a sign-in whose browser came back to a localhost address nothing listened on:
    /// reads the whole address the browser ended on (`http://localhost:PORT/callback?code=…`)
    /// from stdin (`pbpaste | pooltime agent mcp finish`), or asks for it at a terminal, hidden.
    /// Never an argument: it holds a sign-in code, which a shell keeps in its history.
    Finish,
    /// List the fleet server's brokered MCP servers and which this machine uses.
    List,
    /// Whether this machine uses brokered servers: `auto` (every role but `light`), `on` or
    /// `off`; --skip names ones it keeps signing in to by itself. Applied within a minute.
    Use {
        #[arg(value_enum)]
        mode: Option<agent::mcp::BrokerMode>,
        /// Names this machine keeps to itself (comma-separated; replaces the list; "" clears).
        #[arg(long, value_delimiter = ',')]
        skip: Option<Vec<String>>,
    },
    /// Move MCP sign-ins Claude Code made on this machine (its plugins', user-scope and repo
    /// servers') into the fleet server's broker, so every machine uses them with no sign-in of
    /// its own. A transfer, not a copy (refresh tokens rotate): the broker refreshes each once
    /// to prove it, then this machine drops its copy and uses the broker for that name. On a
    /// failure nothing changes here. Sessions keep running: each sign-in is taken out of
    /// Claude Code's store while it moves, so none of them refreshes it meanwhile. Adding a name
    /// the broker lacks needs this machine named on the fleet server once
    /// (`pooltime server secret allow-adopt MACHINE`, or `server mcp allow-adopt MACHINE --profile ID`).
    Adopt {
        /// The servers to move (as Claude Code names them, a plugin's by its server name);
        /// with none, --all.
        names: Vec<String>,
        /// Every signed-in server that can move.
        #[arg(long, conflicts_with = "names")]
        all: bool,
        /// Only show what would move, and what stays and why.
        #[arg(long)]
        dry_run: bool,
        /// Also move new sign-ins every minute (`on`), or stop (`off`; a sign-in held out of
        /// Claude Code's store by an unsettled move goes back). For the machine you sign in on
        /// (the seed).
        #[arg(long, value_parser = ["on", "off"])]
        auto: Option<String>,
        /// Put every sign-in held out of Claude Code's store by a move that wasn't settled back
        /// into it, without asking the fleet server (one that is gone, or a move no longer
        /// wanted).
        #[arg(long, conflicts_with_all = ["names", "all", "dry_run", "auto"])]
        restore: bool,
        /// Delete the copy this machine holds of NAME's sign-in (one an unsettled move, or an
        /// older pooltime, took out of Claude Code's store), putting it back nowhere; repeat for
        /// more.
        #[arg(long, value_name = "NAME", conflicts_with_all = ["names", "all", "dry_run", "auto", "restore"])]
        drop: Vec<String>,
    },
    /// Stop treating NAME as moved from here, so the agent lifts its deny at its next pass.
    /// Claude Code here then reaches the upstream again with the copy of the sign-in it kept,
    /// which the broker already used: the provider may revoke the broker's sign-in for every
    /// machine. Without --force, only says so.
    Forget {
        /// The moved servers (as `agent mcp list` names them).
        #[arg(required = true)]
        names: Vec<String>,
        /// Do it.
        #[arg(long)]
        force: bool,
    },
    /// Claude Code's headersHelper for the fleet's tools and brokered servers: prints an
    /// Authorization header with a key for this machine's agent (or its fleet token, for the
    /// fleet server's own URL), only for those two and never to a terminal.
    #[command(hide = true)]
    Header {
        #[arg(long)]
        fleet_dir: Option<PathBuf>,
    },
}

/// A fleet API call with this machine's token; the answer's body, or the server's error.
async fn fleet_call(
    cfg: &AgentConfig,
    method: reqwest::Method,
    path: &str,
    body: Option<serde_json::Value>,
) -> anyhow::Result<bytes::Bytes> {
    use crate::fleet::proto::{PROTOCOL_VERSION, VERSION_HEADER};
    let http =
        crate::fleet::route::Http::new(&cfg.server, cfg.trust, &cfg.cert, &cfg.token, |b| b)?;
    let mut req = http
        .request(
            method,
            format!("{}{path}", cfg.server.trim_end_matches('/')),
        )
        .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
        .bearer_auth(&cfg.token)
        .timeout(std::time::Duration::from_secs(90));
    if let Some(b) = body {
        req = req
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&b)?);
    }
    let r = req
        .send()
        .await
        .with_context(|| format!("reaching the fleet server at {}", cfg.server))?;
    let status = r.status();
    let bytes = r.bytes().await?;
    if !status.is_success() {
        let why = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned))
            .unwrap_or_else(|| format!("HTTP {status}"));
        bail!("the fleet server said: {why}");
    }
    Ok(bytes)
}

/// How long [`notify_hook`] may take: Claude Code waits for it.
const NOTIFY_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// What `pooltime agent notify-hook` prints for the hook JSON on stdin: what Claude is told once
/// the fleet server took the message, else nothing, whatever went wrong.
async fn notify_hook(dir: &std::path::Path) -> Option<String> {
    use crate::fleet::proto::{NewsOutcome, NotifyAnswer, NotifyRequest};
    let told = async {
        // On a thread of its own, which nothing waits for: stdin may never close. The JSON's own
        // end is enough.
        let (tx, rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let stdin = std::io::stdin().lock();
            let mut values = serde_json::Deserializer::from_reader(stdin).into_iter();
            let _ = tx.send(values.next().and_then(Result::ok));
        });
        let input: serde_json::Value = rx.await.ok()??;
        let text = |v: &serde_json::Value| v.as_str().map(str::to_owned);
        let req = NotifyRequest {
            session_id: text(&input["session_id"])?,
            message: text(&input["tool_input"]["message"])?,
        };
        let cfg = AgentConfig::load(dir).ok()?;
        let body = serde_json::to_value(req).ok()?;
        let post = reqwest::Method::POST;
        let answer = fleet_call(&cfg, post, "/fleet/v1/notify", Some(body)).await;
        serde_json::from_slice::<NotifyAnswer>(&answer.ok()?).ok()
    };
    let answer = tokio::time::timeout(NOTIFY_WAIT, told).await.ok()??;
    let phone = match answer.delivered {
        NewsOutcome::Off => return None,
        NewsOutcome::Shown => "",
        NewsOutcome::Sent | NewsOutcome::Held => {
            ", and it goes to their phone when they are not at one"
        }
    };
    let out = serde_json::json!({"hookSpecificOutput": {
        "hookEventName": "PostToolUse",
        "additionalContext": format!("pooltime shows this to the user in its views until they \
            have seen it{phone}. Ignore \"not sent\"."),
    }});
    Some(out.to_string())
}

/// Give back, and say, every brokered MCP entry and deny entry the agent wrote in its default profile (as
/// when the broker is turned off). Nothing to do for an agent that never joined.
pub(super) fn unbroker_all(dir: &std::path::Path) -> anyhow::Result<Vec<String>> {
    let Ok(cfg) = AgentConfig::load(dir) else {
        return Ok(Vec::new());
    };
    let home = crate::config::home_dir().unwrap_or_default();
    let set = agent::profiles::ProfileSet::new(&cfg, &cfg.claude_cli(), &home)?;
    let p = set.default();
    let agreed = cfg
        .share
        .server
        .then(|| agent::sync::agreed_mcp_servers(dir, &p.id, &home))
        .flatten();
    let cj = crate::claude_code::Profile::from_dir(&p.dir, &home).claude_json;
    let mut had = agent::mcp::brokered_here(dir, &p.id);
    had.extend(
        agent::mcp::brokered_in_projects(dir, &p.id)
            .into_iter()
            .map(|(path, n)| format!("{n} (in {path})")),
    );
    let settings = p.dir.join("settings.json");
    // A used-up sign-in Claude Code still holds keeps its deny; a record of what was handed
    // over that can't be read keeps everything as it is (fail closed).
    let adopted = match agent::adopt::adopted_checked(dir, &p.id) {
        Ok(a) => a,
        Err(e) => {
            eprintln!(
                "warning: {e:#}: brokered MCP servers and their denies left as they are (fix or \
                 remove the file, then run this again)"
            );
            return Ok(Vec::new());
        }
    };
    let handed: Vec<&agent::adopt::AdoptedName> = adopted
        .iter()
        .filter(|a| a.handed.is_some() || a.unsettled)
        .collect();
    let kept = if handed.is_empty() {
        Vec::new()
    } else {
        agent::adopt::still_held_copies(
            &handed,
            &crate::claude_code::mcp_oauth::stores(&p.dir, &home),
        )
        .0
    };
    let mut lines: Vec<String> = kept
        .iter()
        .map(|a| agent::adopt::kept_deny_line(a))
        .collect();
    if !kept.is_empty() {
        lines.push(
            "those deny entries stay after the agent is gone; to lift one, run pooltime agent mcp \
             forget NAME --force first (then uninstall again)"
                .to_owned(),
        );
    }
    let keep_denied: Vec<String> = kept.iter().map(|a| a.url.clone()).collect();
    let place = agent::mcp::Place {
        claude_json: &cj,
        settings: &settings,
        state_dir: dir,
        profile: &p.id,
        keep_denied: &keep_denied,
        busy: crate::fsutil::Busy::WRITE,
    };
    agent::mcp::apply(&place, &cfg.server, "", &[], agreed.as_ref())?;
    if agent::mcp::load_pool(dir, &p.id).written.is_some() {
        agent::mcp::apply_pool(&place, None, None)?;
        had.push(crate::claude_code::mcp::MCP_SERVER_NAME.to_owned());
    }
    if agent::mcp::load_fleet(dir, &p.id).written.is_some() {
        agent::mcp::apply_fleet(&place, None)?;
        had.push(agent::mcp::FLEET_MCP_NAME.to_owned());
    }
    if !had.is_empty() {
        lines.push(format!(
            "brokered MCP servers given back: {}",
            had.join(", ")
        ));
    }
    Ok(lines)
}

/// Put back every MCP sign-in a move left held out of Claude Code's store (`agent mcp adopt
/// --restore`, `--auto off`, and `agent service uninstall`): its lines, and whether all went.
/// `force` (the explicit `--restore`): also put back a sign-in the fleet server can't be asked
/// about.
pub(super) async fn restore_held(
    dir: &std::path::Path,
    cfg: &AgentConfig,
    force: bool,
) -> anyhow::Result<(Vec<String>, bool)> {
    let home = crate::config::home_dir().unwrap_or_default();
    let set = agent::profiles::ProfileSet::new(cfg, &cfg.claude_cli(), &home)?;
    let profile = set.default();
    if !agent::adopt::holds(dir, &profile.id) {
        return Ok((Vec::new(), true));
    }
    let cj = crate::claude_code::Profile::from_dir(&profile.dir, &home).claude_json;
    let r = agent::adopt::restore(
        &agent::adopt::Pass {
            cfg,
            state_dir: dir,
            profile: &profile.id,
            config_dir: &profile.dir,
            claude_json: &cj,
            home: &home,
            only: &[],
            dry_run: false,
            stores: crate::claude_code::mcp_oauth::stores,
            client: None,
            sessions: agent::adopt::claude_processes,
            settle: agent::adopt::SETTLE,
            retry_stuck: true,
        },
        force,
    )
    .await;
    let ok = r.blocked.is_none() && r.failed.is_empty();
    Ok((agent::adopt::describe(&r), ok))
}

/// The doctor's config sync, secrets and MCP lines (local files only).
fn sync_checks(cfg: &AgentConfig, dir: &std::path::Path) -> Vec<agent::doctor::Check> {
    let home = crate::config::home_dir().unwrap_or_default();
    let Ok(set) = agent::profiles::ProfileSet::new(cfg, &cfg.claude_cli(), &home) else {
        return Vec::new();
    };
    let p = set.default();
    let cj = crate::claude_code::Profile::from_dir(&p.dir, &home).claude_json;
    agent::mcp_status::doctor_checks(cfg, &p.id, &cj, dir)
}

/// The id of the profile the agent writes to.
fn default_profile_id(cfg: &AgentConfig) -> anyhow::Result<String> {
    let home = crate::config::home_dir().unwrap_or_default();
    Ok(
        agent::profiles::ProfileSet::new(cfg, &cfg.claude_cli(), &home)?
            .default()
            .id
            .clone(),
    )
}

/// `pooltime agent credentials …`.
async fn agent_credentials(dir: &std::path::Path, cmd: AgentCredentialsCmd) -> anyhow::Result<i32> {
    use agent::credentials::{self as creds, Reader};
    let mut cfg = AgentConfig::load(dir)?;
    let home = crate::config::home_dir().unwrap_or_default();
    let reader = creds::CommandReader::new(&home);
    match cmd {
        AgentCredentialsCmd::List => {
            let published = creds::published(dir);
            for t in creds::tools(&cfg.credentials) {
                println!(
                    "{}: `{}` -> {}",
                    t.name,
                    t.command.join(" "),
                    t.env.join(", ")
                );
                if let Some(why) = creds::invalid(&t) {
                    println!("  can't be used: {why}");
                    continue;
                }
                match reader.read(&t).await {
                    Ok(_) => println!("  signed in here"),
                    Err(why) => println!("  {why}"),
                }
                if let Some((at, _)) = published.get(&t.name) {
                    println!("  last published {}", crate::cli::server::when(*at));
                }
            }
            for s in &cfg.credentials.skip {
                println!("{s}: skipped (agent.toml [credentials] skip)");
            }
            println!(
                "{}",
                if cfg.credentials.adopt {
                    "new sign-ins are published every minute (the agent does it)"
                } else {
                    "published only when you run pooltime agent credentials adopt (--auto on: every minute)"
                }
            );
            Ok(0)
        }
        AgentCredentialsCmd::Adopt {
            tools,
            dry_run,
            auto,
        } => {
            if let Some(a) = &auto {
                cfg = AgentConfig::update(dir, |c| {
                    c.credentials.adopt = a == "on";
                    Ok(())
                })?;
                println!(
                    "{}",
                    if cfg.credentials.adopt {
                        "sign-ins made here are published to the fleet every minute (the agent does it)"
                    } else {
                        "sign-ins made here are no longer published (what was published stays: pooltime server secret rm NAME on the fleet server)"
                    }
                );
                // Turning it on also publishes what is there now; off publishes nothing.
                if !cfg.credentials.adopt && tools.is_empty() && !dry_run {
                    return Ok(0);
                }
            }
            let mut all = creds::tools(&cfg.credentials);
            if !tools.is_empty() {
                if let Some(unknown) = tools.iter().find(|n| !all.iter().any(|t| &t.name == *n)) {
                    anyhow::bail!(
                        "{unknown}: no such tool (pooltime agent credentials list; others go in agent.toml [[credentials.tools]])"
                    );
                }
                all.retain(|t| tools.contains(&t.name));
            }
            let sender = creds::HttpSender { cfg: &cfg };
            let r = creds::run(&creds::Pass {
                tools: all,
                state_dir: dir,
                reader: &reader,
                sender: &sender,
                now_ms: crate::util::now_ms(),
                dry_run,
                force: true,
            })
            .await;
            for l in creds::describe(&r) {
                println!("{l}");
            }
            if r.iter()
                .any(|(_, o)| matches!(o, creds::Outcome::Published { .. }))
            {
                println!("machines that take secrets put them in their Claude Code settings within a minute");
            }
            Ok(
                if r.iter().any(|(_, o)| {
                    matches!(o, creds::Outcome::Failed(_) | creds::Outcome::Invalid(_))
                }) {
                    1
                } else {
                    0
                },
            )
        }
    }
}

/// Ask `question` [y/N] at a terminal; `false` without one.
fn confirm(question: &str) -> anyhow::Result<bool> {
    use std::io::{IsTerminal, Write};
    if !std::io::stdin().is_terminal() {
        return Ok(false);
    }
    eprint!("{question} [y/N] ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes" | "YES" | "Yes"))
}

/// The terminal settings [`Hidden`] changed, for a signal that ends the process while it reads.
static SAVED_TERMINAL: std::sync::OnceLock<libc::termios> = std::sync::OnceLock::new();

/// The signals that end a read at a terminal (`ISIG` stays on: Ctrl-C and Ctrl-\ still work).
const ENDING_SIGNALS: [libc::c_int; 4] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT];

extern "C" fn restore_terminal_and_die(sig: libc::c_int) {
    // SAFETY: tcsetattr, signal and raise are async-signal-safe; the settings were saved before
    // this handler was installed.
    unsafe {
        if let Some(t) = SAVED_TERMINAL.get() {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, t);
        }
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

/// [`restore_terminal_and_die`] for each of `ending` not ignored already (SIGHUP under nohup,
/// say, stays ignored), and `paused` ignored; what each was, for [`restore_signals`].
fn guard_signals(
    ending: &[libc::c_int],
    paused: &[libc::c_int],
) -> Vec<(libc::c_int, libc::sigaction)> {
    let mut previous = Vec::new();
    // SAFETY: sigaction with zeroed structs filled in by the kernel; the handler only restores
    // the saved terminal settings and re-raises.
    unsafe {
        for &sig in ending {
            let mut old: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(sig, std::ptr::null(), &mut old) != 0
                || old.sa_sigaction == libc::SIG_IGN
            {
                continue;
            }
            let mut new: libc::sigaction = std::mem::zeroed();
            new.sa_sigaction = restore_terminal_and_die as *const () as libc::sighandler_t;
            libc::sigemptyset(&mut new.sa_mask);
            if libc::sigaction(sig, &new, &mut old) == 0 {
                previous.push((sig, old));
            }
        }
        for &sig in paused {
            let mut ignore: libc::sigaction = std::mem::zeroed();
            ignore.sa_sigaction = libc::SIG_IGN;
            libc::sigemptyset(&mut ignore.sa_mask);
            let mut old: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(sig, &ignore, &mut old) == 0 {
                previous.push((sig, old));
            }
        }
    }
    previous
}

/// Put back what [`guard_signals`] changed.
fn restore_signals(previous: Vec<(libc::c_int, libc::sigaction)>) {
    for (sig, old) in previous {
        // SAFETY: restoring an action sigaction gave back.
        unsafe {
            libc::sigaction(sig, &old, std::ptr::null_mut());
        }
    }
}

/// The terminal with no echo and no line editing (a terminal's line editing cuts a line at
/// about 1 KiB; an address can be longer), signals still on; restored on drop, and by a signal
/// that ends the process meanwhile (Ctrl-C, a closed terminal, a kill), unless that signal was
/// ignored already. Ctrl-Z (`SIGTSTP`) is ignored while it reads.
struct Hidden {
    saved: libc::termios,
    previous: Vec<(libc::c_int, libc::sigaction)>,
}

impl Hidden {
    fn start() -> std::io::Result<Hidden> {
        // SAFETY: plain termios and sigaction calls on stdin, with zeroed structs filled in by
        // the kernel; the handler only restores the saved settings and re-raises.
        unsafe {
            let mut saved: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut saved) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let _ = SAVED_TERMINAL.set(saved);
            // Ctrl-Z would stop the process with the terminal left quiet: ignored while it reads.
            let previous = guard_signals(&ENDING_SIGNALS, &[libc::SIGTSTP]);
            let guard = Hidden { saved, previous };
            let mut quiet = saved;
            quiet.c_lflag &= !(libc::ICANON | libc::ECHO);
            quiet.c_cc[libc::VMIN] = 1;
            quiet.c_cc[libc::VTIME] = 0;
            if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &quiet) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(guard)
        }
    }
}

impl Drop for Hidden {
    fn drop(&mut self) {
        // SAFETY: restoring what `start` saved.
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.saved);
            restore_signals(std::mem::take(&mut self.previous));
        }
    }
}

/// The address a browser ended on, for `mcp finish`: piped in (`pbpaste | pooltime agent mcp
/// finish`), or pasted at a terminal with nothing echoed ([`Hidden`]).
pub(crate) fn read_pasted_address() -> anyhow::Result<String> {
    use std::io::{IsTerminal, Read, Write};
    let mut stdin = std::io::stdin();
    if !stdin.is_terminal() {
        let mut v = String::new();
        stdin.read_to_string(&mut v)?;
        let v = v.trim().to_owned();
        anyhow::ensure!(!v.is_empty(), "nothing on stdin");
        return Ok(v);
    }
    eprint!("the address the browser ended on (hidden; or pipe it: pbpaste | pooltime agent mcp finish): ");
    std::io::stderr().flush()?;
    let hidden = Hidden::start()?;
    let mut out = Vec::new();
    let mut b = [0u8; 1];
    loop {
        if stdin.read(&mut b)? == 0 {
            break;
        }
        match b[0] {
            b'\r' | b'\n' => break,
            // Ctrl-D: stop (Ctrl-C is a signal, which restores the terminal).
            4 => {
                drop(hidden);
                eprintln!();
                anyhow::bail!("cancelled");
            }
            // Backspace.
            8 | 127 => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    drop(hidden);
    eprintln!();
    let v = String::from_utf8(out)?.trim().to_owned();
    anyhow::ensure!(!v.is_empty(), "nothing pasted");
    Ok(v)
}

/// How one `agent mcp login` sign-in ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoginOutcome {
    SignedIn,
    /// Only the link was printed (`--no-listen`, an SSH session): it ends in the browser.
    LinkPrinted,
    Failed,
}

/// One broker sign-in from this machine (`agent mcp login`): with a localhost callback (the
/// config's port, else a free one), bind it, have the fleet server start the sign-in, open the
/// browser and relay what comes back; with `no_listen`, only print the link. `local_ok`: the
/// fleet server takes localhost callbacks (checked before anything is sent, so an older one
/// never registers a client for nothing).
async fn broker_login(
    cfg: &AgentConfig,
    profile: &str,
    name: &str,
    mut req: crate::fleet::proto::McpLoginRequest,
    r: &agent::mcp_login::Resolved,
    no_listen: bool,
    local_ok: bool,
) -> anyhow::Result<LoginOutcome> {
    use crate::fleet::proto::{McpFinishAnswer, McpLoginAnswer};
    use agent::mcp_login;
    if r.from_config {
        println!(
            "  with its config's own client (oauth.clientId{}): no app of yours needed",
            r.callback_port
                .map(|p| format!(", callback port {p}"))
                .unwrap_or_default()
        );
    }
    let local = !no_listen || req.callback_port.is_some();
    anyhow::ensure!(
        !local || local_ok,
        "the fleet server is too old to sign in with a localhost callback: update pooltime there \
         (pooltime fleet update), or sign in with --no-listen (the browser then comes back to the \
         fleet server, for a server with no oauth block)"
    );
    // Bound before the sign-in starts: a busy port stops it before anything happens. With no
    // port of the config's, a free one (the client is registered dynamically with it).
    let bound = if no_listen {
        None
    } else {
        let b = mcp_login::bind(r.callback_port.unwrap_or(0))?;
        req.callback_port = Some(b.port());
        Some(b)
    };
    let body = fleet_call(
        cfg,
        reqwest::Method::POST,
        &format!("/fleet/v1/mcp-broker/{profile}/{name}/login"),
        Some(serde_json::to_value(&req)?),
    )
    .await?;
    let a: McpLoginAnswer = serde_json::from_slice(&body)?;
    let Some(port) = req.callback_port else {
        super::server::print_login_link(name, &a.authorize_url, a.expires_ms);
        return Ok(LoginOutcome::LinkPrinted);
    };
    let want = crate::fleet::server::mcp::local_redirect_uri(port);
    anyhow::ensure!(
        a.redirect_uri.as_deref() == Some(want.as_str()),
        "the fleet server is too old to sign in with a localhost callback (it would send the \
         browser to itself): update pooltime there (pooltime fleet update)"
    );
    let Some(bound) = bound else {
        println!(
            "Open this link in a browser to sign the fleet server in to {name}:\n\n{}\n",
            a.authorize_url
        );
        println!(
            "The browser then ends on {want}?code=… (a page that doesn't load): within 10 \
             minutes, copy that whole address and run `pbpaste | pooltime agent mcp finish` (or \
             `pooltime server mcp finish` on the fleet server, the same way)."
        );
        return Ok(LoginOutcome::LinkPrinted);
    };
    let state = mcp_login::state_of(&a.authorize_url)?;
    println!(
        "Sign in in the browser (opening it now; or open this link on this machine):\n\n{}\n",
        a.authorize_url
    );
    let _ = super::client::open_browser(&a.authorize_url);
    println!(
        "waiting for the browser on {want} (up to {} minutes)…",
        mcp_login::LOCAL_WAIT.as_secs() / 60
    );
    let rcfg = std::sync::Arc::new(cfg.clone());
    let relay: mcp_login::Relay = std::sync::Arc::new(move |req| {
        let cfg = rcfg.clone();
        Box::pin(async move {
            let body = fleet_call(
                &cfg,
                reqwest::Method::POST,
                "/fleet/v1/mcp-broker/finish",
                Some(serde_json::to_value(&req)?),
            )
            .await?;
            Ok(serde_json::from_slice::<McpFinishAnswer>(&body)?)
        })
    });
    let a = mcp_login::catch(bound, state, relay, mcp_login::LOCAL_WAIT).await?;
    let (ok, msg) = mcp_login::describe(&a, name);
    if ok {
        println!("{msg}");
        Ok(LoginOutcome::SignedIn)
    } else {
        eprintln!("{msg}");
        Ok(LoginOutcome::Failed)
    }
}

async fn agent_mcp(dir: &std::path::Path, cmd: AgentMcpCmd) -> anyhow::Result<i32> {
    use crate::fleet::proto::{McpBrokerList, McpFinishAnswer, McpLoginRequest};
    if let AgentMcpCmd::Header { fleet_dir } = cmd {
        use std::io::IsTerminal;
        anyhow::ensure!(
            !std::io::stdout().is_terminal(),
            "this prints a credential for Claude Code's headersHelper; it never writes to a terminal"
        );
        let fdir = fleet_dir.as_deref().unwrap_or(dir);
        let url = std::env::var("CLAUDE_CODE_MCP_SERVER_URL").ok();
        let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty());
        let config_dir = config_dir.map(PathBuf::from).unwrap_or_else(|| {
            let home = std::env::var_os("HOME").unwrap_or_default();
            PathBuf::from(home).join(".claude")
        });
        // Claude Code shows nothing when a helper fails (it falls back to OAuth): every refusal
        // is logged for `pooltime agent mcp list`.
        let answer = AgentConfig::load(fdir).and_then(|cfg| {
            let session = agent::mcp::session_of_this(&config_dir);
            agent::mcp::header_json(
                &cfg.server,
                &cfg.inference.relay_url(),
                || agent::mcp_relay::local_key(fdir),
                &cfg.token,
                url.as_deref(),
                session.as_deref(),
            )
        });
        return match answer {
            Ok(h) => {
                println!("{h}");
                Ok(0)
            }
            Err(e) => {
                agent::mcp::log_helper_refusal(fdir, &format!("{e:#}"));
                Err(e)
            }
        };
    }
    let mut cfg = AgentConfig::load(dir)?;
    match cmd {
        AgentMcpCmd::Header { .. } => unreachable!("answered above"),
        AgentMcpCmd::Login {
            name,
            all,
            dry_run,
            url,
            profile,
            repo,
            client_id,
            client_secret,
            scope,
            callback_port,
            no_listen,
            yes,
        } => {
            use agent::mcp_login;
            // Over SSH (or with no display) the browser isn't on this machine: its localhost
            // never sees the callback, so only print the link, as with --no-listen.
            let no_listen = no_listen || {
                let far = super::client::headless();
                if far {
                    println!(
                        "no browser on this machine (an SSH session): printing the link only; run \
                         this on the machine with the browser to have it caught there"
                    );
                }
                far
            };
            let repo = repo
                .as_deref()
                .map(crate::fleet::server::mcp::repo_key_arg)
                .transpose()?;
            let home = crate::config::home_dir().unwrap_or_default();
            let set = agent::profiles::ProfileSet::new(&cfg, &cfg.claude_cli(), &home)?;
            let prof = match &profile {
                Some(p) => set.get(p).with_context(|| {
                    format!(
                        "this machine doesn't serve the profile {p} (it serves {}): run this \
                         where it is served",
                        set.all()
                            .iter()
                            .map(|x| x.id.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })?,
                None => set.default(),
            };
            let profile = prof.id.clone();
            let cj = crate::claude_code::Profile::from_dir(&prof.dir, &home).claude_json;
            let json = match std::fs::read(&cj) {
                Ok(b) => serde_json::from_slice(&b)
                    .with_context(|| format!("{} isn't JSON", cj.display()))?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::Value::Null,
                Err(e) => return Err(e).with_context(|| format!("reading {}", cj.display())),
            };
            let user_settings: serde_json::Value = std::fs::read(prof.dir.join("settings.json"))
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or(serde_json::Value::Null);
            // The repo this runs in: its `.mcp.json` is read too, and its servers are meant.
            let (tracked, roots) = cfg.sync_folders();
            let here_dir = std::env::current_dir().ok().and_then(|d| {
                let o = crate::fleet::git::git(&d, &["rev-parse", "--show-toplevel"]).ok()?;
                o.status
                    .success()
                    .then(|| std::path::PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
            });
            let here = here_dir
                .as_deref()
                .and_then(|d| agent::sync::repo_key(d, &roots));
            // The folder's own trust (a trusted parent doesn't count), for what its settings
            // may turn on.
            let here_trusted = here_dir.as_ref().is_some_and(|d| {
                json.get("projects")
                    .and_then(|p| p.get(d.to_string_lossy().as_ref()))
                    .and_then(|e| e.get("hasTrustDialogAccepted"))
                    == Some(&serde_json::Value::Bool(true))
            });
            let plugins = agent::mcp::plugin_servers(
                &prof.dir,
                here_dir.as_deref().map(|dir| agent::mcp::Here {
                    dir,
                    trusted: here_trusted,
                }),
            );
            let key = |d: &std::path::Path| agent::sync::repo_key(d, &roots);
            // --all: only the repos config sync tracks, and the current one.
            let allowed: Option<Vec<String>> = all.then(|| {
                let mut keys: Vec<String> = tracked
                    .iter()
                    .filter(|d| d.is_dir())
                    .filter_map(|d| agent::sync::repo_key(d, &roots))
                    .collect();
                keys.extend(here.clone());
                keys.sort();
                keys.dedup();
                keys
            });
            let extra: Vec<std::path::PathBuf> = here_dir.into_iter().collect();
            let managed = mcp_login::Managed::read(&mcp_login::PolicySources::system(&prof.dir));
            let sources = mcp_login::Sources {
                claude_json: &json,
                plugins: &plugins,
                extra_folders: &extra,
                repo_key: &key,
                user_settings: &user_settings,
                repos: allowed.as_deref(),
                managed: &managed,
            };
            let (targets, notes) = mcp_login::targets(&sources);
            let body = fleet_call(
                &cfg,
                reqwest::Method::GET,
                &format!("/fleet/v1/mcp-broker?profile={profile}&repos=1"),
                None,
            )
            .await?;
            let list = serde_json::from_slice::<McpBrokerList>(&body)?;
            let (on_broker, local_ok) = (list.servers, list.local_callbacks);
            let req_for =
                |r: &mcp_login::Resolved, client_secret: Option<String>| McpLoginRequest {
                    url: r.url.clone(),
                    client_id: r.client_id.clone(),
                    client_secret,
                    scope: scope.clone(),
                    repo: r.repo.clone(),
                    callback_port: r.callback_port,
                };
            if !all {
                let name = name.context("a server name, or --all")?;
                let r = mcp_login::resolve(
                    &name,
                    &mcp_login::Flags {
                        url,
                        client_id,
                        callback_port,
                        client_secret,
                        repo,
                    },
                    here.as_deref(),
                    &on_broker,
                    &targets,
                )?;
                let client_secret = if client_secret {
                    Some(super::server::read_secret_value("the client secret")?)
                } else {
                    None
                };
                if r.off.is_none() && !managed.touching.is_empty() {
                    eprintln!(
                        "note: an organisation's policy for Claude Code is on this machine ({}); \
                         what of it this can read doesn't refuse {}, but signed in, every machine \
                         using the broker gets it",
                        managed.touching.join("; "),
                        r.label(&name)
                    );
                }
                if let Some(why) = &r.off {
                    // The broker would hand it to every machine (into that repo's local scope,
                    // which Claude Code connects without asking): the owner's call.
                    eprintln!(
                        "{} isn't used by Claude Code here: {why}. Signed in, every machine using \
                         the broker gets it, and Claude Code there connects it without asking.",
                        r.label(&name)
                    );
                    anyhow::ensure!(
                        yes || confirm("sign it in anyway?")?,
                        "not signed in (--yes signs it in without asking)"
                    );
                }
                println!("signing the fleet server in to {}", r.label(&name));
                let req = req_for(&r, client_secret);
                let out = broker_login(&cfg, &profile, &name, req, &r, no_listen, local_ok).await?;
                return Ok(if out == LoginOutcome::Failed { 1 } else { 0 });
            }
            // An older fleet server: stop before anything registers a client there.
            anyhow::ensure!(
                no_listen || local_ok,
                "the fleet server is too old to sign in with a localhost callback: update \
                 pooltime there first (pooltime fleet update)"
            );
            let (todo, left) =
                mcp_login::plan_everything(&sources, &targets, &on_broker, &cfg.mcp_broker.skip)?;
            for (label, why) in &left {
                println!("  skip {label}: {why}");
            }
            for n in &notes {
                println!("  skip {}: {}", n.label, n.why);
            }
            if todo.is_empty() {
                println!("nothing to sign in: the broker has every server this profile uses");
                return Ok(0);
            }
            println!(
                "{} to sign in, one browser sign-in each: {}",
                todo.len(),
                todo.iter()
                    .map(mcp_login::Target::label)
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            if dry_run {
                return Ok(0);
            }
            let (mut done, mut printed, mut failed) = (Vec::new(), Vec::new(), Vec::new());
            for (i, t) in todo.iter().enumerate() {
                println!(
                    "\n[{}/{}] {}  {}",
                    i + 1,
                    todo.len(),
                    t.label(),
                    mcp_login::shown(&t.url)
                );
                let r = mcp_login::resolve(
                    &t.name,
                    &mcp_login::Flags {
                        repo: t.repo.clone(),
                        ..Default::default()
                    },
                    None,
                    &on_broker,
                    &targets,
                );
                let out = match r {
                    Ok(r) => broker_login(
                        &cfg,
                        &profile,
                        &t.name,
                        req_for(&r, None),
                        &r,
                        no_listen,
                        local_ok,
                    )
                    .await
                    .unwrap_or_else(|e| {
                        eprintln!("{e:#}");
                        LoginOutcome::Failed
                    }),
                    Err(e) => {
                        eprintln!("{e:#}");
                        LoginOutcome::Failed
                    }
                };
                match out {
                    LoginOutcome::SignedIn => &mut done,
                    LoginOutcome::LinkPrinted => &mut printed,
                    LoginOutcome::Failed => &mut failed,
                }
                .push(t.label());
            }
            println!();
            if !done.is_empty() {
                println!("signed in: {}", done.join(", "));
            }
            if !printed.is_empty() {
                println!(
                    "link printed (finish each in the browser): {}",
                    printed.join(", ")
                );
            }
            if !failed.is_empty() {
                println!("not signed in: {}", failed.join(", "));
                return Ok(1);
            }
            Ok(0)
        }
        AgentMcpCmd::Finish => {
            let pasted = read_pasted_address()?;
            let req = agent::mcp_login::finish_request(&pasted)?;
            let body = fleet_call(
                &cfg,
                reqwest::Method::POST,
                "/fleet/v1/mcp-broker/finish",
                Some(serde_json::to_value(&req)?),
            )
            .await?;
            let a: McpFinishAnswer = serde_json::from_slice(&body)?;
            let (ok, msg) = agent::mcp_login::describe(&a, "the server");
            if ok {
                println!("{msg}");
                Ok(0)
            } else {
                eprintln!("{msg}");
                Ok(1)
            }
        }
        AgentMcpCmd::List => {
            let body = fleet_call(
                &cfg,
                reqwest::Method::GET,
                "/fleet/v1/mcp-broker?repos=1",
                None,
            )
            .await?;
            let l: McpBrokerList = serde_json::from_slice(&body)?;
            super::server::print_brokered(&l.servers);
            let here = if !cfg.mcp_broker.enabled(cfg.role) {
                "this machine doesn't use them (pooltime agent mcp use on), except names it moved there itself".to_owned()
            } else if cfg.trust.is_pinned() {
                "this machine can't use them: the fleet server is pinned, not at a public https URL"
                    .to_owned()
            } else if cfg.mcp_broker.skip.is_empty() {
                "this machine uses them".to_owned()
            } else {
                format!(
                    "this machine uses them, except {}",
                    cfg.mcp_broker.skip.join(", ")
                )
            };
            println!("{here}");
            // Each brokered entry here, its helper tried as Claude Code runs it.
            let home = crate::config::home_dir().unwrap_or_default();
            let set = agent::profiles::ProfileSet::new(&cfg, &cfg.claude_cli(), &home)?;
            let profile = set.default();
            let cj = crate::claude_code::Profile::from_dir(&profile.dir, &home).claude_json;
            let servers = crate::claude_code::read_top_key(&cj, "mcpServers")
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            let plugins = agent::mcp::plugin_urls(&profile.dir);
            for name in agent::mcp::brokered_here(dir, &profile.id) {
                let Some(e) = servers.get(&name) else {
                    println!("  {name}: no entry in {}", cj.display());
                    continue;
                };
                let helper = match agent::mcp::self_test(e) {
                    Ok(()) => "helper OK".to_owned(),
                    Err(why) => format!("helper FAILS: {why}"),
                };
                let up = l
                    .servers
                    .iter()
                    .find(|s| s.name == name && s.profile == profile.id)
                    .map(|s| s.url.clone());
                let plugin = match up
                    .and_then(|u| plugins.iter().find(|(_, p)| agent::mcp::denied_by(p, &u)))
                {
                    Some((p, _)) => format!("replaces the {p} plugin's server"),
                    None => "no installed plugin uses its URL".to_owned(),
                };
                println!("  {name}: {helper}; {plugin}");
            }
            for (path, name) in agent::mcp::brokered_in_projects(dir, &profile.id) {
                let e = crate::claude_code::read_top_key(&cj, "projects")
                    .and_then(|p| p.get(&path)?.get("mcpServers")?.get(&name).cloned());
                let helper = match e.as_ref().map(agent::mcp::self_test) {
                    None => "no entry".to_owned(),
                    Some(Ok(())) => "helper OK".to_owned(),
                    Some(Err(why)) => format!("helper FAILS: {why}"),
                };
                println!("  {name} (repo-bound, local scope of {path}): {helper}");
            }
            for name in agent::mcp::released_here(dir, &profile.id) {
                println!(
                    "  {name}: not used here, its entry was changed on this machine (pooltime agent mcp use takes it back)"
                );
            }
            for (path, name) in agent::mcp::released_in_projects(dir, &profile.id) {
                println!(
                    "  {name} (in {path}): not used there, its entry was changed (pooltime agent mcp use takes it back)"
                );
            }
            for line in agent::adopt::held_lines(dir, &profile.id, crate::util::now_ms()) {
                println!("  {line}");
            }
            for line in agent::adopt::lines(dir, &profile.id) {
                println!("{line}");
            }
            if cfg.mcp_broker.adopt {
                println!("new MCP sign-ins made here move to the broker (pooltime agent mcp adopt --auto off to stop)");
            }
            for line in agent::mcp_status::pool_lines(
                dir,
                &profile.id,
                l.pool_mcp,
                l.pool_mcp_off.as_deref(),
            ) {
                println!("{line}");
            }
            for line in agent::mcp_status::held_lines(&cj) {
                println!("{line}");
            }
            let refusals = agent::mcp::helper_refusals(dir, 5);
            if !refusals.is_empty() {
                println!("recent helper refusals ({}):", agent::mcp::HELPER_LOG);
                for r in refusals {
                    println!("  {r}");
                }
            }
            Ok(0)
        }
        AgentMcpCmd::Adopt {
            names,
            all: _,
            dry_run,
            auto,
            restore,
            drop,
        } => {
            if !drop.is_empty() {
                let home = crate::config::home_dir().unwrap_or_default();
                let set = agent::profiles::ProfileSet::new(&cfg, &cfg.claude_cli(), &home)?;
                let profile = set.default();
                let gone = agent::adopt::drop_held(dir, &profile.id, &drop)?;
                for n in &drop {
                    if !gone
                        .iter()
                        .any(|g| g == n || g.split(' ').next() == Some(n.as_str()))
                    {
                        println!("{n}: no held copy");
                    }
                }
                for g in &gone {
                    println!("{g}: held copy dropped (put back nowhere; sign in again with /mcp if you need it here)");
                }
                return Ok(0);
            }
            if restore {
                let (lines, ok) = restore_held(dir, &cfg, true).await?;
                if lines.is_empty() {
                    println!("no sign-ins held out of Claude Code's store");
                }
                for l in lines {
                    println!("{l}");
                }
                return Ok(if ok { 0 } else { 1 });
            }
            if let Some(a) = &auto {
                cfg = AgentConfig::update(dir, |c| {
                    c.mcp_broker.adopt = a == "on";
                    Ok(())
                })?;
                if !cfg.mcp_broker.adopt {
                    for l in restore_held(dir, &cfg, false).await?.0 {
                        println!("{l}");
                    }
                }
                println!(
                    "{}",
                    if cfg.mcp_broker.adopt {
                        "new MCP sign-ins made here move to the broker every minute (the agent does it)"
                    } else {
                        "MCP sign-ins made here stay here (names moved before keep using the broker)"
                    }
                );
                // Turning it on also moves what is there now; off moves nothing.
                if !cfg.mcp_broker.adopt && names.is_empty() && !dry_run {
                    return Ok(0);
                }
            }
            let home = crate::config::home_dir().unwrap_or_default();
            anyhow::ensure!(
                dry_run || agent::sync::find_pooltime(&home).is_some(),
                "no pooltime binary found for Claude Code's headersHelper: install pooltime on the PATH first"
            );
            let set = agent::profiles::ProfileSet::new(&cfg, &cfg.claude_cli(), &home)?;
            let profile = set.default();
            let cj = crate::claude_code::Profile::from_dir(&profile.dir, &home).claude_json;
            let r = agent::adopt::run(&agent::adopt::Pass {
                cfg: &cfg,
                state_dir: dir,
                profile: &profile.id,
                config_dir: &profile.dir,
                claude_json: &cj,
                home: &home,
                only: &names,
                dry_run,
                stores: crate::claude_code::mcp_oauth::stores,
                client: None,
                sessions: agent::adopt::claude_processes,
                settle: agent::adopt::SETTLE,
                retry_stuck: true,
            })
            .await;
            let lines = agent::adopt::describe(&r);
            if lines.is_empty() {
                println!("no MCP sign-ins of Claude Code here ({})", profile.id);
            }
            for l in lines {
                println!("{l}");
            }
            if r.moved.iter().any(|(_, o)| o != "would be moved") {
                println!("the agent writes the broker's entries within seconds (pooltime agent mcp list)");
            }
            Ok(if r.blocked.is_some() || !r.failed.is_empty() {
                1
            } else {
                0
            })
        }
        AgentMcpCmd::Forget { names, force } => {
            let id = default_profile_id(&cfg)?;
            let moved = agent::adopt::adopted_checked(dir, &id)?;
            let known: Vec<&String> = names
                .iter()
                .filter(|n| moved.iter().any(|a| a.name == **n || a.label() == **n))
                .collect();
            for n in names.iter().filter(|n| !known.contains(n)) {
                println!("{n}: not moved from here");
            }
            if known.is_empty() {
                return Ok(1);
            }
            if !force {
                for n in &known {
                    println!(
                        "{n}: the broker serves it with the sign-in moved from here, and Claude \
                         Code here kept a copy the broker already used. Forgetting it lifts the \
                         deny, so Claude Code here may refresh that copy: the provider may then \
                         revoke the broker's sign-in for every machine. Run again with --force to \
                         do it."
                    );
                }
                return Ok(1);
            }
            let gone = agent::adopt::forget(dir, &id, &names)?;
            for g in &gone {
                println!("{g}: no longer treated as moved from here; the agent lifts its deny at its next pass");
            }
            Ok(0)
        }
        AgentMcpCmd::Use { mode, skip } => {
            // A name moved from here whose used-up copy Claude Code still holds can't be
            // skipped: the broker serves it, and a sign-in here would reuse a refresh token
            // the broker already used.
            if let (Some(s), Ok(id)) = (&skip, default_profile_id(&cfg)) {
                let home = crate::config::home_dir().unwrap_or_default();
                let set = agent::profiles::ProfileSet::new(&cfg, &cfg.claude_cli(), &home)?;
                let stores = crate::claude_code::mcp_oauth::stores(&set.default().dir, &home);
                let blocked = agent::adopt::skip_blocked(dir, &id, &stores, s)?;
                if !blocked.is_empty() {
                    for n in &blocked {
                        eprintln!(
                            "{n}: not skipped: the broker serves it with the sign-in moved from \
                             here, and Claude Code here still holds a copy the broker already \
                             used, so using it here would reuse that refresh token (the provider \
                             may revoke the broker's sign-in for every machine). To do it anyway: \
                             pooltime agent mcp forget {n} --force, then skip it."
                        );
                    }
                    return Ok(1);
                }
            }
            cfg = AgentConfig::update(dir, |c| {
                if let Some(m) = mode {
                    c.mcp_broker.mode = m;
                }
                if let Some(s) = skip {
                    c.mcp_broker.skip = s.into_iter().filter(|n| !n.is_empty()).collect();
                }
                Ok(())
            })?;
            if let Ok(id) = default_profile_id(&cfg) {
                agent::mcp::clear_released(dir, &id)?;
            }
            println!(
                "brokered MCP servers: {} here{}",
                if cfg.mcp_broker.enabled(cfg.role) {
                    "used"
                } else {
                    "not used"
                },
                if cfg.mcp_broker.skip.is_empty() {
                    String::new()
                } else {
                    format!(" (except {})", cfg.mcp_broker.skip.join(", "))
                }
            );
            Ok(0)
        }
    }
}

pub async fn run(paths: &Paths, cmd: AgentCmd) -> anyhow::Result<i32> {
    // The stand-in loads no config: it only speaks to the agent that spawned it.
    if let AgentCmd::Peer {
        sessions_dir,
        sock_dir,
    } = cmd
    {
        // Everything this process creates (the socket included) is private from the first
        // instant, with no window before a chmod. Process-wide, so only here, never in `run`.
        // SAFETY: umask only sets the file-creation mask.
        unsafe {
            libc::umask(0o177);
        }
        let code = match crate::fleet::peers::standin::run(
            &sessions_dir,
            &sock_dir,
            tokio::io::BufReader::new(tokio::io::stdin()),
            tokio::io::stdout(),
        )
        .await
        {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("peer: {e:#}");
                1
            }
        };
        // `run` has already removed its files. Exit here rather than return: a stdin read still
        // pending in a runtime thread can't be cancelled and would hang the runtime's shutdown
        // (a SIGTERM with the agent still holding our stdin open).
        std::process::exit(code);
    }
    let dir = paths.fleet_dir();
    if let AgentCmd::NotifyHook = cmd {
        if let Some(out) = notify_hook(&dir).await {
            use std::io::Write;
            let _ = writeln!(std::io::stdout(), "{out}");
        }
        // Not returned from: the runtime's shutdown would wait for a name lookup that hangs.
        std::process::exit(0);
    }
    match cmd {
        AgentCmd::DialogHook { prompts } => Ok(crate::cli::dialog_hook::run(&paths.home, prompts)),
        AgentCmd::Join {
            code,
            code_file,
            force,
        } => {
            let code = match (code, code_file) {
                (Some(c), _) => c,
                (None, Some(f)) => read_code_file(&f)?,
                (None, None) => bail!("give a join code, or --code-file"),
            };
            agent::check_join_server(&dir, &code, force)?;
            let (mut cfg, inference) = agent::join(&dir, &code).await?;
            println!("joined {} as machine {}", cfg.server, cfg.machine);
            // Profiles first, so the pool lands in the default profile actually served.
            if let Some(profiles) = ask_profiles(&cfg)? {
                let home = crate::config::home_dir().unwrap_or_default();
                for note in set_profiles(&mut cfg, profiles, &home)? {
                    println!("{note}");
                }
                verify_profiles(&cfg).await?;
                cfg = save_join_profiles(&dir, cfg.claude_profiles.clone())?;
                println!("serving profiles {}", cfg.claude_profiles.join(", "));
            }
            if let Some((url, key)) = inference {
                let env_dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
                let url = crate::claude_code::remote::normalize_url(&url).unwrap_or(url);
                let settings = agent::point_at_pool(&cfg, env_dir, &url, &key)?;
                if let Some(dir) = settings.parent() {
                    record_remote_profile(paths, dir, &url);
                }
                println!(
                    "Claude Code here now uses the pool (its own key, in {})",
                    settings.display()
                );
            }
            if let Some((share, seed)) = ask_share()? {
                let via_server = share.as_os_str() == SHARE_VIA_SERVER;
                let shown = share.display().to_string();
                cfg = save_join_share(&dir, share, seed)?;
                if via_server {
                    println!("syncing Claude files through the fleet server");
                } else {
                    println!("sharing Claude files via {shown}");
                }
                seed_rules_dir(&cfg);
            }
            println!("{}", join_next_step(&cfg));
            Ok(0)
        }
        AgentCmd::Share {
            dir: share,
            server,
            seed,
            join,
            off,
            restore,
            confirm_deletes,
            secrets_profile,
            adopt_memory,
        } => {
            let mut cfg = AgentConfig::load(&dir)?;
            if let Some([from, repo]) = adopt_memory.as_deref() {
                let (_, repo) = agent::trust::resolve_repo(&cfg, repo)?;
                // Memory is synced for the default profile only.
                let default_dir = cfg
                    .profile_dirs(Some(cfg.claude_cli().resolved_config_dir()))
                    .into_iter()
                    .next()
                    .unwrap_or_default();
                let backup = dir.join("memory-adopted");
                let home = crate::config::home_dir().unwrap_or_default();
                let cj = agent::trust::claude_json(&default_dir, &home);
                for line in agent::sync::adopt_memory(&default_dir, &cj, from, &repo, &backup)? {
                    println!("{line}");
                }
                return Ok(0);
            }
            if confirm_deletes {
                crate::fsutil::create_private_dir(&dir)?;
                crate::fsutil::atomic_write(&dir.join(agent::sync::CONFIRM_FILE), b"", 0o600)?;
                println!(
                    "the next config sync pass (within a minute) spreads the deletions and changes it held back"
                );
                return Ok(0);
            }
            if let Some(id) = secrets_profile {
                if !id.is_empty() && !crate::fleet::sync::valid_profile(&id) {
                    bail!("{id} is not a profile id (the settings folder's name without the dot, e.g. claude-personal)");
                }
                cfg = AgentConfig::update(&dir, |c| {
                    c.share.secrets_profile = id.clone();
                    Ok(())
                })?;
                if id.is_empty() {
                    println!("secrets off; the agent takes the values it wrote out again");
                    if let Some(note) = secrets_off_login_note(&cfg, std::env::consts::OS, &dir) {
                        println!("{note}");
                    }
                } else {
                    println!(
                        "secrets go into {id}'s settings if it is the agent's default profile (within a minute)"
                    );
                }
                return Ok(0);
            }
            if off {
                let mut before = cfg.share.clone();
                cfg = AgentConfig::update(&dir, |c| {
                    before = c.share.clone();
                    c.share.dir = PathBuf::new();
                    c.share.server = false;
                    Ok(())
                })?;
                println!("sharing off");
                if restore && before.enabled() {
                    // Let a running agent see the change before its links are undone.
                    std::thread::sleep(
                        agent::runner::SHARE_EVERY + std::time::Duration::from_secs(1),
                    );
                    let repos: Vec<_> = cfg
                        .all_repos()
                        .into_values()
                        .filter_map(|p| {
                            Some(agent::share::SharedRepo {
                                project: crate::fleet::claude::prs::origin_cached(&p)?,
                                path: PathBuf::from(p),
                            })
                        })
                        .collect();
                    // Sharing only ever linked the default profile.
                    let default_dir = cfg
                        .profile_dirs(Some(cfg.claude_cli().resolved_config_dir()))
                        .into_iter()
                        .next()
                        .unwrap_or_default();
                    let Some(sharer) =
                        agent::share::Sharer::new(before, default_dir, cfg.machine.clone(), &dir)
                    else {
                        bail!("HOME is not set; cannot restore shared Claude Code files");
                    };
                    for p in sharer.restore(&repos)? {
                        println!("restored {}", p.display());
                    }
                }
                return Ok(0);
            }
            if !seed && !join {
                bail!("say --seed (this machine's files are the starting point) or --join");
            }
            if server {
                cfg = AgentConfig::update(&dir, |c| {
                    c.share.dir = PathBuf::new();
                    c.share.server = true;
                    c.share.seed = seed;
                    Ok(())
                })?;
                seed_rules_dir(&cfg);
                println!(
                    "syncing Claude files through the fleet server as {} (a running agent picks this up within seconds)",
                    if seed {
                        "the seed"
                    } else {
                        "a joining machine"
                    }
                );
                return Ok(0);
            }
            let share = share.unwrap_or_default();
            if !share.is_dir() {
                bail!("{} is not a mounted folder", share.display());
            }
            cfg = AgentConfig::update(&dir, |c| {
                c.share.dir = share;
                c.share.server = false;
                c.share.seed = seed;
                Ok(())
            })?;
            println!(
                "sharing Claude files via {} as {} (a running agent picks this up within seconds)",
                cfg.share.dir.display(),
                if seed {
                    "the seed"
                } else {
                    "a joining machine"
                }
            );
            Ok(0)
        }
        AgentCmd::Launch { command } => {
            init_logging();
            if let Err(e) = crate::fleet::service::private_logs(paths) {
                tracing::warn!("could not make the logs private: {e}");
            }
            crate::fleet::launcher::run(&dir, command.as_deref(), Default::default()).await?;
            Ok(0)
        }
        AgentCmd::Run {
            control_fd: Some(fd),
        } => {
            // Before anything could open a descriptor of that number.
            let launched = agent::launched::Launched::take(fd)?;
            init_logging();
            run_launched(&dir, launched).await
        }
        AgentCmd::Run { control_fd: None } => {
            init_logging();
            // Its log (stderr, which the service manager writes to a file) is the owner's alone.
            if let Err(e) = crate::fleet::service::private_logs(paths) {
                tracing::warn!("could not make the logs private: {e}");
            }
            let cfg = AgentConfig::load(&dir)?;
            let _instance = agent::instance::acquire(&dir)?;
            let cli = cfg.claude_cli();
            if agent::run(cfg, cli, shutdown_signal()).await? == agent::Ended::Renamed {
                use std::os::unix::process::CommandExt;
                crate::fleet::attach::host::hang_up_children();
                // Run by hand, nobody would start it again.
                let e = std::process::Command::new(crate::fsutil::current_bin()?)
                    .args(std::env::args_os().skip(1))
                    .exec();
                return Err(e).context("starting the agent again");
            }
            Ok(0)
        }
        AgentCmd::Set {
            claude,
            claude_config_dir,
            ssh,
            repos,
            repo_roots,
            probe,
            profiles,
            share_hidden,
            project_colors,
            role,
            location,
            capacity,
            trust,
            auto_update,
            auto_respawn,
            auto_resume,
            peers,
            own_worktrees,
            prompt_answers,
            fleet_login,
        } => {
            // From the read to the write: another `agent set` at once would otherwise write from what it
            // read before this one's change, and undo it.
            let mut lock = AgentConfig::lock(&dir)?;
            let mut cfg = AgentConfig::load(&dir)?;
            let before = cfg.clone();
            let prompts = agent::config::PromptsChange {
                own_worktrees,
                answers: prompt_answers,
            };
            if let Some(on) = &prompts.own_worktrees {
                cfg.prompts.own_worktrees = on.clone();
            }
            if let Some(on) = prompts.answers {
                cfg.prompts.answers = on;
            }
            if let Some(on) = auto_update {
                cfg.auto_update = on;
            }
            if let Some(on) = auto_respawn {
                cfg.respawn.enabled = on;
            }
            if let Some(on) = auto_resume {
                cfg.resume.enabled = on;
            }
            if let Some(on) = peers {
                cfg.peers.enabled = on;
            }
            if let Some(FleetLogin(on)) = fleet_login {
                cfg.secrets.fleet_login = on;
            }
            let new_repos: Vec<String> = repos.iter().map(|(n, _)| n.clone()).collect();
            let placing = role.is_some() || location.is_some() || capacity.is_some();
            if let Some(r) = role {
                cfg.role = r;
            }
            if let Some(l) = location {
                cfg.location = Some(l);
            }
            match capacity {
                Some(Capacity::Units(n)) => cfg.capacity = Some(n),
                Some(Capacity::Auto) => {
                    cfg.capacity = None;
                    // The old setting would still count as an explicit capacity.
                    cfg.max_sessions = agent::config::DEFAULT_MAX_SESSIONS;
                }
                None => {}
            }
            if let Some(c) = claude {
                let argv = split_command(&c);
                if argv.is_empty() {
                    anyhow::bail!("--claude must name a command");
                }
                cfg.claude = argv;
            }
            if let Some(d) = claude_config_dir {
                if d.as_os_str().is_empty() {
                    cfg.claude_config_dir = None;
                } else if d.to_string_lossy().contains(char::is_whitespace) {
                    anyhow::bail!("--claude-config-dir must not contain spaces");
                } else {
                    cfg.claude_config_dir = Some(d);
                }
            }
            if let Some(s) = ssh {
                cfg.ssh = (!s.is_empty()).then_some(s);
            }
            if !repo_roots.is_empty() {
                cfg.repo_roots = repo_roots;
            }
            if !repos.is_empty() {
                cfg.repos = repos.into_iter().collect();
            }
            if let Some(p) = probe {
                let argv = split_command(&p);
                cfg.custom_probe = (!argv.is_empty()).then_some(argv);
            }
            if !profiles.is_empty() {
                let home = crate::config::home_dir().unwrap_or_default();
                for note in set_profiles(&mut cfg, profiles, &home)? {
                    println!("{note}");
                }
                // Running `claude` takes seconds: not with the lock held, or every other command waits.
                drop(lock.take());
                verify_profiles(&cfg).await?;
                lock = AgentConfig::lock(&dir)?;
                ensure_unchanged_since(&dir, &before, &mut cfg)?;
            }
            let coloring = !project_colors.is_empty();
            if coloring {
                set_project_colors(&mut cfg, project_colors)?;
            }
            let sharing = !share_hidden.is_empty();
            if sharing {
                let home = crate::config::home_dir().context("HOME is not set")?;
                set_share_hidden(&mut cfg, share_hidden, &home)?;
            }
            // Nothing but `[prompts]` differs: the file is edited as written, with its comments (`save`
            // writes it anew). Compared, not listed by flag: a setting added later is never dropped.
            let only_prompts = !prompts.is_empty() && {
                let mut rest = cfg.clone();
                rest.prompts = before.prompts.clone();
                rest == before
            };
            if only_prompts {
                AgentConfig::save_prompts(&dir, &prompts)?;
            } else if cfg != before {
                cfg.save(&dir)?;
            }
            drop(lock);
            if cfg == before {
                println!("nothing to change in {}", AgentConfig::path(&dir).display());
            } else {
                println!("saved {}", AgentConfig::path(&dir).display());
            }
            if let Some(on) = &prompts.own_worktrees {
                println!("{}", describe_own_worktrees(on));
            }
            match prompts.answers {
                Some(true) => println!(
                    "prompt answers on: a view can allow or deny a permission prompt (at once if the agent was started with it on, otherwise after the agent restarts)"
                ),
                Some(false) => println!(
                    "prompt answers off: a prompt is the session's again from the next one on, and one that waits goes within 3 s; no restart needed"
                ),
                None => {}
            }
            if sharing {
                println!("{}", describe_share_hidden(&cfg));
            }
            if coloring {
                println!("{}", describe_project_colors(&cfg));
            }
            if placing {
                println!("{}", describe_placement(&cfg));
            }
            if fleet_login.is_some() {
                println!("{}", describe_fleet_login(&cfg, std::env::consts::OS, &dir));
            }
            if let Some(on) = auto_respawn {
                println!(
                    "{}",
                    if on {
                        "auto-respawn on: idle sessions move to a newly installed Claude Code by themselves (restart the agent to apply)"
                    } else {
                        "auto-respawn off: respawn sessions yourself with `pooltime fleet respawn` (restart the agent to apply)"
                    }
                );
            }
            if let Some(on) = auto_resume {
                println!(
                    "{}",
                    if on {
                        "auto-resume on: sessions go on by themselves after a restart or a power cut (restart the agent to apply)"
                    } else {
                        "auto-resume off: after a restart sessions stay asleep until a message wakes them (restart the agent to apply)"
                    }
                );
            }
            if let Some(on) = auto_update {
                println!(
                    "{}",
                    if on {
                        "auto-update on: the agent keeps pooltime on the fleet server's version (restart the agent to apply)"
                    } else {
                        "auto-update off: update pooltime yourself with `pooltime update` (restart the agent to apply)"
                    }
                );
            }
            if let Some(on) = peers {
                println!(
                    "{}",
                    if on {
                        "peers on: other machines' sessions are listed here as peers (restart the agent to apply)"
                    } else {
                        "peers off: no stand-ins for other machines' sessions (restart the agent to apply)"
                    }
                );
            }
            if !new_repos.is_empty() {
                let home = crate::config::home_dir().unwrap_or_default();
                let env_dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
                let named = new_repos
                    .iter()
                    .map(|n| agent::trust::resolve_repo(&cfg, n))
                    .collect::<anyhow::Result<Vec<_>>>()?;
                if trust {
                    for line in agent::trust::trust_repos(&cfg, &named, &home, env_dir)? {
                        println!("{line}");
                    }
                } else {
                    for name in agent::trust::untrusted(&cfg, &named, &home, env_dir) {
                        println!("not trusted yet in Claude Code: pooltime agent trust {name}");
                    }
                }
            }
            Ok(0)
        }
        AgentCmd::Peer { .. } | AgentCmd::NotifyHook => unreachable!("answered above"),
        AgentCmd::MoveInbox { move_id } => {
            let cfg = AgentConfig::load(&dir)?;
            let state = crate::fleet::agent::runner::state_dir(&cfg);
            let inbox = crate::fleet::agent::moves::inbox::open(&state, &move_id)?;
            println!("{}", inbox.display());
            Ok(0)
        }
        AgentCmd::MoveGit {
            action,
            repo,
            move_id,
        } => {
            use crate::fleet::agent::moves::gitssh;
            if action == gitssh::PROBE {
                println!("{}", gitssh::probe_line()?);
                return Ok(0);
            }
            let cfg = AgentConfig::load(&dir)?;
            let state = crate::fleet::agent::runner::state_dir(&cfg);
            let move_id = move_id.context("no move id")?;
            let mut cmd = match action.as_str() {
                gitssh::UPLOAD_PACK => gitssh::upload_pack(&state, &move_id)?,
                gitssh::RECEIVE_PACK => {
                    let repos = cfg.all_repos();
                    let repo = repo.context("no repo named")?;
                    gitssh::receive_pack(&state, &repos, &repo, &move_id)?
                }
                other => bail!("no move-git action {other}"),
            };
            let status = cmd.status().context("running git")?;
            Ok(status.code().unwrap_or(1))
        }
        AgentCmd::Mcp(cmd) => agent_mcp(&dir, cmd).await,
        AgentCmd::Credentials(cmd) => agent_credentials(&dir, cmd).await,
        AgentCmd::Trust { repos, all } => {
            let cfg = AgentConfig::load(&dir)?;
            let names: Vec<String> = if all {
                cfg.repos.keys().cloned().collect()
            } else {
                repos
            };
            if names.is_empty() {
                bail!("no repos: add them with `pooltime agent set --repo NAME=PATH`");
            }
            let named = names
                .iter()
                .map(|n| agent::trust::resolve_repo(&cfg, n))
                .collect::<anyhow::Result<Vec<_>>>()?;
            let home = crate::config::home_dir().unwrap_or_default();
            let env_dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
            for line in agent::trust::trust_repos(&cfg, &named, &home, env_dir.clone())? {
                println!("{line}");
            }
            // Yours, even where the agent trusted it first: config sync passes it on.
            agent::trust::claim_repos(&cfg, &dir, &named, &home, env_dir)?;
            Ok(0)
        }
        AgentCmd::Doctor { fix } => {
            let cfg = match AgentConfig::load(&dir) {
                Ok(c) => c,
                Err(e) => {
                    println!("✗ agent.toml: {e:#}");
                    return Ok(1);
                }
            };
            let mut report = agent::doctor::run(&cfg).await;
            report.lines.extend(agent::doctor::local_checks(paths));
            report.once();
            report.lines.extend(sync_checks(&cfg, &dir));
            // `bw` runs (and may wait for another secrets command): off the async workers.
            report.lines.extend(
                tokio::task::spawn_blocking({
                    let takes = cfg.takes_secrets_login(std::env::consts::OS, &dir);
                    move || super::secrets::doctor_checks(takes)
                })
                .await
                .unwrap_or_else(|e| vec![super::secrets::doctor_crashed(&e)]),
            );
            let home = crate::config::home_dir();
            // As the service resolves them, not from this shell's CLAUDE_CONFIG_DIR.
            let all = agent::guard_rules::served(&cfg, &dir);
            let (served, _) = super::secrets::split_served(all.clone());
            report
                .lines
                .extend(super::secrets::guard_checks(home.as_deref(), &served));
            report.lines.extend(agent::guard_rules::checks(&all));
            report
                .lines
                .extend(super::secrets::shell_guard_checks(&cfg, &served));
            for line in &report.lines {
                println!("{line}");
            }
            if fix {
                use std::io::IsTerminal;
                let terminal = std::io::stdin().is_terminal();
                for d in super::secrets::guard_offers(home.as_deref(), &served) {
                    if !terminal {
                        println!(
                            "no terminal to ask on; to add the guard rules, run: {}",
                            super::secrets::guard_command(&d)
                        );
                    } else if super::client::confirm(&super::secrets::guard_question(&d)).await? {
                        let machines = super::ssh::known_machines(paths);
                        let locals = super::ssh::known_locals(paths);
                        let fleet = crate::secrets::guard::Fleet {
                            machines: &machines,
                            locals: locals.as_deref(),
                        };
                        println!("{}", super::secrets::guard_install(&d, &fleet));
                    }
                }
            }
            Ok(if report.failed() { 1 } else { 0 })
        }
        AgentCmd::Cleanup { dry_run, json, log } => {
            init_logging();
            let cfg = AgentConfig::load(&dir)?;
            let log_path = agent::cleanup::log::Log::path(&agent::runner::state_dir(&cfg));
            if log {
                let l = agent::cleanup::log::Log::load(&log_path);
                if json {
                    println!("{}", serde_json::to_string_pretty(&l)?);
                } else {
                    for line in agent::cleanup::log::describe(&l) {
                        println!("{line}");
                    }
                }
                return Ok(0);
            }
            let home = crate::config::home_dir().unwrap_or_default();
            let profiles = agent::profiles::ProfileSet::new(&cfg, &cfg.claude_cli(), &home)?;
            // Every profile's sessions keep their worktrees.
            let clis: Vec<_> = profiles
                .all()
                .iter()
                .filter(|p| p.dir.is_dir())
                .map(|p| p.cli.clone())
                .collect();
            let opts = agent::cleanup::Options {
                prs: cfg.cleanup.gh.then(|| {
                    std::sync::Arc::new(agent::cleanup::prs::Gh::new("gh"))
                        as std::sync::Arc<dyn agent::cleanup::prs::PrLookup>
                }),
                sessions_root: cfg
                    .cleanup
                    .sessions_root_in(crate::config::home_dir().as_deref()),
                temp: agent::cleanup::temp::setup(
                    &cfg,
                    Some(&home),
                    profiles.all().iter().map(|p| p.dir.clone()).collect(),
                    &agent::runner::state_dir(&cfg),
                ),
                roots: cfg.project_roots(),
                state_dir: Some(agent::runner::state_dir(&cfg)),
                log: Some(log_path),
            };
            let times = agent::cleanup::times::load(&agent::runner::state_dir(&cfg));
            let pass = agent::cleanup::run_once(
                cfg.repos.clone(),
                agent::cleanup::times::apply(&cfg.cleanup, &times),
                &clis,
                Default::default(),
                dry_run,
                opts,
            )
            .await;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "dry_run": dry_run,
                        "times_from_server": times,
                        "decisions": pass.decisions,
                        "errors": pass.errors,
                    }))?
                );
                return Ok(if pass.errors.is_empty() { 0 } else { 1 });
            }
            for line in agent::cleanup::describe(&pass, dry_run) {
                println!("{line}");
            }
            if !times.is_empty() {
                println!("(times set by the fleet server: {times})");
            }
            if !cfg.cleanup.enabled {
                println!("(automatic cleanup is off: [cleanup] enabled = false in agent.toml)");
            }
            Ok(if pass.errors.is_empty() { 0 } else { 1 })
        }
        AgentCmd::Service(ServiceCmd::Install {
            headless,
            name,
            print,
            yes,
        }) => {
            let lock = AgentConfig::lock(&dir)?;
            let mut cfg = AgentConfig::load(&dir)?;
            // A service does not inherit this shell's Claude Code profile: keep it in agent.toml.
            if cfg.claude_config_dir.is_none() {
                if let Some(d) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
                    cfg.claude_config_dir = Some(PathBuf::from(d));
                    cfg.save(&dir)?;
                    println!(
                        "using Claude Code config {} (saved to agent.toml)",
                        cfg.claude_config_dir
                            .as_ref()
                            .map_or(String::new(), |d| d.display().to_string())
                    );
                }
            }
            if apply_headless_location(&mut cfg, headless) {
                cfg.save(&dir)?;
                println!("location remote (saved to agent.toml; `agent set --location local` changes it)");
            }
            // Not while sudo waits for a password below: `agent set` would wait with it.
            drop(lock);
            let job = service::Job::named(service::Role::Agent, name);
            let opts = service::Options {
                headless,
                print_only: print,
                yes,
            };
            match service::install(&job, &["agent".into(), "run".into()], paths, opts)? {
                service::Installed::Started(at) => {
                    println!("agent service installed and started ({})", at.display());
                }
                service::Installed::NeedsRoot { definition, steps } => {
                    println!(
                        "agent service written ({}); to finish, run as an administrator:",
                        definition.display()
                    );
                    for step in &steps {
                        println!("  {}", service::sudo_line(step));
                    }
                }
            }
            Ok(0)
        }
        AgentCmd::Restart { name, here } => {
            let job = service::Job::named(service::Role::Agent, name.clone());
            if here {
                if !service::restart(&job, paths)? {
                    bail!("no agent service is installed: pooltime agent service install");
                }
                println!("the agent runs again");
                return Ok(0);
            }
            if matches!(
                service::status(&job, paths),
                Ok(service::Status::NotInstalled)
            ) {
                bail!("no agent service is installed: pooltime agent service install");
            }
            println!(
                "restarting the agent: `pooltime ssh` connections and port tunnels to this machine end"
            );
            let bin = service::own_bin(paths)?;
            let mut args = vec!["agent", "restart", "--here"];
            if let Some(n) = &name {
                args.extend(["--name", n]);
            }
            let log = paths.logs.join("agent-restart.log");
            let (ok, out) = service::detached(&bin, &args, &log)?;
            print!("{out}");
            Ok(i32::from(!ok))
        }
        AgentCmd::Service(ServiceCmd::UseLauncher { name }) => {
            let job = service::Job::named(service::Role::Agent, name);
            crate::fleet::launcher::adopt::adopt(&job, paths)?;
            Ok(0)
        }
        AgentCmd::Service(ServiceCmd::Uninstall { name, print, yes }) => {
            let job = service::Job::named(service::Role::Agent, name);
            let opts = service::Options {
                headless: false,
                print_only: print,
                yes,
            };
            let (had, pending) = service::uninstall(&job, paths, opts)?;
            // Nothing settles a move left unsettled once the agent is gone: its sign-ins go back.
            if !print {
                if let Ok(cfg) = AgentConfig::load(&dir) {
                    match restore_held(&dir, &cfg, false).await {
                        Ok((lines, _)) => lines.iter().for_each(|l| println!("{l}")),
                        Err(e) => eprintln!("warning: held MCP sign-ins not put back: {e:#}"),
                    }
                }
            }
            // Without the agent nothing listens on the inference relay: profiles using it go back
            // to the pool's own URL.
            if !print {
                if let Ok(cfg) = AgentConfig::load(&dir) {
                    let env_dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
                    for d in agent::inference::restore_direct(&cfg, env_dir, Some(&paths.home)) {
                        println!(
                            "{} uses the pool's own URL again (the inference relay is gone with the agent)",
                            d.join("settings.json").display()
                        );
                    }
                }
            }
            // Without the agent nothing keeps the broker's entries working: give them back.
            match unbroker_all(&dir) {
                Ok(lines) => lines.iter().for_each(|l| println!("{l}")),
                Err(e) => eprintln!("warning: brokered MCP servers not given back: {e:#}"),
            }
            if !pending.is_empty() {
                println!("to finish removing the headless service, run as an administrator:");
                for step in &pending {
                    println!("  {}", service::sudo_line(step));
                }
                return Ok(0);
            }
            println!(
                "{}",
                if had {
                    "agent service removed"
                } else {
                    "no agent service installed"
                }
            );
            Ok(0)
        }
        AgentCmd::Setup {
            base_url,
            auth_token_file,
            claude_config_dir,
        } => {
            let token = std::fs::read_to_string(&auth_token_file)
                .with_context(|| format!("read {}", auth_token_file.display()))?;
            let token = token.trim();
            if token.is_empty() {
                bail!("{} is empty", auth_token_file.display());
            }
            let config_dir = claude_config_dir
                .unwrap_or_else(|| resolve_config_dir(None, |k| std::env::var(k).ok()));
            // A pool root URL is written in its normal form (`scheme://host[:port]`), so the
            // record below matches the profile and the status line's probe hits `<url>/health`.
            let base_url = crate::claude_code::remote::normalize_url(&base_url).unwrap_or(base_url);
            let changed = agent::setup_claude_env(&config_dir, &base_url, token)?;
            // So the agent counts a profile using this pool as pooled.
            agent::profiles::record_setup_endpoint(&paths.fleet_dir(), &base_url)?;
            // So `doctor` checks that pool (as after `connect --remote`), not this machine's
            // (absent) one.
            record_remote_profile(paths, &config_dir, &base_url);
            let verb = if changed { "updated" } else { "already set in" };
            println!("{verb} {}", config_dir.join("settings.json").display());
            Ok(0)
        }
    }
}

/// Record the profile at `config_dir` as pointed at the pool at `base_url`
/// (`run/remote-profiles.json`). Best effort: a URL that is not a pool root, or a failed write,
/// only costs `doctor` its check of that pool.
fn record_remote_profile(paths: &Paths, config_dir: &std::path::Path, base_url: &str) {
    use crate::claude_code::remote;
    if remote::normalize_url(base_url).ok().as_deref() != Some(base_url) {
        return;
    }
    let home = crate::config::home_dir();
    let p = crate::claude_code::Profile::from_dir(
        config_dir,
        home.as_deref()
            .unwrap_or(std::path::Path::new("/nonexistent")),
    );
    let r = remote::RemoteProfile {
        id: p.id,
        settings_dir: p.settings_dir,
        base_url: base_url.to_string(),
    };
    if let Err(e) = remote::record(paths, r) {
        eprintln!("warning: status line not pointed at the pool: {e:#}");
    }
}

/// The agent, started by the launcher: on standby until it is told to be the agent.
async fn run_launched(
    dir: &std::path::Path,
    launched: std::sync::Arc<agent::launched::Launched>,
) -> anyhow::Result<i32> {
    use crate::fleet::launcher::NOT_ITS_FAULT;
    let cfg = match AgentConfig::load(dir) {
        Ok(c) => c,
        // The agent can't run whatever its version; but a new one that can't read a config the
        // old one runs with is no good.
        Err(e) if launched.active_already().await => {
            tracing::error!("{e:#}");
            return Ok(NOT_ITS_FAULT);
        }
        Err(e) => return Err(e),
    };
    if !launched.stand_by(&cfg).await? {
        return Ok(0);
    }
    // It may have changed since.
    let (cfg, _instance) = match (AgentConfig::load(dir), agent::launched::lock(dir).await) {
        (Ok(c), Ok(l)) => (c, l),
        (Err(e), _) | (_, Err(e)) => {
            tracing::error!("{e:#}");
            return Ok(NOT_ITS_FAULT);
        }
    };
    let cli = cfg.claude_cli();
    let ends = {
        let launched = launched.clone();
        async move {
            tokio::select! {
                () = shutdown_signal() => {}
                () = launched.gone() => tracing::warn!("the launcher is gone: stopping"),
            }
        }
    };
    // Whatever it ended for, the launcher starts it again unless it is stopping itself.
    agent::run_launched(cfg, cli, Some(launched), ends).await?;
    crate::fleet::attach::host::hang_up_children();
    Ok(0)
}

fn init_logging() {
    use std::io::IsTerminal;
    // A service's log is a file: no colour codes in it.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env(crate::logging::LOG_ENV)
                .unwrap_or_else(|_| "info".into()),
        )
        .with_ansi(std::io::stderr().is_terminal())
        .with_writer(std::io::stderr)
        .try_init();
}

/// What `agent share --secrets-profile ""` adds about the fleet's Bitwarden login (`cfg` as
/// saved): on a Mac that took it and no longer does, that it stops too, and how to keep it; on
/// one that still takes it, that it does. Nothing where it never comes.
fn secrets_off_login_note(
    cfg: &AgentConfig,
    os: &str,
    fleet_dir: &std::path::Path,
) -> Option<&'static str> {
    if os != "macos" || cfg.role == crate::fleet::proto::MachineRole::Light {
        return None;
    }
    if cfg.takes_secrets_login(os, fleet_dir) {
        return (cfg.secrets.fleet_login != Some(true)).then_some(
            "The fleet's Bitwarden login still comes here: to stop it too, run \
             pooltime agent set --fleet-login off.",
        );
    }
    (cfg.secrets.fleet_login.is_none()).then_some(
        "This also stops the fleet's Bitwarden login coming here (a copy already saved stays, \
         no longer updated). To keep taking it, run pooltime agent set \
         --fleet-login on.",
    )
}

async fn shutdown_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let (Ok(mut term), Ok(mut int)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        std::future::pending::<()>().await;
        return;
    };
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The disposition of `sig` now.
    fn disposition(sig: libc::c_int) -> libc::sighandler_t {
        // SAFETY: reading the action only.
        unsafe {
            let mut old: libc::sigaction = std::mem::zeroed();
            assert_eq!(libc::sigaction(sig, std::ptr::null(), &mut old), 0);
            old.sa_sigaction
        }
    }

    #[test]
    fn the_hidden_read_leaves_ignored_signals_ignored_and_pauses_ctrl_z() {
        // Signals no other code here touches: one ignored already, one at its default.
        let (ignored, default, paused) = (libc::SIGVTALRM, libc::SIGPROF, libc::SIGTTOU);
        // SAFETY: setting dispositions of signals nothing else in the tests uses.
        unsafe {
            libc::signal(ignored, libc::SIG_IGN);
            libc::signal(default, libc::SIG_DFL);
            libc::signal(paused, libc::SIG_DFL);
        }
        let ours = restore_terminal_and_die as *const () as libc::sighandler_t;
        let previous = guard_signals(&[ignored, default], &[paused]);
        assert_eq!(disposition(ignored), libc::SIG_IGN);
        assert_eq!(disposition(default), ours);
        assert_eq!(disposition(paused), libc::SIG_IGN);
        restore_signals(previous);
        assert_eq!(disposition(ignored), libc::SIG_IGN);
        assert_eq!(disposition(default), libc::SIG_DFL);
        assert_eq!(disposition(paused), libc::SIG_DFL);
        // SAFETY: as above.
        unsafe {
            libc::signal(ignored, libc::SIG_DFL);
        }
    }

    fn cfg() -> AgentConfig {
        AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into())
    }

    #[test]
    fn turning_secrets_off_says_what_happens_to_the_bitwarden_login() {
        let d = tempfile::tempdir().unwrap();
        let mut c = cfg();
        // Off with setup's mark: the login stops too, unless fleet_login = true.
        std::fs::write(
            d.path()
                .join(crate::fleet::agent::config::SETUP_SECRETS_MARK),
            "",
        )
        .unwrap();
        let note = secrets_off_login_note(&c, "macos", d.path()).unwrap();
        assert!(
            note.contains("also stops") && note.contains("--fleet-login on"),
            "{note}"
        );
        c.secrets.fleet_login = Some(true);
        assert_eq!(secrets_off_login_note(&c, "macos", d.path()), None);
        c.secrets.fleet_login = Some(false);
        assert_eq!(secrets_off_login_note(&c, "macos", d.path()), None);
        // Without the mark (joined before it): it still comes, and how to stop it.
        let bare = tempfile::tempdir().unwrap();
        c.secrets.fleet_login = None;
        let note = secrets_off_login_note(&c, "macos", bare.path()).unwrap();
        assert!(
            note.contains("still comes") && note.contains("--fleet-login off"),
            "{note}"
        );
        // Never on Linux.
        assert_eq!(secrets_off_login_note(&c, "linux", d.path()), None);
    }

    #[test]
    fn fleet_login_says_whether_the_login_comes_here() {
        let d = tempfile::tempdir().unwrap();
        let mut c = cfg();
        c.role = crate::fleet::proto::MachineRole::Light;
        for (word, os, comes) in [
            ("on", "macos", true),
            ("on", "linux", false),
            ("off", "macos", false),
            ("auto", "macos", false),
        ] {
            c.secrets.fleet_login = parse_fleet_login(word).unwrap().0;
            let said = describe_fleet_login(&c, os, d.path());
            assert_eq!(
                said.contains("login comes here"),
                comes,
                "{word} {os}: {said}"
            );
        }
        c.role = crate::fleet::proto::MachineRole::Heavy;
        assert!(describe_fleet_login(&c, "macos", d.path()).contains("login comes here"));
        assert!(parse_fleet_login("true").is_err());
    }

    #[test]
    fn headless_install_sets_remote_when_unset() {
        use crate::fleet::proto::MachineLocation;
        let mut c = cfg();
        assert!(!apply_headless_location(&mut c, false));
        assert_eq!(c.location, None, "a login-session install leaves it unset");
        assert!(apply_headless_location(&mut c, true));
        assert_eq!(c.location, Some(MachineLocation::Remote));
    }

    #[test]
    fn headless_install_keeps_explicit_local() {
        use crate::fleet::proto::MachineLocation;
        let mut c = cfg();
        c.location = Some(MachineLocation::Local);
        assert!(!apply_headless_location(&mut c, true));
        assert_eq!(c.location, Some(MachineLocation::Local));
    }

    #[test]
    fn a_profile_check_saves_only_onto_a_file_that_is_as_it_was() {
        use crate::fleet::agent::config::OwnWorktrees;
        let dir = tempfile::tempdir().unwrap();
        let mut c = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        c.prompts.own_worktrees = OwnWorktrees::All(true);
        c.save(dir.path()).unwrap();
        let before = AgentConfig::load(dir.path()).unwrap();
        let mut cfg = before.clone();
        cfg.claude_profiles = vec!["/x/.claude-a".into()];
        // Nothing changed: fine.
        ensure_unchanged_since(dir.path(), &before, &mut cfg).unwrap();
        // The running agent wrote colours meanwhile: no reason to run it again, and they are kept.
        AgentConfig::update(dir.path(), |c| {
            c.colors.insert("/x/app".into(), "green".into());
            Ok(())
        })
        .unwrap();
        ensure_unchanged_since(dir.path(), &before, &mut cfg).unwrap();
        assert_eq!(cfg.colors.get("/x/app").map(String::as_str), Some("green"));
        assert_eq!(cfg.claude_profiles, ["/x/.claude-a"]);
        // Anything else changed: it says so, and changes nothing.
        AgentConfig::update(dir.path(), |c| {
            c.prompts.own_worktrees = OwnWorktrees::All(false);
            Ok(())
        })
        .unwrap();
        let on_disk = std::fs::read(AgentConfig::path(dir.path())).unwrap();
        let err = ensure_unchanged_since(dir.path(), &before, &mut cfg).unwrap_err();
        assert!(
            format!("{err:#}").contains("changed while the profiles were checked"),
            "{err:#}"
        );
        assert_eq!(
            std::fs::read(AgentConfig::path(dir.path())).unwrap(),
            on_disk
        );
    }

    #[test]
    fn what_join_saves_after_its_questions_goes_onto_the_file_as_it_is_now() {
        use crate::fleet::agent::config::OwnWorktrees;
        let dir = tempfile::tempdir().unwrap();
        let mut c = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        c.prompts.own_worktrees = OwnWorktrees::All(true);
        c.save(dir.path()).unwrap();
        // What `join` held while it asked.
        let held = AgentConfig::load(dir.path()).unwrap();
        assert!(!held.prompts.own_worktrees.is_off());
        // `agent set --own-worktrees off` ran meanwhile.
        AgentConfig::update(dir.path(), |c| {
            c.prompts.own_worktrees = OwnWorktrees::All(false);
            Ok(())
        })
        .unwrap();
        let saved = save_join_profiles(dir.path(), vec!["/x/.claude-a".into()]).unwrap();
        assert_eq!(saved.claude_profiles, ["/x/.claude-a"]);
        assert!(saved.prompts.own_worktrees.is_off());
        let saved = save_join_share(dir.path(), PathBuf::from(SHARE_VIA_SERVER), true).unwrap();
        assert!(saved.share.server && saved.share.seed && saved.share.dir.as_os_str().is_empty());
        let saved = save_join_share(dir.path(), PathBuf::from("/mnt/share"), false).unwrap();
        assert_eq!(saved.share.dir, PathBuf::from("/mnt/share"));
        let now = AgentConfig::load(dir.path()).unwrap();
        assert!(now == saved);
        assert!(now.prompts.own_worktrees.is_off());
        assert_eq!(now.claude_profiles, ["/x/.claude-a"]);
    }

    #[test]
    fn own_worktrees_flag_values() {
        use crate::fleet::agent::config::OwnWorktrees as O;
        assert_eq!(parse_own_worktrees("off"), Ok(O::All(false)));
        assert_eq!(parse_own_worktrees("all"), Ok(O::All(true)));
        assert_eq!(parse_own_worktrees("ALL"), Ok(O::All(true)));
        assert_eq!(
            parse_own_worktrees("acme/shop"),
            Ok(O::Of(vec!["acme/shop".into()]))
        );
        assert_eq!(
            parse_own_worktrees("acme/shop, acme/api,ACME/Shop"),
            Ok(O::Of(vec!["acme/shop".into(), "acme/api".into()]))
        );
        for bad in [
            "app",
            "acme/.github",
            "acme/shop,app",
            "",
            "acme/shop,",
            "on",
            "a/b/c",
        ] {
            let err = parse_own_worktrees(bad).unwrap_err();
            assert!(!err.is_empty(), "{bad}");
        }
        let err = parse_own_worktrees("acme/shop,app").unwrap_err();
        assert!(err.contains("`app` is no GitHub project"), "{err}");
        assert!(describe_own_worktrees(&O::All(true)).contains("somebody else's pull request"));
        assert!(!describe_own_worktrees(&O::Of(vec!["a/b".into()])).contains("warning"));
    }

    #[test]
    fn location_flag_values() {
        use crate::fleet::proto::MachineLocation;
        assert_eq!(parse_location("local"), Ok(MachineLocation::Local));
        assert_eq!(parse_location("remote"), Ok(MachineLocation::Remote));
        assert!(parse_location("moon").is_err());
    }

    #[test]
    fn project_colors_set_replace_clear_and_refuse_bad_colours() {
        let root = tempfile::tempdir().unwrap();
        let app = root.path().join("example-app");
        std::fs::create_dir_all(&app).unwrap();
        let real = app.canonicalize().unwrap().to_string_lossy().into_owned();
        let mut c = cfg();
        set_project_colors(
            &mut c,
            vec![format!("{}=Green", app.display()), "/x/other=red".into()],
        )
        .unwrap();
        assert_eq!(c.colors.get(&real).map(String::as_str), Some("green"));
        assert_eq!(c.colors.get("/x/other").map(String::as_str), Some("red"));
        assert_eq!(c.colors.len(), 2);
        // Refused, and nothing changed.
        for bad in ["/x/a=mauve", "/x/a=", "/x/a", "=red", ""] {
            let err = set_project_colors(&mut c, vec!["/x/b=blue".into(), bad.into()]);
            assert!(err.is_err(), "{bad} accepted");
            assert_eq!(c.colors.len(), 2);
        }
        // Two colours for one project: which one is meant can't be told.
        let twice = vec!["github.com/a/b=red".into(), "github.com/a/b=blue".into()];
        assert!(set_project_colors(&mut c, twice).is_err());
        // Replaced, then cleared.
        set_project_colors(&mut c, vec!["/x/b=blue".into()]).unwrap();
        assert_eq!(
            describe_project_colors(&c),
            "default session colours: /x/b = blue"
        );
        set_project_colors(&mut c, vec![String::new()]).unwrap();
        assert!(c.colors.is_empty());
    }

    #[test]
    fn a_rejoin_with_repos_does_not_ask_for_them_again() {
        let mut c = cfg();
        assert!(join_next_step(&c).contains("agent set --repo"));
        c.repos.insert("app".into(), "/Users/me/git/app".into());
        assert_eq!(
            join_next_step(&c),
            "next: pooltime agent run (or restart the agent service)"
        );
        let mut c = cfg();
        c.repo_roots = vec!["~/git".into()];
        assert!(!join_next_step(&c).contains("--repo"));
    }

    #[test]
    fn setup_profile_flags_replace_the_list() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        for d in [".claude-a", ".claude-b"] {
            std::fs::create_dir_all(h.join(d)).unwrap();
        }
        let dir = |n: &str| h.join(n).to_string_lossy().into_owned();
        let mut c = cfg();
        c.claude_profiles = vec![dir(".claude-old")];
        let notes = set_profiles(&mut c, vec![dir(".claude-a"), dir(".claude-b")], h).unwrap();
        assert_eq!(c.claude_profiles, [dir(".claude-a"), dir(".claude-b")]);
        assert!(notes.is_empty(), "{notes:?}");
        // A missing folder is kept, with a note.
        let notes = set_profiles(&mut c, vec![dir(".claude-a"), dir(".claude-gone")], h).unwrap();
        assert_eq!(c.claude_profiles.len(), 2);
        assert!(notes[0].contains("claude-gone"), "{notes:?}");
        // `""` clears it: back to the single configured profile.
        set_profiles(&mut c, vec![String::new()], h).unwrap();
        assert!(c.claude_profiles.is_empty());
        // Refused, and nothing changed: two ids alike, spaces, a wrapper with two profiles.
        let before = c.clone();
        let other = h.join("x/.claude-a").to_string_lossy().into_owned();
        assert!(set_profiles(&mut c, vec![dir(".claude-a"), other], h).is_err());
        assert!(set_profiles(&mut c, vec![dir("my profile")], h).is_err());
        c.claude = vec!["/opt/claude-wrapper".into()];
        let err = set_profiles(&mut c, vec![dir(".claude-a"), dir(".claude-b")], h)
            .unwrap_err()
            .to_string();
        assert!(err.contains("wrapper"), "{err}");
        assert_eq!(c.claude_profiles, before.claude_profiles);
        // One profile with a wrapper is fine.
        set_profiles(&mut c, vec![dir(".claude-a")], h).unwrap();
    }

    #[test]
    fn share_hidden_sets_replaces_and_clears() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        for d in [".mytool", ".other", ".ssh", ".config", ".claude-x", "docs"] {
            std::fs::create_dir_all(h.join(d)).unwrap();
        }
        let dir = |n: &str| h.join(n).to_string_lossy().into_owned();
        let mut c = cfg();
        set_share_hidden(&mut c, vec![dir(".mytool"), dir(".other")], h).unwrap();
        assert_eq!(
            c.share_hidden,
            [PathBuf::from(dir(".mytool")), PathBuf::from(dir(".other"))]
        );
        assert_eq!(
            describe_share_hidden(&c),
            format!(
                "sharing hidden folders: {}, {}",
                dir(".mytool"),
                dir(".other")
            )
        );
        // `~/…` is kept as given.
        set_share_hidden(&mut c, vec!["~/.mytool".into()], h).unwrap();
        assert_eq!(c.share_hidden, [PathBuf::from("~/.mytool")]);
        // Refused, and nothing changed: credentials and settings, home, outside home, a plain
        // folder, a missing one.
        let tmp = std::env::temp_dir().to_string_lossy().into_owned();
        for bad in [
            dir(".ssh"),
            dir(".config"),
            dir(".claude-x"),
            dir(""),
            "~".into(),
            "/tmp".into(),
            tmp,
            dir("docs"),
            dir(".gone"),
            String::new(),
        ] {
            let err = set_share_hidden(&mut c, vec![dir(".other"), bad.clone()], h);
            assert!(err.is_err(), "{bad} accepted");
            assert_eq!(c.share_hidden, [PathBuf::from("~/.mytool")], "{bad}");
        }
        let err = set_share_hidden(&mut c, vec![dir(".ssh")], h)
            .unwrap_err()
            .to_string();
        assert!(err.contains("never shared"), "{err}");
        // `""` clears it.
        set_share_hidden(&mut c, vec![String::new()], h).unwrap();
        assert!(c.share_hidden.is_empty());
        assert_eq!(describe_share_hidden(&c), "sharing no hidden folders");
    }
}
