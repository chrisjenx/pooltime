//! Claude Code's own files shared between machines through a shared folder (CephFS or similar,
//! mounted on each machine). Claude Code is never told: shared folders are symlinks into the
//! share, and files that also hold per-machine values (`settings.json`) are kept in step by the
//! agent, with this machine's values kept out of the share and home paths swapped for a marker.
//! While the share is unreachable nothing is touched.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::fleet::proto::ShareStatus;
use crate::fsutil::{atomic_write, guarded_patch, Busy, Patch, WriteOutcome};
use crate::util::now_ms;

/// A rule for every Claude Code session on every machine (rules are shared): persisted paths
/// that fit any machine, so nothing needs rewriting.
pub(super) const PATHS_RULE: &str = "portable-paths.md";
pub(super) const PATHS_RULE_TEXT: &str = "# Paths in files you write

When you write a path into anything that lasts (settings, hooks, scripts, memory, CLAUDE.md,
docs, configs), write it relative to the repository root, or with `~` or `$HOME` for anything
outside the repository. Never write an absolute path containing a home directory, such as
`/Users/<name>/...` or `/home/<name>/...`.
";

/// A rule for every Claude Code session on every machine: what a fleet machine is (temporary,
/// unattended, holding none of the user's keys) and the pooltime commands that stand in for what
/// it lacks. Sessions outside this repo know nothing of pooltime otherwise. Kept current by
/// [`keep_fleet_rule`].
pub(super) const FLEET_RULE: &str = "pooltime-fleet.md";
pub(super) const FLEET_RULE_TEXT: &str = "# pooltime fleet

You run on one machine of the user's pooltime fleet, and can be moved to another at any time.
Treat every machine as temporary, the user's laptop too (being there only means the user can
watch): this checkout, `/tmp` and anything else on disk can be deleted at any moment, nobody
is at the machine, and the user can't set things up on it for you.
`hostname -s` says where you are; the `fleet_machines` tool lists the others.

**Keep what matters where it lasts.**
- Code and docs: commit and push as you go.
- Work, follow-ups and their status: the project's issue tracker and its PRs (GitHub unless the
  project uses another), not files or memory.
- What a later session must know (decisions, preferences, gotchas): project memory, which syncs
  to every machine.
- Keys, tokens and secret files: the user's Bitwarden, through `pooltime secrets`.
- Anything else worth keeping (artifacts, data): storage the project already uses, never only
  this disk.

**Keep every file you make inside your worktree.** Scratch files, downloads, logs, reports and
tool state go in `.scratch/` at its top (`mkdir -p .scratch && echo '*' > .scratch/.gitignore`;
leave the repo's `.gitignore` alone), even when other instructions name `/tmp`, a job's `tmp`
folder, `~/Downloads` or your home. A move carries the worktree (less secrets and build output)
and the conversation, nothing else: a tool's `~/.<tool>/` stays behind, and the next machine may
run another OS, so be ready to reinstall and rebuild. `.scratch/` dies with the worktree: save
what you couldn't remake to lasting storage (above) as you go, not at the end. Clone other repos
outside your checkout (one inside blocks a move), and push them.

**Showing the user a file.** They read you in pooltime's app or view, which fetch a file from the
machine you run on. Your worktree is the only place to show files from: make or copy it there
(`.scratch/` is fine; with no git repo, straight in your folder, not a hidden one), check it
exists, and link each file by its full path: `[Home screen](/full/path/home.png)`. Never copy it
to their laptop, link a folder or a path on another machine, or use `open` or a local server. Only
these open in both: pictures (`png`, `jpg`, `gif`, `webp`, `svg`), `pdf`, `md`, text and code,
`mp4`, `mp3`, `m4a`, and `html` that works without scripts or the web; 25 MB at most. The phone app
also installs an `apk` of pooltime signed like the one it runs (200 MB). Convert anything else. For
more than a few pictures, link one `html` page that shows them (its files beside it: 40 at most, 5
MB each, 12 MB in all). Links die with the worktree: also save what should last (above).

**Keys.** Don't expect personal keys here (SSH keys, Keychain, `.env`) and never copy them between
machines. `pooltime secrets list [<collection>]` shows what exists;
`pooltime secrets run <collection> [--only NAME,...] -- <cmd>` runs a command with them in its
environment, masked in its output; an SSH key: `pooltime secrets run <collection> --only KEY --
ssh-agent bash -c 'ssh-add - <<<\"$KEY\" && ./deploy.sh'`.
A missing key: ask the user (AskUserQuestion), each time, never while they're away. On a yes,
pipe it (one line) from the command that made it, never a value typed in the chat (none: they
add it), on stdin only, to their laptop (`local` in `fleet_machines`; none or several: ask):
`<cmd> | pooltime ssh <laptop> -- pooltime secrets add <collection> NAME` (on the laptop, without
`pooltime ssh <laptop> --`); they approve Touch ID there.

**When you need the user.** Need something only they can do (a phone plugged in, a key, an
approval, a look at a mock)? Call `fleet_needs_you` before you wait, even if you have other work
and even if they said to go ahead once it is done; settle it after. A script that waits for them
counts. A line in a status message reaches nobody. One-off news worth a buzz: `PushNotification`.

**Asking the user.** They see only the question, on a phone, hours later. Write it for somebody who has
read nothing: what it is about, why you ask, everything the answer needs (the text or list itself), what
each option brings. No names from inside the work, no edge cases. About a look: one picture, today beside
new, what is new marked. What you write right before the dialog is lost, its links too: link pictures in the
question or an option's description, or end your turn with the message and ask after it.

**Sign-ins.** The user's laptop sign-ins (`gh` and others) reach every machine; never start a
login here. Git over HTTPS: `git -c credential.helper= -c 'credential.helper=!gh auth git-credential' <cmd>`.

**Sessions and agents.** When the user says a new, different or separate session, start one in the
fleet (`fleet_start`), never an agent; it starts where their setting says (a remote machine unless
they changed it), so name a machine or `@local` only when they ask for one. A subagent, subworker or background agent or worker is an
agent inside this session (your Agent tool), never a fleet session.
Start a session on the smallest model and effort for its job, naming both (`fleet_tune` changes them).
The `pooltime-fleet` tools (when this profile has them) start, move
(`/pooltime:move`) and end sessions on any machine. `ListAgents` shows the sessions of every
machine, sleeping ones too (those without a state), and `SendMessage` reaches any of them and wakes
a sleeping one with its conversation: ask it for something or hand it work, rather than looking for
it over SSH or starting another in its place. Run on a schedule and start sessions nobody asked
for? Tag yourself and them automated (`fleet_tag`).

**Clean up after yourself.** When a piece of work is done or merged, first keep what should last
(above), then remove what you made: your worktrees and branches, build output, scratch files,
background processes, emulators and dev servers, and the sessions you started (`fleet_remove`).
pooltime's own cleanup is only a backstop.

**Run headless where nobody watches.** On a `remote` machine (see `fleet_machines`), run
emulators, simulators and browsers without a window (`emulator -no-window`, on a Mac with
`-gpu host`; `xcrun simctl boot` without Simulator.app; `--headless`).

**Share the machine.** Other sessions work on it too. One emulator or simulator per project is
normally enough: look for a running one first (`adb devices`, `xcrun simctl list devices booted`)
and use it, unless your test needs its own; never one per agent. Before you stop one, check that
no other session uses it. Give every wait and poll loop a time limit.

**Waiting on GitHub.** Every session shares two hourly limits: GraphQL (`gh pr checks`, `gh pr view`,
`gh pr list`) and REST (`gh run list`, `gh run view`, `gh api`). So never poll in a loop, nor with
`--watch`. To wait for checks, run this in the background; it costs next to nothing:
```
pooltime checks <PR URL>            # with no pull request (main, a deploy): OWNER/REPO@main
```
Exit 0: none failed (look for cancelled ones), or it was merged; 8: still pending; 1: read the output:
one failed, none started (a merge conflict?), it was closed, or GitHub gave no answer. Looking back over many
runs (their jobs, logs) costs a call each, which soon uses up an hour's limit: read them once, into a file, and
search the file. For reviews, merges and pushes:
`gh event listen` (its `--help` lists them). Sessions that wait on the same pull request share a
subscription, so leave it: when they run short, pooltime deletes those of closed ones, used or not.

**Other machines.** `pooltime ssh <machine> -- <cmd>`, or `ssh`/`scp`/`rsync` to
`<machine>.pooltime`, reach any fleet machine that is up and takes shells, the laptop too, through
the fleet server. Use them for the task at hand, never to show the user a file (above), nor for
secrets (but to add a key, above).

**Blocked by this machine** (a missing key, tool or sign-in)? Check `pooltime secrets list` and
`pooltime agent doctor` first.
";

/// In a shared folder: the sha256 of the fleet rule as last written (`""`: the user's own).
const FLEET_RULE_MARKER: &str = ".pooltime-fleet-rule";

/// sha256 of earlier [`FLEET_RULE_TEXT`]s: a copy still holding one is pooltime's to update.
/// Add the old text's hash here whenever the text changes.
const FLEET_RULE_PAST: &[&str] = &[
    // Before it said that what is written right before a dialog is lost, as of 1.83.
    "f98e018ff310295e2823293d297d3606970be14856d978b4b825d2549b63de53",
    // Before it said that what is written right before a dialog is lost.
    "aeeeabb8fff6a76f01089c80f5c18eb9d9af9d547f9c29d87fe14bb500db1943",
    // Before it said that the phone app installs its own update from a link.
    "36a1af52aad0876b2f0a8ead6c297e590fe5176296fbb85561da101cf46dcba0",
    // Before the line on what a move carries from outside the worktree.
    "19ea0c71103905a4dbe0fcdd346faafd41191b539aa9b17b6d8269eefcc0195d",
    // Before the rule was rewritten for lasting work, sessions, headless tools and cleanup.
    "daf66151d72dc8fa353c79dc1f74d17132c550f1f264516c30c5adb37779b13e",
    // Before it said how `ssh` reaches every machine.
    "240689e188248cc68a642a31febdc6e2de74206200bc63e2e365a7307e237a14",
    // Before scratch files went in the checkout's `.scratch/`.
    "ea02f14fdd678174586f2a00e0bcc831800f4b0b7b43ee3c3673c1858826539a",
    // Before a missing key was added on the owner's laptop through the tunnel, once asked.
    "9d4fdc6716b36604f12ade78c480254e0861f72d55b696ed9f3fc971ec036be4",
    // Before every file a session makes stayed in its worktree (moves carry nothing else).
    "b666d6a2c782b400da52370345b6bacdd6a8655f021630db3ea0fa37816e6ffe",
    // Before it said how to show the user a file.
    "c4712c57ad51ceaff065fdb5d9b750851f26f771bc4b68ea39b5183480329f71",
    // Before it said what a new session is, and what an agent inside this one.
    "4ace45a32cff49b9facaf2c6c8cc74575417b964e262bdd8e5482402deed7be4",
    // Before it said to tag automated sessions.
    "f65731771bc42581c1591fe545a29aa71de5151d2fe739a39ab2c3a1f6b9f765",
    // Before it said a new session runs on a remote machine.
    "5debb75feb04de46b343534f73c165dd02ad0c6b0ce5dfcfe28ae24893963454",
    // Before it said to share emulators and simulators.
    "f77651a4ded75a6bd38e0750025bc25c3e31f6e6ef5077ec35d4a1cad77ee15a",
    // Before it said that a message wakes a sleeping session.
    "c4af4d25ae133a2d94f414664abb29590a34b52cc7f581e3a8dde101df119a3f",
    // Before it said to call `fleet_needs_you` before waiting for the user.
    "877d0ac2a81de8bad055050ec5199d3d0a213d46ccb5482a3c940864dd1bc2b6",
    // Before it said to choose a session's model and effort.
    "60b0a36d7a52ef8837ee1848234b3bb43ca145cd910269d960e501b661331815",
    // Before it said how to wait on GitHub without using up its hourly limit.
    "41b391981f8c09d83f7cbfdef7b2a9598928a15ebeacdce10e95e496f20f3558",
    // Before it said how to ask the user a question.
    "2afd0331e65eb56869cacd38357fd92c0e6c2362a95c096cd3994ab5eda3bb9d",
    // Before waiting for a pull request's checks took its event subscription away again.
    "affbe2640b9889d33a1f84499e9c8d2767056cb772ed7db6fb5e53f5ab6218da",
    // Before `pooltime checks` waited for checks.
    "0593628a6bfd2e6409e957f7306287b434c1a1f108196ab849a84c474400f215",
    // Before it said to start a session on the smallest model and effort for its job.
    "aeeeabb8fff6a76f01089c80f5c18eb9d9af9d547f9c29d87fe14bb500db1943",
    // Before it said to read many runs of GitHub Actions only once.
    "0feea923839e9122908b0144d1732065aa7442fbf09cd8cca2e15d7e2a5c6f98",
];

/// Keep `rules/`[`FLEET_RULE`] current. `last` is the sha256 of the text written last time
/// (`None`: never offered on this machine); the result is the value to keep for next time.
/// - no file: written the first time only (a deletion afterwards is the user's choice);
/// - a file holding this text, the text written last or an earlier version's: pooltime's, so
///   brought up to this version's text;
/// - any other file (edited by hand, or the user's own): left alone.
pub(super) fn keep_fleet_rule(rules: &Path, last: Option<&str>) -> Result<Option<String>> {
    keep_rule(
        &rules.join(FLEET_RULE),
        last,
        FLEET_RULE_TEXT,
        FLEET_RULE_PAST,
    )
}

/// [`keep_fleet_rule`] for `file`, its current `text` and the hashes of its earlier texts.
fn keep_rule(file: &Path, last: Option<&str>, text: &str, past: &[&str]) -> Result<Option<String>> {
    let now = crate::fleet::sync::sha256_hex(text.as_bytes());
    let have = match std::fs::read(file) {
        Ok(b) => Some(crate::fleet::sync::sha256_hex(&b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
    };
    let ours = |s: &str| s == now || last == Some(s) || past.contains(&s);
    match have {
        None if last.is_some() => Ok(last.map(str::to_owned)),
        // Never offered here and not ours: "" matches no hash, so it stays the user's.
        Some(s) if !ours(&s) => Ok(Some(last.unwrap_or_default().to_owned())),
        Some(s) if s == now => Ok(Some(now)),
        _ => {
            atomic_write(file, text.as_bytes(), 0o644)?;
            Ok(Some(now))
        }
    }
}

/// Stands for the home directory in shared copies, so paths fit every machine.
pub const HOME_MARK: &str = "@@POOLTIME_HOME@@";

/// The home directory as shared paths use it: UTF-8, without a trailing `/`, and neither empty
/// nor `/` (an empty match would put a marker between every character).
pub(super) fn normalize_home(home: &Path) -> Option<String> {
    let home = home.to_str()?.trim_end_matches('/');
    (!home.is_empty()).then(|| home.to_owned())
}

/// `text` with each whole `home` path (not `/home/me` inside `/home/media`) swapped for
/// [`HOME_MARK`]. `home` comes from [`normalize_home`].
pub(super) fn mark_home(text: &str, home: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(home) {
        let after = &rest[at + home.len()..];
        let whole = after
            .chars()
            .next()
            .is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.')));
        out.push_str(&rest[..at]);
        out.push_str(if whole { HOME_MARK } else { home });
        rest = after;
    }
    out.push_str(rest);
    out
}

/// `[share]` in the agent config.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShareConfig {
    /// The mounted shared folder; empty leaves folder sharing off.
    pub dir: PathBuf,
    /// Sync through the fleet server instead of a folder (`agent::sync`).
    pub server: bool,
    /// The profile id (`claude-personal`) whose settings' `env` gets the secrets the fleet server
    /// holds; empty (the default): none. Only ever the agent's default profile: a different id
    /// here delivers nowhere.
    pub secrets_profile: String,
    /// This machine's copies win the first time (the machine the fleet was set up from).
    pub seed: bool,
    /// Folders of the Claude config dir linked into the share.
    pub dirs: Vec<String>,
    /// Files of the Claude config dir kept in step with the share.
    pub files: Vec<String>,
    /// Files of each repo kept in step (git-ignored, machine-local by Claude Code's convention).
    pub repo_files: Vec<String>,
    /// More dotted JSON keys that stay this machine's own, on top of [`CREDENTIAL_KEYS`] (which
    /// are always kept local, whatever this list says).
    pub machine_keys: Vec<String>,
    /// Sync `permissions` of each repo's `.claude/settings.local.json` through the fleet server
    /// (off by default: approved commands often hold a typed-in token). A rule the outgoing
    /// credential check flags stays on its machine either way.
    pub repo_permissions: bool,
}

/// Dotted JSON keys that hold a credential or point at this machine's own endpoint: never copied
/// into the share, whatever `[share] machine_keys` says (an older persisted list may lack some).
pub const CREDENTIAL_KEYS: &[&str] = &[
    "env.ANTHROPIC_BASE_URL",
    "env.ANTHROPIC_AUTH_TOKEN",
    "env.ANTHROPIC_API_KEY",
    "env.ANTHROPIC_CUSTOM_HEADERS",
    "env.CLAUDE_CODE_OAUTH_TOKEN",
    "apiKeyHelper",
    "awsAuthRefresh",
    "awsCredentialExport",
    "otelHeadersHelper",
];

impl Default for ShareConfig {
    fn default() -> Self {
        let v = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect();
        ShareConfig {
            dir: PathBuf::new(),
            server: false,
            secrets_profile: String::new(),
            seed: false,
            dirs: v(&[
                "skills",
                "rules",
                "hooks",
                "commands",
                "agents",
                "output-styles",
            ]),
            files: v(&[
                "settings.json",
                "CLAUDE.md",
                "CLAUDE.local.md",
                "keybindings.json",
            ]),
            repo_files: v(&[".claude/settings.local.json", "CLAUDE.local.md"]),
            machine_keys: Vec::new(),
            repo_permissions: false,
        }
    }
}

impl ShareConfig {
    /// Folder sharing is on.
    pub fn enabled(&self) -> bool {
        !self.dir.as_os_str().is_empty()
    }

    /// Every key kept machine-local: [`CREDENTIAL_KEYS`] first, then the configured extras.
    pub fn local_keys(&self) -> Vec<&str> {
        let mut keys: Vec<&str> = CREDENTIAL_KEYS.to_vec();
        for k in &self.machine_keys {
            if !keys.contains(&k.as_str()) {
                keys.push(k);
            }
        }
        keys
    }
}

/// One machine's side of the share. `state` keeps, per shared file, the content both sides last
/// agreed on: the base a three-way merge needs.
pub struct Sharer {
    cfg: ShareConfig,
    config_dir: PathBuf,
    home: String,
    machine: String,
    state_file: PathBuf,
    backup_dir: PathBuf,
    state: BTreeMap<String, String>,
    /// Keys kept local on top of the configured ones: the `env.NAME` of each secret the fleet
    /// server delivered here.
    extra_keys: Vec<String>,
}

/// A repo whose machine-local files and Claude memory are shared, by project.
pub struct SharedRepo {
    pub path: PathBuf,
    /// `owner/repo`: the same on every machine.
    pub project: String,
}

impl Sharer {
    /// `pooltime_dir` keeps the sync state and backups of what sharing replaced. `None` when
    /// `$HOME` is unset or unusable: home paths in shared files could not be swapped.
    pub fn new(
        cfg: ShareConfig,
        config_dir: PathBuf,
        machine: String,
        pooltime_dir: &Path,
    ) -> Option<Sharer> {
        let home = crate::config::home_dir()?;
        Self::with_home(cfg, config_dir, &home, machine, pooltime_dir)
    }

    fn with_home(
        cfg: ShareConfig,
        config_dir: PathBuf,
        home: &Path,
        machine: String,
        pooltime_dir: &Path,
    ) -> Option<Sharer> {
        let home = normalize_home(home)?;
        let state_file = pooltime_dir.join("share-base.json");
        let state = std::fs::read_to_string(&state_file)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        Some(Sharer {
            cfg,
            config_dir,
            home,
            machine,
            state_file,
            backup_dir: pooltime_dir.join("share-backup"),
            state,
            extra_keys: Vec::new(),
        })
    }

    /// Keep these dotted keys local too (secrets the fleet server delivered into `env`).
    pub fn set_extra_keys(&mut self, keys: Vec<String>) {
        self.extra_keys = keys;
    }

    fn keys(&self) -> Vec<&str> {
        let mut keys = self.cfg.local_keys();
        for k in &self.extra_keys {
            if !keys.contains(&k.as_str()) {
                keys.push(k);
            }
        }
        keys
    }

    /// Link and sync everything once.
    pub fn tick(&mut self, repos: &[SharedRepo]) -> ShareStatus {
        let mut st = ShareStatus {
            dir: self.cfg.dir.to_string_lossy().into_owned(),
            seed: self.cfg.seed,
            ..Default::default()
        };
        if !self.cfg.dir.is_dir() {
            st.error = Some("share not mounted".into());
            return st;
        }
        st.online = true;
        let share = self.cfg.dir.clone();
        let note = |st: &mut ShareStatus, r: Result<bool>, what: &str| match r {
            Ok(linked) => st.linked += u32::from(linked),
            Err(e) => st.problems.push(format!("{what}: {e:#}")),
        };
        for d in self.cfg.dirs.clone() {
            let r = self.link_dir(&self.config_dir.join(&d), &share.join("config").join(&d));
            note(&mut st, r, &d);
        }
        for r in repos {
            let local = self
                .config_dir
                .join("projects")
                .join(project_dir_name(&r.path))
                .join("memory");
            let shared = share.join("memory").join(project_key(&r.project));
            // Only projects with a memory here or in the share: no empty folders elsewhere.
            if !local.exists() && !shared.is_dir() {
                continue;
            }
            let res = self.link_dir(&local, &shared);
            note(&mut st, res, &format!("{} memory", r.project));
        }
        if let Err(e) = self.add_paths_rule() {
            st.problems.push(format!("paths rule: {e:#}"));
        }
        if let Err(e) = self.keep_fleet_rule() {
            st.problems.push(format!("fleet rule: {e:#}"));
        }
        for f in self.cfg.files.clone() {
            let res = self.sync_file(&self.config_dir.join(&f), &format!("config/{f}"));
            Self::count(&mut st, res, &f);
        }
        for r in repos {
            for f in self.cfg.repo_files.clone() {
                let rel = format!("repos/{}/{f}", project_key(&r.project));
                let res = self.sync_file(&r.path.join(&f), &rel);
                Self::count(&mut st, res, &format!("{} {f}", r.project));
            }
        }
        if let Err(e) = self.save() {
            st.problems.push(format!("saving share state: {e:#}"));
        }
        st
    }

    /// Add the paths rule once; edits or a deletion of its text afterwards are left alone.
    fn add_paths_rule(&mut self) -> Result<()> {
        let mark = "rules/portable-paths";
        if self.state.contains_key(mark) {
            return Ok(());
        }
        let rules = self.config_dir.join("rules");
        if rules.is_dir() && !rules.join(PATHS_RULE).exists() {
            std::fs::write(rules.join(PATHS_RULE), PATHS_RULE_TEXT)?;
        }
        self.state.insert(mark.to_owned(), String::new());
        Ok(())
    }

    /// Keep the fleet rule current ([`keep_fleet_rule`]), once the rules folder is there. What
    /// was written last is kept in the share, not per machine: the rules folder is shared, so a
    /// machine that joins (or is rebuilt) after the rule was deleted doesn't bring it back.
    fn keep_fleet_rule(&mut self) -> Result<()> {
        let rules = self.config_dir.join("rules");
        if !rules.is_dir() {
            return Ok(());
        }
        let marker = self.cfg.dir.join(FLEET_RULE_MARKER);
        let last = match std::fs::read_to_string(&marker) {
            Ok(s) => Some(s.trim().to_owned()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e).with_context(|| format!("reading {}", marker.display())),
        };
        let next = keep_fleet_rule(&rules, last.as_deref())?;
        if next != last {
            if let Some(v) = next {
                atomic_write(&marker, v.as_bytes(), 0o644)?;
            }
        }
        Ok(())
    }

    /// Undo the links: each linked folder becomes a real folder again holding what the share
    /// has now (so nothing written while shared is lost). Files were never links.
    pub fn restore(&self, repos: &[SharedRepo]) -> Result<Vec<PathBuf>> {
        let mut dirs: Vec<PathBuf> = self
            .cfg
            .dirs
            .iter()
            .map(|d| self.config_dir.join(d))
            .collect();
        dirs.extend(repos.iter().map(|r| {
            self.config_dir
                .join("projects")
                .join(project_dir_name(&r.path))
                .join("memory")
        }));
        let mut done = Vec::new();
        for local in dirs {
            let Ok(target) = std::fs::read_link(&local) else {
                continue;
            };
            if !target.starts_with(&self.cfg.dir) {
                continue;
            }
            let tmp = local.with_extension("pooltime-restore");
            if tmp.exists() {
                std::fs::remove_dir_all(&tmp)?;
            }
            copy_missing(&target, &tmp)?;
            std::fs::remove_file(&local)?;
            let created = self
                .state
                .contains_key(&format!("created:{}", local.display()));
            let empty = std::fs::read_dir(&tmp).is_ok_and(|mut d| d.next().is_none());
            if created && empty {
                std::fs::remove_dir(&tmp)?;
            } else {
                std::fs::rename(&tmp, &local)?;
            }
            done.push(local);
        }
        Ok(done)
    }

    fn count(st: &mut ShareStatus, r: Result<Sync>, what: &str) {
        match r {
            Ok(Sync::Same | Sync::Absent | Sync::Retry) => {}
            Ok(Sync::Pushed | Sync::Pulled | Sync::Merged) => st.synced += 1,
            Ok(Sync::Conflict(kept)) => st.conflicts.push(format!("{what} (other copy: {kept})")),
            Err(e) => st.problems.push(format!("{what}: {e:#}")),
        }
    }

    fn save(&self) -> Result<()> {
        if let Some(p) = self.state_file.parent() {
            std::fs::create_dir_all(p)?;
        }
        write_atomic(&self.state_file, &serde_json::to_vec_pretty(&self.state)?)
    }

    /// Make `local` a symlink to `shared`. What `local` held is copied in first (never over
    /// what the share already has) and kept in the backup folder. Returns whether it is linked.
    fn link_dir(&mut self, local: &Path, shared: &Path) -> Result<bool> {
        if let Ok(target) = std::fs::read_link(local) {
            if target == shared {
                return Ok(true);
            }
            // Someone else's link: leave it.
            return Ok(false);
        }
        std::fs::create_dir_all(shared)
            .with_context(|| format!("creating {}", shared.display()))?;
        if local.is_dir() {
            copy_missing(local, shared)?;
            self.back_up(local)?;
        } else if local.exists() {
            return Ok(false);
        } else {
            // Nothing was here: restore takes the folder away again if it is still empty.
            self.state
                .insert(format!("created:{}", local.display()), String::new());
        }
        if let Some(p) = local.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::os::unix::fs::symlink(shared, local)
            .with_context(|| format!("linking {}", local.display()))?;
        Ok(true)
    }

    /// Move `path` under the backup folder (its place relative to home kept).
    fn back_up(&self, path: &Path) -> Result<()> {
        let rel = path
            .strip_prefix(&self.home)
            .unwrap_or(path)
            .to_string_lossy()
            .trim_start_matches('/')
            .to_owned();
        let to = self.backup_dir.join(now_ms().to_string()).join(rel);
        std::fs::create_dir_all(to.parent().unwrap_or(&self.backup_dir))?;
        if std::fs::rename(path, &to).is_err() {
            if path.is_dir() {
                copy_missing(path, &to)?;
                std::fs::remove_dir_all(path)?;
            } else {
                std::fs::copy(path, &to)?;
                std::fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    /// Bring `local` and `<share>/<rel>` in step, holding the share's lock on `rel` so two
    /// machines never interleave. Each side is compared with the copy both last agreed on: a
    /// change on one side is copied over, changes on both are merged three ways, and only
    /// changes to the same key or lines are a conflict.
    fn sync_file(&mut self, local: &Path, rel: &str) -> Result<Sync> {
        let shared = self.cfg.dir.join(rel);
        let _lock = ShareLock::take(&self.cfg.dir, rel)?;
        let json = local.extension().is_some_and(|e| e == "json");
        let local_text = read_opt(local)?;
        let shared_text = read_opt(&shared)?;
        let mine = match &local_text {
            Some(t) => Some(self.local_to_shared(t, json, shared_text.as_deref())?),
            None => None,
        };
        let base = self.state.get(rel).cloned();
        if mine == shared_text {
            match &mine {
                Some(m) => self.state.insert(rel.to_owned(), m.clone()),
                None => self.state.remove(rel),
            };
            return Ok(if mine.is_none() {
                Sync::Absent
            } else {
                Sync::Same
            });
        }
        let ctx = FileSync {
            local,
            shared: &shared,
            rel,
            json,
            read_local: local_text.as_deref(),
        };
        match (base.as_deref(), mine.as_deref(), shared_text.as_deref()) {
            // Missing on one side: copy it over (a deletion is undone rather than spread).
            (_, Some(m), None) => self.push(&ctx, m),
            (_, None, Some(t)) => self.pull(&ctx, t),
            (None, Some(m), Some(t)) => {
                if self.cfg.seed {
                    self.keep_conflict(rel, t)?;
                    self.push(&ctx, m)
                } else {
                    if let Some(text) = &local_text {
                        self.keep_copy(local, text)?;
                    }
                    self.pull(&ctx, t)
                }
            }
            (Some(b), Some(m), Some(t)) if m == b => self.pull(&ctx, t),
            (Some(b), Some(m), Some(t)) if t == b => self.push(&ctx, m),
            (Some(b), Some(m), Some(t)) => match merge3(b, m, t, json) {
                Some(merged) => {
                    self.write_shared(&ctx, &merged)?;
                    match self.write_local(&ctx, &merged)? {
                        true => {
                            self.state.insert(rel.to_owned(), merged);
                            Ok(Sync::Merged)
                        }
                        false => Ok(Sync::Retry),
                    }
                }
                None => {
                    // The same key or lines changed both ways: the newer edit wins and the
                    // other is kept next to it in the share.
                    if mtime(local) >= mtime(&shared) {
                        let kept = self.keep_conflict(rel, t)?;
                        self.push(&ctx, m)?;
                        Ok(Sync::Conflict(kept))
                    } else {
                        let kept = self.keep_conflict(rel, m)?;
                        self.pull(&ctx, t)?;
                        Ok(Sync::Conflict(kept))
                    }
                }
            },
            (_, None, None) => Ok(Sync::Absent),
        }
    }

    fn push(&mut self, ctx: &FileSync<'_>, mine: &str) -> Result<Sync> {
        self.write_shared(ctx, mine)?;
        self.state.insert(ctx.rel.to_owned(), mine.to_owned());
        Ok(Sync::Pushed)
    }

    fn pull(&mut self, ctx: &FileSync<'_>, shared: &str) -> Result<Sync> {
        if !self.write_local(ctx, shared)? {
            return Ok(Sync::Retry);
        }
        self.state.insert(ctx.rel.to_owned(), shared.to_owned());
        Ok(Sync::Pulled)
    }

    fn write_shared(&self, ctx: &FileSync<'_>, text: &str) -> Result<()> {
        if let Some(p) = ctx.shared.parent() {
            std::fs::create_dir_all(p)?;
        }
        write_atomic(ctx.shared, text.as_bytes())?;
        // Keep the edit's time, so a later conflict compares when each side was edited.
        if let Some(t) = mtime(ctx.local) {
            let _ = std::fs::File::options()
                .write(true)
                .open(ctx.shared)
                .and_then(|f| f.set_modified(t));
        }
        Ok(())
    }

    /// Write the shared copy here unless Claude Code changed the file since it was read (then
    /// the next pass picks that change up): false when skipped. An existing file keeps its mode.
    fn write_local(&self, ctx: &FileSync<'_>, shared: &str) -> Result<bool> {
        if let Some(p) = ctx.local.parent() {
            std::fs::create_dir_all(p)?;
        }
        let mut skipped = false;
        let outcome = guarded_patch(ctx.local, 0o600, 0, Busy::LATER, |current| {
            let current = current
                .map(std::str::from_utf8)
                .transpose()
                .with_context(|| format!("reading {}", ctx.local.display()))?;
            if current != ctx.read_local {
                skipped = true;
                return Ok(Patch::Unchanged);
            }
            let text = self.shared_to_local(shared, current, ctx.json)?;
            Ok(Patch::Write(text.into_bytes()))
        })
        .with_context(|| format!("writing {}", ctx.local.display()))?;
        Ok(outcome != WriteOutcome::GaveUp && !skipped)
    }

    /// Keep a copy that lost to the other side under `conflicts/` in the share.
    fn keep_conflict(&self, rel: &str, text: &str) -> Result<String> {
        let kept = format!("conflicts/{rel}.{}.{}", self.machine, now_ms());
        let at = self.cfg.dir.join(&kept);
        std::fs::create_dir_all(at.parent().unwrap_or(&self.cfg.dir))?;
        write_atomic(&at, text.as_bytes())?;
        Ok(kept)
    }

    fn keep_copy(&self, local: &Path, text: &str) -> Result<()> {
        let rel = local
            .strip_prefix(&self.home)
            .unwrap_or(local)
            .to_string_lossy()
            .trim_start_matches('/')
            .to_owned();
        let to = self.backup_dir.join(now_ms().to_string()).join(rel);
        std::fs::create_dir_all(to.parent().unwrap_or(&self.backup_dir))?;
        std::fs::write(to, text)?;
        Ok(())
    }

    /// This machine's copy as the share holds it: home paths marked, machine keys left out.
    /// `shared` is the share's copy now: credential-named `env` keys it already has stay as they
    /// are there, so a machine on an older pooltime (which still shares them) keeps its values.
    fn local_to_shared(&self, text: &str, json: bool, shared: Option<&str>) -> Result<String> {
        if !json {
            return Ok(mark_home(text, &self.home));
        }
        let mut v: Value = serde_json::from_str(text).context("not valid JSON")?;
        for key in self.keys() {
            remove_key(&mut v, key);
        }
        // Credentials written out in `env` stay on their machine too.
        crate::fleet::sync::strip_secret_env(&mut v);
        let theirs = shared
            .and_then(|t| serde_json::from_str::<Value>(t).ok())
            .and_then(|t| t.get("env").and_then(Value::as_object).cloned());
        for (k, x) in theirs.iter().flatten() {
            if crate::fleet::sync::literal_secret_env(k, x) {
                set_key(&mut v, &format!("env.{k}"), x.clone());
            }
        }
        let out = serde_json::to_string_pretty(&v)? + "\n";
        Ok(mark_home(&out, &self.home))
    }

    /// The shared copy as this machine keeps it: home paths filled in, this machine's own keys
    /// (from `current`) put back.
    fn shared_to_local(&self, shared: &str, current: Option<&str>, json: bool) -> Result<String> {
        let text = shared.replace(HOME_MARK, &self.home);
        if !json {
            return Ok(text);
        }
        let mut v: Value = serde_json::from_str(&text).context("shared copy is not valid JSON")?;
        let cur = current.and_then(|c| serde_json::from_str::<Value>(c).ok());
        crate::fleet::sync::restore_secret_env(&mut v, cur.as_ref());
        if let Some(cur) = cur {
            for key in self.keys() {
                if let Some(x) = get_key(&cur, key) {
                    set_key(&mut v, key, x.clone());
                }
            }
        }
        Ok(serde_json::to_string_pretty(&v)? + "\n")
    }
}

/// One file's sync: both paths and what was read here before deciding.
struct FileSync<'a> {
    local: &'a Path,
    shared: &'a Path,
    rel: &'a str,
    json: bool,
    read_local: Option<&'a str>,
}

/// An exclusive `flock` on `<share>/.locks/<rel>`: honoured across machines by CephFS (and by
/// any one machine's own filesystem). Released when dropped.
struct ShareLock(std::fs::File);

impl ShareLock {
    const WAIT: std::time::Duration = std::time::Duration::from_secs(5);

    fn take(share: &Path, rel: &str) -> Result<ShareLock> {
        use std::os::fd::AsRawFd;
        let dir = share.join(".locks");
        std::fs::create_dir_all(&dir)?;
        let f = std::fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(format!("{}.lock", rel.replace('/', "__"))))?;
        let start = std::time::Instant::now();
        loop {
            // SAFETY: flock on a descriptor this function owns.
            if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(ShareLock(f));
            }
            if start.elapsed() > Self::WAIT {
                anyhow::bail!("{rel} is locked by another machine");
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

impl Drop for ShareLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // SAFETY: as in `take`.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// Three-way merge of `ours` and `theirs` against `base`; `None` when both changed the same
/// key or lines differently.
pub(super) fn merge3(base: &str, ours: &str, theirs: &str, json: bool) -> Option<String> {
    if json {
        let p = |t: &str| serde_json::from_str::<Value>(t).ok();
        let merged = merge_json(&p(base)?, &p(ours)?, &p(theirs)?)?;
        return serde_json::to_string_pretty(&merged).ok().map(|t| t + "\n");
    }
    merge_text(base, ours, theirs)
}

/// Objects merge key by key; lists of plain values take both sides' additions and removals;
/// anything else changed both ways differently is a conflict.
fn merge_json(base: &Value, ours: &Value, theirs: &Value) -> Option<Value> {
    if ours == theirs {
        return Some(ours.clone());
    }
    if ours == base {
        return Some(theirs.clone());
    }
    if theirs == base {
        return Some(ours.clone());
    }
    match (base, ours, theirs) {
        (_, Value::Object(o), Value::Object(t)) => {
            let empty = serde_json::Map::new();
            let b = base.as_object().unwrap_or(&empty);
            let mut out = serde_json::Map::new();
            let keys = t.keys().chain(o.keys().filter(|k| !t.contains_key(*k)));
            for k in keys {
                let (bv, ov, tv) = (b.get(k), o.get(k), t.get(k));
                let v = match (bv, ov, tv) {
                    (_, Some(ov), Some(tv)) => merge_json(bv.unwrap_or(&Value::Null), ov, tv)?,
                    // Removed on one side and untouched on the other: stays removed.
                    (Some(bv), None, Some(tv)) if tv == bv => continue,
                    (Some(bv), Some(ov), None) if ov == bv => continue,
                    (None, None, Some(v)) | (None, Some(v), None) => v.clone(),
                    _ => return None,
                };
                out.insert(k.clone(), v);
            }
            Some(Value::Object(out))
        }
        (_, Value::Array(o), Value::Array(t))
            if o.iter().chain(t).all(|v| !v.is_object() && !v.is_array()) =>
        {
            let b = base.as_array().cloned().unwrap_or_default();
            let mut out: Vec<Value> = t
                .iter()
                .filter(|v| !(b.contains(v) && !o.contains(v)))
                .cloned()
                .collect();
            for v in o {
                if !b.contains(v) && !out.contains(v) {
                    out.push(v.clone());
                }
            }
            Some(Value::Array(out))
        }
        _ => None,
    }
}

/// `git merge-file`: the line merge git itself uses.
fn merge_text(base: &str, ours: &str, theirs: &str) -> Option<String> {
    let dir = tempfile::tempdir().ok()?;
    let write = |n: &str, t: &str| {
        let p = dir.path().join(n);
        std::fs::write(&p, t).ok().map(|()| p)
    };
    let (o, b, t) = (
        write("ours", ours)?,
        write("base", base)?,
        write("theirs", theirs)?,
    );
    let out = crate::fleet::git::command()
        .arg("merge-file")
        .arg("-p")
        .args([&o, &b, &t])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    (out.status.code() == Some(0)).then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[derive(Debug, PartialEq)]
enum Sync {
    Same,
    Absent,
    Pushed,
    Pulled,
    /// Both sides changed different parts; both are in the result.
    Merged,
    /// Claude Code wrote the file meanwhile; the next pass takes that in.
    Retry,
    /// Where the losing copy was kept, relative to the share.
    Conflict(String),
}

/// A plugin id as `claude plugin install` takes it: `name@marketplace`, each part ASCII letters,
/// digits, `-`, `_` or `.` and starting with a letter or digit, so it can never read as a flag.
pub(super) fn valid_plugin_id(id: &str) -> bool {
    let part = |p: &str| {
        p.starts_with(|c: char| c.is_ascii_alphanumeric())
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    id.split_once('@')
        .is_some_and(|(name, market)| part(name) && part(market))
}

/// Plugins the (shared) settings enable that aren't installed here for the user, as
/// `name@marketplace`: installing them is how plugins reach every machine, since installs record
/// machine paths. Ids come from settings other machines wrote, so malformed ones are dropped.
pub fn missing_plugins(config_dir: &Path) -> Vec<String> {
    let read = |p: PathBuf| -> Value {
        std::fs::read_to_string(p)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null)
    };
    let settings = read(config_dir.join("settings.json"));
    let installed = read(config_dir.join("plugins/installed_plugins.json"));
    settings["enabledPlugins"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(id, on)| {
            on.as_bool() == Some(true) && valid_plugin_id(id) && !for_user(&installed, id)
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// Whether `installed` (Claude Code's list) has plugin `id` for the user.
fn for_user(installed: &Value, id: &str) -> bool {
    installed["plugins"][id]
        .as_array()
        .is_some_and(|l| l.iter().any(|i| i["scope"] == "user"))
}

/// Whether plugin `id` is installed here for the user.
pub(super) fn plugin_installed(config_dir: &Path, id: &str) -> bool {
    std::fs::read(config_dir.join("plugins/installed_plugins.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .is_some_and(|v| for_user(&v, id))
}

/// A plugin a repo's settings enable that isn't installed for that repo here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoPlugin {
    /// `name@marketplace`.
    pub id: String,
    /// `project` (from `.claude/settings.json`) or `local` (`.claude/settings.local.json`).
    pub scope: &'static str,
    /// The repo, where `claude plugin install --scope <scope>` runs.
    pub repo: PathBuf,
}

/// Plugins each of `repos` enables in its `.claude/settings.json` (project scope) or
/// `.claude/settings.local.json` (local scope) that aren't installed here for that repo (an install
/// for the user counts too). Ids are checked as [`missing_plugins`] checks them.
pub fn missing_repo_plugins(config_dir: &Path, repos: &[PathBuf]) -> Vec<RepoPlugin> {
    let read = |p: PathBuf| -> Value {
        std::fs::read_to_string(p)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null)
    };
    let installed = read(config_dir.join("plugins/installed_plugins.json"));
    let mut out = Vec::new();
    for repo in repos {
        let spellings = [
            repo.to_string_lossy().into_owned(),
            std::fs::canonicalize(repo)
                .unwrap_or_else(|_| repo.clone())
                .to_string_lossy()
                .into_owned(),
        ];
        let has = |id: &str, scope: &str| {
            installed["plugins"][id].as_array().is_some_and(|l| {
                l.iter().any(|i| {
                    i["scope"] == "user"
                        || (i["scope"] == scope
                            && i["projectPath"]
                                .as_str()
                                .is_some_and(|p| spellings.iter().any(|s| s == p)))
                })
            })
        };
        for (file, scope) in [
            ("settings.json", "project"),
            ("settings.local.json", "local"),
        ] {
            let settings = read(repo.join(".claude").join(file));
            for (id, on) in settings["enabledPlugins"].as_object().into_iter().flatten() {
                if on.as_bool() == Some(true) && valid_plugin_id(id) && !has(id, scope) {
                    out.push(RepoPlugin {
                        id: id.clone(),
                        scope,
                        repo: repo.clone(),
                    });
                }
            }
        }
    }
    out
}

/// Claude Code's folder name for a project: its path with `/` and `.` as `-`.
pub fn project_dir_name(path: &Path) -> String {
    path.to_string_lossy().replace(['/', '.'], "-")
}

/// A project as a single folder name in the share.
fn project_key(project: &str) -> String {
    project.replace('/', "__")
}

fn read_opt(p: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(p) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", p.display())),
    }
}

fn mtime(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Write via a temporary file in the same folder, so readers never see half a file.
fn write_atomic(p: &Path, body: &[u8]) -> Result<()> {
    atomic_write(p, body, 0o600).with_context(|| format!("writing {}", p.display()))
}

/// Copy files of `from` that `to` lacks (never overwriting), keeping the layout.
fn copy_missing(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)?.flatten() {
        let (src, dst) = (e.path(), to.join(e.file_name()));
        let ft = e.file_type()?;
        if ft.is_dir() {
            copy_missing(&src, &dst)?;
        } else if ft.is_symlink() {
            if dst.symlink_metadata().is_err() {
                std::os::unix::fs::symlink(std::fs::read_link(&src)?, &dst)?;
            }
        } else if !dst.exists() {
            std::fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

pub(super) fn get_key<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    key.split('.').try_fold(v, |v, k| v.get(k))
}

pub(super) fn remove_key(v: &mut Value, key: &str) {
    let (parent, last) = match key.rsplit_once('.') {
        Some((p, l)) => (p.split('.').try_fold(&mut *v, |v, k| v.get_mut(k)), l),
        None => (Some(v), key),
    };
    if let Some(Value::Object(m)) = parent {
        m.shift_remove(last);
    }
}

pub(super) fn set_key(v: &mut Value, key: &str, x: Value) {
    let mut cur = v;
    let parts: Vec<&str> = key.split('.').collect();
    for k in &parts[..parts.len() - 1] {
        if !cur.get(*k).is_some_and(Value::is_object) {
            if let Value::Object(m) = cur {
                m.insert((*k).to_owned(), Value::Object(Default::default()));
            } else {
                return;
            }
        }
        cur = cur.get_mut(*k).expect("just made");
    }
    if let Value::Object(m) = cur {
        m.insert(parts[parts.len() - 1].to_owned(), x);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fleet_rule_stays_short_and_keeps_its_old_text() {
        // Every session reads it: raise this only on purpose (3400 until a missing key was
        // added through the tunnel, 3800 until every file had to stay in the worktree,
        // 4000 until it said how to show the user a file, 4900 until it told a new session
        // from an agent inside this one, 5200 until automated sessions were tagged,
        // 5400 until sessions shared emulators, 5900 until a message woke a sleeping one,
        // 6200 until sessions said when they needed the user, 6400 until they waited on
        // GitHub's events rather than polling, 7600 until it said how to ask a question, 7900 until a wait
        // took its event subscription away again).
        assert!(
            FLEET_RULE_TEXT.len() < 8100,
            "{} bytes",
            FLEET_RULE_TEXT.len()
        );
        // Changed the text? Add the old text's sha256 (this value) to `FLEET_RULE_PAST`, or
        // installed copies stop updating; then update the hash here.
        assert_eq!(
            crate::fleet::sync::sha256_hex(FLEET_RULE_TEXT.as_bytes()),
            "dcd216ea4b8bf17d529d94fc7288a2f940b34fa2551059fe72626af18123ee37"
        );
    }

    #[test]
    fn the_rules_name_fleet_needs_you() {
        let at = |s: &str| FLEET_RULE_TEXT.find(s).unwrap_or_else(|| panic!("no {s}"));
        let need = at("**When you need the user.**");
        assert!(need < at("`fleet_needs_you`"));
        assert!(at("`fleet_needs_you`") < at("**Sign-ins.**"));
    }

    struct Fx {
        _tmp: tempfile::TempDir,
        share: PathBuf,
        homes: [PathBuf; 2],
    }

    fn fx() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let share = root.join("share");
        std::fs::create_dir_all(&share).unwrap();
        let homes = [root.join("home/laptop"), root.join("home/mini")];
        for h in &homes {
            std::fs::create_dir_all(h.join(".claude")).unwrap();
        }
        Fx {
            _tmp: tmp,
            share,
            homes,
        }
    }

    fn sharer(f: &Fx, i: usize, seed: bool) -> Sharer {
        let home = &f.homes[i];
        Sharer::with_home(
            ShareConfig {
                dir: f.share.clone(),
                seed,
                ..Default::default()
            },
            home.join(".claude"),
            home,
            ["laptop", "mini"][i].into(),
            &home.join(".pooltime"),
        )
        .unwrap()
    }

    fn write(p: &Path, t: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, t).unwrap();
    }

    #[test]
    fn a_credential_an_older_machine_already_shares_stays_in_the_shared_file() {
        let f = fx();
        let s = sharer(&f, 0, true);
        // An older pooltime on another machine shared its literal value.
        let shared = r#"{"env":{"OLD_TOKEN":"older-machine","LOG":"1"}}"#;
        let out = s
            .local_to_shared(
                r#"{"env":{"OLD_TOKEN":"mine","NEW_TOKEN":"mine-too","LOG":"1"}}"#,
                true,
                Some(shared),
            )
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            v["env"]["OLD_TOKEN"], "older-machine",
            "left as the share has it"
        );
        assert!(v["env"].get("NEW_TOKEN").is_none(), "new ones never added");
    }

    #[test]
    fn credentials_written_out_in_env_never_reach_the_shared_folder() {
        let f = fx();
        let s = sharer(&f, 0, true);
        let shared = s
            .local_to_shared(
                r#"{"env":{"MY_SERVICE_TOKEN":"lap-value","REF_KEY":"${REF_KEY}","LOG":"1"}}"#,
                true,
                None,
            )
            .unwrap();
        assert!(!shared.contains("lap-value"));
        assert!(shared.contains("${REF_KEY}") && shared.contains("LOG"));
        let back = s
            .shared_to_local(
                r#"{"env":{"OTHER_TOKEN":"theirs","LOG":"1"}}"#,
                Some(r#"{"env":{"MY_SERVICE_TOKEN":"lap-value"}}"#),
                true,
            )
            .unwrap();
        let v: Value = serde_json::from_str(&back).unwrap();
        assert_eq!(v["env"]["MY_SERVICE_TOKEN"], "lap-value");
        assert!(v["env"].get("OTHER_TOKEN").is_none());
    }

    fn json(p: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    #[test]
    fn settings_are_shared_but_each_machine_keeps_its_own_keys_and_home() {
        let f = fx();
        let [lap, mini] = &f.homes;
        let lh = lap.to_string_lossy();
        write(
            &lap.join(".claude/settings.json"),
            &format!(
                r#"{{"theme":"dark","env":{{"ANTHROPIC_AUTH_TOKEN":"lap-key","X":"1"}},"statusLine":{{"command":"{lh}/.claude/s.sh"}}}}"#
            ),
        );
        write(
            &mini.join(".claude/settings.json"),
            r#"{"theme":"light","env":{"ANTHROPIC_AUTH_TOKEN":"mini-key"}}"#,
        );
        let (mut a, mut b) = (sharer(&f, 0, true), sharer(&f, 1, false));
        let st = a.tick(&[]);
        assert!(st.online && st.problems.is_empty(), "{st:?}");
        let shared = std::fs::read_to_string(f.share.join("config/settings.json")).unwrap();
        assert!(
            !shared.contains("lap-key") && shared.contains(HOME_MARK),
            "{shared}"
        );

        // The joining machine takes the seed's settings but keeps its own key and home.
        b.tick(&[]);
        let m = json(&mini.join(".claude/settings.json"));
        assert_eq!(m["theme"], "dark");
        assert_eq!(m["env"]["ANTHROPIC_AUTH_TOKEN"], "mini-key");
        assert_eq!(m["env"]["X"], "1");
        assert_eq!(
            m["statusLine"]["command"],
            format!("{}/.claude/s.sh", mini.display())
        );

        // A change on the mini (Claude rewriting the file) reaches the laptop, key untouched.
        let mut m2 = m.clone();
        m2["theme"] = "light".into();
        write(&mini.join(".claude/settings.json"), &m2.to_string());
        assert_eq!(b.tick(&[]).synced, 1);
        a.tick(&[]);
        let l = json(&lap.join(".claude/settings.json"));
        assert_eq!(l["theme"], "light");
        assert_eq!(l["env"]["ANTHROPIC_AUTH_TOKEN"], "lap-key");

        // Steady state: nothing moves.
        assert_eq!(a.tick(&[]).synced, 0);
        assert_eq!(b.tick(&[]).synced, 0);
    }

    #[test]
    fn folders_and_project_memory_are_linked_and_nothing_is_lost() {
        let f = fx();
        let [lap, mini] = &f.homes;
        write(&lap.join(".claude/skills/tidy/SKILL.md"), "tidy");
        write(&mini.join(".claude/skills/local/SKILL.md"), "mini only");
        write(&mini.join(".claude/skills/tidy/SKILL.md"), "older tidy");
        let (lap_repo, mini_repo) = (lap.join("git/app"), mini.join("work/app"));
        let mem = |home: &Path, repo: &Path| {
            home.join(".claude/projects")
                .join(project_dir_name(repo))
                .join("memory")
        };
        write(&mem(lap, &lap_repo).join("MEMORY.md"), "laptop memory");
        let repos = |p: &Path| {
            [SharedRepo {
                path: p.to_path_buf(),
                project: "acme/app".into(),
            }]
        };
        let (mut a, mut b) = (sharer(&f, 0, true), sharer(&f, 1, false));
        a.tick(&repos(&lap_repo));
        b.tick(&repos(&mini_repo));
        let read = |p: PathBuf| std::fs::read_to_string(p).unwrap();
        // Both see one skills folder: the seed's tidy, the mini's own skill kept.
        for h in [lap, mini] {
            assert!(h.join(".claude/skills").is_symlink());
            assert_eq!(read(h.join(".claude/skills/tidy/SKILL.md")), "tidy");
            assert_eq!(read(h.join(".claude/skills/local/SKILL.md")), "mini only");
        }
        // Memory follows the project, wherever each machine cloned it.
        assert_eq!(
            read(mem(mini, &mini_repo).join("MEMORY.md")),
            "laptop memory"
        );
        write(&mem(mini, &mini_repo).join("new.md"), "learned on mini");
        assert_eq!(read(mem(lap, &lap_repo).join("new.md")), "learned on mini");
        // What the link replaced is backed up, not deleted.
        let backups = mini.join(".pooltime/share-backup");
        assert!(std::fs::read_dir(backups).unwrap().count() > 0);
    }

    #[test]
    fn a_change_on_both_sides_keeps_the_older_copy_in_the_share() {
        let f = fx();
        let [lap, mini] = &f.homes;
        write(&lap.join(".claude/CLAUDE.md"), "v1");
        let (mut a, mut b) = (sharer(&f, 0, true), sharer(&f, 1, false));
        a.tick(&[]);
        b.tick(&[]);
        write(&mini.join(".claude/CLAUDE.md"), "mini edit");
        std::thread::sleep(std::time::Duration::from_millis(20));
        write(&lap.join(".claude/CLAUDE.md"), "laptop edit");
        b.tick(&[]);
        let st = a.tick(&[]);
        assert_eq!(st.conflicts.len(), 1, "{st:?}");
        let read = |p: PathBuf| std::fs::read_to_string(p).unwrap();
        assert_eq!(read(f.share.join("config/CLAUDE.md")), "laptop edit");
        let kept = std::fs::read_dir(f.share.join("conflicts/config")).unwrap();
        let kept: Vec<String> = kept.flatten().map(|e| read(e.path())).collect();
        assert_eq!(kept, ["mini edit"]);
        b.tick(&[]);
        assert_eq!(read(mini.join(".claude/CLAUDE.md")), "laptop edit");
    }

    #[test]
    fn changes_to_different_parts_on_two_machines_merge() {
        let f = fx();
        let [lap, mini] = &f.homes;
        let set = |h: &Path, v: Value| write(&h.join(".claude/settings.json"), &v.to_string());
        set(
            lap,
            serde_json::json!({"theme": "dark", "model": "opus", "permissions": {"allow": ["A", "B"]}}),
        );
        write(&lap.join(".claude/CLAUDE.md"), "one\ntwo\nthree\n");
        let (mut a, mut b) = (sharer(&f, 0, true), sharer(&f, 1, false));
        a.tick(&[]);
        b.tick(&[]);
        // Each machine changes something else before either syncs again.
        set(
            lap,
            serde_json::json!({"theme": "light", "model": "opus", "permissions": {"allow": ["A", "B", "C"]}}),
        );
        set(
            mini,
            serde_json::json!({"theme": "dark", "model": "sonnet", "permissions": {"allow": ["B", "D"]}}),
        );
        write(&lap.join(".claude/CLAUDE.md"), "ONE\ntwo\nthree\n");
        write(&mini.join(".claude/CLAUDE.md"), "one\ntwo\nTHREE\n");
        b.tick(&[]);
        let st = a.tick(&[]);
        assert!(st.conflicts.is_empty(), "{st:?}");
        b.tick(&[]);
        for h in [lap, mini] {
            let v = json(&h.join(".claude/settings.json"));
            assert_eq!(v["theme"], "light");
            assert_eq!(v["model"], "sonnet");
            // A removed by the mini, C added by the laptop, D by the mini.
            assert_eq!(
                v["permissions"]["allow"],
                serde_json::json!(["B", "D", "C"])
            );
            assert_eq!(
                std::fs::read_to_string(h.join(".claude/CLAUDE.md")).unwrap(),
                "ONE\ntwo\nTHREE\n"
            );
        }
    }

    #[test]
    fn a_write_by_claude_mid_sync_is_never_overwritten() {
        let f = fx();
        let lap = &f.homes[0];
        let local = lap.join(".claude/CLAUDE.md");
        write(&local, "v1");
        let mut a = sharer(&f, 0, true);
        let ctx = FileSync {
            local: &local,
            shared: &f.share.join("config/CLAUDE.md"),
            rel: "config/CLAUDE.md",
            json: false,
            read_local: Some("what was read before"),
        };
        assert_eq!(a.pull(&ctx, "shared").unwrap(), Sync::Retry);
        assert_eq!(std::fs::read_to_string(&local).unwrap(), "v1");
    }

    #[test]
    fn restore_turns_links_back_into_folders_keeping_what_was_written() {
        let f = fx();
        let lap = &f.homes[0];
        write(&lap.join(".claude/skills/tidy/SKILL.md"), "tidy");
        write(&lap.join(".claude/rules/mine.md"), "mine");
        let mut a = sharer(&f, 0, true);
        a.tick(&[]);
        assert!(lap.join(".claude/rules").is_symlink());
        // The rule reached the share; written once.
        assert!(f.share.join("config/rules/portable-paths.md").exists());
        write(
            &lap.join(".claude/skills/new/SKILL.md"),
            "written while shared",
        );
        let back = a.restore(&[]).unwrap();
        assert!(back.contains(&lap.join(".claude/skills")));
        for d in ["skills", "rules"] {
            assert!(!lap.join(".claude").join(d).is_symlink(), "{d}");
        }
        // Folders sharing made where there were none are gone again.
        assert!(!lap.join(".claude/agents").exists());
        let read = |p: &str| std::fs::read_to_string(lap.join(".claude").join(p)).unwrap();
        assert_eq!(read("skills/tidy/SKILL.md"), "tidy");
        assert_eq!(read("skills/new/SKILL.md"), "written while shared");
        assert_eq!(read("rules/mine.md"), "mine");
    }

    #[test]
    fn an_unmounted_share_touches_nothing() {
        let f = fx();
        let lap = &f.homes[0];
        write(&lap.join(".claude/skills/a/SKILL.md"), "a");
        std::fs::remove_dir(&f.share).unwrap();
        let st = sharer(&f, 0, true).tick(&[]);
        assert!(!st.online);
        assert!(!lap.join(".claude/skills").is_symlink());
    }

    #[test]
    fn enabled_plugins_not_installed_for_the_user_are_missing() {
        let f = fx();
        let c = f.homes[1].join(".claude");
        write(
            &c.join("settings.json"),
            r#"{"enabledPlugins":{"a@m":true,"b@m":true,"c@m":false,"d@m":true,"-x@m":true,"e@-m":true,"bare":true,"":true,"f@m@n":true,"g h@m":true}}"#,
        );
        write(
            &c.join("plugins/installed_plugins.json"),
            r#"{"version":2,"plugins":{"a@m":[{"scope":"user"}],"d@m":[{"scope":"project"}]}}"#,
        );
        assert_eq!(missing_plugins(&c), ["b@m", "d@m"]);
        assert!(plugin_installed(&c, "a@m") && !plugin_installed(&c, "b@m"));
    }

    #[test]
    fn plugins_a_repo_enables_are_missing_until_installed_for_that_repo() {
        let f = fx();
        let c = f.homes[1].join(".claude");
        let repo = f.homes[1].join("git/app");
        let other = f.homes[1].join("git/other");
        write(
            &repo.join(".claude/settings.json"),
            r#"{"enabledPlugins":{"p@m":true,"done@m":true,"user@m":true,"off@m":false,"-x@m":true}}"#,
        );
        write(
            &repo.join(".claude/settings.local.json"),
            r#"{"enabledPlugins":{"l@m":true}}"#,
        );
        write(
            &other.join(".claude/settings.json"),
            r#"{"enabledPlugins":{"done@m":true}}"#,
        );
        write(
            &c.join("plugins/installed_plugins.json"),
            &serde_json::json!({"version": 2, "plugins": {
                "done@m": [{"scope": "project", "projectPath": repo.to_string_lossy()}],
                "user@m": [{"scope": "user"}],
                "l@m": [{"scope": "local", "projectPath": other.to_string_lossy()}]
            }})
            .to_string(),
        );
        let got: Vec<(String, &str, PathBuf)> =
            missing_repo_plugins(&c, &[repo.clone(), other.clone()])
                .into_iter()
                .map(|p| (p.id, p.scope, p.repo))
                .collect();
        assert_eq!(
            got,
            [
                ("p@m".to_owned(), "project", repo.clone()),
                ("l@m".to_owned(), "local", repo.clone()),
                ("done@m".to_owned(), "project", other.clone()),
            ]
        );
    }

    /// A `[share]` table persisted by an older version: its `machine_keys` lacks the pool key.
    const STALE_SHARE_TOML: &str = r#"
machine_keys = ["env.ANTHROPIC_BASE_URL", "env.MY_LOCAL"]
"#;

    #[test]
    fn a_stale_machine_keys_list_never_shares_credentials() {
        let f = fx();
        let [lap, mini] = &f.homes;
        let stale: ShareConfig = toml::from_str(STALE_SHARE_TOML).unwrap();
        assert!(!stale
            .machine_keys
            .iter()
            .any(|k| k == "env.ANTHROPIC_AUTH_TOKEN"));
        let make = |i: usize, seed: bool| {
            let home = &f.homes[i];
            Sharer::with_home(
                ShareConfig {
                    dir: f.share.clone(),
                    seed,
                    ..stale.clone()
                },
                home.join(".claude"),
                home,
                ["laptop", "mini"][i].into(),
                &home.join(".pooltime"),
            )
            .unwrap()
        };
        write(
            &lap.join(".claude/settings.json"),
            r#"{"theme":"dark","apiKeyHelper":"/bin/lap-helper","env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:3460","ANTHROPIC_AUTH_TOKEN":"lap-key","ANTHROPIC_API_KEY":"lap-api","ANTHROPIC_CUSTOM_HEADERS":"x-k: lap-h","CLAUDE_CODE_OAUTH_TOKEN":"lap-oauth","MY_LOCAL":"lap-only","X":"1"}}"#,
        );
        write(
            &mini.join(".claude/settings.json"),
            r#"{"env":{"ANTHROPIC_AUTH_TOKEN":"mini-key","MY_LOCAL":"mini-only"}}"#,
        );
        let (mut a, mut b) = (make(0, true), make(1, false));
        let st = a.tick(&[]);
        assert!(st.online && st.problems.is_empty(), "{st:?}");
        let shared = std::fs::read_to_string(f.share.join("config/settings.json")).unwrap();
        for secret in [
            "lap-key",
            "lap-api",
            "lap-h",
            "lap-oauth",
            "lap-helper",
            "lap-only",
            "127.0.0.1",
        ] {
            assert!(!shared.contains(secret), "{secret} leaked: {shared}");
        }
        assert!(shared.contains(r#""X": "1""#), "{shared}");

        b.tick(&[]);
        let m = json(&mini.join(".claude/settings.json"));
        assert_eq!(m["theme"], "dark");
        assert_eq!(m["env"]["ANTHROPIC_AUTH_TOKEN"], "mini-key");
        assert_eq!(m["env"]["MY_LOCAL"], "mini-only");
        assert!(m.get("apiKeyHelper").is_none(), "{m}");
        assert!(m["env"].get("ANTHROPIC_BASE_URL").is_none(), "{m}");

        // The laptop keeps its own credentials after pulling the share back.
        a.tick(&[]);
        let l = json(&lap.join(".claude/settings.json"));
        assert_eq!(l["env"]["ANTHROPIC_AUTH_TOKEN"], "lap-key");
        assert_eq!(l["apiKeyHelper"], "/bin/lap-helper");
    }

    #[test]
    fn configured_machine_keys_only_add_to_the_credential_keys() {
        let empty = ShareConfig {
            machine_keys: Vec::new(),
            ..Default::default()
        };
        assert_eq!(empty.local_keys(), CREDENTIAL_KEYS);
        let extra = ShareConfig {
            machine_keys: vec!["env.ANTHROPIC_AUTH_TOKEN".into(), "env.MINE".into()],
            ..Default::default()
        };
        let keys = extra.local_keys();
        assert_eq!(keys.len(), CREDENTIAL_KEYS.len() + 1);
        assert!(keys.contains(&"env.MINE"));
        for k in CREDENTIAL_KEYS {
            assert!(keys.contains(k), "{k}");
        }
    }

    #[test]
    fn json_keys_are_removed_and_restored_by_path() {
        let mut v: Value = serde_json::json!({"env": {"A": 1, "B": 2}, "k": 3});
        remove_key(&mut v, "env.A");
        remove_key(&mut v, "k");
        remove_key(&mut v, "nope.x");
        assert_eq!(v, serde_json::json!({"env": {"B": 2}}));
        set_key(&mut v, "env.A", 1.into());
        set_key(&mut v, "new.deep.x", 4.into());
        assert_eq!(get_key(&v, "env.A"), Some(&Value::from(1)));
        assert_eq!(get_key(&v, "new.deep.x"), Some(&Value::from(4)));
        assert_eq!(
            project_dir_name(Path::new("/Users/me/.claude-x/a.b")),
            "-Users-me--claude-x-a-b"
        );
    }

    #[test]
    fn the_fleet_rule_is_kept_current_until_the_user_takes_it_over() {
        let dir = tempfile::tempdir().unwrap();
        let rules = dir.path();
        let file = rules.join(FLEET_RULE);
        let now = crate::fleet::sync::sha256_hex(FLEET_RULE_TEXT.as_bytes());
        // First time: written.
        let last = keep_fleet_rule(rules, None).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), FLEET_RULE_TEXT);
        assert_eq!(last.as_deref(), Some(now.as_str()));
        // A copy still holding what was written last (an older version's text): updated.
        std::fs::write(&file, "older pooltime text").unwrap();
        let old = crate::fleet::sync::sha256_hex(b"older pooltime text");
        let last = keep_fleet_rule(rules, Some(&old)).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), FLEET_RULE_TEXT);
        assert_eq!(last.as_deref(), Some(now.as_str()));
        // Edited by hand: left alone, now and later.
        std::fs::write(&file, "edited").unwrap();
        let last = keep_fleet_rule(rules, last.as_deref()).unwrap();
        let last = keep_fleet_rule(rules, last.as_deref()).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "edited");
        // Deleted: never made again.
        std::fs::remove_file(&file).unwrap();
        let last = keep_fleet_rule(rules, last.as_deref()).unwrap();
        keep_fleet_rule(rules, last.as_deref()).unwrap();
        assert!(!file.exists());
        // The user's own file there before pooltime ever offered it: never overwritten.
        std::fs::write(&file, "theirs").unwrap();
        let last = keep_fleet_rule(rules, None).unwrap();
        let last = keep_fleet_rule(rules, last.as_deref()).unwrap();
        keep_fleet_rule(rules, last.as_deref()).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "theirs");
    }

    #[test]
    fn an_unedited_copy_of_an_earlier_fleet_rule_is_updated() {
        let (earlier, text) = ("rule v1\n", "rule v2\n");
        let past = [crate::fleet::sync::sha256_hex(earlier.as_bytes())];
        let past: Vec<&str> = past.iter().map(String::as_str).collect();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FLEET_RULE);
        // A machine that never wrote it (its copy came through sync) still updates it.
        std::fs::write(&file, earlier).unwrap();
        let now = crate::fleet::sync::sha256_hex(text.as_bytes());
        let last = keep_rule(&file, None, text, &past).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        assert_eq!(last.as_deref(), Some(now.as_str()));
        // One edited by hand stays as it is.
        std::fs::write(&file, format!("{earlier}my own line\n")).unwrap();
        keep_rule(&file, None, text, &past).unwrap();
        assert!(std::fs::read_to_string(&file)
            .unwrap()
            .ends_with("my own line\n"));
    }

    #[test]
    fn in_a_shared_folder_a_deleted_fleet_rule_stays_deleted_for_new_machines() {
        let f = fx();
        for h in &f.homes {
            write(&h.join(".claude/rules/mine.md"), "mine");
        }
        let mut a = sharer(&f, 0, true);
        a.tick(&[]);
        let rule = f.share.join("config/rules").join(FLEET_RULE);
        assert_eq!(std::fs::read_to_string(&rule).unwrap(), FLEET_RULE_TEXT);
        let mut b = sharer(&f, 1, false);
        b.tick(&[]);
        assert!(f.homes[1].join(".claude/rules").join(FLEET_RULE).exists());
        std::fs::remove_file(&rule).unwrap();
        a.tick(&[]);
        b.tick(&[]);
        // A machine with no state of its own (rebuilt) joins: still gone.
        let _ = std::fs::remove_dir_all(f.homes[1].join(".pooltime"));
        let mut c = sharer(&f, 1, false);
        c.tick(&[]);
        a.tick(&[]);
        assert!(!rule.exists());
    }

    #[test]
    fn only_whole_home_paths_are_marked() {
        let m = HOME_MARK;
        assert_eq!(
            mark_home("/home/me/x /home/media/y \"/home/me\"", "/home/me"),
            format!("{m}/x /home/media/y \"{m}\"")
        );
        // No usable home: no sharer, rather than a marker between every character.
        assert_eq!(normalize_home(Path::new("")), None);
        assert_eq!(normalize_home(Path::new("/")), None);
        assert_eq!(normalize_home(Path::new("//")), None);
        assert_eq!(
            normalize_home(Path::new("/home/me/")).as_deref(),
            Some("/home/me")
        );
        assert!(Sharer::with_home(
            ShareConfig::default(),
            "/c".into(),
            Path::new("/"),
            "m".into(),
            Path::new("/p")
        )
        .is_none());
    }

    #[test]
    fn a_trailing_slash_home_round_trips_without_doubled_slashes() {
        let f = fx();
        let home = format!("{}/", f.homes[0].display());
        let s = Sharer::with_home(
            ShareConfig::default(),
            f.homes[0].join(".claude"),
            Path::new(&home),
            "laptop".into(),
            &f.homes[0].join(".pooltime"),
        )
        .unwrap();
        let local = format!("{}/x", f.homes[0].display());
        let shared = s.local_to_shared(&local, false, None).unwrap();
        assert_eq!(shared, format!("{HOME_MARK}/x"));
        assert_eq!(s.shared_to_local(&shared, None, false).unwrap(), local);
    }
}
