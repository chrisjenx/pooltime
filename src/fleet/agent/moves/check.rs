//! A move's check, before the session is told anything ([`crate::fleet::proto::capability::MOVE_CHECK`]):
//! the source's survey ([`survey`]: its checkout's refusals, where the repo comes from, the
//! move's estimated size) and the target's check ([`check`]: the repo, where the session would
//! go, free disk, git, Claude Code, the profile and the size limits). Both only read.
//!
//! Finding texts go to the server and the owner: they name no absolute path.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::{conversation, deps, git, home, ignored, pack, ship, source, target, MoveCtx};
use crate::fleet::claude::rewind::{checkout_top, parse_version, TESTED_BELOW, TESTED_FROM};
use crate::fleet::proto::{
    valid_github_project, CheckFinding, CheckKind, MoveEstimate, MoveSurvey,
};

/// The oldest git the move code runs on (`rev-parse --path-format`).
pub const GIT_MIN: (u32, u32, u32) = (2, 31, 0);
/// The git a main checkout ahead of the session's commit needs to take its uncommitted changes
/// (`merge-tree --write-tree --merge-base`).
pub const GIT_MERGE_TREE: (u32, u32, u32) = (2, 40, 0);
/// Free disk kept beyond what a move writes: at least this much, and at least as much again.
pub const DISK_MARGIN: u64 = 1 << 30;

/// [`crate::fleet::proto::Command::MoveSurvey`].
#[derive(Clone, Debug)]
pub struct SurveyCmd {
    pub session_id: String,
    /// The home folders it uses would go too.
    pub deps: bool,
    /// The files would go with rsync.
    pub rsync: bool,
}

/// [`crate::fleet::proto::Command::MoveCheck`].
#[derive(Clone, Debug, Default)]
pub struct CheckCmd {
    pub session_id: String,
    pub from: String,
    pub profile: Option<String>,
    pub repo: Option<String>,
    pub clone: Option<String>,
    pub survey: Option<MoveSurvey>,
    pub rsync: bool,
}

fn blocked(kind: CheckKind, text: impl Into<String>) -> MoveSurvey {
    MoveSurvey {
        findings: vec![CheckFinding::block(kind, text)],
        ..MoveSurvey::default()
    }
}

/// `MoveSurvey`: what the source finds of the session (in `profile`) before it is told
/// anything.
pub async fn survey(ctx: &MoveCtx, profile: &str, cmd: SurveyCmd) -> MoveSurvey {
    let prof = match ctx.profile(Some(profile)) {
        Ok(p) => p.clone(),
        Err(e) => return blocked(CheckKind::Agent, format!("{e:#}")),
    };
    let row = match prof.cli.session_row(&cmd.session_id).await {
        Ok((row, _)) => row,
        Err(_) => {
            return blocked(
                CheckKind::Session,
                format!("the session is not listed on {}", ctx.machine),
            )
        }
    };
    let Some(cwd) = source::folder_of(&row).filter(|f| f.is_dir()) else {
        return blocked(
            CheckKind::Session,
            "the session's folder is not on this machine",
        );
    };
    let (cfg, home, profiles) = (prof.dir.clone(), ctx.home.clone(), ctx.profile_dirs());
    tokio::task::spawn_blocking(move || {
        let places = SurveyPlaces {
            cfg: &cfg,
            home: &home,
            profiles: &profiles,
        };
        survey_checkout(&places, &cmd, &cwd)
    })
    .await
    .unwrap_or_else(|e| blocked(CheckKind::Agent, format!("the check stopped: {e}")))
}

/// Where a survey looks.
pub struct SurveyPlaces<'a> {
    /// The session's profile folder.
    pub cfg: &'a Path,
    pub home: &'a Path,
    /// Every profile folder served here.
    pub profiles: &'a [PathBuf],
}

/// [`survey`] of the session working in `cwd` (a blocking call).
pub fn survey_checkout(p: &SurveyPlaces<'_>, cmd: &SurveyCmd, cwd: &Path) -> MoveSurvey {
    let top = match checkout_top(cwd) {
        Ok(Some(t)) => t,
        Ok(None) => {
            return blocked(
                CheckKind::Checkout,
                "the session's folder is not in a git checkout; moving such a session is not \
                 supported",
            )
        }
        Err(e) => {
            return blocked(
                CheckKind::Checkout,
                format!("pooltime could not read the session's checkout: {e:#}"),
            )
        }
    };
    let mut s = MoveSurvey::default();
    if let Some(why) = git::refuse_reason(&top) {
        s.findings
            .push(CheckFinding::block(CheckKind::Checkout, why));
    }
    (s.branch, s.remote_url, s.github) = git::identity(&top);
    s.worktree = worktree_name(&top);
    let Some(transcript) = conversation::find(p.cfg, &cmd.session_id) else {
        s.findings.push(CheckFinding::block(
            CheckKind::Session,
            "the session's transcript is not on this machine",
        ));
        return s;
    };
    s.estimate = Some(estimate(p, cmd, &top, cwd, &transcript));
    s
}

/// The size of a regular file, else 0.
fn size(p: &Path) -> u64 {
    std::fs::symlink_metadata(p)
        .ok()
        .filter(|m| m.is_file())
        .map_or(0, |m| m.len())
}

/// About how much moving the session in the checkout `top` writes (see [`MoveEstimate`]).
fn estimate(
    p: &SurveyPlaces<'_>,
    cmd: &SurveyCmd,
    top: &Path,
    cwd: &Path,
    transcript: &Path,
) -> MoveEstimate {
    let conv = conversation::files(p.cfg, &cmd.session_id);
    let conv_bytes: u64 = conv.iter().map(|(f, _)| size(f)).sum();
    let canon_top = top.canonicalize().unwrap_or_else(|_| top.to_path_buf());
    let written = conversation::written_paths(transcript, &canon_top);
    let limits = if cmd.rsync {
        ignored::Limits::RSYNC
    } else {
        ignored::Limits::PACK
    };
    let sel = ignored::select_with(top, &written, limits);
    let ignored_bytes: u64 = sel.files.iter().map(|r| size(&top.join(r))).sum();
    let changed = git::changed_bytes(top);
    let deps_bytes = if cmd.deps {
        let caps = if cmd.rsync {
            deps::Caps::RSYNC
        } else {
            deps::Caps::PACK
        };
        source::deps_of(p.cfg, &cmd.session_id, p.home, top, cwd, p.profiles, caps)
            .map(|f| f.entries.iter().map(|(a, _)| size(a)).sum())
            .unwrap_or(0)
    } else {
        0
    };
    MoveEstimate {
        files_bytes: conv_bytes + ignored_bytes + changed,
        pack_bytes: deps::compressed_size(conv.iter().map(|(f, _)| f.as_path()))
            + ignored_bytes
            + changed,
        deps_bytes,
        repo_bytes: git::objects_bytes(top),
    }
}

/// The name of the Claude Code worktree (`<repo>/.claude/worktrees/<name>`) the checkout `top`
/// is, when it is one with a plain name.
pub fn worktree_name(top: &Path) -> Option<String> {
    let parent = top.parent()?;
    if !parent.ends_with(".claude/worktrees") {
        return None;
    }
    let name = top.file_name()?.to_str()?;
    plain_name(name).then(|| name.to_owned())
}

/// A folder name safe to make: not empty, not hidden or an option, plain characters only.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['.', '-'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// `MoveCheck`: what this machine (the target) finds of a session coming from `cmd.from`.
pub async fn check(ctx: &MoveCtx, cmd: CheckCmd) -> Vec<CheckFinding> {
    let mut out = Vec::new();
    match ctx.profile(cmd.profile.as_deref()) {
        Ok(p) => out.extend(claude_finding(
            &ctx.machine,
            p.cli.version().await.as_deref(),
        )),
        Err(_) => out.push(CheckFinding::block(
            CheckKind::Profile,
            format!(
                "{} does not serve the session's profile{}",
                ctx.machine,
                cmd.profile
                    .as_deref()
                    .map(|p| format!(" {p}"))
                    .unwrap_or_default()
            ),
        )),
    }
    let repos = (ctx.repos)();
    let (machine, clone_root, state_dir) = (
        ctx.machine.clone(),
        ctx.clone_root.clone(),
        ctx.state_dir.clone(),
    );
    let here = tokio::task::spawn_blocking(move || {
        let h = Here {
            machine: &machine,
            repos: &repos,
            clone_root: &clone_root,
            state_dir: &state_dir,
            git_version: git_version(),
            free: &|p| crate::fleet::agent::resources::disk_usage(p).map(|(free, _)| free),
        };
        check_here(&h, &cmd)
    })
    .await;
    match here {
        Ok(f) => out.extend(f),
        Err(e) => out.push(CheckFinding::block(
            CheckKind::Agent,
            format!("the check stopped on {}: {e}", ctx.machine),
        )),
    }
    out
}

/// Claude Code's version here against the range moving is tested on.
pub fn claude_finding(machine: &str, version: Option<&str>) -> Option<CheckFinding> {
    let (a, b, c) = TESTED_FROM;
    let (x, y, _) = TESTED_BELOW;
    match version.and_then(parse_version) {
        Some(v) if v >= TESTED_FROM && v < TESTED_BELOW => None,
        Some(_) => Some(CheckFinding::block(
            CheckKind::Claude,
            format!(
                "moving is tested with Claude Code {a}.{b}.{c} up to (not including) {x}.{y}; \
                 {machine} has {}",
                version.unwrap_or_default()
            ),
        )),
        None => Some(CheckFinding::block(
            CheckKind::Claude,
            format!("Claude Code does not answer on {machine} (claude --version), so the session can't be resumed there"),
        )),
    }
}

/// `git --version`'s first line, when git runs.
fn git_version() -> Option<String> {
    let out = crate::fleet::git::command()
        .arg("--version")
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// What the target checks without async calls.
pub struct Here<'a> {
    pub machine: &'a str,
    /// The configured repos (name to folder).
    pub repos: &'a BTreeMap<String, String>,
    /// Where a repo missing here is cloned.
    pub clone_root: &'a Path,
    /// The agent's folder (a session's home records).
    pub state_dir: &'a Path,
    /// `git --version`'s output; `None`: git doesn't run here.
    pub git_version: Option<String>,
    /// Free bytes of the volume holding a folder.
    pub free: &'a dyn Fn(&Path) -> Option<u64>,
}

/// [`check`]'s findings but the profile and Claude Code (a blocking call).
pub fn check_here(h: &Here<'_>, cmd: &CheckCmd) -> Vec<CheckFinding> {
    let mut out = Vec::new();
    out.extend(git_finding(h.machine, h.git_version.as_deref()));
    let survey = cmd.survey.clone().unwrap_or_default();
    let repo = cmd
        .repo
        .as_ref()
        .and_then(|r| h.repos.get(r))
        .map(PathBuf::from)
        .filter(|d| d.is_dir());
    let project = cmd
        .clone
        .as_deref()
        .or(survey.github.as_deref())
        .filter(|p| valid_github_project(p));
    let repo_word = cmd
        .repo
        .as_deref()
        .map(|r| format!(" {r}"))
        .unwrap_or_default();
    // Where the session's files would be written.
    let place = match (&repo, project) {
        (Some(r), _) => {
            out.push(destination(h, cmd, &survey, r));
            r.clone()
        }
        (None, Some(p)) => {
            if writable_place(h.clone_root) {
                out.push(CheckFinding::note(
                    CheckKind::Repo,
                    format!("{} has no copy of the repo; it would clone {p}", h.machine),
                ));
                out.push(CheckFinding::note(
                    CheckKind::Destination,
                    "a new worktree in the new clone",
                ));
            } else {
                out.push(CheckFinding::block(
                    CheckKind::Repo,
                    format!(
                        "{} has no copy of the repo, and the folder it clones {p} into can't be \
                         written",
                        h.machine
                    ),
                ));
            }
            h.clone_root.to_path_buf()
        }
        (None, None) => {
            out.push(CheckFinding::block(
                CheckKind::Repo,
                format!(
                    "{} has no copy of the session's repo{repo_word}, and it can't be cloned",
                    h.machine
                ),
            ));
            return out;
        }
    };
    if let Some(e) = &survey.estimate {
        let clone_bytes = if repo.is_none() { e.repo_bytes } else { 0 };
        let need = e.files_bytes + e.deps_bytes + clone_bytes;
        out.extend(disk_finding(
            h.machine,
            existing(&place).and_then(|p| (h.free)(&p)),
            need,
        ));
        out.extend(size_finding(e, cmd.rsync));
    }
    out
}

/// git here against what the move code needs.
pub fn git_finding(machine: &str, version: Option<&str>) -> Option<CheckFinding> {
    let word = |(a, b, _): (u32, u32, u32)| format!("{a}.{b}");
    let Some(v) = version else {
        return Some(CheckFinding::block(
            CheckKind::Git,
            format!("git does not run on {machine}"),
        ));
    };
    let shown = v.trim().strip_prefix("git version ").unwrap_or(v.trim());
    match parse_version(v) {
        Some(n) if n >= GIT_MERGE_TREE => None,
        Some(n) if n >= GIT_MIN => Some(CheckFinding::note(
            CheckKind::Git,
            format!(
                "{machine} has git {shown}: a main checkout ahead of the session's commit can't \
                 take its uncommitted changes there (that needs git {})",
                word(GIT_MERGE_TREE)
            ),
        )),
        _ => Some(CheckFinding::block(
            CheckKind::Git,
            format!(
                "{machine} has git {shown}; moving needs git {} or newer",
                word(GIT_MIN)
            ),
        )),
    }
}

/// Where the session would go in the repo `repo` here, and whether that folder can be made.
fn destination(h: &Here<'_>, cmd: &CheckCmd, survey: &MoveSurvey, repo: &Path) -> CheckFinding {
    let root = repo.join(".claude").join("worktrees");
    if !writable_place(&root) {
        return CheckFinding::block(
            CheckKind::Destination,
            "the repo's .claude/worktrees folder can't be written here",
        );
    }
    let keep = survey.worktree.as_deref().filter(|n| plain_name(n));
    let name =
        target::pick_name(&root, &cmd.session_id, keep).unwrap_or_else(|_| "a new name".to_owned());
    let worktree = format!("a new worktree .claude/worktrees/{name}");
    let went_home = home::get(h.state_dir, &cmd.session_id, cmd.profile.as_deref())
        .is_some_and(|r| r.home.top.is_dir());
    let text = if went_home {
        format!("back to its old checkout here if that is as it left it, else {worktree}")
    } else if let Some(b) = &survey.branch {
        format!("the main checkout if it is on {b} and clean, else {worktree}")
    } else {
        worktree
    };
    CheckFinding::note(CheckKind::Destination, text)
}

/// Free disk against what the move writes (`need`), with [`DISK_MARGIN`].
pub fn disk_finding(machine: &str, free: Option<u64>, need: u64) -> Option<CheckFinding> {
    let want = need.saturating_mul(2).max(need.saturating_add(DISK_MARGIN));
    match free {
        None => Some(CheckFinding::note(
            CheckKind::Disk,
            format!("could not read the free disk on {machine}"),
        )),
        Some(f) if f < want => Some(CheckFinding::block(
            CheckKind::Disk,
            format!(
                "{machine} has {} free where the session would go; the move writes about {} \
                 and needs {} free to go ahead",
                ship::size_word(f),
                ship::size_word(need),
                ship::size_word(want)
            ),
        )),
        Some(_) => None,
    }
}

/// The estimate against the pack's limit, and rsync's when the files would go with it.
pub fn size_finding(e: &MoveEstimate, rsync: bool) -> Option<CheckFinding> {
    let over_pack = e.pack_bytes > pack::PACK_MAX;
    let over_rsync = e.files_bytes > ship::RSYNC_MAX;
    let pack_limit = ship::size_word(pack::PACK_MAX);
    if rsync && over_rsync && over_pack {
        Some(CheckFinding::block(
            CheckKind::Size,
            format!(
                "the move's files are about {}, over the {} a move copies with rsync and the \
                 {pack_limit} of a pack",
                ship::size_word(e.files_bytes),
                ship::size_word(ship::RSYNC_MAX)
            ),
        ))
    } else if !rsync && over_pack {
        Some(CheckFinding::block(
            CheckKind::Size,
            format!(
                "the move's pack would be about {}, over its {pack_limit} limit (rsync over ssh \
                 isn't possible between these machines)",
                ship::size_word(e.pack_bytes)
            ),
        ))
    } else {
        None
    }
}

/// `p`, else its nearest folder above that exists.
fn existing(p: &Path) -> Option<PathBuf> {
    p.ancestors().find(|a| a.is_dir()).map(Path::to_path_buf)
}

/// Whether the folder `p` can be made (or written, when it is there): the nearest folder of it
/// that exists can be written by this user.
fn writable_place(p: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Some(dir) = existing(p) else {
        return false;
    };
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c` is NUL-terminated.
    unsafe { libc::access(c.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SID: &str = "8e1b4946-9a00-4707-9744-fc42659b67c7";
    const GIB: u64 = 1 << 30;

    fn git(dir: &Path, args: &[&str]) {
        let out = crate::fleet::git::command()
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args([
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q"]);
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-qm", "one"]);
    }

    fn here<'a>(
        repos: &'a BTreeMap<String, String>,
        root: &'a Path,
        free: &'a dyn Fn(&Path) -> Option<u64>,
    ) -> Here<'a> {
        Here {
            machine: "mini-1",
            repos,
            clone_root: root,
            state_dir: root,
            git_version: Some("git version 2.45.1".into()),
            free,
        }
    }

    fn cmd(survey: Option<MoveSurvey>) -> CheckCmd {
        CheckCmd {
            session_id: SID.into(),
            from: "laptop".into(),
            repo: Some("app".into()),
            survey,
            ..CheckCmd::default()
        }
    }

    fn blocking(f: &[CheckFinding]) -> Vec<CheckKind> {
        f.iter().filter(|f| f.blocking).map(|f| f.kind).collect()
    }

    #[test]
    fn a_repo_here_passes_and_says_where_the_session_goes() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        repo(&app);
        let repos = BTreeMap::from([("app".to_owned(), app.display().to_string())]);
        let free = |_: &Path| Some(100 * GIB);
        let h = here(&repos, tmp.path(), &free);
        let survey = MoveSurvey {
            branch: Some("feat".into()),
            worktree: Some("fix".into()),
            estimate: Some(MoveEstimate::default()),
            ..MoveSurvey::default()
        };
        let f = check_here(&h, &cmd(Some(survey.clone())));
        assert!(blocking(&f).is_empty(), "{f:?}");
        let dest = f.iter().find(|f| f.kind == CheckKind::Destination).unwrap();
        assert_eq!(
            dest.text,
            "the main checkout if it is on feat and clean, else a new worktree \
             .claude/worktrees/fix"
        );
        // Its name taken here: the moved name.
        std::fs::create_dir_all(app.join(".claude/worktrees/fix")).unwrap();
        let f = check_here(&h, &cmd(Some(survey)));
        let dest = f.iter().find(|f| f.kind == CheckKind::Destination).unwrap();
        assert!(
            dest.text.ends_with(".claude/worktrees/moved-8e1b4946"),
            "{}",
            dest.text
        );
        // No path of this machine is named.
        let home = tmp.path().display().to_string();
        assert!(f.iter().all(|x| !x.text.contains(&home)), "{f:?}");
        // The check made nothing.
        assert!(!app.join(".claude/worktrees/moved-8e1b4946").exists());
    }

    #[test]
    fn a_missing_repo_is_cloned_or_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let repos = BTreeMap::new();
        let free = |_: &Path| Some(100 * GIB);
        let clones = tmp.path().join("clones");
        let mut h = here(&repos, &clones, &free);
        h.state_dir = tmp.path();
        let f = check_here(&h, &cmd(None));
        assert_eq!(blocking(&f), [CheckKind::Repo]);
        assert_eq!(
            f[0].text,
            "mini-1 has no copy of the session's repo app, and it can't be cloned"
        );
        let survey = MoveSurvey {
            github: Some("acme/app".into()),
            ..MoveSurvey::default()
        };
        let f = check_here(&h, &cmd(Some(survey.clone())));
        assert!(blocking(&f).is_empty(), "{f:?}");
        assert!(f.iter().any(|x| x.text.contains("it would clone acme/app")));
        // Nothing made: the clone folder is not there yet.
        assert!(!clones.exists());
        // Where the clone would go can't be written.
        let ro = tmp.path().join("ro");
        std::fs::create_dir(&ro).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o500)).unwrap();
        let in_ro = ro.join("clones");
        h.clone_root = &in_ro;
        let f = check_here(&h, &cmd(Some(survey)));
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Root may write anywhere: only checked as another user.
        if unsafe { libc::geteuid() } != 0 {
            assert_eq!(blocking(&f), [CheckKind::Repo], "{f:?}");
        }
    }

    #[test]
    fn free_disk_must_cover_the_move_with_a_margin() {
        assert_eq!(disk_finding("mini-1", Some(10 * GIB), GIB), None);
        // Under 1 GiB of margin.
        let f = disk_finding("mini-1", Some(GIB + (GIB / 2)), GIB).unwrap();
        assert!(f.blocking);
        assert_eq!(
            f.text,
            "mini-1 has 1.5 GiB free where the session would go; the move writes about 1 GiB \
             and needs 2 GiB free to go ahead"
        );
        // Twice the move when that is more.
        assert!(
            disk_finding("mini-1", Some(15 * GIB), 8 * GIB)
                .unwrap()
                .blocking
        );
        assert_eq!(disk_finding("mini-1", Some(16 * GIB), 8 * GIB), None);
        // Unknown: said, not blocking.
        assert!(!disk_finding("mini-1", None, GIB).unwrap().blocking);

        // Through the check: the repo's volume and a clone's size.
        let tmp = tempfile::tempdir().unwrap();
        let repos = BTreeMap::new();
        let free = |_: &Path| Some(3 * GIB);
        let h = here(&repos, tmp.path(), &free);
        let survey = MoveSurvey {
            github: Some("acme/app".into()),
            estimate: Some(MoveEstimate {
                files_bytes: GIB,
                repo_bytes: GIB,
                ..MoveEstimate::default()
            }),
            ..MoveSurvey::default()
        };
        let f = check_here(&h, &cmd(Some(survey)));
        assert_eq!(blocking(&f), [CheckKind::Disk], "{f:?}");
    }

    #[test]
    fn git_must_be_new_enough() {
        assert_eq!(git_finding("mini-1", Some("git version 2.45.1")), None);
        let f = git_finding("mini-1", Some("git version 2.39.5 (Apple Git-154)")).unwrap();
        assert!(!f.blocking);
        assert!(
            f.text.starts_with("mini-1 has git 2.39.5 (Apple Git-154)"),
            "{}",
            f.text
        );
        let f = git_finding("mini-1", Some("git version 2.25.1")).unwrap();
        assert!(f.blocking);
        assert_eq!(
            f.text,
            "mini-1 has git 2.25.1; moving needs git 2.31 or newer"
        );
        assert!(git_finding("mini-1", None).unwrap().blocking);
        // Through the check.
        let tmp = tempfile::tempdir().unwrap();
        let repos = BTreeMap::new();
        let free = |_: &Path| None;
        let mut h = here(&repos, tmp.path(), &free);
        h.git_version = None;
        assert!(check_here(&h, &cmd(None))
            .iter()
            .any(|f| f.kind == CheckKind::Git && f.blocking));
    }

    #[test]
    fn claude_code_must_be_in_the_tested_range() {
        let (a, b, c) = TESTED_FROM;
        assert_eq!(
            claude_finding("mini-1", Some(&format!("{a}.{b}.{c} (Claude Code)"))),
            None
        );
        let f = claude_finding("mini-1", Some("1.0.0")).unwrap();
        assert!(f.blocking);
        assert!(f.text.ends_with("mini-1 has 1.0.0"), "{}", f.text);
        assert!(claude_finding("mini-1", None).unwrap().blocking);
    }

    #[test]
    fn size_limits_are_enforced_from_the_estimate() {
        let small = MoveEstimate {
            files_bytes: 10 << 20,
            pack_bytes: 5 << 20,
            ..MoveEstimate::default()
        };
        assert_eq!(size_finding(&small, false), None);
        let big = MoveEstimate {
            files_bytes: 300 << 20,
            pack_bytes: 250 << 20,
            ..MoveEstimate::default()
        };
        let f = size_finding(&big, false).unwrap();
        assert!(f.blocking);
        assert!(f.text.contains("over its 200.0 MiB limit"), "{}", f.text);
        // With rsync it goes, up to rsync's limit.
        assert_eq!(size_finding(&big, true), None);
        let huge = MoveEstimate {
            files_bytes: 11 << 30,
            pack_bytes: 11 << 30,
            ..MoveEstimate::default()
        };
        assert!(size_finding(&huge, true).unwrap().blocking);
    }

    #[test]
    fn the_survey_refuses_a_checkout_mid_rebase_and_reads_where_it_comes_from() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        repo(&app);
        git(
            &app,
            &["remote", "add", "origin", "https://github.com/acme/app.git"],
        );
        git(
            &app,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat",
                ".claude/worktrees/fix",
            ],
        );
        let wt = app.join(".claude/worktrees/fix");
        std::fs::write(wt.join("new.txt"), "12345").unwrap();
        let cfg = tmp.path().join("profile");
        let places = SurveyPlaces {
            cfg: &cfg,
            home: tmp.path(),
            profiles: &[],
        };
        let c = SurveyCmd {
            session_id: SID.into(),
            deps: false,
            rsync: false,
        };
        let s = survey_checkout(&places, &c, &wt);
        assert_eq!(s.branch.as_deref(), Some("feat"));
        assert_eq!(s.github.as_deref(), Some("acme/app"));
        assert_eq!(s.worktree.as_deref(), Some("fix"));
        // No transcript here: said, blocking.
        assert_eq!(blocking(&s.findings), [CheckKind::Session]);
        assert_eq!(s.estimate, None);

        // A transcript: estimated (the new file counted), nothing blocking.
        let proj = cfg.join("projects").join("p");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join(format!("{SID}.jsonl")), "{}\n").unwrap();
        let s = survey_checkout(&places, &c, &wt);
        assert!(blocking(&s.findings).is_empty(), "{:?}", s.findings);
        let e = s.estimate.unwrap();
        assert!(e.files_bytes >= 5, "{e:?}");
        assert!(e.repo_bytes > 0, "{e:?}");

        // Mid rebase: refused, as the start would.
        let gitdir =
            crate::fleet::git::git_out(&wt, &["rev-parse", "--path-format=absolute", "--git-dir"])
                .unwrap();
        std::fs::create_dir_all(Path::new(gitdir.trim()).join("rebase-merge")).unwrap();
        let s = survey_checkout(&places, &c, &wt);
        let refusal = s.findings.iter().find(|f| f.blocking).unwrap();
        assert_eq!(refusal.kind, CheckKind::Checkout);
        assert!(
            refusal.text.contains("middle of a rebase"),
            "{}",
            refusal.text
        );

        // Not a checkout at all.
        let plain = tmp.path().join("plain");
        std::fs::create_dir(&plain).unwrap();
        let s = survey_checkout(&places, &c, &plain);
        assert_eq!(blocking(&s.findings), [CheckKind::Checkout]);
    }
}
