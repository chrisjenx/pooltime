//! Which worktrees some session still has, also when it works from another folder: a session in
//! the main checkout that made one and uses it by its path, its subagents, and sessions of a
//! Claude Code profile this agent doesn't serve; and a session that is on no list just now, as it
//! moves here or is started again. A worktree no session has goes without a wait, so whatever can't
//! be read makes every worktree count as claimed.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead, Read as _, Seek, SeekFrom};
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

/// A session in a terminal is on no list between its end and its next start (`claude --resume`), and
/// nothing on disk says that it will come back: its worktrees stay its own for this long after it last
/// wrote. A background session has a job file as long as it exists, and needs no such time.
const RESTARTS_WITHIN: Duration = Duration::from_secs(10 * 60);

/// What Claude Code lists of the served profiles.
#[derive(Clone, Debug, Default)]
pub struct Listing {
    /// Each id that a session goes by, with the one it is known by.
    pub ids: HashMap<String, String>,
    /// The profiles whose list doesn't show that a session in a terminal is gone: it is empty, or
    /// has a session without an id.
    pub unsure: BTreeSet<PathBuf>,
    /// When the machine started.
    pub booted: Option<SystemTime>,
}

/// Names of worktrees in a `.claude/worktrees/` (whatever the project: one name too many only
/// keeps more), each with the ids of the sessions that have it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Claims {
    /// By what the session itself did.
    pub own: Names,
    /// By what subagents did that are quiet by now.
    pub helpers: Names,
    /// The sessions that are done and quiet, with nothing left to come back for ([`live::over`]).
    pub over: BTreeSet<String>,
    /// The sessions that told their user of something only they can do, and didn't take it back.
    pub asked: BTreeSet<String>,
    /// When a session, or a subagent of it, last worked with a worktree (ms since 1970).
    pub used: BTreeMap<String, u64>,
    /// The folders of sessions on their way from or to this machine.
    pub moving: Vec<PathBuf>,
    /// The sessions of served profiles that are certainly gone, and when each last wrote.
    pub gone: BTreeMap<String, SystemTime>,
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
        if self.moves(path) {
            return true;
        }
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
        if self.moves(path) {
            return By::Session;
        }
        match (self.own.get(&n), self.helpers.get(&n)) {
            (Some(ids), _) if !ids.is_subset(&self.over) => By::Session,
            (Some(_), _) => By::Done,
            (None, Some(_)) => By::Subagent,
            (None, None) => By::Nobody,
        }
    }

    fn moves(&self, path: &Path) -> bool {
        self.moving.iter().any(|f| live::inside(f, path))
    }

    /// When a session last worked with the worktree at `path`, as far as conversations say when.
    pub fn last_used(&self, path: &Path) -> Option<SystemTime> {
        let ms = *self.used.get(&name_of(path)?)?;
        SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(ms))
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
    let has = |what: &[u8]| memchr::memmem::find(line, what).is_some();
    if !has(FOLDER) && !has(ADDS) {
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
    let parts = v.pointer("/message/content").and_then(Value::as_array);
    for p in parts
        .into_iter()
        .flatten()
        .filter(|p| p["type"] == "tool_use")
    {
        made_by(p["input"]["command"].as_str().unwrap_or_default(), out);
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

/// The command that makes a worktree.
const ADDS: &[u8] = b"worktree add";

/// The worktrees that `command` may make by a relative path or in a loop (`cd .claude/worktrees; for
/// n in a b; do git worktree add ../$n`): each of its words may be the name of one.
fn made_by(command: &str, out: &mut BTreeSet<String>) {
    if command.as_bytes().windows(ADDS.len()).any(|w| w == ADDS) {
        let words = command.split(|c: char| !(c.is_ascii_alphanumeric() || "-_.+@#~".contains(c)));
        out.extend(words.filter(|w| !w.is_empty()).map(str::to_owned));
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
    seen: Seen,
}

/// What a conversation says.
#[derive(Clone, Debug, Default, PartialEq)]
struct Seen {
    /// The worktrees it worked with, and when last (ms since 1970; 0: it doesn't say).
    names: BTreeMap<String, u64>,
    /// `fleet_needs_you` was called and not settled since.
    asked: bool,
}

impl Seen {
    fn line(&mut self, line: &[u8]) {
        if memchr::memmem::find(line, ASKS).is_some() {
            if let Some(asked) = asks(line) {
                self.asked = asked;
            }
        }
        let mut names = BTreeSet::new();
        worked_with(line, &mut names);
        if names.is_empty() {
            return;
        }
        // Rows that only repeat where a session once was have no time.
        let at = serde_json::from_slice::<Value>(line)
            .ok()
            .and_then(|v| crate::fleet::claude::state::parse_iso_ms(v.get("timestamp")?.as_str()?));
        for n in names {
            let last = self.names.entry(n).or_default();
            *last = (*last).max(at.unwrap_or(0));
        }
    }
}

/// The tool a session tells its user with that it needs something only they can do.
const ASKS: &[u8] = b"fleet_needs_you";

/// Whether the call of [`ASKS`] in a line of a transcript asks, or settles what was asked.
fn asks(line: &[u8]) -> Option<bool> {
    let v: Value = serde_json::from_slice(line).ok()?;
    let parts = v.pointer("/message/content")?.as_array()?;
    let call = parts.iter().rev().find(|p| {
        let name = p["name"].as_str().unwrap_or_default();
        p["type"] == "tool_use" && name.as_bytes().ends_with(ASKS)
    })?;
    Some(call["input"]["settled"] != true)
}

/// Transcripts only grow: each pass reads what is new in them.
static READ: Mutex<Option<HashMap<PathBuf, Read>>> = Mutex::new(None);

fn seen_in(path: &Path) -> std::io::Result<Seen> {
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
    let mut seen = read.seen.clone();
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = f.read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        seen.line(&line);
        // A line still being written is read again.
        if line.ends_with(b"\n") {
            read.upto += n as u64;
            if read.seen != seen {
                read.seen.clone_from(&seen);
            }
        }
    }
    READ.lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_default()
        .insert(path.to_path_buf(), read);
    Ok(seen)
}

/// The conversation at `path` last went on in a background session, by the newest message at its end.
/// False when that can't be told, as for one in a terminal.
fn in_background(path: &Path) -> bool {
    const TAIL: u64 = 1 << 20;
    let read = || {
        let mut f = std::fs::File::open(path).ok()?;
        let len = f.metadata().ok()?.len();
        f.seek(SeekFrom::Start(len.saturating_sub(TAIL))).ok()?;
        let mut end = Vec::new();
        f.read_to_end(&mut end).ok()?;
        end.rsplit(|b| *b == b'\n').find_map(|line| {
            let row: Value = serde_json::from_slice(line).ok()?;
            let message = matches!(row["type"].as_str()?, "user" | "assistant");
            message.then(|| row["sessionKind"] == "bg")
        })
    };
    read().unwrap_or(false)
}

/// Whether the session that wrote `t`, in a profile whose list and jobs don't have it, may go on:
/// started again a moment later, or after a restart of the machine that cut it off.
fn may_go_on(
    t: &live::Transcript,
    sure: bool,
    damaged: bool,
    booted: Option<SystemTime>,
    now: SystemTime,
) -> bool {
    let ago = now.duration_since(t.written).unwrap_or_default();
    if ago > live::ACTIVITY_WINDOW {
        return false;
    }
    // It has a job file for as long as it exists; one that can't be read may be this one's.
    if in_background(&t.path) {
        return damaged;
    }
    !sure || ago < RESTARTS_WITHIN || booted.is_none_or(|b| t.written < b)
}

/// The worktrees that the sessions of the `served` profiles that are `listed`, or may be about to be,
/// have by their conversations, and those in the jobs and newer conversations of the `unserved` ones.
/// `None` when any of it can't be read. Blocking.
pub fn find(
    served: &[PathBuf],
    listed: &Listing,
    unserved: &[PathBuf],
    now: SystemTime,
) -> Option<Claims> {
    let mut claims = Claims::default();
    // Those that may be back, though one of their conversations looks as if they were gone.
    let mut back = BTreeSet::new();
    let profiles = served.iter().map(|d| (d, true));
    for (dir, served) in profiles.chain(unserved.iter().map(|d| (d, false))) {
        // A job also names its worktree, and the ids its session had before (`/clear`, a resume).
        let jobs = jobs(dir)?;
        for j in &jobs {
            let mut names = BTreeSet::new();
            named_in(j.text.as_bytes(), &mut names);
            Claims::add(&mut claims.own, &j.session, names);
        }
        let damaged = jobs.iter().any(|j| j.damaged);
        let sure = !listed.unsure.contains(dir);
        for t in live::transcripts(dir)? {
            let ago = now.duration_since(t.written).unwrap_or_default();
            if t.subagent && ago > SUBAGENT_FOR {
                // Too long ago for anything here to look at.
                continue;
            }
            let of_job = || jobs.iter().find(|j| j.is_of(&t.session_id));
            let session = match listed.ids.get(&t.session_id) {
                Some(id) => id,
                None => match of_job() {
                    Some(j) => &j.session,
                    None if !served && ago <= UNSERVED_FOR => &t.session_id,
                    None if served && may_go_on(&t, sure, damaged, listed.booted, now) => {
                        back.insert(t.session_id.clone());
                        &t.session_id
                    }
                    None => {
                        let last = claims.gone.entry(t.session_id).or_insert(t.written);
                        *last = (*last).max(t.written);
                        continue;
                    }
                },
            };
            // One at work now counts like its session.
            let by = match t.subagent && ago > live::ACTIVITY_WINDOW {
                true => &mut claims.helpers,
                false => &mut claims.own,
            };
            let seen = seen_in(&t.path).ok()?;
            for (n, at) in &seen.names {
                let last = claims.used.entry(n.clone()).or_default();
                *last = (*last).max(*at);
            }
            Claims::add(by, session, seen.names.into_keys().collect());
            if seen.asked {
                claims.asked.insert(session.clone());
            }
        }
    }
    claims.gone.retain(|id, _| !back.contains(id));
    Some(claims)
}

/// The state file of a background session.
struct Job {
    /// Its folder's name: how its session's id starts.
    id: String,
    session: String,
    text: String,
    /// It can't be read as one: the power went while it was written, say.
    damaged: bool,
}

impl Job {
    /// The conversation `id` is its session's.
    fn is_of(&self, id: &str) -> bool {
        self.text.contains(id) || (self.damaged && !self.id.is_empty() && id.starts_with(&self.id))
    }
}

/// Those of a profile.
fn jobs(profile: &Path) -> Option<Vec<Job>> {
    let mut out = Vec::new();
    for job in live::entries(&profile.join("jobs"))? {
        match std::fs::read(job.join("state.json")) {
            Ok(text) => {
                let state: Value = serde_json::from_slice(&text).unwrap_or_default();
                let session = state["sessionId"].as_str().unwrap_or_default().to_owned();
                out.push(Job {
                    id: (job.file_name().unwrap_or_default())
                        .to_string_lossy()
                        .into(),
                    session,
                    text: String::from_utf8_lossy(&text).into_owned(),
                    damaged: !state.is_object(),
                });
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
        let hours = SystemTime::now() - Duration::from_secs(4 * 3600);
        filetime::set_file_mtime(p.join("projects/-r-app/old.jsonl"), hours.into()).unwrap();
        let listed = Listing {
            ids: HashMap::from([("s1".to_owned(), "s1".to_owned())]),
            ..Listing::default()
        };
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

    /// Whose conversation nobody lists: when it still has its worktree.
    #[test]
    fn a_session_on_no_list_has_its_worktree_while_it_may_go_on() {
        const MINUTE: Duration = Duration::from_secs(60);
        let now = SystemTime::now();
        let has = |kind: &str, ago: u32, booted: Option<u32>, unsure: bool| {
            let d = tempfile::tempdir().unwrap();
            let p = d.path().join(".claude");
            let t = p.join("projects/-r-app/s1.jsonl");
            let row = |kind: &str| {
                serde_json::json!({"type": "user", "cwd": "/r/app/.claude/worktrees/w",
                    "sessionKind": kind, "message": {"content": "\"sessionKind\":\"bg\""}})
            };
            // What it was before doesn't count.
            put(&t, &format!("{}\n{}\n", row("bg"), row(kind)));
            filetime::set_file_mtime(&t, (now - MINUTE * ago).into()).unwrap();
            let listed = Listing {
                unsure: unsure.then(|| p.clone()).into_iter().collect(),
                booted: booted.map(|b| now - MINUTE * b),
                ..Listing::default()
            };
            let c = find(&[p], &listed, &[], now).unwrap();
            assert_ne!(c.has(&wt("w")), c.gone.contains_key("s1"));
            c.has(&wt("w"))
        };
        let up = Some(9999);
        assert!(!has("bg", 0, up, true), "removed");
        assert!(has("", 5, up, false) && !has("", 15, up, false));
        assert!(has("", 15, up, true), "the list proves nothing");
        assert!(has("", 15, Some(10), false), "cut off by a restart");
        assert!(has("", 15, None, false));
        assert!(!has("", 200, Some(10), true));
    }

    #[test]
    fn a_worktree_made_by_a_relative_path_is_claimed() {
        let made = |command: &str| {
            let mut out = BTreeSet::new();
            let row = serde_json::json!({"type": "assistant", "cwd": "/r/app", "message":
                {"content": [{"type": "tool_use", "input": {"command": command}}]}});
            worked_with(row.to_string().as_bytes(), &mut out);
            out
        };
        assert!(made("set -e\ngit worktree add -b fix ../one origin/main").contains("one"));
        let two = made("cd .claude/worktrees; for n in a b; do git worktree add \"$n\"; done");
        assert!(two.contains("a") && two.contains("b"));
        assert!(made("git worktree list; ls ../one").is_empty());
    }

    #[test]
    fn a_conversation_says_when_it_last_used_a_worktree_and_what_it_asked() {
        let mut seen = Seen::default();
        let mut say = |row: Value| {
            seen.line(row.to_string().as_bytes());
            seen.clone()
        };
        let used = |at: &str| {
            serde_json::json!({"type": "assistant", "timestamp": at, "message": {"content": [
                {"type": "tool_use", "name": "Bash",
                 "input": {"command": "git -C /r/app/.claude/worktrees/w status"}}]}})
        };
        let ms = |at| crate::fleet::claude::state::parse_iso_ms(at).unwrap();
        let (first, last) = ("2026-12-01T10:00:00Z", "2026-12-03T10:00:00Z");
        say(used(last));
        assert_eq!(say(used(first)).names["w"], ms(last));
        // Where it once was, with no time.
        let was = serde_json::json!({"type": "worktree-state", "path": "/r/.claude/worktrees/old"});
        assert_eq!(say(was).names["old"], 0);
        let ask = |input: Value| {
            serde_json::json!({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "name": "mcp__fleet__fleet_needs_you", "input": input}]}})
        };
        assert!(!say(used(first)).asked);
        assert!(say(ask(serde_json::json!({"what": "Look at the mock"}))).asked);
        let about = serde_json::json!({"type": "user", "message": {"content": "fleet_needs_you?"}});
        assert!(say(about).asked);
        assert!(!say(ask(serde_json::json!({"settled": true}))).asked);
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
        let c = find(&[served], &Listing::default(), &others, SystemTime::now()).unwrap();
        assert!(c.has(&wt("asleep")) && c.has(&wt("new")) && !c.has(&wt("old")));
    }

    #[test]
    fn what_cannot_be_read_is_unknown() {
        let d = tempfile::tempdir().unwrap();
        // `projects` is a file: listing it fails with something else than "not there".
        put(&d.path().join(".claude/projects"), "");
        let p = [d.path().join(".claude")];
        assert_eq!(find(&p, &Listing::default(), &[], SystemTime::now()), None);
        assert_eq!(find(&[], &Listing::default(), &p, SystemTime::now()), None);
    }
}
