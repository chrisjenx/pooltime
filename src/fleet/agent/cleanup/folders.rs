//! Folders for sessions with no project (`@home`): one per session, under `sessions_root`
//! (default `~/pooltime-sessions`), named `<yyyy-mm-dd>-<slug>-<id8>`, made 0700 with a
//! `.pooltime-session.json` marker. The cleaner touches only direct children of the root that
//! carry a marker it can parse, never through a symlink: a folder goes to `<root>/.trash/` when
//! its session was removed, or finished `folder_finished_days` ago (unpinned, nothing live in
//! it, no git commits that no remote holds), and is deleted from the trash
//! `folder_trash_days` later.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};

use super::live::{self, Owner, Snapshot};
use super::log::Action;
use super::registry::{Candidate, Cleaner, Outcome, Pass};
use crate::fleet::proto::{SessionInfo, SessionState};
use crate::util::human_duration;

pub const MARKER: &str = ".pooltime-session.json";
pub const TRASH: &str = ".trash";

/// What the agent knows about a folder it made, kept inside it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Marker {
    pub version: u32,
    pub session_id: Option<String>,
    pub profile: Option<String>,
    pub name: String,
    /// Unix ms.
    pub created_at: u64,
    /// Unix ms the session was removed through the fleet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub removed_at: Option<u64>,
    /// Unix ms the folder went to the trash.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trashed_at: Option<u64>,
}

impl Marker {
    pub fn read(folder: &Path) -> Option<Marker> {
        let p = folder.join(MARKER);
        let meta = std::fs::symlink_metadata(&p).ok()?;
        if !meta.is_file() {
            return None;
        }
        let m: Marker = serde_json::from_slice(&std::fs::read(p).ok()?).ok()?;
        (m.version >= 1).then_some(m)
    }

    pub fn write(&self, folder: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        crate::fsutil::atomic_write(&folder.join(MARKER), &bytes, 0o600)
    }
}

/// A plain directory, not a symlink.
fn real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

/// `fix the login page` → `fix-the-login-page` (ASCII letters and digits, at most 40).
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for w in name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(&w.to_ascii_lowercase());
        if out.len() >= 40 {
            break;
        }
    }
    out.truncate(40);
    let out = out.trim_end_matches('-').to_owned();
    if out.is_empty() {
        "session".into()
    } else {
        out
    }
}

/// Make the folder for a new session named `name` in `profile` under `root` (made 0700 if
/// missing; a root that is a symlink is refused), with its marker.
pub fn create(root: &Path, name: &str, profile: &str, now: SystemTime) -> anyhow::Result<PathBuf> {
    match std::fs::symlink_metadata(root) {
        Ok(m) if m.file_type().is_symlink() => bail!(
            "{} is a symlink: sessions with no project need a real folder there",
            root.display()
        ),
        Ok(m) if !m.is_dir() => bail!("{} is not a folder", root.display()),
        Ok(_) => {}
        Err(_) => {
            std::fs::create_dir_all(root).with_context(|| format!("make {}", root.display()))?;
            crate::fsutil::ensure_mode(root, 0o700)?;
        }
    }
    let date = time::OffsetDateTime::from(now).date();
    for _ in 0..8 {
        let id: u32 = rand::random();
        let dir = root.join(format!("{date}-{}-{id:08x}", slug(name)));
        match std::fs::create_dir(&dir) {
            Ok(()) => {
                crate::fsutil::ensure_mode(&dir, 0o700)?;
                let created_at = now
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                Marker {
                    version: 1,
                    profile: Some(profile.to_owned()),
                    name: name.to_owned(),
                    created_at,
                    ..Marker::default()
                }
                .write(&dir)?;
                return Ok(dir);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("make {}", dir.display())),
        }
    }
    bail!("could not find a free folder name under {}", root.display())
}

/// Note the session that runs in `folder`.
pub fn set_session(folder: &Path, session_id: &str) -> anyhow::Result<()> {
    let mut m = Marker::read(folder).context("no marker")?;
    m.session_id = Some(session_id.to_owned());
    m.write(folder)?;
    Ok(())
}

/// The folders under `root` the agent made (direct children with a marker), with their markers.
pub fn list(root: &Path) -> Vec<(PathBuf, Marker)> {
    if !real_dir(root) {
        return Vec::new();
    }
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out: Vec<(PathBuf, Marker)> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n != TRASH) && real_dir(p))
        .filter_map(|p| Marker::read(&p).map(|m| (p, m)))
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The agent's folder under `root` that `path` lies in.
pub fn folder_of(root: &Path, path: &Path) -> Option<PathBuf> {
    let rel = path
        .strip_prefix(root)
        .ok()
        .or_else(|| path.strip_prefix(root.canonicalize().ok()?).ok())?;
    let first = rel.components().next()?;
    let dir = root.join(first.as_os_str());
    (dir.file_name().is_some_and(|n| n != TRASH) && real_dir(&dir) && Marker::read(&dir).is_some())
        .then_some(dir)
}

/// Mark the folder of `session_id` (by its marker) removed, so the next pass trashes it.
pub fn mark_removed(root: &Path, session_id: &str, now_ms: u64) -> bool {
    for (dir, mut m) in list(root) {
        if m.session_id.as_deref() == Some(session_id) && m.removed_at.is_none() {
            m.removed_at = Some(now_ms);
            return m.write(&dir).is_ok();
        }
    }
    false
}

/// How deep inside a folder [`newest_write`] looks.
const NEWEST_DEPTH: usize = 6;

/// The newest modification (or status change) time of `dir` or anything a few levels inside
/// it, symlinks not followed.
pub fn newest_write(dir: &Path) -> SystemTime {
    use std::os::unix::fs::MetadataExt;
    let stamp = |m: &std::fs::Metadata| {
        let mtime = m.modified().unwrap_or(UNIX_EPOCH);
        let ctime = UNIX_EPOCH + Duration::from_secs(m.ctime().max(0) as u64);
        mtime.max(ctime)
    };
    let mut newest = std::fs::symlink_metadata(dir)
        .map(|m| stamp(&m))
        .unwrap_or(UNIX_EPOCH);
    let mut stack = vec![(dir.to_path_buf(), NEWEST_DEPTH)];
    while let Some((d, left)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            if e.file_name() == MARKER {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(e.path()) else {
                continue;
            };
            newest = newest.max(stamp(&meta));
            if meta.is_dir() && left > 0 {
                stack.push((e.path(), left - 1));
            }
        }
    }
    newest
}

/// Git repos at most three levels inside `dir` with commits no remote holds (or that git can't
/// answer for): such a folder holds work that exists nowhere else.
pub fn unpushed_git(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), 3usize)];
    while let Some((d, left)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            // Unreadable: can't tell, so keep.
            out.push(d);
            continue;
        };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if e.file_name() == ".git" {
                let held = crate::fleet::git::git_out(
                    &d,
                    &["rev-list", "--max-count=1", "--all", "--not", "--remotes"],
                );
                if held.is_none_or(|s| !s.trim().is_empty()) {
                    out.push(d.clone());
                }
            } else if ft.is_dir() && left > 0 {
                stack.push((e.path(), left - 1));
            }
        }
    }
    out
}

/// The session finished at (Unix ms): its own stamp, else for a finished state the folder's
/// last write.
fn finished_at(s: &SessionInfo, folder: &Path) -> Option<SystemTime> {
    if live::active(s) {
        return None;
    }
    match s.state {
        SessionState::Done | SessionState::Failed | SessionState::Stopped => Some(
            s.finished_at
                .map(|ms| UNIX_EPOCH + Duration::from_millis(ms))
                .unwrap_or_else(|| newest_write(folder)),
        ),
        _ => None,
    }
}

/// The no-project folder cleaner.
pub struct SessionFolders {
    pub root: PathBuf,
    /// A finished session's folder goes to the trash after this.
    pub finished: Duration,
    /// And is deleted from it after this.
    pub trash: Duration,
    /// How long its own session must have been quiet (no transcript write).
    pub quiet: Duration,
}

impl SessionFolders {
    fn session_of<'a>(
        &self,
        dir: &Path,
        m: &Marker,
        sessions: &'a [SessionInfo],
    ) -> Option<&'a SessionInfo> {
        sessions
            .iter()
            .find(|s| m.session_id.as_deref() == Some(s.session_id.as_str()))
            .or_else(|| {
                sessions
                    .iter()
                    .find(|s| !s.cwd.is_empty() && live::inside(Path::new(&s.cwd), dir))
            })
    }

    /// Why `dir` must stay now; empty when it may go to the trash. Also why it goes.
    fn judge(&self, dir: &Path, snap: &Snapshot, now: SystemTime) -> (Vec<String>, Vec<String>) {
        let Some(m) = Marker::read(dir) else {
            return (vec!["its marker can't be read".into()], vec![]);
        };
        let Some(sessions) = snap.sessions.as_deref() else {
            return (vec!["sessions unknown".into()], vec![]);
        };
        let session = self.session_of(dir, &m, sessions);
        let mut why = Vec::new();
        let mut keep = Vec::new();
        let since = |t: SystemTime| now.duration_since(t).unwrap_or(Duration::ZERO);
        if m.removed_at.is_some() {
            why.push("its session was removed".into());
            if session.is_some_and(|s| Some(s.session_id.as_str()) != m.session_id.as_deref()) {
                keep.push("another listed session works in it".into());
            }
        } else {
            match session {
                Some(s) if s.pinned => keep.push("its session is pinned".into()),
                Some(s) => match finished_at(s, dir) {
                    None => keep.push("its session is not finished".into()),
                    Some(t) if since(t) < self.finished => keep.push(format!(
                        "its session finished {} ago (< {})",
                        human_duration(since(t)),
                        human_duration(self.finished)
                    )),
                    Some(t) => why.push(format!(
                        "its session finished {} ago",
                        human_duration(since(t))
                    )),
                },
                None => {
                    // Its session vanished without a removal (moved, a crash): wait from the
                    // folder's last activity.
                    let last = newest_write(dir);
                    if since(last) < self.finished {
                        keep.push(format!(
                            "no session listed, last written {} ago (< {})",
                            human_duration(since(last)),
                            human_duration(self.finished)
                        ));
                    } else {
                        why.push(format!(
                            "no session listed, last written {} ago",
                            human_duration(since(last))
                        ));
                    }
                }
            }
        }
        if keep.is_empty() {
            let owner = m.session_id.clone().map(|id| Owner {
                session_id: id,
                quiet: self.quiet,
            });
            if let Some(w) = snap.why_live(dir, owner.as_ref(), now) {
                keep.push(w);
            }
        }
        if keep.is_empty() {
            let repos = unpushed_git(dir);
            if !repos.is_empty() {
                keep.push("holds git commits that no remote has".into());
            }
        }
        (keep, why)
    }
}

/// When `p` itself was last changed or moved, in Unix ms.
fn changed_ms(p: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    let secs = std::fs::symlink_metadata(p).ok()?.ctime();
    u64::try_from(secs).ok()?.checked_mul(1000)
}

impl Cleaner for SessionFolders {
    fn id(&self) -> &'static str {
        "session-folders"
    }

    fn plan(&self, cx: &Pass<'_>) -> Vec<Candidate> {
        let mut out = Vec::new();
        if std::fs::symlink_metadata(&self.root).is_ok_and(|m| m.file_type().is_symlink()) {
            out.push(Candidate {
                target: self.root.clone(),
                bytes: None,
                why: vec![],
                keep: vec!["the sessions folder is a symlink: nothing in it is touched".into()],
                action: Action::Trashed,
            });
            return out;
        }
        for (dir, _) in list(&self.root) {
            let (keep, why) = self.judge(&dir, cx.snapshot, cx.now);
            out.push(Candidate {
                bytes: Some(crate::fleet::agent::resources::dir_size(&dir)),
                target: dir,
                why,
                keep,
                action: Action::Trashed,
            });
        }
        let trash = self.root.join(TRASH);
        if real_dir(&trash) {
            for e in std::fs::read_dir(&trash).into_iter().flatten().flatten() {
                let p = e.path();
                if !real_dir(&p) {
                    continue;
                }
                let Some(m) = Marker::read(&p) else { continue };
                // Without it (the disk was full, or the agent ended right after the move): since it was
                // last changed, as a move does on most file systems.
                let Some(at) = m.trashed_at.or_else(|| changed_ms(&p)) else {
                    continue;
                };
                let age = cx
                    .now
                    .duration_since(UNIX_EPOCH + Duration::from_millis(at))
                    .unwrap_or(Duration::ZERO);
                let keep = if age < self.trash {
                    vec![format!(
                        "in the trash {} (< {})",
                        human_duration(age),
                        human_duration(self.trash)
                    )]
                } else {
                    // A process whose working folder moved into the trash with it.
                    cx.snapshot.why_live(&p, None, cx.now).into_iter().collect()
                };
                out.push(Candidate {
                    bytes: Some(crate::fleet::agent::resources::dir_size(&p)),
                    target: p,
                    why: vec![format!("in the trash {}", human_duration(age))],
                    keep,
                    action: Action::Removed,
                });
            }
        }
        out
    }

    fn apply(&self, cx: &Pass<'_>, c: &Candidate) -> Outcome {
        let trash = self.root.join(TRASH);
        // Never through a symlink, never outside the root.
        if std::fs::symlink_metadata(&self.root).is_ok_and(|m| m.file_type().is_symlink())
            || !real_dir(&c.target)
        {
            return Outcome::Kept(vec!["not a plain folder any more".into()]);
        }
        let bytes = c.bytes.unwrap_or(0);
        match c.action {
            Action::Trashed => {
                if c.target.parent() != Some(self.root.as_path()) {
                    return Outcome::Failed("not directly in the sessions folder".into());
                }
                // A last look: the machine and the folder as they are now.
                let (keep, _) = self.judge(&c.target, &(cx.fresh)(), cx.now);
                if !keep.is_empty() {
                    return Outcome::Kept(keep);
                }
                if let Err(e) = std::fs::create_dir_all(&trash)
                    .and_then(|()| crate::fsutil::ensure_mode(&trash, 0o700))
                {
                    return Outcome::Failed(format!("make the trash: {e}"));
                }
                let Some(name) = c.target.file_name() else {
                    return Outcome::Failed("no folder name".into());
                };
                let to = trash.join(name);
                if to.exists() {
                    return Outcome::Failed(format!("{} is already in the trash", to.display()));
                }
                if let Err(e) = std::fs::rename(&c.target, &to) {
                    return Outcome::Failed(format!("move to the trash: {e}"));
                }
                if let Some(mut m) = Marker::read(&to) {
                    m.trashed_at = Some(crate::util::now_ms());
                    if let Err(e) = m.write(&to) {
                        return Outcome::Failed(format!("mark it trashed: {e}"));
                    }
                }
                Outcome::Done(bytes)
            }
            Action::Removed => {
                if c.target.parent() != Some(trash.as_path()) {
                    return Outcome::Failed("not in the trash".into());
                }
                // A last look: something may have started working in it since.
                if let Some(w) = (cx.fresh)().why_live(&c.target, None, cx.now) {
                    return Outcome::Kept(vec![w]);
                }
                // `remove_dir_all` removes symlinks inside, never what they point to.
                match std::fs::remove_dir_all(&c.target) {
                    Ok(()) => Outcome::Done(bytes),
                    Err(e) => Outcome::Failed(format!("delete: {e}")),
                }
            }
            _ => Outcome::Failed("unknown action".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::agent::cleanup::registry::{run, Tier};
    use crate::fleet::agent::config::CleanupMode;

    const DAY: Duration = Duration::from_secs(86_400);

    fn quiet(sessions: Vec<SessionInfo>) -> Snapshot {
        Snapshot {
            processes: Some(vec![]),
            commands: Some(vec![]),
            sessions: Some(sessions),
            transcripts: Some(vec![]),
        }
    }

    fn cleaner(root: &Path) -> SessionFolders {
        SessionFolders {
            root: root.to_path_buf(),
            finished: 7 * DAY,
            trash: 2 * DAY,
            quiet: Duration::from_secs(1800),
        }
    }

    fn pass_at(
        c: &SessionFolders,
        snap: &Snapshot,
        now: SystemTime,
    ) -> Vec<super::super::log::Decision> {
        let fresh = || snap.clone();
        let cx = Pass {
            now,
            dry_run: false,
            tier: Tier::Normal,
            snapshot: snap,
            fresh: &fresh,
        };
        run(c, &cx, CleanupMode::On)
    }

    fn done(id: &str, cwd: &Path, finished: SystemTime) -> SessionInfo {
        SessionInfo {
            session_id: id.into(),
            name: id.into(),
            cwd: cwd.to_string_lossy().into_owned(),
            state: SessionState::Done,
            finished_at: Some(finished.duration_since(UNIX_EPOCH).unwrap().as_millis() as u64),
            ..SessionInfo::default()
        }
    }

    #[test]
    fn folders_are_named_marked_and_private() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("pooltime-sessions");
        let now = SystemTime::now();
        let a = create(&root, "Fix the login page!", "default", now).unwrap();
        let b = create(&root, "Fix the login page!", "default", now).unwrap();
        assert_ne!(a, b, "never shared");
        let name = a.file_name().unwrap().to_string_lossy().into_owned();
        let date = time::OffsetDateTime::from(now).date().to_string();
        assert!(
            name.starts_with(&format!("{date}-fix-the-login-page-")),
            "{name}"
        );
        assert_eq!(name.len(), date.len() + "-fix-the-login-page-".len() + 8);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&a).unwrap().permissions().mode() & 0o777,
            0o700
        );
        set_session(&a, "s-1").unwrap();
        assert_eq!(Marker::read(&a).unwrap().session_id.as_deref(), Some("s-1"));
        assert_eq!(folder_of(&root, &a.join("sub/dir")), Some(a.clone()));
        assert_eq!(folder_of(&root, Path::new("/elsewhere")), None);
        assert!(mark_removed(&root, "s-1", 5));
        assert_eq!(Marker::read(&a).unwrap().removed_at, Some(5));
        assert_eq!(slug("!!!"), "session");
        // A root that is a symlink is refused.
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        assert!(create(&link, "x", "default", now).is_err());
    }

    #[test]
    fn a_folder_without_a_marker_is_never_touched_and_a_symlinked_root_neither() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("s");
        std::fs::create_dir_all(root.join("mine-by-hand")).unwrap();
        std::fs::write(root.join("mine-by-hand/notes.txt"), "x").unwrap();
        let ds = pass_at(
            &cleaner(&root),
            &quiet(vec![]),
            SystemTime::now() + 30 * DAY,
        );
        assert!(ds.is_empty(), "{ds:?}");
        assert!(root.join("mine-by-hand/notes.txt").exists());

        let real = tmp.path().join("real");
        let f = create(&real, "x", "default", SystemTime::now()).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let ds = pass_at(
            &cleaner(&link),
            &quiet(vec![]),
            SystemTime::now() + 30 * DAY,
        );
        assert_eq!(ds.len(), 1);
        assert_eq!(ds[0].action, Action::Kept);
        assert!(f.is_dir());
    }

    #[test]
    fn a_finished_folder_goes_to_the_trash_then_away_after_the_grace() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("s");
        let t0 = SystemTime::now();
        let f = create(&root, "sketch", "default", t0).unwrap();
        set_session(&f, "s-1").unwrap();
        std::fs::write(f.join("idea.md"), "x").unwrap();
        let c = cleaner(&root);
        // Finished 3 days ago: kept.
        let s = done("s-1", &f, t0);
        let ds = pass_at(&c, &quiet(vec![s.clone()]), t0 + 3 * DAY);
        assert_eq!(ds[0].action, Action::Kept);
        assert!(
            ds[0].why[0].starts_with("its session finished 3d ago"),
            "{ds:?}"
        );
        // Pinned: kept whatever the age.
        let mut pinned = s.clone();
        pinned.pinned = true;
        let ds = pass_at(&c, &quiet(vec![pinned]), t0 + 30 * DAY);
        assert_eq!(ds[0].why, ["its session is pinned"]);
        // Live (a process works in it): kept.
        let mut busy = quiet(vec![s.clone()]);
        busy.processes = Some(vec![f.join("sub")]);
        let ds = pass_at(&c, &busy, t0 + 30 * DAY);
        assert_eq!(ds[0].action, Action::Kept);
        // Processes unknown: kept.
        let mut unknown = quiet(vec![s.clone()]);
        unknown.processes = None;
        assert_eq!(pass_at(&c, &unknown, t0 + 30 * DAY)[0].action, Action::Kept);
        // Finished 8 days ago and nothing uses it: to the trash.
        let ds = pass_at(&c, &quiet(vec![s.clone()]), t0 + 8 * DAY);
        assert_eq!(ds[0].action, Action::Trashed, "{ds:?}");
        assert!(!f.exists());
        let trashed = root.join(TRASH).join(f.file_name().unwrap());
        assert!(trashed.join("idea.md").exists());
        // In the trash for less than its grace: kept there. The marker says when it went.
        let ds = pass_at(&c, &quiet(vec![]), SystemTime::now() + DAY);
        assert_eq!(ds.len(), 1);
        assert_eq!(ds[0].action, Action::Kept);
        // A process that followed it into the trash keeps it there, seen when planned...
        let mut busy = quiet(vec![]);
        busy.processes = Some(vec![trashed.join("sub")]);
        let ds = pass_at(&c, &busy, SystemTime::now() + 3 * DAY);
        assert_eq!(ds[0].action, Action::Kept, "{ds:?}");
        assert_eq!(ds[0].why, ["a process works in it"]);
        // ...or only at the last look before the delete.
        let plan = quiet(vec![]);
        let fresh = || busy.clone();
        let cx = Pass {
            now: SystemTime::now() + 3 * DAY,
            dry_run: false,
            tier: Tier::Normal,
            snapshot: &plan,
            fresh: &fresh,
        };
        let ds = run(&c, &cx, CleanupMode::On);
        assert_eq!(ds[0].action, Action::Kept, "{ds:?}");
        assert!(trashed.exists());
        let ds = pass_at(&c, &quiet(vec![]), SystemTime::now() + 3 * DAY);
        assert_eq!(ds[0].action, Action::Removed);
        assert!(!trashed.exists());
    }

    /// The disk was full, or the agent ended, right after the move to the trash.
    #[test]
    fn a_folder_whose_time_in_the_trash_was_not_written_goes_too() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("s");
        let now = SystemTime::now();
        let f = create(&root, "sketch", "default", now).unwrap();
        let trashed = root.join(TRASH).join(f.file_name().unwrap());
        std::fs::create_dir(root.join(TRASH)).unwrap();
        std::fs::rename(&f, &trashed).unwrap();
        let c = cleaner(&root);
        let ds = pass_at(&c, &quiet(vec![]), now + DAY);
        assert_eq!(ds[0].action, Action::Kept, "{ds:?}");
        pass_at(&c, &quiet(vec![]), now + 3 * DAY);
        assert!(!trashed.exists());
    }

    #[test]
    fn a_removed_session_trashes_its_folder_at_once_and_a_vanished_one_waits() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("s");
        let now = SystemTime::now();
        let gone = create(&root, "removed", "default", now).unwrap();
        set_session(&gone, "s-gone").unwrap();
        let vanished = create(&root, "vanished", "default", now).unwrap();
        set_session(&vanished, "s-moved").unwrap();
        mark_removed(&root, "s-gone", crate::util::now_ms());
        let ds = pass_at(&cleaner(&root), &quiet(vec![]), now);
        let of = |p: &Path| {
            ds.iter()
                .find(|d| d.target == p.to_string_lossy())
                .unwrap()
                .clone()
        };
        assert_eq!(of(&gone).action, Action::Trashed);
        let v = of(&vanished);
        assert_eq!(v.action, Action::Kept);
        assert!(v.why[0].starts_with("no session listed"), "{v:?}");
    }

    #[test]
    fn a_folder_holding_unpushed_git_commits_is_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("s");
        let now = SystemTime::now();
        let f = create(&root, "repo", "default", now).unwrap();
        set_session(&f, "s-1").unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&f)
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@example.test",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(out.status.success());
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "mine"]);
        mark_removed(&root, "s-1", crate::util::now_ms());
        let ds = pass_at(&cleaner(&root), &quiet(vec![]), now);
        assert_eq!(ds[0].action, Action::Kept);
        assert_eq!(ds[0].why, ["holds git commits that no remote has"]);
        assert!(f.is_dir());
    }
}
