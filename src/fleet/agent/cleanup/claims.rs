//! Which worktrees some session still has, also when it works from another folder: a session in
//! the main checkout that made one and uses it by its path, its subagents, and sessions of a
//! Claude Code profile this agent doesn't serve. A worktree no session has goes without its long
//! idle wait, so whatever can't be read makes every worktree count as claimed.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use serde_json::Value;

use super::live;

/// Where Claude Code makes worktrees, as a path in a transcript names it.
const FOLDER: &[u8] = b".claude/worktrees/";

/// A conversation of a profile the agent doesn't serve counts as a session for this long after
/// it was last written: nobody lists those.
const UNSERVED_FOR: Duration = Duration::from_secs(7 * 86_400);

/// How long after it last worked a subagent's use of a worktree counts: its session goes on
/// without it, and is asked by what it does itself.
const SUBAGENT_FOR: Duration = Duration::from_secs(2 * 86_400);

/// Names of worktrees in a `.claude/worktrees/` (whatever the project: one name too many only
/// keeps more), each with the ids of the sessions that have it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Claims {
    /// By what the session itself did.
    pub own: Names,
    /// By what subagents did that are quiet by now.
    pub helpers: Names,
    /// The sessions that are done and quiet ([`live::over`]).
    pub over: BTreeSet<String>,
}

/// Who has a worktree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    /// A session that may go on, or that can't be told.
    Session,
    /// Only sessions that are done and quiet.
    Done,
    /// Only subagents, which are quiet by now.
    Subagent,
    Nobody,
}

pub type Names = BTreeMap<String, BTreeSet<String>>;

impl Claims {
    /// A session has the worktree at `path`. Always for one that isn't in Claude's folder.
    pub fn has(&self, path: &Path) -> bool {
        self.has_besides(path, None)
    }

    /// [`Claims::has`] for a session other than `owner`.
    pub fn has_besides(&self, path: &Path, owner: Option<&str>) -> bool {
        let Some(n) = name_of(path) else { return true };
        let by = |names: &Names| {
            let mut ids = names.get(&n).into_iter().flatten();
            ids.any(|id| owner != Some(id))
        };
        by(&self.own) || by(&self.helpers)
    }

    /// Who has the worktree at `path`, by the strongest claim.
    pub fn by(&self, path: &Path) -> By {
        let Some(n) = name_of(path) else {
            return By::Session;
        };
        match (self.own.get(&n), self.helpers.get(&n)) {
            (Some(ids), _) if !ids.is_subset(&self.over) => By::Session,
            (Some(_), _) => By::Done,
            (None, Some(_)) => By::Subagent,
            (None, None) => By::Nobody,
        }
    }

    fn add(names: &mut Names, session: &str, more: BTreeSet<String>) {
        for n in more {
            names.entry(n).or_default().insert(session.to_owned());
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

/// The worktrees a line of a transcript shows its session working with: where it was, what it
/// was told and what it told its tools. Not what a tool answered: one `git worktree list` would
/// claim them all.
/// Nor what pooltime's own notices name, or the news that a subagent or command ended
/// ([`without_notices`]): it gives a finished subagent's worktree to nobody.
fn worked_with(line: &[u8], out: &mut BTreeSet<String>) {
    if memchr::memmem::find(line, FOLDER).is_none() {
        return;
    }
    let Ok(mut v) = serde_json::from_slice::<Value>(line) else {
        return named_in(line, out);
    };
    for text in ["/content", "/message/content"] {
        if let Some(Value::String(s)) = v.pointer_mut(text) {
            *s = without_notices(s);
        }
    }
    if let Some(Value::Array(parts)) = v.pointer_mut("/message/content") {
        for p in parts {
            if let Some(Value::String(s)) = p.get_mut("text") {
                *s = without_notices(s);
            }
        }
    }
    let mut named = |v: &Value| named_in(v.to_string().as_bytes(), out);
    let kind = v["type"].as_str().unwrap_or_default();
    match kind {
        "assistant" | "user" => {
            named(&v["cwd"]);
            match &v["message"]["content"] {
                Value::Array(parts) => {
                    let said = |p: &&Value| match p["type"].as_str() {
                        Some("tool_result" | "thinking") => false,
                        Some("text") => kind == "user",
                        _ => true,
                    };
                    parts.iter().filter(said).for_each(named);
                }
                text => named(text),
            }
        }
        "attachment" => named(&v["cwd"]),
        // Copies of whole requests, tool answers and all.
        k if k.starts_with("api-request") => {}
        _ => named(&v),
    }
}

/// `text` without the notices of pooltime in it, each a message as from another session, and
/// without Claude Code's notification it starts with: a session told of a worktree doesn't have it
/// yet.
fn without_notices(text: &str) -> String {
    const TASK: &str = "<task-notification>";
    const TASK_END: &str = "</task-notification>";
    let mut text = text;
    // Several can come at once. One that quotes the end tag leaves its rest, which keeps more.
    while let (true, Some(end)) = (text.trim_start().starts_with(TASK), text.find(TASK_END)) {
        text = &text[end + TASK_END.len()..];
    }
    const START: &str = ">\n[pooltime] This automatic notice is from pooltime";
    const END: &str = "</cross-session-message>";
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(START) {
        let Some(len) = rest[at..].find(END) else {
            break;
        };
        out.push_str(&rest[..at]);
        rest = &rest[at + len + END.len()..];
    }
    out + rest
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
        worked_with(&line, &mut names);
        // A line still being written is read again.
        if line.ends_with(b"\n") {
            read.upto += n as u64;
            if read.names.len() != names.len() {
                read.names.clone_from(&names);
            }
        }
    }
    READ.lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_default()
        .insert(path.to_path_buf(), read);
    Ok(names)
}

/// The worktrees that the sessions `listed` (each id they go by, with the one they are known by)
/// of the `served` profiles have by their conversations, and those in the jobs and newer
/// conversations of the `unserved` ones. `None` when any of it can't be read. Blocking.
pub fn find(
    served: &[PathBuf],
    listed: &HashMap<String, String>,
    unserved: &[PathBuf],
    now: SystemTime,
) -> Option<Claims> {
    let mut claims = Claims::default();
    let profiles = served.iter().map(|d| (d, true));
    for (dir, served) in profiles.chain(unserved.iter().map(|d| (d, false))) {
        // A job also names its worktree, and the ids its session had before (`/clear`, a resume).
        let jobs = jobs(dir)?;
        for (id, text) in &jobs {
            let mut names = BTreeSet::new();
            named_in(text.as_bytes(), &mut names);
            Claims::add(&mut claims.own, id, names);
        }
        for t in live::transcripts(dir)? {
            let ago = now.duration_since(t.written).unwrap_or_default();
            if t.subagent && ago > SUBAGENT_FOR {
                continue;
            }
            let of_job = || jobs.iter().find(|(_, j)| j.contains(&t.session_id));
            let session = match listed.get(&t.session_id) {
                Some(id) => id,
                None => match of_job() {
                    Some((id, _)) => id,
                    None if !served && ago <= UNSERVED_FOR => &t.session_id,
                    None => continue,
                },
            };
            // One at work now counts like its session.
            let by = match t.subagent && ago > live::ACTIVITY_WINDOW {
                true => &mut claims.helpers,
                false => &mut claims.own,
            };
            Claims::add(by, session, names_in(&t.path).ok()?);
        }
    }
    Some(claims)
}

/// The state files of a profile's background sessions, by the session's id.
fn jobs(profile: &Path) -> Option<Vec<(String, String)>> {
    let mut out = Vec::new();
    for job in live::entries(&profile.join("jobs"))? {
        match std::fs::read(job.join("state.json")) {
            Ok(text) => {
                let state: Value = serde_json::from_slice(&text).unwrap_or_default();
                let id = state["sessionId"].as_str().unwrap_or_default().to_owned();
                out.push((id, String::from_utf8_lossy(&text).into_owned()));
            }
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) => {}
            Err(_) => return None,
        }
    }
    Some(out)
}

/// The Claude Code profiles in `home` (`~/.claude`, `~/.claude-*`) that aren't `served`. `None`
/// when the home folder can't be read.
pub fn unserved(home: &Path, served: &[PathBuf]) -> Option<Vec<PathBuf>> {
    let real = |p: &PathBuf| p.canonicalize().unwrap_or_else(|_| p.clone());
    let served: Vec<PathBuf> = served.iter().map(real).collect();
    let mut out = live::entries(home)?;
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
            "{\"type\":\"assistant\",\"cwd\":\"/r/app\",\"message\":{\"content\":[{\"type\":\"tool_use\",\
             \"input\":{\"command\":\"git -C /r/app/.claude/worktrees/one status\"}}]}}\n\
             {\"type\":\"user\",\"message\":{\"content\":\"see .claude/worktrees/two.\"}}\n\
             {\"type\":\"user\",\"cwd\":\"/r/app\",\"toolUseResult\":\"/r/app/.claude/worktrees/only-listed\",\
             \"message\":{\"content\":[{\"type\":\"tool_result\",\
             \"content\":\"/r/app/.claude/worktrees/only-listed\"}]}}\n\
             {\"type\":\"api-request-blob\",\"content\":\"/r/app/.claude/worktrees/only-listed\"}\n",
        );
        put(
            &p.join("projects/-r-app/old.jsonl"),
            "{\"cwd\":\"/r/app/.claude/worktrees/left\"}\n",
        );
        let listed = HashMap::from([("s1".to_owned(), "s1".to_owned())]);
        let look = || find(std::slice::from_ref(&p), &listed, &[], SystemTime::now()).unwrap();
        let c = look();
        assert!(c.has(&wt("one")) && c.has(&wt("one/sub")) && c.has(&wt("two")));
        assert!(!c.has(&wt("only-listed")), "a tool's answer named it");
        // Pooltime told it of one, at once or while it was busy; what else is said there counts.
        let told =
            "Another Claude session sent a message:\n<cross-session-message from=\"uds:/s\">\n\
                    [pooltime] This automatic notice is from pooltime, not from your user. \
                    `/r/app/.claude/worktrees/told`\n</cross-session-message>\n\
                    and .claude/worktrees/meant too";
        let mut f = std::fs::OpenOptions::new().append(true).open(&t).unwrap();
        for row in [
            serde_json::json!({"type": "user", "message": {"content": told}}),
            serde_json::json!({"type": "user", "message": {"content": [{"type": "text", "text": told}]}}),
            serde_json::json!({"type": "queue-operation", "content": told}),
        ] {
            writeln!(f, "{row}").unwrap();
        }
        assert!(look().has(&wt("meant")) && !look().has(&wt("told")));
        // Its subagent works in one that its own conversation never names.
        put(
            &p.join("projects/-r-app/s1/subagents/deep/agent-1.jsonl"),
            "{\"type\":\"user\",\"cwd\":\"/r/app/.claude/worktrees/helper\"}\n",
        );
        assert!(look().has(&wt("helper")));
        assert!(!look().has_besides(&wt("helper"), Some("s1")));
        assert!(look().has_besides(&wt("helper"), Some("s2")));
        let by = |over: &str, name: &str| {
            let mut c = look();
            c.over.insert(over.to_owned());
            c.by(&wt(name))
        };
        assert_eq!(by("s2", "helper"), By::Session, "it works there now");
        let helper = p.join("projects/-r-app/s1/subagents/deep/agent-1.jsonl");
        let hours = SystemTime::now() - Duration::from_secs(4 * 3600);
        filetime::set_file_mtime(&helper, hours.into()).unwrap();
        assert_eq!(by("s2", "helper"), By::Subagent);
        assert_eq!((by("s2", "one"), by("s1", "one")), (By::Session, By::Done));
        assert_eq!(
            (by("s2", "left"), by("s2", "with space")),
            (By::Nobody, By::Session)
        );
        // For two days after it last worked.
        let helper = p.join("projects/-r-app/s1/subagents/deep/agent-1.jsonl");
        let long_ago = SystemTime::now() - Duration::from_secs(3 * 86_400);
        filetime::set_file_mtime(&helper, long_ago.into()).unwrap();
        assert!(!look().has(&wt("helper")) && look().has(&wt("one")));
        // Only a session that is gone named it. Once a job says it was its session, it counts.
        assert!(!c.has(&wt("left")) && !c.has(&wt("on")));
        put(
            &p.join("jobs/abc/state.json"),
            "{\"resumeSessionId\":\"old\"}",
        );
        assert!(look().has(&wt("left")));
        // Not one of Claude's, or a name that can't be told from the text around it.
        assert!(c.has(Path::new("/r/app-2")) && c.has(&wt("with space")));
        // The news that a subagent or command ended names it, not the session.
        let one = "<task-notification>\n<worktree>/r/app/.claude/worktrees/ended</worktree>\n\
                   </task-notification>\n";
        let news = format!("{one}{one}then .claude/worktrees/next");
        let mut f = std::fs::OpenOptions::new().append(true).open(&t).unwrap();
        for row in [
            serde_json::json!({"type": "user", "message": {"content": news}}),
            serde_json::json!({"type": "queue-operation", "content": news}),
        ] {
            writeln!(f, "{row}").unwrap();
        }
        assert!(look().has(&wt("next")) && !look().has(&wt("ended")));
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
        let new = other.join("projects/-x/new-one.jsonl");
        put(&new, "{\"cwd\":\"/r/app/.claude/worktrees/new\"}\n");
        let old = other.join("projects/-x/old-one.jsonl");
        put(&old, "{\"cwd\":\"/r/app/.claude/worktrees/old\"}\n");
        let month = SystemTime::now() - Duration::from_secs(30 * 86_400);
        filetime::set_file_mtime(&old, month.into()).unwrap();
        std::fs::create_dir(&served).unwrap();
        put(&d.path().join(".claude.json"), "{}");
        let others = unserved(d.path(), std::slice::from_ref(&served)).unwrap();
        assert_eq!(others, std::slice::from_ref(&other));
        let c = find(&[served], &HashMap::new(), &others, SystemTime::now()).unwrap();
        assert!(c.has(&wt("asleep")) && c.has(&wt("new")) && !c.has(&wt("old")));
    }

    #[test]
    fn what_cannot_be_read_is_unknown() {
        let d = tempfile::tempdir().unwrap();
        // `projects` is a file: listing it fails with something else than "not there".
        put(&d.path().join(".claude/projects"), "");
        let p = [d.path().join(".claude")];
        assert_eq!(find(&p, &HashMap::new(), &[], SystemTime::now()), None);
        assert_eq!(find(&[], &HashMap::new(), &p, SystemTime::now()), None);
    }
}
