//! The shared liveness check every cleaner asks before it deletes anything: is a path in use?
//! Fail closed: any signal that says "in use", and any probe that failed or can't be shown to
//! work, keeps the path. Signals: a process of this user works in it or names it on its command
//! line; a listed session works in it (the session the removal is for counts only while it is
//! active, see [`Owner`]); a transcript under a served profile's `projects/` was written in the
//! activity window with the path as its project folder or as a `"cwd"` field.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::fleet::proto::{SessionInfo, SessionState, SessionStatus};

/// How recently a transcript must have been written to keep the paths it names.
pub const ACTIVITY_WINDOW: Duration = Duration::from_secs(180 * 60);

/// How much of the end of each recent transcript is read for `"cwd"` fields at first; when
/// that holds no whole line, up to [`MAX_TAIL_BYTES`] is read.
const TAIL_BYTES: u64 = 256 * 1024;
const MAX_TAIL_BYTES: u64 = 16 * 1024 * 1024;

/// Claude Code cuts a project folder name longer than this and appends a hash of the whole
/// path, so a long path only matches by this many leading characters.
pub const MAX_PROJECT_DIR: usize = 200;

/// One recently written transcript: the session it belongs to (its file stem), its project
/// folder name under `projects/`, the working directories its newest lines name, and when it
/// was last written.
#[derive(Clone, Debug, PartialEq)]
pub struct TranscriptHit {
    pub session_id: String,
    pub project_dir: String,
    /// `None` when they couldn't be read: the transcript then counts as naming every path.
    pub cwds: Option<Vec<PathBuf>>,
    pub written: SystemTime,
}

/// Claude Code's name for a project folder under `projects/`: every `/` and `.` (and any other
/// character that isn't alphanumeric or `-`) becomes `-`.
pub fn project_dir_name(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// The transcripts under each of `profile_dirs`' `projects/` written within `window` of `now`.
/// `None` when a profile's `projects/` exists but can't be read (unknown, so everything is in
/// use); a profile with no `projects/` yet has none.
pub fn scan_transcripts(
    profile_dirs: &[PathBuf],
    now: SystemTime,
    window: Duration,
) -> Option<Vec<TranscriptHit>> {
    let mut out = Vec::new();
    for dir in profile_dirs {
        for t in transcripts(dir)? {
            if now.duration_since(t.written).unwrap_or(Duration::ZERO) > window {
                continue;
            }
            out.push(TranscriptHit {
                cwds: tail_cwds(&t.path),
                session_id: t.session_id,
                project_dir: t.project_dir,
                written: t.written,
            });
        }
    }
    Some(out)
}

/// A conversation file of a profile: a session's own, or one of its subagents'.
pub(super) struct Transcript {
    pub path: PathBuf,
    /// The session it belongs to.
    pub session_id: String,
    pub subagent: bool,
    /// Its folder under `projects/`.
    pub project_dir: String,
    pub written: SystemTime,
}

/// What is in `dir`; nothing when it doesn't exist, `None` when it can't be read.
pub(super) fn entries(dir: &Path) -> Option<Vec<PathBuf>> {
    match std::fs::read_dir(dir) {
        Ok(rd) => rd.map(|e| Some(e.ok()?.path())).collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Vec::new()),
        Err(_) => None,
    }
}

/// Every conversation under a profile's `projects/`: `<project>/<session>.jsonl`, and its
/// subagents' anywhere below `<project>/<session>/subagents/`. `None` when they can't all be read.
pub(super) fn transcripts(profile: &Path) -> Option<Vec<Transcript>> {
    let mut out = Vec::new();
    for project in entries(&profile.join("projects"))? {
        if !project.is_dir() {
            continue;
        }
        let project_dir = project.file_name()?.to_string_lossy().into_owned();
        let mut add = |path: PathBuf, session_id: &str, subagent: bool| {
            let written = match std::fs::metadata(&path) {
                Ok(m) => m.modified().ok()?,
                // Deleted just now.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(()),
                Err(_) => return None,
            };
            out.push(Transcript {
                path,
                session_id: session_id.to_owned(),
                subagent,
                project_dir: project_dir.clone(),
                written,
            });
            Some(())
        };
        for e in entries(&project)? {
            let is_log = |p: &Path| p.extension().is_some_and(|x| x == "jsonl");
            if is_log(&e) {
                let id = e.file_stem()?.to_string_lossy().into_owned();
                add(e, &id, false)?;
                continue;
            }
            let id = e.file_name()?.to_string_lossy().into_owned();
            let subagents = e.join("subagents");
            let mut dirs = match subagents.is_dir() {
                true => vec![subagents],
                false => continue,
            };
            while let Some(d) = dirs.pop() {
                for p in entries(&d)? {
                    if is_log(&p) {
                        add(p, &id, true)?;
                    } else if p.is_dir() && !p.is_symlink() {
                        dirs.push(p);
                    }
                }
            }
        }
    }
    Some(out)
}

/// The distinct `"cwd"` fields of the JSON lines at the end of the transcript at `path` (a
/// text mention of a path is not one: only the field counts). `None` when it can't be read,
/// or when even the last [`MAX_TAIL_BYTES`] hold no whole line (one huge line was cut).
fn tail_cwds(path: &Path) -> Option<Vec<PathBuf>> {
    let mut want = TAIL_BYTES;
    loop {
        match tail_cwds_within(path, want)? {
            Some(cwds) => return Some(cwds),
            None if want < MAX_TAIL_BYTES => want = (want * 4).min(MAX_TAIL_BYTES),
            None => return None,
        }
    }
}

/// The `"cwd"` fields within the last `want` bytes; `Some(None)` when those were cut from a
/// longer file and hold no whole JSON line; `None` when the file can't be read.
fn tail_cwds_within(path: &Path, want: u64) -> Option<Option<Vec<PathBuf>>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(want);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.take(want).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let mut out: Vec<PathBuf> = Vec::new();
    let mut whole = 0usize;
    for (i, line) in text.lines().enumerate() {
        // The first line of a cut tail is partial: it never counts.
        if i == 0 && start > 0 {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        whole += 1;
        if let Some(c) = v.get("cwd").and_then(|c| c.as_str()) {
            let p = PathBuf::from(c);
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    if start > 0 && whole == 0 {
        return Some(None);
    }
    Some(Some(out))
}

/// Whether the project folder name `dir` (under `projects/`) may be the one Claude Code made
/// for `name` (see [`project_dir_name`]) or a folder inside it. A name longer than
/// [`MAX_PROJECT_DIR`] was cut and hashed, so its leading characters are all there is to match.
pub(super) fn project_dir_matches(dir: &str, name: &str) -> bool {
    if dir == name || dir.starts_with(&format!("{name}-")) {
        return true;
    }
    name.len() >= MAX_PROJECT_DIR
        && name.is_char_boundary(MAX_PROJECT_DIR)
        && dir.starts_with(&name[..MAX_PROJECT_DIR])
}

/// What runs on the machine, as one pass sampled it. Each part is `None` when it could not be
/// learned, which keeps everything.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// Working directories of this user's processes.
    pub processes: Option<Vec<PathBuf>>,
    /// Their command lines.
    pub commands: Option<Vec<String>>,
    /// The sessions every served profile lists.
    pub sessions: Option<Vec<SessionInfo>>,
    /// Transcripts written in the activity window.
    pub transcripts: Option<Vec<TranscriptHit>>,
}

/// The session a removal is for: it counts as using the path only while it is active, or while
/// its own transcript was written within `quiet` (it may be about to go on). Every other session
/// and process counts as usual.
#[derive(Clone, Debug)]
pub struct Owner {
    pub session_id: String,
    pub quiet: Duration,
}

/// Whether the session is doing something or waits for someone.
pub fn active(s: &SessionInfo) -> bool {
    matches!(s.state, SessionState::Working | SessionState::Blocked)
        || matches!(s.status, Some(SessionStatus::Busy | SessionStatus::Waiting))
        || s.needs.is_some()
}

/// Done or stopped, with nothing left that it or its user may come back for: no pin, schedule,
/// question, board or open pull request, and nothing running. Claude Code says `done` after every
/// turn, so on its own this doesn't mean that its work is: whoever asks also looks whether that
/// landed, how long the session has been quiet, and for what only the fleet server knows or a move
/// does ([`super::claims::Claims::over`]). What can't be told counts as something left.
pub fn over(s: &SessionInfo) -> bool {
    let landed = |state: &str| matches!(state, "merged" | "closed");
    s.finished()
        && !active(s)
        && !s.pinned
        && s.scheduled == Some(false)
        && s.board.is_none()
        && s.dialog.is_none()
        && !s.dialogs
        && s.prs.iter().all(|p| landed(&p.state))
        && s.pr.iter().all(|p| landed(&p.state))
}

/// `inner` is `outer` or inside it, as given or resolved (a symlinked home must still match).
pub fn inside(inner: &Path, outer: &Path) -> bool {
    if inner.starts_with(outer) {
        return true;
    }
    match (inner.canonicalize(), outer.canonicalize()) {
        (Ok(i), Ok(o)) => i.starts_with(o),
        (Err(_), Ok(o)) => inner.starts_with(o),
        _ => false,
    }
}

/// `cmd` names `path` (or something inside it) as a whole path, not a prefix of another name.
pub fn mentions(cmd: &str, path: &Path) -> bool {
    let p = path.to_string_lossy();
    let p = p.trim_end_matches('/');
    !p.is_empty()
        && cmd.match_indices(p).any(|(i, _)| {
            // Any character that can't go on a name ends the path (`cd /w/a;`, `source=/w/a,`).
            cmd[i + p.len()..]
                .chars()
                .next()
                .is_none_or(|c| !(c.is_alphanumeric() || "-_.+@~".contains(c)))
        })
}

impl Snapshot {
    /// Without the sessions `over`, for a worktree whose work landed. Their transcripts still say
    /// when they last did something there.
    pub fn without(&self, over: &std::collections::BTreeSet<String>) -> Snapshot {
        let mut out = self.clone();
        if let Some(sessions) = &mut out.sessions {
            sessions.retain(|s| !(self::over(s) && over.contains(&s.session_id)));
        }
        out
    }

    /// Without what the sessions `gone` wrote, for a worktree that no session has: they are on no list
    /// any more ([`super::claims::Claims::gone`]). One that wrote since then, or is listed now, counts.
    pub fn without_gone(&self, gone: &std::collections::BTreeMap<String, SystemTime>) -> Snapshot {
        let mut out = self.clone();
        let listed = |id: &String| {
            let mut all = self.sessions.iter().flatten();
            all.any(|s| s.session_id == *id || s.other_ids.contains(id))
        };
        if let Some(transcripts) = &mut out.transcripts {
            transcripts.retain(|t| {
                gone.get(&t.session_id).is_none_or(|last| t.written > *last)
                    || listed(&t.session_id)
            });
        }
        out
    }

    /// Why `path` is in use (or must be taken as in use); `None` when nothing uses it.
    pub fn why_live(&self, path: &Path, owner: Option<&Owner>, now: SystemTime) -> Option<String> {
        let canon = path.canonicalize().ok();
        let paths: Vec<&Path> = std::iter::once(path).chain(canon.as_deref()).collect();
        let Some(procs) = &self.processes else {
            return Some("running processes unknown".into());
        };
        if procs.iter().any(|c| paths.iter().any(|p| c.starts_with(p))) {
            return Some("a process works in it".into());
        }
        let Some(cmds) = &self.commands else {
            return Some("process command lines unknown".into());
        };
        if cmds.iter().any(|c| paths.iter().any(|p| mentions(c, p))) {
            return Some("a process names it".into());
        }
        let Some(sessions) = &self.sessions else {
            return Some("sessions unknown".into());
        };
        for s in sessions.iter().filter(|s| !s.cwd.is_empty()) {
            if !inside(Path::new(&s.cwd), path) {
                continue;
            }
            let own = owner.is_some_and(|o| o.session_id == s.session_id);
            if !own {
                return Some(format!("session {:?} works in it", s.name));
            }
            if active(s) {
                return Some(format!("its session {:?} is active", s.name));
            }
            if s.pinned {
                return Some(format!("its session {:?} is pinned", s.name));
            }
        }
        let Some(transcripts) = &self.transcripts else {
            return Some("transcripts unknown".into());
        };
        let names: Vec<String> = paths.iter().map(|p| project_dir_name(p)).collect();
        for t in transcripts {
            let named = names.iter().any(|n| project_dir_matches(&t.project_dir, n))
                || t.cwds
                    .as_ref()
                    .is_none_or(|cwds| cwds.iter().any(|c| paths.iter().any(|p| c.starts_with(p))));
            if !named {
                continue;
            }
            let ago = now.duration_since(t.written).unwrap_or(Duration::ZERO);
            match owner.filter(|o| o.session_id == t.session_id) {
                Some(o) if ago >= o.quiet => continue,
                _ => {}
            }
            return Some(format!(
                "a session wrote to its transcript here {} ago",
                crate::util::human_duration(ago)
            ));
        }
        None
    }
}

/// Whether the process `pid` exists (a process of another user counts).
pub fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return true;
    };
    if pid <= 0 {
        return true;
    }
    // SAFETY: signal 0 only checks that the process exists and may be signalled.
    let r = unsafe { libc::kill(pid, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// The process ids a `git worktree lock` reason names (`… (pid 1234)`, `pid=1234`, `pid:1234`).
pub fn lock_pids(reason: &str) -> Vec<u32> {
    let mut out = Vec::new();
    let lower = reason.to_ascii_lowercase();
    for (i, _) in lower.match_indices("pid") {
        let rest = lower[i + 3..].trim_start_matches([' ', '=', ':', '#']);
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(n) = digits.parse() {
            out.push(n);
        }
    }
    out
}

/// A lock is stale when its reason names process ids and none of them runs any more. A lock
/// with no reason, or a reason that names no pid, is never stale (someone locked it by hand).
pub fn lock_stale(reason: Option<&str>, alive: &dyn Fn(u32) -> bool) -> bool {
    let pids = reason.map(lock_pids).unwrap_or_default();
    !pids.is_empty() && pids.iter().all(|p| !alive(*p))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Duration = Duration::from_secs(60);

    fn quiet() -> Snapshot {
        Snapshot {
            processes: Some(vec![]),
            commands: Some(vec![]),
            sessions: Some(vec![]),
            transcripts: Some(vec![]),
        }
    }

    fn session(id: &str, cwd: &str, state: SessionState) -> SessionInfo {
        SessionInfo {
            session_id: id.into(),
            name: id.into(),
            cwd: cwd.into(),
            state,
            ..SessionInfo::default()
        }
    }

    /// Gone when the claims were read; what happened since counts.
    #[test]
    fn a_gone_session_that_wrote_again_or_is_listed_again_counts() {
        let now = SystemTime::now();
        let seen = |written, sessions| Snapshot {
            sessions: Some(sessions),
            transcripts: Some(vec![TranscriptHit {
                session_id: "s1".into(),
                project_dir: "-w".into(),
                cwds: Some(vec!["/w/a".into()]),
                written,
            }]),
            ..quiet()
        };
        let gone = [("s1".to_owned(), now - MIN)].into();
        let live = |s: Snapshot| s.without_gone(&gone).why_live(Path::new("/w/a"), None, now);
        assert_eq!(live(seen(now - MIN, vec![])), None);
        assert!(live(seen(now, vec![])).is_some(), "it wrote again");
        let back = session("s1", "/elsewhere", SessionState::Working);
        assert!(live(seen(now - MIN, vec![back])).is_some(), "listed again");
        let mut under_a_new_id = session("s2", "/elsewhere", SessionState::Working);
        under_a_new_id.other_ids = vec!["s1".into()];
        assert!(live(seen(now - MIN, vec![under_a_new_id])).is_some());
    }

    #[test]
    fn nothing_running_means_not_live() {
        assert_eq!(
            quiet().why_live(Path::new("/w/a"), None, SystemTime::now()),
            None
        );
    }

    #[test]
    fn each_unknown_probe_alone_keeps_the_path() {
        let now = SystemTime::now();
        let p = Path::new("/w/a");
        for s in [
            Snapshot {
                processes: None,
                ..quiet()
            },
            Snapshot {
                commands: None,
                ..quiet()
            },
            Snapshot {
                sessions: None,
                ..quiet()
            },
            Snapshot {
                transcripts: None,
                ..quiet()
            },
        ] {
            let why = s.why_live(p, None, now).expect("unknown is live");
            assert!(why.contains("unknown"), "{why}");
        }
    }

    #[test]
    fn each_signal_alone_keeps_the_path() {
        let now = SystemTime::now();
        let p = Path::new("/w/a");
        let cases = [
            Snapshot {
                processes: Some(vec!["/w/a/src".into()]),
                ..quiet()
            },
            Snapshot {
                commands: Some(vec!["cargo test --manifest-path /w/a/Cargo.toml".into()]),
                ..quiet()
            },
            Snapshot {
                sessions: Some(vec![session("s1", "/w/a", SessionState::Done)]),
                ..quiet()
            },
            Snapshot {
                transcripts: Some(vec![TranscriptHit {
                    session_id: "s2".into(),
                    project_dir: "-w".into(),
                    cwds: Some(vec!["/w/a/sub".into()]),
                    written: now - 5 * MIN,
                }]),
                ..quiet()
            },
            Snapshot {
                transcripts: Some(vec![TranscriptHit {
                    session_id: "s3".into(),
                    project_dir: "-w-a".into(),
                    cwds: Some(vec![]),
                    written: now - 5 * MIN,
                }]),
                ..quiet()
            },
        ];
        for (i, s) in cases.iter().enumerate() {
            assert!(s.why_live(p, None, now).is_some(), "case {i}");
        }
        // Another path's process or name doesn't count.
        let other = Snapshot {
            processes: Some(vec!["/w/ab".into()]),
            commands: Some(vec!["vim /w/ab/x".into()]),
            ..quiet()
        };
        assert_eq!(other.why_live(p, None, now), None);
    }

    #[test]
    fn the_owner_counts_only_while_active_pinned_or_just_written() {
        let now = SystemTime::now();
        let p = Path::new("/w/a");
        let owner = Owner {
            session_id: "s1".into(),
            quiet: 30 * MIN,
        };
        let mut s = quiet();
        s.sessions = Some(vec![session("s1", "/w/a", SessionState::Done)]);
        assert_eq!(s.why_live(p, Some(&owner), now), None, "done and quiet");
        s.sessions = Some(vec![session("s1", "/w/a", SessionState::Working)]);
        assert!(s.why_live(p, Some(&owner), now).is_some(), "working again");
        let mut pinned = session("s1", "/w/a", SessionState::Done);
        pinned.pinned = true;
        s.sessions = Some(vec![pinned]);
        assert!(s.why_live(p, Some(&owner), now).is_some(), "pinned");
        // Its own transcript: only within the quiet time; another session's: the whole window.
        s.sessions = Some(vec![session("s1", "/w/a", SessionState::Done)]);
        let hit = |id: &str, ago| TranscriptHit {
            session_id: id.into(),
            project_dir: "-w-a".into(),
            cwds: Some(vec![]),
            written: now - ago,
        };
        s.transcripts = Some(vec![hit("s1", 40 * MIN)]);
        assert_eq!(s.why_live(p, Some(&owner), now), None);
        s.transcripts = Some(vec![hit("s1", 10 * MIN)]);
        assert!(s.why_live(p, Some(&owner), now).is_some());
        s.transcripts = Some(vec![hit("s9", 100 * MIN)]);
        assert!(s.why_live(p, Some(&owner), now).is_some());
        // Another session in the same folder always counts.
        s.transcripts = Some(vec![]);
        s.sessions = Some(vec![
            session("s1", "/w/a", SessionState::Done),
            session("s2", "/w/a/x", SessionState::Done),
        ]);
        assert!(s.why_live(p, Some(&owner), now).is_some());
    }

    #[test]
    fn transcripts_are_scanned_by_field_not_by_text() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = tmp.path().join("profile");
        let proj = profile.join("projects").join("-r-app");
        std::fs::create_dir_all(&proj).unwrap();
        // A session that started in the main checkout and moved into a worktree.
        std::fs::write(
            proj.join("s1.jsonl"),
            "{\"type\":\"user\",\"cwd\":\"/r/app\"}\n{\"type\":\"user\",\"cwd\":\"/r/app/.wt/x\"}\n",
        )
        .unwrap();
        // One that only talks about a path.
        std::fs::write(
            proj.join("s2.jsonl"),
            "{\"type\":\"user\",\"cwd\":\"/r/app\",\"message\":\"look at /r/app/.wt/y please\"}\n",
        )
        .unwrap();
        let now = SystemTime::now();
        let hits = scan_transcripts(std::slice::from_ref(&profile), now, ACTIVITY_WINDOW).unwrap();
        assert_eq!(hits.len(), 2);
        let s = Snapshot {
            transcripts: Some(hits),
            ..quiet()
        };
        assert!(s.why_live(Path::new("/r/app/.wt/x"), None, now).is_some());
        assert_eq!(s.why_live(Path::new("/r/app/.wt/y"), None, now), None);
        // Older than the window: not a hit.
        let later = now + ACTIVITY_WINDOW + MIN;
        assert!(scan_transcripts(&[profile], later, ACTIVITY_WINDOW)
            .unwrap()
            .is_empty());
        // No profile folder yet: nothing, not unknown.
        assert_eq!(
            scan_transcripts(&[tmp.path().join("none")], now, ACTIVITY_WINDOW),
            Some(vec![])
        );
    }

    #[test]
    fn a_transcript_whose_tail_cannot_be_read_names_every_path() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = tmp.path().join("profile");
        let proj = profile.join("projects").join("-elsewhere");
        std::fs::create_dir_all(&proj).unwrap();
        let now = SystemTime::now();
        let hit = |name: &str| {
            scan_transcripts(std::slice::from_ref(&profile), now, ACTIVITY_WINDOW)
                .unwrap()
                .into_iter()
                .find(|h| h.session_id == name)
                .unwrap()
        };
        // A whole line well before the last 256 KiB, then one long line: read further back.
        let long = format!(
            "{{\"cwd\":\"/w/a\"}}\n{{\"type\":\"user\",\"cwd\":\"/w/b\",\"t\":\"{}\"}}\n",
            "x".repeat(600 * 1024)
        );
        std::fs::write(proj.join("long.jsonl"), &long).unwrap();
        assert_eq!(
            hit("long").cwds,
            Some(vec![PathBuf::from("/w/a"), PathBuf::from("/w/b")])
        );
        // One line longer than everything read: unknown.
        let huge = format!(
            "{{\"cwd\":\"/w/a\",\"t\":\"{}\"}}\n",
            "x".repeat((MAX_TAIL_BYTES + 1024) as usize)
        );
        std::fs::write(proj.join("huge.jsonl"), &huge).unwrap();
        assert_eq!(hit("huge").cwds, None);
        let s = Snapshot {
            transcripts: Some(vec![hit("huge")]),
            ..quiet()
        };
        assert!(s.why_live(Path::new("/w/anything"), None, now).is_some());
        std::fs::remove_file(proj.join("huge.jsonl")).unwrap();
        // A transcript that can't be opened: unknown too.
        use std::os::unix::fs::PermissionsExt;
        let locked = proj.join("locked.jsonl");
        std::fs::write(&locked, "{\"cwd\":\"/w/a\"}\n").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable = std::fs::File::open(&locked).is_ok(); // root reads anything
        if !readable {
            assert_eq!(hit("locked").cwds, None);
        }
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[test]
    fn a_long_path_matches_claude_codes_cut_and_hashed_folder_name() {
        let now = SystemTime::now();
        let long = format!("/w/{}", "deep-folder/".repeat(30));
        let long = Path::new(long.trim_end_matches('/'));
        let name = project_dir_name(long);
        assert!(name.len() > MAX_PROJECT_DIR);
        let cut = format!("{}-1a2b3c", &name[..MAX_PROJECT_DIR]);
        let s = Snapshot {
            transcripts: Some(vec![TranscriptHit {
                session_id: "s1".into(),
                project_dir: cut.clone(),
                cwds: Some(vec![]),
                written: now - MIN,
            }]),
            ..quiet()
        };
        assert!(s.why_live(long, None, now).is_some());
        // A short path still needs the whole name.
        assert!(!project_dir_matches(&cut, "-w-other"));
        assert!(project_dir_matches("-w-a-sub", "-w-a"));
        assert!(!project_dir_matches("-w-ab", "-w-a"));
    }

    #[test]
    fn project_dir_names_match_claude_codes() {
        assert_eq!(
            project_dir_name(Path::new("/Users/me/git/app/.claude/worktrees/x")),
            "-Users-me-git-app--claude-worktrees-x"
        );
    }

    #[test]
    fn locks_are_stale_only_when_every_named_pid_is_gone() {
        assert_eq!(lock_pids("claude agent agent-a1 (pid 4242)"), vec![4242]);
        assert_eq!(lock_pids("pid=7 and PID: 9"), vec![7, 9]);
        let dead = |_| false;
        let alive = |_| true;
        assert!(lock_stale(Some("agent (pid 4242)"), &dead));
        assert!(!lock_stale(Some("agent (pid 4242)"), &alive));
        assert!(!lock_stale(Some("on a usb disk"), &dead), "no pid: never");
        assert!(!lock_stale(None, &dead));
        assert!(pid_alive(std::process::id()));
    }

    #[test]
    fn a_session_is_over_only_with_nothing_left_to_come_back_for() {
        use crate::fleet::proto::PrInfo;
        let pr = |state: &str| PrInfo {
            state: state.into(),
            ..PrInfo::default()
        };
        let done = SessionInfo {
            scheduled: Some(false),
            prs: vec![pr("merged"), pr("closed")],
            ..session("s1", "/w/a", SessionState::Done)
        };
        assert!(over(&done));
        let left: [fn(&mut SessionInfo); 10] = [
            |s| s.board = Some(Default::default()),
            |s| s.dialogs = true,
            |s| s.state = SessionState::Working,
            |s| s.state = SessionState::Blocked,
            |s| s.status = Some(SessionStatus::Busy),
            |s| s.pinned = true,
            |s| s.scheduled = Some(true),
            |s| s.scheduled = None,
            |s| s.needs = Some("an answer".into()),
            |s| s.prs[0].state = "open".into(),
        ];
        for (i, change) in left.iter().enumerate() {
            let mut s = done.clone();
            change(&mut s);
            assert!(!over(&s), "case {i}");
        }
        let mut unknown = done.clone();
        unknown.prs[1].state = String::new();
        assert!(!over(&unknown));
        // For a worktree whose work landed only its transcript counts, while that is new.
        let now = SystemTime::now();
        let mut snap = Snapshot {
            sessions: Some(vec![done]),
            ..quiet()
        };
        assert!(snap.why_live(Path::new("/w/a"), None, now).is_some());
        snap = snap.without(&["s1".to_owned()].into());
        assert_eq!(snap.why_live(Path::new("/w/a"), None, now), None);
        snap.transcripts = Some(vec![TranscriptHit {
            session_id: "s1".into(),
            project_dir: "-w-a".into(),
            cwds: Some(vec![]),
            written: now,
        }]);
        assert!(snap.why_live(Path::new("/w/a"), None, now).is_some());
    }
}
