//! Which worktrees some session still has, also when it works from another folder: a session in
//! the main checkout that made one and uses it by its path, and sessions of a Claude Code
//! profile this agent doesn't serve. A worktree no session has goes without its long idle wait,
//! so whatever can't be read makes every worktree count as claimed.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{BufRead, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

/// Where Claude Code makes worktrees, as a path in a transcript names it.
const FOLDER: &[u8] = b".claude/worktrees/";

/// A conversation of a profile the agent doesn't serve counts as a session for this long after
/// it was last written: nobody lists those.
const UNSERVED_FOR: Duration = Duration::from_secs(7 * 86_400);

/// Names of worktrees in a `.claude/worktrees/` (whatever the project: one name too many only
/// keeps more).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Claims(pub BTreeSet<String>);

impl Claims {
    /// A session has the worktree at `path`. Always for one that isn't in Claude's folder.
    pub fn has(&self, path: &Path) -> bool {
        match name_of(path) {
            Some(n) => self.0.contains(&n),
            None => true,
        }
    }
}

/// The folder name after the last `.claude/worktrees/` in `path`.
fn name_of(path: &Path) -> Option<String> {
    let mut names = BTreeSet::new();
    named_in(path.to_str()?.as_bytes(), &mut names);
    let text = path.to_str()?;
    let at = text.rfind(std::str::from_utf8(FOLDER).ok()?)?;
    let name = text[at + FOLDER.len()..].split('/').next()?;
    // One a transcript can't be searched for counts as claimed.
    names.contains(name).then(|| name.to_owned())
}

/// Every name after `.claude/worktrees/` in `text`, up to a character that ends a path.
fn named_in(text: &[u8], out: &mut BTreeSet<String>) {
    for at in memchr::memmem::find_iter(text, FOLDER) {
        let rest = &text[at + FOLDER.len()..];
        let end = rest
            .iter()
            .position(|b| !(b.is_ascii_alphanumeric() || b"-_.+@#=~".contains(b)))
            .unwrap_or(rest.len());
        if let (1.., Ok(name)) = (end, std::str::from_utf8(&rest[..end])) {
            out.insert(name.to_owned());
            // At the end of a sentence.
            out.insert(name.trim_end_matches('.').to_owned());
        }
    }
}

/// What was read of a transcript so far.
#[derive(Clone, Default)]
struct Read {
    upto: u64,
    names: BTreeSet<String>,
}

/// Transcripts only grow: each pass reads what is new in them.
static READ: Mutex<Option<HashMap<PathBuf, Read>>> = Mutex::new(None);

fn names_in(path: &Path) -> std::io::Result<BTreeSet<String>> {
    let known = READ
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_default()
        .get(path)
        .cloned()
        .unwrap_or_default();
    let mut f = std::fs::File::open(path)?;
    let mut read = if f.metadata()?.len() < known.upto {
        Read::default()
    } else {
        known
    };
    f.seek(SeekFrom::Start(read.upto))?;
    let mut f = std::io::BufReader::with_capacity(1 << 20, f);
    let mut names = read.names.clone();
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = f.read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        named_in(&line, &mut names);
        // A line still being written is read again.
        if line.ends_with(b"\n") {
            read.upto += n as u64;
            read.names.clone_from(&names);
        }
    }
    READ.lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_default()
        .insert(path.to_path_buf(), read);
    Ok(names)
}

/// The worktrees named in the conversations of the sessions `listed` (their ids) of the
/// `served` profiles, and in the jobs and newer conversations of the `unserved` ones. `None`
/// when any of it can't be read. Blocking.
pub fn find(
    served: &[PathBuf],
    listed: &HashSet<String>,
    unserved: &[PathBuf],
    now: SystemTime,
) -> Option<Claims> {
    let mut names = BTreeSet::new();
    for dir in served {
        // A job also names its worktree, and the ids its session had before (`/clear`, a resume).
        let jobs = jobs(dir)?;
        for job in &jobs {
            named_in(job.as_bytes(), &mut names);
        }
        for (path, _) in transcripts(dir)? {
            let id = path.file_stem()?.to_string_lossy();
            if listed.contains(id.as_ref()) || jobs.iter().any(|j| j.contains(id.as_ref())) {
                names.extend(names_in(&path).ok()?);
            }
        }
    }
    for dir in unserved {
        for (path, written) in transcripts(dir)? {
            if now.duration_since(written).unwrap_or_default() <= UNSERVED_FOR {
                names.extend(names_in(&path).ok()?);
            }
        }
        for job in jobs(dir)? {
            named_in(job.as_bytes(), &mut names);
        }
    }
    Some(Claims(names))
}

/// What is in `dir`; nothing when it doesn't exist, `None` when it can't be read.
fn entries(dir: &Path) -> Option<Vec<PathBuf>> {
    match std::fs::read_dir(dir) {
        Ok(rd) => rd.map(|e| Some(e.ok()?.path())).collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Vec::new()),
        Err(_) => None,
    }
}

/// The state files of a profile's background sessions.
fn jobs(profile: &Path) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for job in entries(&profile.join("jobs"))? {
        match std::fs::read(job.join("state.json")) {
            Ok(text) => out.push(String::from_utf8_lossy(&text).into_owned()),
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) => {}
            Err(_) => return None,
        }
    }
    Some(out)
}

/// The conversations under a profile's `projects/`, with when each was last written.
fn transcripts(profile: &Path) -> Option<Vec<(PathBuf, SystemTime)>> {
    let mut out = Vec::new();
    for project in entries(&profile.join("projects"))? {
        if !project.is_dir() {
            continue;
        }
        for f in entries(&project)? {
            if f.extension().is_some_and(|e| e == "jsonl") {
                // One deleted just now holds nothing.
                match std::fs::metadata(&f) {
                    Ok(m) => out.push((f, m.modified().ok()?)),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return None,
                }
            }
        }
    }
    Some(out)
}

/// The Claude Code profiles in `home` (`~/.claude`, `~/.claude-*`) that aren't `served`. `None`
/// when the home folder can't be read.
pub fn unserved(home: &Path, served: &[PathBuf]) -> Option<Vec<PathBuf>> {
    let real = |p: &PathBuf| p.canonicalize().unwrap_or_else(|_| p.clone());
    let served: Vec<PathBuf> = served.iter().map(real).collect();
    let mut out = entries(home)?;
    out.retain(|p| {
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        (name == ".claude" || name.starts_with(".claude-"))
            && p.is_dir()
            && !served.contains(&real(p))
    });
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn put(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn wt(name: &str) -> PathBuf {
        Path::new("/r/app/.claude/worktrees").join(name)
    }

    #[test]
    fn a_listed_sessions_conversation_claims_the_worktrees_it_names() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(".claude");
        let t = p.join("projects/-r-app/s1.jsonl");
        put(
            &t,
            "{\"cwd\":\"/r/app\",\"command\":\"git -C /r/app/.claude/worktrees/one status\"}\n\
             {\"text\":\"see .claude/worktrees/two.\"}\n",
        );
        put(
            &p.join("projects/-r-app/old.jsonl"),
            "{\"cwd\":\"/r/app/.claude/worktrees/left\"}\n",
        );
        let listed = HashSet::from(["s1".to_owned()]);
        let look = || find(std::slice::from_ref(&p), &listed, &[], SystemTime::now()).unwrap();
        let c = look();
        assert!(c.has(&wt("one")) && c.has(&wt("one/sub")) && c.has(&wt("two")));
        // Only a session that is gone named it. Once a job says it was its session, it counts.
        assert!(!c.has(&wt("left")) && !c.has(&wt("on")));
        put(
            &p.join("jobs/abc/state.json"),
            "{\"resumeSessionId\":\"old\"}",
        );
        assert!(look().has(&wt("left")));
        // Not one of Claude's, or a name that can't be told from the text around it.
        assert!(c.has(Path::new("/r/app-2")) && c.has(&wt("with space")));
        // What was added since, a line half written too.
        let mut f = std::fs::OpenOptions::new().append(true).open(&t).unwrap();
        write!(f, "{{\"cwd\":\"/r/app/.claude/worktrees/thr").unwrap();
        assert!(!look().has(&wt("three")));
        writeln!(f, "ee\"}}").unwrap();
        assert!(look().has(&wt("three")) && look().has(&wt("one")));
    }

    #[test]
    fn a_profile_nobody_serves_claims_by_its_jobs_and_newer_conversations() {
        let d = tempfile::tempdir().unwrap();
        let (served, other) = (d.path().join(".claude-a"), d.path().join(".claude-b"));
        put(
            &other.join("jobs/abc/state.json"),
            "{\"worktreePath\":\"/r/app/.claude/worktrees/asleep\"}",
        );
        put(&other.join("jobs/pins.json"), "[]");
        let new = other.join("projects/-x/n.jsonl");
        put(&new, "{\"cwd\":\"/r/app/.claude/worktrees/new\"}\n");
        let old = other.join("projects/-x/o.jsonl");
        put(&old, "{\"cwd\":\"/r/app/.claude/worktrees/old\"}\n");
        let month = SystemTime::now() - Duration::from_secs(30 * 86_400);
        filetime::set_file_mtime(&old, month.into()).unwrap();
        std::fs::create_dir(&served).unwrap();
        put(&d.path().join(".claude.json"), "{}");
        let others = unserved(d.path(), std::slice::from_ref(&served)).unwrap();
        assert_eq!(others, std::slice::from_ref(&other));
        let c = find(&[served], &HashSet::new(), &others, SystemTime::now()).unwrap();
        assert!(c.has(&wt("asleep")) && c.has(&wt("new")) && !c.has(&wt("old")));
    }

    #[test]
    fn what_cannot_be_read_is_unknown() {
        let d = tempfile::tempdir().unwrap();
        // `projects` is a file: listing it fails with something else than "not there".
        put(&d.path().join(".claude/projects"), "");
        let p = [d.path().join(".claude")];
        assert_eq!(find(&p, &HashSet::new(), &[], SystemTime::now()), None);
        assert_eq!(find(&[], &HashSet::new(), &p, SystemTime::now()), None);
    }
}
