//! Which worktrees some session still has, also when it works from another folder: a session in
//! the main checkout that made one and uses it by its path, its subagents, and sessions of a
//! Claude Code profile this agent doesn't serve; and a session that is on no list just now, as it
//! moves here or is started again. A worktree no session has goes within minutes, so whatever can't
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
    /// The sessions in a terminal.
    pub terminals: BTreeSet<String>,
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
            let mut ids = named(names, &n).flatten();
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
        if named(&self.own, &n).any(|ids| !ids.is_subset(&self.over)) {
            By::Session
        } else if named(&self.own, &n).next().is_some() {
            By::Done
        } else if named(&self.helpers, &n).next().is_some() {
            By::Subagent
        } else {
            By::Nobody
        }
    }

    fn moves(&self, path: &Path) -> bool {
        self.moving.iter().any(|f| live::inside(f, path))
    }

    /// When a session last worked with the worktree at `path`, as far as conversations say when.
    pub fn last_used(&self, path: &Path) -> Option<SystemTime> {
        let ms = *named(&self.used, &name_of(path)?).max()?;
        SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(ms))
    }

    fn add(names: &mut Names, session: &str, more: BTreeSet<String>) {
        for n in more {
            names.entry(n).or_default().insert(session.to_owned());
        }
    }
}

/// Stands after the start of a name in the claims whose rest a command worked out ([`made_by`]).
const ANY: char = '*';

/// What `names` has for the worktree `name`, by its whole name or by how it starts.
fn named<'a, T>(names: &'a BTreeMap<String, T>, name: &'a str) -> impl Iterator<Item = &'a T> {
    let is = move |n: &str| n == name || n.strip_suffix(ANY).is_some_and(|s| name.starts_with(s));
    names.iter().filter(move |(n, _)| is(n)).map(|(_, v)| v)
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
/// n in a b; do git worktree add ../$n`): each of its words may be the name of one, or
/// the start of one (`fix-$n`).
fn made_by(command: &str, out: &mut BTreeSet<String>) {
    let part = |c: char| c.is_ascii_alphanumeric() || "-_.+@#~".contains(c);
    if command.as_bytes().windows(ADDS.len()).any(|w| w == ADDS) {
        let words = command.split(|c| !part(c));
        out.extend(words.filter(|w| !w.is_empty()).map(str::to_owned));
        for (at, _) in command.match_indices('$') {
            let start = command[..at]
                .rsplit(|c| !part(c))
                .next()
                .unwrap_or_default();
            if !start.is_empty() {
                out.insert(format!("{start}{ANY}"));
            }
        }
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

/// What says of a served profile whether a session on none of its lists is gone.
struct Lists {
    /// The list proves that a session in a terminal is gone.
    sure: bool,
    /// A job's file can't be read as one.
    damaged: bool,
    /// The project folders with a conversation of a background session whose id changed: its job names
    /// the first and the current one, not those in between.
    changed: BTreeSet<String>,
    /// Those with one of a listed session in a terminal, which may have had another id before.
    terminals: BTreeSet<String>,
    booted: Option<SystemTime>,
}

impl Lists {
    fn of(dir: &Path, listed: &Listing, jobs: &[Job], all: &[live::Transcript]) -> Lists {
        let beside = |is: &dyn Fn(&str) -> bool| {
            let those = all.iter().filter(|t| is(&t.session_id));
            those.map(|t| t.project_dir.clone()).collect()
        };
        let changed = |id: &str| jobs.iter().any(|j| j.changed && j.text.contains(id));
        Lists {
            sure: !listed.unsure.contains(dir),
            damaged: jobs.iter().any(|j| j.damaged),
            changed: beside(&changed),
            terminals: beside(&|id| listed.terminals.contains(id)),
            booted: listed.booted,
        }
    }

    /// Whether the session that wrote `t`, which is on no list and has no job, may go on: under
    /// another id, started again a moment later, or after a restart of the machine cut it off.
    fn may_go_on(&self, t: &live::Transcript, now: SystemTime) -> bool {
        let ago = now.duration_since(t.written).unwrap_or_default();
        if ago > live::ACTIVITY_WINDOW {
            return false;
        }
        // It has a job file for as long as it exists.
        if in_background(&t.path) {
            return self.damaged || self.changed.contains(&t.project_dir);
        }
        !self.sure
            || ago < RESTARTS_WITHIN
            || self.terminals.contains(&t.project_dir)
            || self.booted.is_none_or(|b| t.written < b)
    }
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
        let all = live::transcripts(dir)?;
        let lists = Lists::of(dir, listed, &jobs, &all);
        for t in all {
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
                    None if served && lists.may_go_on(&t, now) => {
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
#[derive(Default)]
struct Job {
    /// Its folder's name: how its session's id starts.
    id: String,
    session: String,
    text: String,
    /// It can't be read as one: the power went while it was written, say.
    damaged: bool,
    /// Its session goes by another id than at first.
    changed: bool,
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
        let id = (job.file_name().unwrap_or_default())
            .to_string_lossy()
            .into_owned();
        match std::fs::read(job.join("state.json")) {
            Ok(text) => {
                let state: Value = serde_json::from_slice(&text).unwrap_or_default();
                let session = state["sessionId"].as_str().unwrap_or_default().to_owned();
                let now = state["resumeSessionId"].as_str();
                // Those from before a move of the session stand beside the file.
                let former = crate::fleet::claude::jobfiles::former_ids(&job).join(" ");
                out.push(Job {
                    id,
                    changed: now.is_some_and(|n| n != session),
                    session,
                    text: format!("{} {former}", String::from_utf8_lossy(&text)),
                    damaged: !state.is_object(),
                });
            }
            // Lost with the power, say. Not in a folder that pooltime made before the job.
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {
                if job.is_dir() && !crate::fleet::claude::tune::alone_in(&job) {
                    out.push(Job {
                        id,
                        damaged: true,
                        ..Job::default()
                    });
                }
            }
            Err(e) if e.raw_os_error() == Some(libc::ENOTDIR) => {}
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

    /// Its job names the first and the current id: a worktree it made under one in between, and
    /// works with by its path, is its own.
    #[test]
    fn a_session_whose_id_changed_twice_keeps_what_it_made_in_between() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(".claude");
        let said = |id: &str, project: &str, name: &str| {
            let row = serde_json::json!({"type": "user", "sessionKind": "bg",
                "cwd": format!("/r/app/.claude/worktrees/{name}"), "message": {"content": "x"}});
            put(
                &p.join(format!("projects/{project}/{id}.jsonl")),
                &format!("{row}\n"),
            );
        };
        said("id-b", "-r-app", "between");
        said("id-c", "-r-app", "current");
        said("id-x", "-r-other", "removed");
        let look = |state: Value| {
            put(&p.join("jobs/aaaaaaaa/state.json"), &state.to_string());
            find(
                std::slice::from_ref(&p),
                &Listing::default(),
                &[],
                SystemTime::now(),
            )
            .unwrap()
        };
        let c = look(serde_json::json!({"sessionId": "id-a", "resumeSessionId": "id-c"}));
        assert!(c.has(&wt("between")) && c.has(&wt("current")));
        assert!(!c.has(&wt("removed")) && c.gone.contains_key("id-x"));
        // One that kept its id: the other was a session of its own.
        let c = look(serde_json::json!({"sessionId": "id-c", "resumeSessionId": "id-c"}));
        assert!(!c.has(&wt("between")) && c.has(&wt("current")));
        // Ids from before a move of the session.
        put(
            &p.join("jobs/aaaaaaaa/pooltime-former-ids.json"),
            "[\"id-x\"]",
        );
        assert!(look(serde_json::json!({"sessionId": "id-c"})).has(&wt("removed")));
    }

    #[test]
    fn a_job_folder_that_lost_its_file_still_counts() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(".claude");
        let row = serde_json::json!({"type": "user", "sessionKind": "bg",
            "cwd": "/r/app/.claude/worktrees/w", "message": {"content": "x"}});
        let t = p.join("projects/-r-app/aaaaaaaa-1.jsonl");
        put(&t, &format!("{row}\n"));
        let day = SystemTime::now() - Duration::from_secs(86_400);
        filetime::set_file_mtime(&t, day.into()).unwrap();
        let has = || {
            let listed = Listing::default();
            let c = find(std::slice::from_ref(&p), &listed, &[], SystemTime::now());
            c.unwrap().has(&wt("w"))
        };
        assert!(!has());
        put(&p.join("jobs/aaaaaaaa/timeline.jsonl"), "");
        assert!(has());
    }

    #[test]
    fn a_terminal_session_with_a_new_id_keeps_what_it_had_under_the_old_one() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(".claude");
        let now = SystemTime::now();
        for (id, name) in [("old", "w"), ("new", "other")] {
            let t = p.join(format!("projects/-r-app/{id}.jsonl"));
            put(
                &t,
                &format!("{{\"type\":\"user\",\"cwd\":\"/r/app/.claude/worktrees/{name}\"}}\n"),
            );
            filetime::set_file_mtime(&t, (now - Duration::from_secs(1200)).into()).unwrap();
        }
        let has = |terminals: &[&str]| {
            let listed = Listing {
                terminals: terminals.iter().map(|t| (*t).to_owned()).collect(),
                booted: Some(SystemTime::UNIX_EPOCH),
                ..Listing::default()
            };
            find(std::slice::from_ref(&p), &listed, &[], now)
                .unwrap()
                .has(&wt("w"))
        };
        assert!(has(&["new"]) && !has(&[]));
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
    fn a_worktree_with_a_name_from_a_loop_is_claimed_by_how_it_starts() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(".claude");
        let command = "for i in 1 2; do git worktree add ../fix-$i; done";
        let row = serde_json::json!({"type": "assistant", "timestamp": "2026-12-01T10:00:00Z",
            "message": {"content": [{"type": "tool_use", "input": {"command": command}}]}});
        put(&p.join("projects/-r-app/s1.jsonl"), &format!("{row}\n"));
        let listed = Listing {
            ids: HashMap::from([("s1".to_owned(), "s1".to_owned())]),
            ..Listing::default()
        };
        let mut c = find(&[p], &listed, &[], SystemTime::now()).unwrap();
        assert!(c.has(&wt("fix-1")) && !c.has(&wt("other")));
        assert!(!c.has_besides(&wt("fix-1"), Some("s1")));
        assert_eq!(c.by(&wt("fix-2")), By::Session);
        assert!(c.last_used(&wt("fix-2")).is_some() && c.last_used(&wt("other")).is_none());
        c.over.insert("s1".to_owned());
        assert_eq!(c.by(&wt("fix-2")), By::Done);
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
