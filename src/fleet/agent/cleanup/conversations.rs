//! Claude Code's conversations (`<profile>/projects/`) of sessions that are gone: no list, job,
//! process or move knows them any more. First their subagents' conversations and the tool output
//! kept in files go, later the conversation itself. Their text is saved first ([`text`]),
//! compressed, under `<state dir>/conversation-text/`, for a year.
//!
//! Claude Code reads only its own plain files, so nothing is changed in place: a session that can
//! still be opened keeps every byte. Whatever can't be told keeps everything.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{bail, ensure, Context, Result};

use super::log::{Action, Decision};
use super::open_files::OpenFiles;
use super::{headroom, Live, PassReport};
use crate::fleet::agent::config::{CleanupConfig, CleanupMode};
use crate::fleet::proto::Cleanup;
use crate::util::human_bytes;

pub mod text;

pub const ID: &str = "conversations";

/// Below the agent's state folder: the saved text, and since when each session is gone.
pub const TEXT_DIR: &str = "conversation-text";
const GONE_FILE: &str = "conversations-gone.json";

/// A session is on no list for this long before anything of it goes: one that a listing left
/// out, or removed by mistake, is still there the next day.
const GONE_FOR: Duration = Duration::from_secs(86_400);

/// Between two passes at most this long counts towards that day.
const PAUSE: Duration = Duration::from_secs(2 * 3600);

/// So many sessions, or so much time, are saved before they are deleted.
const BATCH: usize = 25;
const BATCH_FOR: Duration = Duration::from_secs(20);

/// Saving text ends after this long; the next pass goes on.
const SAVE_FOR: Duration = Duration::from_secs(300);

/// The sessions of one profile that `claude agents` lists, by every id they go by.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listed {
    pub profile: PathBuf,
    pub ids: BTreeSet<String>,
}

pub struct Setup<'a> {
    pub state_dir: &'a Path,
    pub live: &'a dyn Live,
    pub now: SystemTime,
    pub dry_run: bool,
    pub save_for: Duration,
}

impl<'a> Setup<'a> {
    pub fn new(state_dir: &'a Path, live: &'a dyn Live, now: SystemTime, dry_run: bool) -> Self {
        Setup {
            state_dir,
            live,
            now,
            dry_run,
            save_for: SAVE_FOR,
        }
    }
}

/// Whether another one of `profiles` keeps its conversations in the same folder as `profile`, by a
/// link: its list may be unknown. `true` when that can't be told.
pub fn shared(profile: &Path, profiles: &[PathBuf]) -> bool {
    let real = |p: &Path| match p.join("projects").canonicalize() {
        Ok(p) => Ok(Some(p)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    };
    let Ok(mine) = real(profile) else { return true };
    let same = |o: &PathBuf| real(o).map_or(true, |o| o.is_some() && o == mine);
    profiles.iter().filter(|p| *p != profile).any(same)
}

/// A file as it was when its text was saved.
#[derive(Clone, Debug, PartialEq)]
struct Seen {
    path: PathBuf,
    len: u64,
    written: SystemTime,
}

/// A conversation under `projects/<project>/`: `<id>.jsonl` and what is in `<id>/`.
#[derive(Clone, Debug, PartialEq)]
struct Session {
    id: String,
    /// `projects/<project>`.
    project: PathBuf,
    files: Vec<Seen>,
}

/// How much of a session goes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Part {
    /// Its subagents' conversations and the tool output in files.
    Extras,
    All,
}

const EXTRAS: [&str; 2] = ["subagents", "tool-results"];

impl Session {
    fn transcript(&self) -> PathBuf {
        self.project.join(format!("{}.jsonl", self.id))
    }

    fn folder(&self) -> PathBuf {
        self.project.join(&self.id)
    }

    fn written(&self) -> Option<SystemTime> {
        self.files.iter().map(|f| f.written).max()
    }

    /// The paths that go with `part`, the conversation last: without it the rest is nobody's.
    fn targets(&self, part: Part) -> Vec<PathBuf> {
        let all = match part {
            Part::Extras => EXTRAS.iter().map(|e| self.folder().join(e)).collect(),
            Part::All => vec![self.folder(), self.transcript()],
        };
        all.into_iter()
            .filter(|p: &PathBuf| p.symlink_metadata().is_ok())
            .collect()
    }

    /// A process names it, or has it open.
    fn used(&self, part: Part, named: &BTreeSet<String>, open: &OpenFiles) -> bool {
        let mut paths = self.targets(part);
        paths.extend(Some(self.transcript()).filter(|t| t.exists()));
        named.contains(&self.id) || paths.iter().any(|p| headroom::is_open(p, open))
    }

    fn files_of(&self, part: Part) -> Vec<Seen> {
        let targets = self.targets(part);
        let goes = |f: &&Seen| targets.iter().any(|t| f.path.starts_with(t));
        self.files.iter().filter(goes).cloned().collect()
    }
}

/// Run the cleaner as `[cleanup]` says.
pub fn run(policy: &CleanupConfig, cx: &Setup<'_>, report: &mut PassReport) {
    let mode = policy.mode_of(ID);
    if mode == CleanupMode::Off {
        return;
    }
    let dry = cx.dry_run || mode == CleanupMode::Report;
    let mut tally = Tally::default();
    if let Err(e) = clean(policy, cx, dry, &mut tally) {
        report.errors.push(format!("conversations: {e:#}"));
    }
    if !dry && policy.conversation_text_days > 0 {
        let keep = days(policy.conversation_text_days);
        forget(&cx.state_dir.join(TEXT_DIR), cx.now, keep);
    }
    tally.report(report);
}

fn days(n: u64) -> Duration {
    Duration::from_secs(n.saturating_mul(86_400))
}

/// Since when each session is on no list, as far as passes looked.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Gone {
    /// When a pass last looked (Unix milliseconds).
    looked: u64,
    since: BTreeMap<String, u64>,
}

impl Gone {
    /// Time in which nobody looked (the machine slept, the cleaner was off) doesn't count, but for
    /// `most`: a session may have been on the list all the while.
    fn read(path: &Path, now: u64, most: Duration) -> Gone {
        let mut gone: Gone = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let most = u64::try_from(most.as_millis()).unwrap_or(u64::MAX);
        let unseen = now.saturating_sub(gone.looked).saturating_sub(most);
        for s in gone.since.values_mut() {
            *s = s.saturating_add(unseen);
        }
        gone.looked = now;
        gone
    }
}

/// `dry` deletes nothing, and a `cx.dry_run` doesn't write down what is gone either.
fn clean(policy: &CleanupConfig, cx: &Setup<'_>, dry: bool, tally: &mut Tally) -> Result<()> {
    let Some(listed) = cx.live.listed() else {
        bail!("kept: the sessions are unknown");
    };
    // 0 keeps them.
    let after = |n: u64| (n > 0).then(|| days(n));
    let extras_after = after(policy.conversation_extras_days);
    let all_after = after(policy.conversation_days);
    // What goes of a session next, and when: its bytes matter only to who asks with a dry run.
    let next = |s: &Session| {
        let extras = extras_after.filter(|_| !s.targets(Part::Extras).is_empty());
        let (part, after) = match extras {
            Some(a) => (Part::Extras, a),
            None => (Part::All, all_after?),
        };
        let bytes = s.files_of(part).iter().map(|f| f.len).sum();
        Some((s.written()?.checked_add(after)?, bytes))
    };
    let gone_file = cx.state_dir.join(GONE_FILE);
    let now_ms = ms(cx.now);
    let pause = Duration::from_secs(policy.interval_minutes.saturating_mul(120));
    let mut gone = Gone::read(&gone_file, now_ms, pause.max(PAUSE));
    let mut go: Vec<(PathBuf, Session, Part)> = Vec::new();
    let mut found = BTreeSet::new();
    for l in &listed {
        let known = Known::of(l, cx.state_dir)?;
        for s in sessions(&l.profile)? {
            if known.has(&s) {
                gone.since.remove(&s.id);
                tally.keep(&l.profile, "on a list", 0);
                continue;
            }
            found.insert(s.id.clone());
            let since = *gone.since.entry(s.id.clone()).or_insert(now_ms);
            let quiet = s
                .written()
                .and_then(|w| cx.now.duration_since(w).ok())
                .unwrap_or_default();
            let part = if all_after.is_some_and(|a| quiet >= a) {
                Part::All
            } else if extras_after.is_some_and(|a| quiet >= a) {
                Part::Extras
            } else {
                tally.wait(&l.profile, "not old enough", next(&s), cx.dry_run);
                continue;
            };
            let targets = s.targets(part);
            if targets.is_empty() {
                let why = "only the conversation is left";
                tally.wait(&l.profile, why, next(&s), cx.dry_run);
            } else if Duration::from_millis(now_ms.saturating_sub(since)) < GONE_FOR {
                tally.keep(&l.profile, "on no list for less than a day", size(&targets));
            } else {
                go.push((l.profile.clone(), s, part));
            }
        }
    }
    if !cx.dry_run {
        // One in a profile that lists nothing now starts its day again.
        gone.since.retain(|id, _| found.contains(id));
        // Without this file no session is ever gone for a day.
        crate::fsutil::atomic_write(&gone_file, &serde_json::to_vec(&gone)?, 0o600)
            .with_context(|| format!("writing {}", gone_file.display()))?;
    }
    if dry {
        for (profile, s, part) in &go {
            let bytes = size(&s.targets(*part));
            tally.add(profile, *part, Action::WouldRemove, bytes);
        }
        return Ok(());
    }
    if go.is_empty() {
        return Ok(());
    }

    // What is in use now isn't worth saving.
    let (named, open) = in_use(cx.live)?;
    go.retain(|(profile, s, part)| {
        let used = s.used(*part, &named, &open);
        if used {
            tally.keep(profile, "in use", 0);
        }
        !used
    });
    // Saving takes a while, so what was saved is looked at again before it goes, a few at a time:
    // that look mustn't be old either.
    let began = Instant::now();
    let mut go = go.into_iter().peekable();
    while go.peek().is_some() {
        if began.elapsed() >= cx.save_for {
            for (profile, ..) in go {
                tally.keep(&profile, "waits for the next pass", 0);
            }
            break;
        }
        let batch = Instant::now();
        let mut saved = Vec::new();
        while saved.len() < BATCH && batch.elapsed() < BATCH_FOR {
            let Some((profile, s, part)) = go.next() else {
                break;
            };
            match save(&s, part, &text_folder(cx.state_dir, &profile, &s.project)) {
                Ok(bytes) => saved.push((profile, s, part, bytes)),
                Err(e) => tally.fail(&profile, format!("saving its text failed: {e:#}")),
            }
        }
        remove_saved(saved, cx, tally)?;
    }
    Ok(())
}

/// Delete what was saved and is still as it was, in use by nobody.
fn remove_saved(
    saved: Vec<(PathBuf, Session, Part, u64)>,
    cx: &Setup<'_>,
    tally: &mut Tally,
) -> Result<()> {
    if saved.is_empty() {
        return Ok(());
    }
    let listed = cx.live.listed().context("kept: the sessions are unknown")?;
    let (named, open) = in_use(cx.live)?;
    let mut known: HashMap<&Path, Known> = HashMap::new();
    for l in &listed {
        known.insert(&l.profile, Known::of(l, cx.state_dir)?);
    }
    for (profile, s, part, text_bytes) in saved {
        if known.get(profile.as_path()).is_none_or(|k| k.has(&s))
            || s.used(part, &named, &open)
            || read_session(&s.project, &s.id).as_ref() != Some(&s)
        {
            tally.keep(&profile, "used again meanwhile", 0);
            continue;
        }
        let targets = s.targets(part);
        let bytes = size(&targets);
        match targets.iter().try_for_each(|t| remove(t)) {
            Ok(()) => {
                let freed = bytes.saturating_sub(text_bytes);
                tracing::info!(session = %s.id, ?part, freed, "cleanup: old conversation, text kept");
                tally.add(&profile, part, Action::Removed, freed);
            }
            Err(e) => tally.fail(&profile, format!("{e}")),
        }
    }
    Ok(())
}

/// The sessions that running processes name, and what those have open.
fn in_use(live: &dyn Live) -> Result<(BTreeSet<String>, OpenFiles)> {
    let commands = live.commands().context("kept: the processes are unknown")?;
    let open = live.open().context("kept: open files are unknown")?;
    let mut named = BTreeSet::new();
    for c in &commands {
        ids_in(c.as_bytes(), &mut named);
    }
    Ok((named, open))
}

fn ms(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn size(paths: &[PathBuf]) -> u64 {
    paths.iter().map(|p| super::dir_size(p)).sum()
}

fn remove(path: &Path) -> std::io::Result<()> {
    match path.symlink_metadata()?.is_dir() {
        true => std::fs::remove_dir_all(path),
        false => std::fs::remove_file(path),
    }
}

/// The ids that still belong to somebody: listed ones, and those that a job, a running session or
/// a move of the last week names.
struct Known {
    ids: BTreeSet<String>,
    /// Jobs' folders, named by the start of their first session's id.
    jobs: Vec<String>,
    /// Both ids of the jobs whose session got a new one (a `/clear`, a resume, a compaction). It
    /// may have had others between them that nothing names, so all beside them stays.
    changed: Vec<String>,
}

impl Known {
    /// An error when any of it can't be read.
    fn of(listed: &Listed, state_dir: &Path) -> Result<Known> {
        let mut ids = listed.ids.clone();
        let mut jobs = Vec::new();
        let mut changed = Vec::new();
        for job in entries(&listed.profile.join("jobs"))? {
            if job.is_dir() {
                jobs.extend(job.file_name().map(|n| n.to_string_lossy().into_owned()));
                named_in_files(&job, 0, &mut ids)?;
                changed.extend(changed_ids(&job.join("state.json"))?);
            }
        }
        for dir in ["sessions", "daemon"] {
            named_in_files(&listed.profile.join(dir), 0, &mut ids)?;
        }
        named_in_files(&state_dir.join("moves"), 2, &mut ids)?;
        jobs.retain(|j| j.len() >= 8);
        Ok(Known { ids, jobs, changed })
    }

    fn has(&self, s: &Session) -> bool {
        self.ids.contains(&s.id)
            || self.jobs.iter().any(|j| s.id.starts_with(j.as_str()))
            || self.changed.iter().any(|id| {
                let beside = s.project.join(id);
                beside.exists() || beside.with_extension("jsonl").exists()
            })
    }
}

/// The first and the current id of a job's session, when they differ.
fn changed_ids(state: &Path) -> Result<Vec<String>> {
    let text = match std::fs::read(state) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", state.display())),
    };
    let v: serde_json::Value =
        serde_json::from_slice(&text).with_context(|| format!("reading {}", state.display()))?;
    let ids: BTreeSet<&str> = ["sessionId", "resumeSessionId"]
        .iter()
        .filter_map(|k| v[k].as_str())
        .collect();
    Ok(match ids.len() {
        2 => ids.into_iter().map(str::to_owned).collect(),
        _ => Vec::new(),
    })
}

/// What is in `dir`; nothing when it doesn't exist.
fn entries(dir: &Path) -> Result<Vec<PathBuf>> {
    super::live::entries(dir).with_context(|| format!("reading {}", dir.display()))
}

/// Every session id in the JSON files of `dir`, `deeper` levels down.
fn named_in_files(dir: &Path, deeper: usize, out: &mut BTreeSet<String>) -> Result<()> {
    for p in entries(dir)? {
        if p.is_dir() {
            if deeper > 0 && !p.is_symlink() {
                named_in_files(&p, deeper - 1, out)?;
            }
        } else if p.extension().is_some_and(|x| x == "json") {
            match std::fs::read(&p) {
                Ok(text) => ids_in(&text, out),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("reading {}", p.display())),
            }
        }
    }
    Ok(())
}

fn is_id(b: &[u8]) -> bool {
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_digit() || (b'a'..=b'f').contains(c),
        })
}

fn ids_in(text: &[u8], out: &mut BTreeSet<String>) {
    for at in memchr::memchr_iter(b'-', text) {
        let id = at.checked_sub(8).and_then(|from| text.get(from..from + 36));
        if let Some(id) = id.filter(|id| is_id(id)) {
            out.insert(String::from_utf8_lossy(id).into_owned());
        }
    }
}

/// Every conversation of `profile`. Folders that aren't a session's (`memory`) aren't looked at.
fn sessions(profile: &Path) -> Result<Vec<Session>> {
    let mut out = Vec::new();
    for project in entries(&profile.join("projects"))? {
        if project.is_symlink() || !project.is_dir() {
            continue;
        }
        let mut ids = BTreeSet::new();
        for e in entries(&project)? {
            let name = e.file_name().unwrap_or_default().to_string_lossy();
            let id = name.strip_suffix(".jsonl").unwrap_or(&name);
            if is_id(id.as_bytes()) {
                ids.insert(id.to_owned());
            }
        }
        // One with a link in the place of its folder or file, or that can't be read, stays.
        out.extend(ids.iter().filter_map(|id| read_session(&project, id)));
    }
    Ok(out)
}

fn read_session(project: &Path, id: &str) -> Option<Session> {
    let mut s = Session {
        id: id.to_owned(),
        project: project.to_path_buf(),
        files: Vec::new(),
    };
    let mut dirs = Vec::new();
    for top in [s.transcript(), s.folder()] {
        match top.symlink_metadata() {
            Ok(m) if m.is_dir() => dirs.push(top),
            Ok(m) if m.is_file() => s.files.push(seen(top, &m)?),
            Ok(_) => return None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).ok()? {
            let p = e.ok()?.path();
            let m = p.symlink_metadata().ok()?;
            match m.is_dir() {
                true => dirs.push(p),
                false => s.files.push(seen(p, &m)?),
            }
        }
    }
    s.files.sort_by(|a, b| a.path.cmp(&b.path));
    Some(s)
}

fn seen(path: PathBuf, m: &std::fs::Metadata) -> Option<Seen> {
    Some(Seen {
        path,
        len: m.size(),
        written: m.modified().ok()?,
    })
}

/// Where the text of the conversations in `project` goes: the folders keep their names.
fn text_folder(state_dir: &Path, profile: &Path, project: &Path) -> PathBuf {
    let name = |p: &Path| p.file_name().unwrap_or_default().to_owned();
    let profile = name(profile).to_string_lossy().replace('.', "");
    state_dir.join(TEXT_DIR).join(profile).join(name(project))
}

/// Save the text of `part` of `s` under `into`: each conversation in a file of its own, and the
/// rest (tool output, what a subagent was for) in one. The bytes it takes.
fn save(s: &Session, part: Part, into: &Path) -> Result<u64> {
    let mut total = 0;
    let mut rest = Vec::new();
    for f in s.files_of(part) {
        let rel = f.path.strip_prefix(&s.project)?;
        if f.path.extension().is_none_or(|x| x != "jsonl") || f.path.is_symlink() {
            rest.push(f);
            continue;
        }
        let mut shortener = text::Shortener::default();
        let from = BufReader::with_capacity(1 << 20, File::open(&f.path)?);
        total += write(&into.join(rel), |out| {
            let mut from = from;
            let mut line = Vec::new();
            let mut n = 0;
            while from.read_until(b'\n', &mut line)? > 0 {
                if let Some(l) = shortener.line(&line) {
                    writeln!(out, "{l}")?;
                    n += 1;
                }
                line.clear();
            }
            Ok(n)
        })?;
    }
    if !rest.is_empty() {
        total += write(&into.join(&s.id).join("files.jsonl"), |out| {
            for f in &rest {
                let mut l = serde_json::json!({
                    "file": f.path.strip_prefix(s.folder())?.to_string_lossy(),
                    "bytes": f.len,
                });
                if !f.path.is_symlink() {
                    if let Some(t) = text::of_file(&f.path)? {
                        l["text"] = t.into();
                    }
                }
                writeln!(out, "{l}")?;
            }
            Ok(rest.len())
        })?;
    }
    Ok(total)
}

/// Write `<path>.gz` with what `fill` writes, which answers its number of lines, and read it back
/// before it counts. Text saved earlier under that name stays: the new one gets a number.
fn write(path: &Path, fill: impl FnOnce(&mut dyn Write) -> Result<usize>) -> Result<u64> {
    let dir = path.parent().context("no folder")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let filled = (|| {
        let _ = std::fs::remove_file(&tmp);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let gz = flate2::write::GzEncoder::new(BufWriter::new(file), flate2::Compression::new(6));
        let mut gz = BufWriter::with_capacity(1 << 16, gz);
        let lines = fill(&mut gz)?;
        let file = gz
            .into_inner()
            .map_err(|e| e.into_error())?
            .finish()?
            .into_inner()
            .map_err(|e| e.into_error())?;
        file.sync_all()?;
        let back = BufReader::new(flate2::read::GzDecoder::new(File::open(&tmp)?));
        let mut read = 0;
        for l in back.split(b'\n') {
            l?;
            read += 1;
        }
        ensure!(read == lines, "read back {read} of {lines} lines");
        for n in 1.. {
            let to = dir.join(match n {
                1 => format!("{name}.gz"),
                n => format!("{name}.{n}.gz"),
            });
            if !to.try_exists()? {
                std::fs::rename(&tmp, &to)?;
                File::open(dir)?.sync_all()?;
                return Ok(to);
            }
            // A pass that saved it and got no further.
            if same(&tmp, &to)? {
                std::fs::remove_file(&tmp)?;
                return Ok(to);
            }
        }
        unreachable!("a free name")
    })();
    if filled.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(super::dir_size(&filled?))
}

fn same(a: &Path, b: &Path) -> std::io::Result<bool> {
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let read = |p: &Path| -> std::io::Result<Vec<u8>> {
        let mut v = Vec::new();
        File::open(p)?.read_to_end(&mut v)?;
        Ok(v)
    };
    Ok(read(a)? == read(b)?)
}

/// Delete the text saved longer than `keep` ago, and the folders that
/// leaves empty.
fn forget(dir: &Path, now: SystemTime, keep: Duration) {
    for p in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = p.path();
        let Ok(m) = p.symlink_metadata() else {
            continue;
        };
        if m.is_dir() {
            forget(&p, now, keep);
            // Only an empty one goes.
            let _ = std::fs::remove_dir(&p);
        } else if m
            .modified()
            .is_ok_and(|w| now.duration_since(w).is_ok_and(|d| d > keep))
        {
            let _ = std::fs::remove_file(&p);
        }
    }
}

/// What was done, counted per profile and reason: a profile holds thousands of conversations.
#[derive(Default)]
struct Tally(BTreeMap<(PathBuf, u8, String), Count>);

struct Count {
    action: Action,
    sessions: u32,
    bytes: u64,
    /// When the first and the last of them go, for a dry run.
    due: Option<(SystemTime, SystemTime)>,
}

impl Tally {
    fn count(&mut self, profile: &Path, order: u8, action: Action, why: String, bytes: u64) {
        let key = (profile.join("projects"), order, why);
        let e = self.0.entry(key).or_insert(Count {
            action,
            sessions: 0,
            bytes: 0,
            due: None,
        });
        e.sessions += 1;
        e.bytes = e.bytes.saturating_add(bytes);
    }

    fn keep(&mut self, profile: &Path, why: &str, bytes: u64) {
        self.count(profile, 2, Action::Kept, why.to_owned(), bytes);
    }

    /// Kept until `next`, when that is known: its time and what it frees. Said in a dry run only, as the
    /// dates would make every pass's line in the log another one.
    fn wait(&mut self, profile: &Path, why: &str, next: Option<(SystemTime, u64)>, say: bool) {
        let Some((at, bytes)) = next.filter(|_| say) else {
            return self.keep(profile, why, 0);
        };
        self.keep(profile, why, bytes);
        let key = (profile.join("projects"), 2, why.to_owned());
        if let Some(c) = self.0.get_mut(&key) {
            let (first, last) = c.due.unwrap_or((at, at));
            c.due = Some((first.min(at), last.max(at)));
        }
    }

    fn fail(&mut self, profile: &Path, why: String) {
        self.count(profile, 1, Action::Failed, why, 0);
    }

    fn add(&mut self, profile: &Path, part: Part, action: Action, bytes: u64) {
        let why = match part {
            Part::Extras => "subagents and tool output of a session that is gone, text kept",
            Part::All => "conversation of a session that is gone, text kept",
        };
        self.count(profile, 0, action, why.to_owned(), bytes);
    }

    fn report(self, report: &mut PassReport) {
        for ((target, _, mut why), count) in self.0 {
            if let Some((first, last)) = count.due {
                let day = |t: SystemTime| time::OffsetDateTime::from(t).date();
                why.push_str(&match (day(first), day(last)) {
                    (a, b) if a == b => format!(", goes on {a}"),
                    (a, b) => format!(", goes between {a} and {b}"),
                });
            }
            let (action, n, bytes) = (count.action, count.sessions, count.bytes);
            let (at, target) = (crate::util::now_ms(), target.to_string_lossy().into_owned());
            match action {
                Action::Removed => report.removed.push(Cleanup {
                    at,
                    path: target.clone(),
                    bytes,
                    reason: format!("{n} sessions: {why}"),
                }),
                Action::Failed => report
                    .errors
                    .push(format!("{target}: {n} conversations: {why}")),
                _ => {}
            }
            report.decisions.push(Decision {
                at,
                cleaner: ID.into(),
                target,
                bytes: (bytes > 0).then_some(bytes),
                count: Some(n),
                action,
                why: vec![why],
            });
        }
    }
}

/// Lines for people.
pub(super) fn describe(ds: &[Decision]) -> Vec<String> {
    let of_mine = ds.iter().filter(|d| d.cleaner == ID);
    of_mine
        .map(|d| {
            let (n, why) = (d.count.unwrap_or(1), d.why.join(", "));
            let size = d
                .bytes
                .map(|b| format!(", {}", human_bytes(b, false)))
                .unwrap_or_default();
            let verb = match d.action {
                Action::Kept => "keep         ",
                Action::Removed => "removed      ",
                Action::Failed => "failed       ",
                _ => "would remove ",
            };
            format!("{verb} {}  [{n} sessions{size}]: {why}", d.target)
        })
        .collect()
}

#[cfg(test)]
mod tests;
