//! The home folders a move carried ([`super::deps`]), on the source once the target has them:
//! a session started here later must not work from the old copy (a crawl's politeness ledger,
//! say). The rule agreed with the move-dependencies owner:
//!
//! - nothing is deleted at move time;
//! - only once the target has restored them: the server tells the source to finish
//!   ([`super::source::finish`]) only after the target reported the session running, and a
//!   target that takes home folders ([`crate::fleet::proto::capability::MOVE_DEPS`]) puts
//!   them back before its session can start (a failed restore fails the move before its
//!   commit). A source asked to carry nothing (an older target) has nothing to settle here;
//! - a carried folder nothing here uses ([`in_use`]: a session in any profile served, the moved
//!   one too once it runs here again, or a process with a file open inside it; unsure counts as
//!   used) and that holds only what the move carried is renamed `<name>.moved-<YYYYMMDD>`
//!   (`-2`, `-3`… when taken), a [`MARKER`] in it saying where it went, when, and by which
//!   move. Nothing when the session came back here meanwhile;
//! - one something uses, or that holds anything the move left here (secrets, private files,
//!   links, other checkouts, a file changed since), stays where it is with only the marker.
//!   Links are never followed, and a folder not this user's is left as it is;
//! - a renamed folder whose marker pooltime wrote goes [`KEEP`] after the marker's time
//!   ([`sweep_loop`], hourly), unless something uses it or anything in it changed after the
//!   rename; never one without a valid marker.

use std::collections::BTreeSet;
use std::io::BufRead;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use super::deps::{self, Deps};
use super::{AgentMove, MoveCtx};

/// The file in a moved home folder that says where its session went.
pub const MARKER: &str = ".pooltime-moved";
/// The extension of the list of home folders a move carried (`<id>.homes`, beside its record).
pub const HOMES: &str = "homes";
/// How long a renamed folder is kept after its move.
pub const KEEP: Duration = Duration::from_secs(14 * 24 * 3600);
/// What a marker pooltime wrote says it was written by.
const WRITER: &str = "pooltime";
/// The biggest marker read.
const MARKER_MAX: u64 = 64 << 10;
/// The most names tried for a renamed folder.
const NAMES_MAX: usize = 100;

/// The home folders a move carried, and their files carried.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carried {
    /// When the move looked at them: a file changed after that is not the copy it carried.
    pub at: Option<SystemTime>,
    pub folders: Vec<CarriedFolder>,
}

/// One carried home folder.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarriedFolder {
    /// Relative to the home folder (`.example-state`, `.config/app`).
    pub path: PathBuf,
    /// Its files carried, relative to it.
    pub files: Vec<PathBuf>,
}

impl Carried {
    /// What `deps` (as the move sent it) carries of home folders, looked at `at`. A folder none
    /// of whose files went (only secrets, say) is not one.
    pub fn of(deps: &Deps, at: SystemTime) -> Carried {
        let folders = deps
            .folders
            .iter()
            .map(|f| CarriedFolder {
                path: f.path.clone(),
                files: deps
                    .home_files
                    .iter()
                    .filter_map(|h| h.strip_prefix(&f.path).ok())
                    .map(Path::to_path_buf)
                    .collect(),
            })
            .filter(|f| !f.files.is_empty())
            .collect();
        Carried {
            at: Some(at),
            folders,
        }
    }
}

/// What a [`MARKER`] holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    /// [`WRITER`]: only such a marker lets [`sweep`] remove its folder.
    pub written_by: String,
    pub note: String,
    /// The folder as it was named (`~/.example-state`).
    pub folder: String,
    /// The machine its session went to.
    pub to: String,
    /// When (RFC 3339, UTC).
    pub at: String,
    pub move_id: String,
    /// The folder was renamed (`<name>.moved-<YYYYMMDD>`), else it stayed where it is.
    pub renamed: bool,
}

/// What became of one carried folder here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Renamed (home-relative, both).
    Renamed { folder: PathBuf, to: PathBuf },
    /// Left where it is with the marker in it, and why.
    Marked { folder: PathBuf, why: String },
    /// Left as it is, no marker, and why.
    Left { folder: PathBuf, why: String },
}

fn shown(rel: &Path) -> String {
    format!("~/{}/", rel.display())
}

impl Outcome {
    /// One line for the owner (the session went to `machine`).
    pub fn line(&self, machine: &str) -> String {
        match self {
            Outcome::Renamed { folder, to } => format!(
                "{} was renamed {} here, its session's copy is on {machine} (removed after {} days)",
                shown(folder),
                shown(to),
                KEEP.as_secs() / 86400
            ),
            Outcome::Marked { folder, why } => format!(
                "{} stays here, marked as moved to {machine} ({why})",
                shown(folder)
            ),
            Outcome::Left { folder, why } => {
                format!("{} was left as it is ({why})", shown(folder))
            }
        }
    }
}

/// Where and for which move [`settle`] acts.
pub struct Here<'a> {
    pub home: &'a Path,
    /// The Claude Code profile folders here (never touched).
    pub profiles: &'a [PathBuf],
    pub move_id: &'a str,
    /// The machine the session went to.
    pub to: &'a str,
    pub now: SystemTime,
}

fn rfc3339(t: SystemTime) -> String {
    time::OffsetDateTime::from(t)
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

fn ymd(t: SystemTime) -> String {
    let d = time::OffsetDateTime::from(t);
    format!("{:04}{:02}{:02}", d.year(), u8::from(d.month()), d.day())
}

/// The home-relative `rel` as a real folder: no link on the way from the home folder (never
/// followed), and this user's. `Err(None)`: it is gone.
fn plain_dir(home: &Path, rel: &Path) -> Result<(), Option<&'static str>> {
    let mut at = home.to_path_buf();
    for c in rel.components() {
        at.push(c);
        let m = match std::fs::symlink_metadata(&at) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(None),
            Err(_) => return Err(Some("it could not be looked at")),
        };
        if m.file_type().is_symlink() {
            return Err(Some("a link, never followed"));
        }
        if !m.is_dir() {
            return Err(Some("not a folder"));
        }
        if at.as_path() == home.join(rel) && m.uid() != crate::fsutil::uid() {
            return Err(Some("not this user's"));
        }
    }
    Ok(())
}

/// Whether the folder `dir` holds only the files `files` (relative to it), none changed after
/// `since`; else why not. Links, other checkouts and dependencies' folders count as what the
/// move did not carry.
fn only_carried(dir: &Path, files: &BTreeSet<PathBuf>, since: SystemTime) -> Result<(), String> {
    const NOT_CARRIED: &str = "it holds files the move did not carry";
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let rd = std::fs::read_dir(dir.join(&rel)).map_err(|_| "it could not be read through")?;
        for e in rd {
            let e = e.map_err(|_| "it could not be read through")?;
            let r = rel.join(e.file_name());
            let m = std::fs::symlink_metadata(dir.join(&r))
                .map_err(|_| "it could not be read through")?;
            if m.file_type().is_symlink() {
                return Err("it holds a link the move did not carry".into());
            }
            if m.is_dir() {
                let skipped = deps::SKIP_IN_FOLDERS.iter().any(|s| e.file_name() == *s)
                    || std::fs::symlink_metadata(dir.join(&r).join(".git")).is_ok();
                if skipped {
                    return Err(NOT_CARRIED.into());
                }
                stack.push(r);
                continue;
            }
            if !m.is_file() {
                return Err("it holds something other than files and folders".into());
            }
            if e.file_name() == ".DS_Store"
                || (rel.as_os_str().is_empty() && e.file_name() == MARKER)
            {
                continue;
            }
            if !files.contains(&r) {
                return Err(NOT_CARRIED.into());
            }
            if m.modified().is_ok_and(|t| t > since) {
                return Err("a file in it changed after the move".into());
            }
        }
    }
    Ok(())
}

fn write_marker(dir: &Path, h: &Here<'_>, rel: &Path, renamed: bool) -> std::io::Result<()> {
    let at = rfc3339(h.now);
    let m = Marker {
        written_by: WRITER.into(),
        note: format!(
            "The session that used this folder moved to {} at {at} and took a copy of it there; \
             this copy is out of date.{}",
            h.to,
            if renamed {
                format!(
                    " pooltime renamed it and removes it {} days after the move.",
                    KEEP.as_secs() / 86400
                )
            } else {
                String::new()
            }
        ),
        folder: format!("~/{}", rel.display()),
        to: h.to.into(),
        at,
        move_id: h.move_id.into(),
        renamed,
    };
    let body = serde_json::to_vec_pretty(&m).map_err(std::io::Error::other)?;
    crate::fsutil::atomic_write(&dir.join(MARKER), &body, 0o600)
}

/// A free name beside `abs` for it renamed: `<name>.moved-<YYYYMMDD>`, then `-2`, `-3`…
fn free_name(abs: &Path, now: SystemTime) -> Option<String> {
    let name = abs.file_name()?.to_str()?;
    let parent = abs.parent()?;
    let date = ymd(now);
    (1..=NAMES_MAX)
        .map(|n| {
            if n == 1 {
                format!("{name}.moved-{date}")
            } else {
                format!("{name}.moved-{date}-{n}")
            }
        })
        .find(|c| {
            matches!(std::fs::symlink_metadata(parent.join(c)), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        })
}

/// Settle the carried folders `carried` here (see the module doc); `used`: those another
/// session here uses, or might. A folder gone already says nothing.
pub fn settle(h: &Here<'_>, carried: &Carried, used: &BTreeSet<PathBuf>) -> Vec<Outcome> {
    let mut out = Vec::new();
    for f in &carried.folders {
        let rel = f.path.clone();
        let left = |why: &str| Outcome::Left {
            folder: rel.clone(),
            why: why.into(),
        };
        // Only a folder a move carries: never a secrets folder, a profile, or one of their
        // parents.
        let abs = h.home.join(&rel);
        let carriable = super::clean_rel(&rel)
            && deps::folder_of(&rel).as_ref() == Ok(&rel)
            && !crate::fleet::agent::files::sensitive(&rel)
            && !h
                .profiles
                .iter()
                .any(|p| p.starts_with(&abs) || abs.starts_with(p));
        if !carriable {
            out.push(left("not a folder a move carries"));
            continue;
        }
        match plain_dir(h.home, &rel) {
            Ok(()) => {}
            Err(None) => continue,
            Err(Some(why)) => {
                out.push(left(why));
                continue;
            }
        }
        let mark = |why: String| match write_marker(&abs, h, &rel, false) {
            Ok(()) => Outcome::Marked {
                folder: rel.clone(),
                why,
            },
            Err(e) => Outcome::Left {
                folder: rel.clone(),
                why: format!("its marker could not be written: {e}"),
            },
        };
        if used.contains(&rel) {
            out.push(mark("a session or a process here uses it".into()));
            continue;
        }
        let files: BTreeSet<PathBuf> = f.files.iter().cloned().collect();
        let since = carried.at.unwrap_or(SystemTime::UNIX_EPOCH);
        if let Err(why) = only_carried(&abs, &files, since) {
            out.push(mark(why));
            continue;
        }
        let Some(name) = free_name(&abs, h.now) else {
            out.push(mark("no free name to rename it to".into()));
            continue;
        };
        // The marker first: a rename cut off still leaves the folder saying where it went.
        if let Err(e) = write_marker(&abs, h, &rel, true) {
            out.push(Outcome::Left {
                folder: rel.clone(),
                why: format!("its marker could not be written: {e}"),
            });
            continue;
        }
        let to = rel.with_file_name(&name);
        match std::fs::rename(&abs, h.home.join(&to)) {
            Ok(()) => out.push(Outcome::Renamed {
                folder: rel.clone(),
                to,
            }),
            Err(e) => out.push(mark(format!("it could not be renamed: {e}"))),
        }
    }
    out
}

/// Whether a line of the file at `p` holds one of `names`.
fn mentions(p: &Path, names: &[Vec<u8>]) -> std::io::Result<bool> {
    let f = std::fs::File::open(p)?;
    for line in std::io::BufReader::new(f).split(b'\n') {
        let line = line?;
        if names
            .iter()
            .any(|n| !n.is_empty() && line.windows(n.len()).any(|w| w == n.as_slice()))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Another session here: its profile's folder, its id, and its folder.
pub(super) type Other = (PathBuf, String, Option<PathBuf>);

/// Session `sid`'s transcript in the profile at `cfg`: `Ok(None)` when it has none any more
/// (it can't be resumed with its history), `Err` when that can't be told (a folder or the file
/// can't be read).
fn transcript_of(cfg: &Path, sid: &str) -> Result<Option<PathBuf>, ()> {
    if !crate::fleet::claude::jobfiles::valid_job_id(sid) {
        return Err(());
    }
    let name = format!("{sid}.jsonl");
    let rd = match std::fs::read_dir(cfg.join("projects")) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for e in rd {
        let p = e.map_err(|_| ())?.path().join(&name);
        let m = match std::fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotADirectory => continue,
            Err(_) => return Err(()),
        };
        if !m.is_file() {
            return Err(());
        }
        let t = m.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(bt, _)| t > *bt) {
            best = Some((t, p));
        }
    }
    Ok(best.map(|(_, p)| p))
}

/// Which of the home-relative `folders` the sessions `others` use: one works in it, or its
/// transcript shows it used it (as [`deps`] finds a session's folders). A session whose
/// transcript is gone (an old stopped one) uses none; one whose transcript can't be read
/// counts as using them all.
pub(super) fn used_by(home: &Path, folders: &[PathBuf], others: &[Other]) -> BTreeSet<PathBuf> {
    let mut used = BTreeSet::new();
    for (cfg, sid, cwd) in others {
        let left: Vec<&PathBuf> = folders.iter().filter(|f| !used.contains(*f)).collect();
        if left.is_empty() {
            break;
        }
        if let Some(c) = cwd {
            for f in &left {
                if c.starts_with(home.join(f)) {
                    used.insert((*f).clone());
                }
            }
        }
        let t = match transcript_of(cfg, sid) {
            Ok(Some(t)) => t,
            Ok(None) => continue,
            Err(()) => {
                used.extend(left.into_iter().cloned());
                continue;
            }
        };
        // Read through only when it names one of them at all.
        let names: Vec<Vec<u8>> = left
            .iter()
            .filter_map(|f| f.file_name())
            .map(|n| n.as_bytes().to_vec())
            .collect();
        match mentions(&t, &names) {
            Ok(false) => {}
            Ok(true) => {
                let found = deps::folders_used(&t, home, cwd.as_deref().unwrap_or(home));
                used.extend(left.into_iter().filter(|f| found.contains(*f)).cloned());
            }
            Err(_) => used.extend(left.into_iter().cloned()),
        }
    }
    used
}

/// How long `lsof` may take for one folder.
pub const LSOF_WITHIN: Duration = Duration::from_secs(30);

/// The `lsof` to ask with: the first installed of the usual places, else `lsof` on the PATH.
pub fn find_lsof() -> PathBuf {
    ["/usr/sbin/lsof", "/usr/bin/lsof", "/sbin/lsof", "/bin/lsof"]
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("lsof"))
}

/// Whether a process here has its folder or a file open inside `dir` (`lsof +D`, which does
/// not follow links out of it). Not known (no `lsof`, an error, longer than `within`): yes.
pub async fn open_inside(lsof: &Path, dir: &Path, within: Duration) -> bool {
    let child = tokio::process::Command::new(lsof)
        .args(["-w", "-n", "-P", "-t", "+D"])
        .arg(dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn();
    let Ok(child) = child else {
        tracing::info!(folder = %dir.display(), "lsof can't be run; the folder counts as in use");
        return true;
    };
    match tokio::time::timeout(within, child.wait_with_output()).await {
        // `lsof` says 1 when it found nothing, and also on errors: only a silent 1 is "none".
        Ok(Ok(o)) => {
            let none = o.status.code() == Some(1)
                && o.stdout.iter().all(u8::is_ascii_whitespace)
                && o.stderr.iter().all(u8::is_ascii_whitespace);
            if !none && !(o.status.success() && !o.stdout.is_empty()) {
                tracing::info!(folder = %dir.display(), status = ?o.status.code(), "lsof failed; the folder counts as in use");
            }
            !none
        }
        Ok(Err(_)) | Err(_) => {
            tracing::info!(folder = %dir.display(), "lsof failed or took too long; the folder counts as in use");
            true
        }
    }
}

/// Which of the home-relative `folders` something here uses: a session in any profile served
/// (the moved session of `rec` aside, unless it runs here again), or a process with its folder
/// or a file open inside one. Unsure (a profile's sessions can't be listed, `lsof` fails): all
/// of them.
pub(super) async fn in_use(
    ctx: &MoveCtx,
    rec: Option<&AgentMove>,
    folders: &[PathBuf],
) -> BTreeSet<PathBuf> {
    let all = || folders.iter().cloned().collect::<BTreeSet<PathBuf>>();
    let mut others: Vec<Other> = Vec::new();
    for p in &ctx.profiles {
        let rows = match p.cli.list_without_prs().await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::info!(profile = %p.id, "the sessions here could not be listed; the home folders count as used: {e:#}");
                return all();
            }
        };
        for r in &rows {
            let moved = rec.filter(|m| {
                r.session_id == m.session_id || m.job_id.as_deref() == Some(r.job_id.as_str())
            });
            if let Some(m) = moved {
                // The moved session itself, unless it runs here again (it came back).
                match p.cli.session_row(&m.session_id).await {
                    Ok((_, false)) => continue,
                    Ok((_, true)) => {
                        tracing::info!(move_id = %m.id, "the moved session runs here again; its home folders count as used");
                        return all();
                    }
                    Err(_) => return all(),
                }
            }
            others.push((
                p.dir.clone(),
                r.session_id.clone(),
                super::source::folder_of(r),
            ));
        }
    }
    let (home, wanted) = (ctx.home.clone(), folders.to_vec());
    let mut used = tokio::task::spawn_blocking(move || used_by(&home, &wanted, &others))
        .await
        .unwrap_or_else(|_| all());
    for f in folders {
        if !used.contains(f) && open_inside(&ctx.lsof, &ctx.home.join(f), LSOF_WITHIN).await {
            used.insert(f.clone());
        }
    }
    used
}

/// Settle the home folders move `rec` carried, once (its target has them: only called when the
/// source finishes), and what the note says of it. Done before: what it said then. Nothing when
/// the session came back here meanwhile.
pub(super) async fn after_move(ctx: &MoveCtx, rec: &mut AgentMove) -> Option<String> {
    let file = ctx.file(&rec.id, HOMES);
    let Ok(bytes) = std::fs::read(&file) else {
        return rec.homes_note.clone();
    };
    let carried: Carried = match serde_json::from_slice(&bytes) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(move_id = %rec.id, "the list of carried home folders can't be read; they are left as they are: {e}");
            let _ = std::fs::remove_file(&file);
            return None;
        }
    };
    if carried.folders.is_empty() || ctx.moves.came_back(&rec.id) {
        let _ = std::fs::remove_file(&file);
        return None;
    }
    let folders: Vec<PathBuf> = carried.folders.iter().map(|f| f.path.clone()).collect();
    let used = in_use(ctx, Some(rec), &folders).await;
    // Looked at again right before: the session may have come back during the look.
    if ctx.moves.came_back(&rec.id) {
        tracing::info!(move_id = %rec.id, "the session came back here; its home folders are left as they are");
        let _ = std::fs::remove_file(&file);
        return None;
    }
    let (home, profiles, id, to) = (
        ctx.home.clone(),
        ctx.profile_dirs(),
        rec.id.clone(),
        rec.peer.clone(),
    );
    let outcomes = tokio::task::spawn_blocking(move || {
        let h = Here {
            home: &home,
            profiles: &profiles,
            move_id: &id,
            to: &to,
            now: SystemTime::now(),
        };
        settle(&h, &carried, &used)
    })
    .await
    .unwrap_or_default();
    for o in &outcomes {
        tracing::info!(move_id = %rec.id, home = %ctx.home.display(), "{}", o.line(&rec.peer));
    }
    let lines: Vec<String> = outcomes.iter().map(|o| o.line(&rec.peer)).collect();
    rec.homes_note = (!lines.is_empty()).then(|| lines.join("; "));
    if let Err(e) = ctx.save(rec) {
        tracing::warn!(move_id = %rec.id, "{e:#}");
    }
    let _ = std::fs::remove_file(&file);
    rec.homes_note.clone()
}

/// The name a renamed folder `name` had (`.example-state` of `.example-state.moved-20261220`
/// or `….moved-20261220-2`).
fn moved_from(name: &str) -> Option<&str> {
    let (orig, tail) = name.rsplit_once(".moved-")?;
    let (date, n) = match tail.split_once('-') {
        Some((d, n)) => (d, Some(n)),
        None => (tail, None),
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    (!orig.is_empty() && date.len() == 8 && digits(date) && n.is_none_or(digits)).then_some(orig)
}

/// The marker pooltime wrote in the renamed folder `dir` (once named `orig`), and when its move
/// was; `None` for any other.
fn valid_marker(dir: &Path, orig: &str) -> Option<SystemTime> {
    let p = dir.join(MARKER);
    let m = std::fs::symlink_metadata(&p).ok()?;
    if !m.is_file() || m.len() > MARKER_MAX {
        return None;
    }
    let marker: Marker = serde_json::from_slice(&std::fs::read(&p).ok()?).ok()?;
    let named = Path::new(&marker.folder).file_name()?.to_str()?;
    if marker.written_by != WRITER || !marker.renamed || named != orig {
        return None;
    }
    let at =
        time::OffsetDateTime::parse(&marker.at, &time::format_description::well_known::Rfc3339)
            .ok()?;
    Some(SystemTime::from(at))
}

/// When `m` last changed: its modification or its status change (which a copy that keeps the
/// modification time can't set back), the later.
fn changed_at(m: &std::fs::Metadata) -> SystemTime {
    let ctime = u64::try_from(m.ctime()).ok().map(|s| {
        SystemTime::UNIX_EPOCH
            + Duration::from_secs(s)
            + Duration::from_nanos(u64::try_from(m.ctime_nsec()).unwrap_or(0))
    });
    let mtime = m.modified().ok();
    mtime.max(ctime).unwrap_or(SystemTime::UNIX_EPOCH)
}

/// Whether nothing in the renamed folder `dir` changed after `at` (the rename): every entry
/// under it (its own top and the marker aside) is older. Unsure (one can't be read): no.
fn unchanged_since(dir: &Path, at: SystemTime) -> Result<(), String> {
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let rd = std::fs::read_dir(dir.join(&rel)).map_err(|_| "it could not be read through")?;
        for e in rd {
            let e = e.map_err(|_| "it could not be read through")?;
            if rel.as_os_str().is_empty() && e.file_name() == MARKER {
                continue;
            }
            let r = rel.join(e.file_name());
            let m = std::fs::symlink_metadata(dir.join(&r))
                .map_err(|_| "it could not be read through")?;
            if changed_at(&m) > at {
                return Err(format!("{} changed after the move", r.display()));
            }
            if m.is_dir() {
                stack.push(r);
            }
        }
    }
    Ok(())
}

/// The renamed home folders ([`settle`]) whose marker pooltime wrote more than [`KEEP`] before
/// `now` (home-relative), with the marker's time, looking where carried folders are (`~/`,
/// `~/.config/`, `~/.local/share/`, `~/.local/state/`). A folder without a valid marker, a
/// link, or one not this user's is never one.
pub fn due(home: &Path, now: SystemTime) -> Vec<(PathBuf, SystemTime)> {
    let mut out = Vec::new();
    let places = [
        PathBuf::new(),
        PathBuf::from(".config"),
        PathBuf::from(".local/share"),
        PathBuf::from(".local/state"),
    ];
    for rel in places {
        if !rel.as_os_str().is_empty() && plain_dir(home, &rel).is_err() {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(home.join(&rel)) else {
            continue;
        };
        for e in rd.flatten() {
            let name = e.file_name();
            let Some(orig) = name.to_str().and_then(moved_from) else {
                continue;
            };
            let dir = e.path();
            let Ok(m) = std::fs::symlink_metadata(&dir) else {
                continue;
            };
            if m.file_type().is_symlink() || !m.is_dir() || m.uid() != crate::fsutil::uid() {
                continue;
            }
            let Some(at) = valid_marker(&dir, orig) else {
                continue;
            };
            if at.checked_add(KEEP).is_some_and(|due| due <= now) {
                out.push((rel.join(&name), at));
            }
        }
    }
    out
}

/// Remove the folders [`due`] for removal at `now`, but none in `used` and none with anything
/// in it changed after its rename (said in the log); the ones removed.
pub fn sweep(home: &Path, now: SystemTime, used: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
    let mut gone = Vec::new();
    for (rel, at) in due(home, now) {
        let dir = home.join(&rel);
        if used.contains(&rel) {
            tracing::info!(folder = %dir.display(), "a home folder a move left behind is in use; kept");
            continue;
        }
        if let Err(why) = unchanged_since(&dir, at) {
            tracing::info!(folder = %dir.display(), "a home folder a move left behind is kept: {why}");
            continue;
        }
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => {
                tracing::info!(folder = %dir.display(), "removed a home folder a move left behind, {} days on", KEEP.as_secs() / 86400);
                gone.push(dir);
            }
            Err(e) => {
                tracing::warn!(folder = %dir.display(), "removing a home folder a move left behind: {e}")
            }
        }
    }
    gone
}

/// [`sweep`] the home folders moves left renamed here, those something uses ([`in_use`])
/// aside; off the async workers.
pub async fn sweep_homes(ctx: &MoveCtx) {
    let home = ctx.home.clone();
    let now = SystemTime::now();
    let h = home.clone();
    let due: Vec<PathBuf> = tokio::task::spawn_blocking(move || due(&h, now))
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|(rel, _)| rel)
        .collect();
    if due.is_empty() {
        return;
    }
    let used = in_use(ctx, None, &due).await;
    let _ = tokio::task::spawn_blocking(move || sweep(&home, now, &used)).await;
}

/// How often the home folders moves renamed here are looked at for removal.
pub const SWEEP_EVERY: Duration = Duration::from_secs(3600);

/// [`sweep_homes`] now and every [`SWEEP_EVERY`], for as long as the agent runs.
pub async fn sweep_loop(ctx: std::sync::Arc<MoveCtx>) {
    loop {
        sweep_homes(&ctx).await;
        tokio::time::sleep(SWEEP_EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(p: &Path, body: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    struct Fix {
        _tmp: tempfile::TempDir,
        home: PathBuf,
    }

    fn fix() -> Fix {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap().join("home");
        std::fs::create_dir_all(&home).unwrap();
        Fix { _tmp: tmp, home }
    }

    const NOW: u64 = 1_797_724_800; // 2026-12-20T00:00:00Z

    fn now() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(NOW)
    }

    fn here<'a>(home: &'a Path, profiles: &'a [PathBuf]) -> Here<'a> {
        Here {
            home,
            profiles,
            move_id: "m0123456789abcdef",
            to: "mini-1",
            now: now(),
        }
    }

    /// `.example-state` with a ledger and a page, both carried, looked at just now.
    fn state(home: &Path) -> Carried {
        put(&home.join(".example-state/ledger.json"), "{}");
        put(&home.join(".example-state/pages/a.html"), "<p>");
        Carried {
            at: Some(SystemTime::now() + Duration::from_secs(5)),
            folders: vec![CarriedFolder {
                path: ".example-state".into(),
                files: vec!["ledger.json".into(), "pages/a.html".into()],
            }],
        }
    }

    fn marker(dir: &Path) -> Marker {
        serde_json::from_slice(&std::fs::read(dir.join(MARKER)).unwrap()).unwrap()
    }

    #[test]
    fn an_unused_folder_is_renamed_with_a_marker_saying_where_it_went() {
        let f = fix();
        let c = state(&f.home);
        let out = settle(&here(&f.home, &[]), &c, &BTreeSet::new());
        let to = PathBuf::from(".example-state.moved-20261220");
        assert_eq!(
            out,
            [Outcome::Renamed {
                folder: ".example-state".into(),
                to: to.clone()
            }]
        );
        assert!(!f.home.join(".example-state").exists());
        let moved = f.home.join(&to);
        assert!(moved.join("ledger.json").is_file());
        let m = marker(&moved);
        assert_eq!(m.written_by, "pooltime");
        assert_eq!(m.to, "mini-1");
        assert_eq!(m.at, "2026-12-20T00:00:00Z");
        assert_eq!(m.move_id, "m0123456789abcdef");
        assert_eq!(m.folder, "~/.example-state");
        assert!(m.renamed);
        let line = out[0].line("mini-1");
        assert!(
            line.contains("~/.example-state/ was renamed ~/.example-state.moved-20261220/")
                && line.contains("mini-1")
                && line.contains("14 days"),
            "{line}"
        );
    }

    #[test]
    fn a_folder_another_session_uses_only_gets_the_marker() {
        let f = fix();
        let c = state(&f.home);
        let used = BTreeSet::from([PathBuf::from(".example-state")]);
        let out = settle(&here(&f.home, &[]), &c, &used);
        assert!(
            matches!(&out[..], [Outcome::Marked { why, .. }] if why.contains("a session or a process")),
            "{out:?}"
        );
        let dir = f.home.join(".example-state");
        assert!(dir.join("ledger.json").is_file());
        assert!(!marker(&dir).renamed);
        assert!(out[0].line("mini-1").contains("marked as moved to mini-1"));
    }

    #[test]
    fn a_taken_name_gets_the_next_number() {
        let f = fix();
        let c = state(&f.home);
        std::fs::create_dir_all(f.home.join(".example-state.moved-20261220")).unwrap();
        put(&f.home.join(".example-state.moved-20261220-2"), "a file");
        let out = settle(&here(&f.home, &[]), &c, &BTreeSet::new());
        assert_eq!(
            out,
            [Outcome::Renamed {
                folder: ".example-state".into(),
                to: ".example-state.moved-20261220-3".into()
            }]
        );
        assert!(f
            .home
            .join(".example-state.moved-20261220-3/ledger.json")
            .is_file());
    }

    #[test]
    fn a_folder_holding_what_the_move_left_stays_with_the_marker() {
        // A secret (restored from Deploy on the target, never carried), a file written since,
        // a link, or another checkout: the folder stays.
        type Setup = fn(&Path, &mut Carried);
        let cases: [(&str, Setup); 4] = [
            ("did not carry", |h, _| {
                put(&h.join(".example-state/api-token"), "x")
            }),
            ("changed after", |_, c| c.at = Some(SystemTime::UNIX_EPOCH)),
            ("link", |h, _| {
                std::os::unix::fs::symlink("/etc", h.join(".example-state/l")).unwrap()
            }),
            ("did not carry", |h, _| {
                std::fs::create_dir_all(h.join(".example-state/repo/.git")).unwrap()
            }),
        ];
        for (why, setup) in cases {
            let f = fix();
            let mut c = state(&f.home);
            setup(&f.home, &mut c);
            let out = settle(&here(&f.home, &[]), &c, &BTreeSet::new());
            assert!(
                matches!(&out[..], [Outcome::Marked { why: w, .. }] if w.contains(why)),
                "{why}: {out:?}"
            );
            assert!(f.home.join(".example-state/ledger.json").is_file());
        }
    }

    #[test]
    fn secrets_profiles_and_links_are_never_touched() {
        let f = fix();
        put(&f.home.join(".ssh/config"), "Host x");
        put(&f.home.join(".claude-work/settings.json"), "{}");
        put(&f.home.join("real/state/ledger.json"), "{}");
        std::os::unix::fs::symlink(f.home.join("real/state"), f.home.join(".linked")).unwrap();
        put(&f.home.join("real/app/a"), "a");
        std::os::unix::fs::symlink(f.home.join("real"), f.home.join(".config")).unwrap();
        let folder = |p: &str, file: &str| CarriedFolder {
            path: p.into(),
            files: vec![file.into()],
        };
        let c = Carried {
            at: Some(SystemTime::now() + Duration::from_secs(5)),
            folders: vec![
                folder(".ssh", "config"),
                folder(".claude-work", "settings.json"),
                folder(".linked", "ledger.json"),
                folder(".config/app", "a"),
            ],
        };
        let profiles = [f.home.join(".claude-work")];
        let out = settle(&here(&f.home, &profiles), &c, &BTreeSet::new());
        assert_eq!(out.len(), 4, "{out:?}");
        assert!(
            out.iter().all(|o| matches!(o, Outcome::Left { .. })),
            "{out:?}"
        );
        for p in [
            ".ssh/config",
            ".claude-work/settings.json",
            "real/state/ledger.json",
            "real/app/a",
        ] {
            assert!(f.home.join(p).is_file(), "{p}");
        }
        for p in [".ssh", ".claude-work", "real/state", "real/app"] {
            assert!(!f.home.join(p).join(MARKER).exists(), "{p}");
        }
        assert!(std::fs::symlink_metadata(f.home.join(".linked"))
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn a_folder_gone_already_says_nothing() {
        let f = fix();
        let c = Carried {
            at: Some(now()),
            folders: vec![CarriedFolder {
                path: ".example-state".into(),
                files: vec!["ledger.json".into()],
            }],
        };
        assert_eq!(settle(&here(&f.home, &[]), &c, &BTreeSet::new()), []);
    }

    #[test]
    fn only_folders_pooltime_marked_go_and_only_after_14_days() {
        let f = fix();
        let c = state(&f.home);
        let t = SystemTime::now();
        let h = Here {
            now: t,
            ..here(&f.home, &[])
        };
        let out = settle(&h, &c, &BTreeSet::new());
        let [Outcome::Renamed { to, .. }] = &out[..] else {
            panic!("{out:?}")
        };
        let moved = f.home.join(to);
        assert!(moved.is_dir());
        // A look-alike without a marker, one whose marker someone else wrote, one marked but
        // not renamed by pooltime, and a link to a marked folder.
        let plain = f.home.join(".other.moved-20261201");
        put(&plain.join("x"), "x");
        let foreign = f.home.join(".foreign.moved-20261201");
        put(&foreign.join(MARKER), "{\"written_by\":\"someone\"}");
        let unrenamed = f.home.join(".kept.moved-20261201");
        std::fs::create_dir_all(&unrenamed).unwrap();
        write_marker(&unrenamed, &h, Path::new(".kept"), false).unwrap();
        let link = f.home.join(".example-state.moved-19991231");
        std::os::unix::fs::symlink(&moved, &link).unwrap();
        // In .config too.
        let cfg_moved = f.home.join(".config/app.moved-20261220");
        std::fs::create_dir_all(&cfg_moved).unwrap();
        write_marker(&cfg_moved, &h, Path::new(".config/app"), true).unwrap();

        let day = Duration::from_secs(86400);
        let none = BTreeSet::new();
        assert_eq!(sweep(&f.home, t + 13 * day, &none), Vec::<PathBuf>::new());
        assert!(moved.is_dir());
        // One in use stays.
        let used = BTreeSet::from([to.clone()]);
        assert_eq!(
            sweep(&f.home, t + 14 * day, &used),
            std::slice::from_ref(&cfg_moved)
        );
        assert!(moved.is_dir() && !cfg_moved.exists());
        assert_eq!(
            sweep(&f.home, t + 14 * day, &none),
            std::slice::from_ref(&moved)
        );
        assert!(!moved.exists());
        for kept in [&plain, &foreign, &unrenamed] {
            assert!(kept.is_dir(), "{}", kept.display());
        }
        assert!(std::fs::symlink_metadata(&link).is_ok());
    }

    #[test]
    fn a_file_written_after_the_rename_keeps_the_folder() {
        for place in ["notes.txt", "pages/b.html"] {
            let f = fix();
            let c = state(&f.home);
            let t = SystemTime::now();
            let h = Here {
                now: t,
                ..here(&f.home, &[])
            };
            let out = settle(&h, &c, &BTreeSet::new());
            let [Outcome::Renamed { to, .. }] = &out[..] else {
                panic!("{out:?}")
            };
            let moved = f.home.join(to);
            std::thread::sleep(Duration::from_millis(20));
            put(&moved.join(place), "written later");
            let day = Duration::from_secs(86400);
            assert_eq!(
                sweep(&f.home, t + 30 * day, &BTreeSet::new()),
                Vec::<PathBuf>::new()
            );
            assert_eq!(
                std::fs::read_to_string(moved.join(place)).unwrap(),
                "written later"
            );
        }
    }

    #[test]
    fn renamed_names_are_read_back() {
        assert_eq!(moved_from(".x.moved-20261220"), Some(".x"));
        assert_eq!(moved_from(".x.moved-20261220-12"), Some(".x"));
        assert_eq!(moved_from(".x.moved-2026122"), None);
        assert_eq!(moved_from(".x.moved-20261220-"), None);
        assert_eq!(moved_from(".x.moved-20261220-a"), None);
        assert_eq!(moved_from(".moved-20261220"), None);
        assert_eq!(moved_from(".x"), None);
    }

    fn transcript(cfg: &Path, sid: &str, cmd: &str) {
        let row = serde_json::json!({"type": "assistant", "cwd": "/tmp", "message": {"content": [
            {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": cmd}}
        ]}});
        put(
            &cfg.join("projects/-tmp").join(format!("{sid}.jsonl")),
            &format!("{row}\n"),
        );
    }

    #[test]
    fn other_sessions_use_a_folder_by_their_transcript_or_their_folder() {
        let f = fix();
        let cfg = f.home.join(".claude");
        let (a, b, c, d) = (
            "aaaaaaaa-1111-4222-8333-444455556666",
            "bbbbbbbb-1111-4222-8333-444455556666",
            "cccccccc-1111-4222-8333-444455556666",
            "dddddddd-1111-4222-8333-444455556666",
        );
        transcript(&cfg, a, "ls ~/.unrelated && echo .example-state-ish");
        transcript(&cfg, b, "cat ~/.example-state/ledger.json");
        transcript(&cfg, c, "true");
        let folders = [
            PathBuf::from(".example-state"),
            PathBuf::from(".config/app"),
        ];
        let other = |sid: &str, cwd: Option<PathBuf>| (cfg.clone(), sid.to_owned(), cwd);
        // Mentioned by name but not used: not used.
        assert!(used_by(&f.home, &folders, &[other(a, None)]).is_empty());
        assert_eq!(
            used_by(&f.home, &folders, &[other(a, None), other(b, None)]),
            BTreeSet::from([PathBuf::from(".example-state")])
        );
        // Working in it.
        assert_eq!(
            used_by(
                &f.home,
                &folders,
                &[other(c, Some(f.home.join(".config/app/sub")))]
            ),
            BTreeSet::from([PathBuf::from(".config/app")])
        );
        // Its transcript deleted (an old stopped session that can't be resumed): none.
        assert!(used_by(&f.home, &folders, &[other(d, None)]).is_empty());
        // A transcript there that can't be read: unsure, so all of them. (Root reads it anyway.)
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            let t = cfg.join("projects/-tmp").join(format!("{b}.jsonl"));
            std::fs::set_permissions(&t, std::fs::Permissions::from_mode(0o000)).unwrap();
            assert_eq!(
                used_by(&f.home, &folders, &[other(b, None)]),
                folders.iter().cloned().collect()
            );
            std::fs::set_permissions(&t, std::fs::Permissions::from_mode(0o600)).unwrap();
            // A profile whose projects folder can't be read: the same.
            let projects = cfg.join("projects");
            std::fs::set_permissions(&projects, std::fs::Permissions::from_mode(0o000)).unwrap();
            assert_eq!(
                used_by(&f.home, &folders, &[other(d, None)]),
                folders.iter().cloned().collect()
            );
            std::fs::set_permissions(&projects, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    }

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[tokio::test]
    async fn a_folder_counts_as_open_unless_lsof_plainly_finds_nothing() {
        let f = fix();
        let dir = f.home.join(".example-state");
        std::fs::create_dir_all(&dir).unwrap();
        let within = Duration::from_secs(5);
        let nothing = script(&f.home, "none", "exit 1");
        assert!(!open_inside(&nothing, &dir, within).await);
        let found = script(&f.home, "found", "echo 4242");
        assert!(open_inside(&found, &dir, within).await);
        let failed = script(&f.home, "failed", "echo 'lsof: bad option' >&2; exit 1");
        assert!(open_inside(&failed, &dir, within).await);
        assert!(open_inside(&f.home.join("missing"), &dir, within).await);
        let slow = script(&f.home, "slow", "sleep 5; exit 1");
        assert!(open_inside(&slow, &dir, Duration::from_millis(200)).await);
        // The real one, when installed: a process working in the folder is seen.
        let lsof = find_lsof();
        if lsof.is_absolute() {
            let mut child = std::process::Command::new("sleep")
                .arg("10")
                .current_dir(&dir)
                .spawn()
                .unwrap();
            let seen = open_inside(&lsof, &dir, Duration::from_secs(20)).await;
            let _ = child.kill();
            let _ = child.wait();
            assert!(seen);
        }
    }

    #[test]
    fn carried_lists_folders_with_their_carried_files() {
        let deps = Deps {
            folders: vec![
                deps::Folder {
                    path: ".example-state".into(),
                    ..Default::default()
                },
                deps::Folder {
                    path: ".only-secrets".into(),
                    ..Default::default()
                },
            ],
            home_files: vec![".example-state/a".into(), ".example-state/b/c".into()],
            secret_files: vec![".only-secrets/key".into()],
            ..Default::default()
        };
        let c = Carried::of(&deps, now());
        assert_eq!(
            c.folders,
            [CarriedFolder {
                path: ".example-state".into(),
                files: vec!["a".into(), "b/c".into()]
            }]
        );
    }
}
