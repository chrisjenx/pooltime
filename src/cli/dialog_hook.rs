//! `pooltime agent dialog-hook`: what Claude Code runs beside an open question dialog (the
//! pooltime plugin's `PermissionRequest` hook). It hands its input to this machine's agent and
//! waits for the owner's answers from there ([`crate::fleet::agent::dialogs`]), also when the agent
//! restarts meanwhile, as it does for every update ([`answer`]). Beside the prompt to
//! enter a worktree it answers itself, without the agent: yes, where that is turned on and the
//! worktree is the project's own ([`own_worktree`]). Beside a plan it waits as beside a question
//! ([`plan`], [`crate::fleet::agent::plans`]).
//!
//! With `--prompts` it is the hook beside any permission prompt, and waits for Allow or Deny from the
//! agent ([`crate::fleet::agent::prompts`]). The plugin is updated by itself and may be newer than the
//! pooltime it finds: one that knows no Allow and Deny refuses the flag, and the prompt is as ever.
//!
//! Whatever goes wrong, it ends with no output and no error: the dialog is then as it is without
//! pooltime. (An error would show in the session's row, and some exit codes refuse the dialog.)

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::fleet::agent::config::AgentConfig;
use crate::fleet::agent::dialogs::{
    not_written, only_open, own_socket, same, which_socket, Changes, Closed, Hello, Word, FIND,
    GONE, MAX_LINE, PRINTS, SILENT,
};
use crate::fleet::agent::{own_worktree, prompts};
use crate::fleet::claude::{peek, unwritten};
use crate::fleet::dialog::{self, Given};
use crate::fleet::plan as its_plan;
use crate::fleet::prompt::{self, Verdict};

/// How often it looks whether Claude Code is still there ([`unread`]). It is started through a shell,
/// and a signal to that may not reach it.
const LOOK: Duration = Duration::from_secs(1);
/// How long it may take to read its input and hand it to the agent.
const REACH: Duration = Duration::from_secs(10);
/// How long the hook beside a question waits for an agent while none is there. A restart takes
/// seconds, and one for an update that fails and is taken back some minutes.
const AWAY: Duration = Duration::from_secs(60 * 60);
/// How long an agent that a hook came back to has to last, where the hook hides its prompt: several
/// that stop sooner could hide it for good, with nobody who sees it.
const LASTS: Duration = Duration::from_secs(30);
/// How long it waits before it looks for one again.
const PAUSE: Duration = Duration::from_secs(1);

/// When the hook ends if nothing more was heard. `None` once the owner may take their time.
struct Limit {
    at: Mutex<Option<Instant>>,
    /// The time it goes by.
    now: Box<dyn Fn() -> Instant + Send + Sync>,
}

impl Default for Limit {
    fn default() -> Limit {
        Limit {
            at: Mutex::default(),
            now: Box::new(Instant::now),
        }
    }
}

impl Limit {
    fn at(&self) -> MutexGuard<'_, Option<Instant>> {
        self.at.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// It ends `after` now.
    fn set(&self, after: Duration) {
        *self.at() = Some((self.now)() + after);
    }

    /// It ends then.
    fn until(&self, at: Option<Instant>) {
        *self.at() = at;
    }

    fn lift(&self) {
        *self.at() = None;
    }

    fn over(&self) -> bool {
        self.at().is_some_and(|at| (self.now)() >= at)
    }
}

/// What to print, and who is told first that it is.
struct Out {
    text: String,
    tell: Option<UnixStream>,
}

impl Out {
    /// The text once that was told. An agent that is gone by now, or gave up on this hook, won't say
    /// that the answer was used, so it isn't.
    fn told(self) -> Option<String> {
        if let Some(mut agent) = self.tell {
            agent.write_all(PRINTS.as_bytes()).ok()?;
        }
        Some(self.text)
    }
}

/// The hook. Always succeeds. `prompts`: the one beside permission prompts.
pub fn run(home: &Path, prompts: bool) -> i32 {
    let (parent, fleet) = (parent(), home.join("fleet"));
    let left = move || parent != self::parent() || unread(std::io::stdout());
    let ask = move |limit: &Limit| {
        let input = std::io::stdin().lock();
        match prompts {
            true => allowed(input, &fleet, limit),
            false => respond(input, &fleet, limit).map(|text| Out { text, tell: None }),
        }
    };
    if let Some(out) = watched(ask, left, (LOOK, REACH), Arc::default()).and_then(Out::told) {
        let mut to = std::io::stdout().lock();
        let _ = to.write_all(out.as_bytes()).and_then(|()| to.flush());
    }
    0
}

fn parent() -> i32 {
    // SAFETY: getppid has no preconditions and cannot fail.
    unsafe { libc::getppid() }
}

/// Whether nobody can read any more what is written to `out`. That tells that Claude Code is gone,
/// which has the other end of the hook's output: a Claude Code that crashed or was killed leaves the
/// shell that it ran the hook through, and so the hook's parent, as they were. And a hook whose output
/// nobody reads is of no use, whatever else is still there. An end to be read that is only shut for
/// writing doesn't count, nor does an output that is no pipe or socket.
fn unread(out: impl AsFd) -> bool {
    let mut at = libc::pollfd {
        fd: out.as_fd().as_raw_fd(),
        // Without it macOS doesn't look at the end that writes.
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: one pollfd, as said, of a descriptor that is open meanwhile; it doesn't wait.
    let n = unsafe { libc::poll(&mut at, 1, 0) };
    n == 1 && at.revents & (libc::POLLHUP | libc::POLLERR) != 0
}

/// What `ask` comes back with. `None` once what called this is gone (`left`), or when the limit is
/// over: `reach` from now, unless `ask` sets another. It is on a thread of its own, which ends with
/// this process: reading the input, a file or the socket can each block for good.
///
/// What called this may have gone since the last look, so there is one more before the answer is
/// used: the agent would be told that it reaches somebody.
fn watched<T: Send + 'static>(
    ask: impl FnOnce(&Limit) -> Option<T> + Send + 'static,
    left: impl Fn() -> bool,
    (look, reach): (Duration, Duration),
    limit: Arc<Limit>,
) -> Option<T> {
    limit.set(reach);
    let (say, said) = mpsc::channel();
    let at = limit.clone();
    let asking = std::thread::Builder::new().spawn(move || say.send(ask(&at)));
    asking.ok()?;
    loop {
        match said.recv_timeout(look) {
            Ok(out) => return out.filter(|_| !left()),
            Err(RecvTimeoutError::Disconnected) => return None,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if left() || limit.over() {
            return None;
        }
    }
}

/// The hook's input, as it came and as it reads.
fn read(input: impl Read) -> Option<(String, Value)> {
    let mut text = String::new();
    input.take(MAX_LINE).read_to_string(&mut text).ok()?;
    let hook = serde_json::from_str(&text).ok()?;
    Some((text, hook))
}

/// What to print beside a question dialog, or the prompt to enter a worktree.
fn respond(input: impl Read, fleet_dir: &Path, limit: &Limit) -> Option<String> {
    let (text, hook) = read(input)?;
    match hook.get("tool_name")?.as_str()? {
        dialog::TOOL => answer(
            &hook,
            fleet_dir,
            limit,
            (AWAY, || std::thread::sleep(PAUSE)),
        ),
        // A yes may come of either: it has to be clear to what.
        its_plan::TOOL if prompt::plain(&text) => plan(
            &hook,
            fleet_dir,
            limit,
            (AWAY, || std::thread::sleep(PAUSE)),
        ),
        own_worktree::TOOL if prompt::plain(&text) => {
            own_worktree::answer(&hook, fleet_dir, project())
        }
        _ => None,
    }
}

/// Where the session was started.
fn project() -> Option<OsString> {
    std::env::var_os("CLAUDE_PROJECT_DIR")
}

/// Whether the agent is to be asked about this permission prompt: not where the hook that is there
/// for worktrees alone says yes.
fn for_agent(hook: &Value, fleet_dir: &Path, project: Option<OsString>) -> bool {
    hook["tool_name"] != own_worktree::TOOL
        || own_worktree::answer(hook, fleet_dir, project).is_none()
}

/// How a connection to an agent ended.
enum End {
    /// With the owner's answer. `ours`: the agent said which dialog it is for, and it is this one.
    Answer { given: Given, ours: bool },
    /// To close this dialog, with a message to the session.
    Close(String),
    /// It said that there is nothing to wait for, or something that makes no sense.
    LetGo,
    /// With neither. `told`: that agent says so when it lets a hook go, so it stopped.
    Cut { told: bool },
    /// There was none: nobody listens.
    None,
}

/// What to print: the dialog's answer, once an agent has one. `None` when there is none to be had.
/// There is no limit while an agent has the input: the dialog can be used meanwhile.
///
/// An agent that stops leaves the hook without a word, and the hook goes to the next one, for as
/// long as `away` while there is none, with a `pause` before each look for one. It ends when it is let go, which an agent says
/// ([`Word::LetGo`]). One of an older pooltime doesn't: there it was let go when the dialog is over,
/// or when the same agent (the same socket) ends the connection a second time.
fn answer(
    hook: &Value,
    fleet_dir: &Path,
    limit: &Limit,
    (away, mut pause): (Duration, impl FnMut()),
) -> Option<String> {
    let input = hook.get("tool_input")?;
    let mut own = Own::of(hook);
    let mut silent = None;
    let wait = || limit.set(away);
    wait();
    loop {
        if let Some(path) = own_socket(fleet_dir) {
            let socket = which_socket(&path);
            match own.ask(hook, &path, limit) {
                // An older agent finds the dialog by its words, which another one may have by now.
                End::Answer { given, ours } if ours || own.dialog.is_none() || own.stands() => {
                    return Some(dialog::output(input, &given)?.to_string());
                }
                End::Close(message) => return Some(dialog::closing(&message).to_string()),
                End::Answer { .. } | End::LetGo => return None,
                End::Cut { told: false } if silent.is_some() && silent == socket => return None,
                End::Cut { told } => {
                    silent = socket.filter(|_| !told);
                    wait();
                }
                End::None => {}
            }
        }
        // Turned off, or no agent's folder: none comes that would answer.
        let on = || AgentConfig::load(fleet_dir).is_ok_and(|c| c.dialogs.answers);
        // Looked at before the pause too: the dialog open now is the one this hook is beside.
        if !own.stands() || !on() {
            return None;
        }
        pause();
        if limit.over() || !own.stands() {
            return None;
        }
    }
}

/// What to print beside a plan, once an agent has the owner's answer to this very one. As with
/// [`answer`], an agent that stops leaves the hook without a word, and the hook goes to the next one.
fn plan(
    hook: &Value,
    fleet_dir: &Path,
    limit: &Limit,
    (away, mut pause): (Duration, impl FnMut()),
) -> Option<String> {
    let text = its_plan::text(hook)?;
    let transcript = PathBuf::from(hook.get("transcript_path")?.as_str()?);
    let on = || AgentConfig::load(fleet_dir).is_ok_and(|c| c.dialogs.answers);
    // Its id, once that is known. It stays the same whatever is open later.
    let mut own: Option<String> = None;
    let since = Instant::now();
    limit.set(away);
    loop {
        let conn = own_socket(fleet_dir).and_then(|at| UnixStream::connect(at).ok());
        if let Some(conn) = conn {
            match ask_plan(conn, hook, &mut own, limit) {
                PlanEnd::Answer(a) => return Some(its_plan::output(hook, &a)?.to_string()),
                PlanEnd::LetGo => return None,
                PlanEnd::Cut => limit.set(away),
            }
        }
        // One that can't be read now says nothing.
        let stands = peek::plans(&transcript).is_none_or(|rows| {
            if own.is_none() {
                own = peek::only_plan(&rows, text);
            }
            match &own {
                Some(id) => rows.open.iter().any(|(open, _)| open == id),
                None => since.elapsed() < FIND,
            }
        });
        if !stands || !on() {
            return None;
        }
        pause();
        if limit.over() {
            return None;
        }
    }
}

/// How a connection to an agent ended, for a hook beside a plan.
enum PlanEnd {
    Answer(its_plan::Answer),
    /// There is nothing to wait for, or it said something that makes no sense.
    LetGo,
    /// The agent stopped.
    Cut,
}

/// Hand `hook` to the agent at `conn`, and wait for what it says. `own`: the id of the hook's plan.
fn ask_plan(
    mut conn: UnixStream,
    hook: &Value,
    own: &mut Option<String>,
    limit: &Limit,
) -> PlanEnd {
    let hello = Hello {
        hook: hook.clone(),
        says: false,
        again: true,
        dialog: own.clone(),
        kept: None,
        closes: false,
    };
    if hand_over(&mut conn, &hello).is_none() {
        return PlanEnd::Cut;
    }
    limit.lift();
    let mut said = BufReader::new(conn.take(MAX_LINE));
    let mut told = false;
    loop {
        let mut line = String::new();
        let read = said.read_line(&mut line);
        // Whole, or not at all.
        let Some(line) = read.ok().and_then(|_| line.strip_suffix('\n')) else {
            return PlanEnd::Cut;
        };
        if let Ok(answer) = serde_json::from_str::<its_plan::Answer>(line) {
            return match told && own.as_ref() == Some(&answer.dialog) {
                true => PlanEnd::Answer(answer),
                false => PlanEnd::LetGo,
            };
        }
        match serde_json::from_str(line) {
            Ok(Word::Beside(id)) if own.as_ref().is_none_or(|own| *own == id) => {
                told = true;
                *own = Some(id);
            }
            _ => return PlanEnd::LetGo,
        }
    }
}

/// The dialog the hook is beside.
struct Own {
    questions: Value,
    transcript: Option<PathBuf>,
    /// Its id, once that is known. It stays the same whatever is open later.
    dialog: Option<String>,
    /// Whether an agent had the hook.
    asked: bool,
    open: bool,
    /// Since when a dialog that is not in the transcript is not in the job's file either.
    gone: Option<Instant>,
    watch: Changes,
    since: Instant,
}

impl Own {
    fn of(hook: &Value) -> Own {
        let transcript = hook.get("transcript_path").and_then(Value::as_str);
        let questions = hook.pointer("/tool_input/questions");
        Own {
            questions: questions.cloned().unwrap_or_default(),
            transcript: transcript.map(PathBuf::from),
            dialog: None,
            asked: false,
            open: true,
            gone: None,
            watch: Changes::default(),
            since: Instant::now(),
        }
    }

    /// Whether the dialog is still open, as far as the session's transcript says. Not when it can't
    /// be told which one it is: the next agent could take another one in the same words for it.
    fn stands(&mut self) -> bool {
        let Some(path) = &self.transcript else {
            return false;
        };
        // What is not in the transcript, the job's file tells.
        let unwritten = match &self.dialog {
            Some(id) => unwritten::is_stand_in(id),
            None => self.since.elapsed() >= unwritten::AFTER,
        };
        if self.watch.changed(path) || unwritten {
            // One that can't be read now says nothing.
            if let Some(rows) = peek::dialogs(path) {
                // An agent that says nothing had it, and one in the same words was answered: that
                // may have been this one, and what is open now another.
                let over = self.asked && rows.done.iter().any(|d| same(&d.raw, &self.questions));
                if self.dialog.is_none() && !over {
                    self.dialog = only_open(&rows, &self.questions).or_else(|| {
                        let state = unwritten::state_file(path).filter(|_| unwritten)?;
                        not_written(&state, &rows, &self.questions)
                    });
                }
                self.dialog = self.dialog.take().map(|id| rows.real(&id).to_owned());
                self.open = match &self.dialog {
                    Some(id) if unwritten::is_stand_in(id) => {
                        let state = unwritten::state_file(path);
                        let open = state.and_then(|s| unwritten::is_open(&s, &rows, id));
                        self.gone = match open {
                            Some(false) => Some(self.gone.unwrap_or_else(Instant::now)),
                            _ => None,
                        };
                        self.gone.is_none_or(|since| since.elapsed() < GONE)
                    }
                    Some(id) => rows.open.iter().any(|(open, _)| open == id),
                    // Not written yet.
                    None => !over,
                };
            }
        }
        self.open && (self.dialog.is_some() || self.since.elapsed() < FIND)
    }

    /// Hand `hook` to the agent at `socket`, and wait for what it says.
    fn ask(&mut self, hook: &Value, socket: &Path, limit: &Limit) -> End {
        let Ok(mut conn) = UnixStream::connect(socket) else {
            return End::None;
        };
        let hello = Hello {
            hook: hook.clone(),
            says: false,
            again: true,
            dialog: self.dialog.clone(),
            kept: None,
            closes: true,
        };
        let mut told = false;
        if hand_over(&mut conn, &hello).is_none() {
            return End::Cut { told };
        }
        limit.lift();
        self.asked = true;
        let mut said = BufReader::new(conn.take(MAX_LINE));
        loop {
            let mut line = String::new();
            let read = said.read_line(&mut line);
            // Whole, or not at all.
            let Some(line) = read.ok().and_then(|_| line.strip_suffix('\n')) else {
                return End::Cut { told };
            };
            if let Ok(given) = serde_json::from_str(line) {
                return End::Answer { given, ours: told };
            }
            if let Ok(Closed { closed }) = serde_json::from_str(line) {
                // Only from an agent that said which dialog it is for.
                return if told { End::Close(closed) } else { End::LetGo };
            }
            match serde_json::from_str(line) {
                // Its call may have been written since.
                Ok(Word::Beside(id))
                    if (self.dialog.as_ref())
                        .is_none_or(|own| *own == id || unwritten::is_stand_in(own)) =>
                {
                    told = true;
                    self.dialog = Some(id);
                }
                _ => return End::LetGo,
            }
        }
    }
}

/// What to print beside a permission prompt: to allow or deny the call, once the agent says so. The
/// prompt may be hidden until this is done, so there is no wait for one that nothing can answer or
/// where that is off, whatever listens at the socket. And the agent has to say again and again that
/// it is there, or the limit is over: a connection alone doesn't tell, the system makes that for an
/// agent that hangs.
///
/// As with [`answer`], an agent that stops leaves the hook without a word, and the hook goes to the
/// next one with what it was given to keep ([`Word::Kept`]). An agent that gave it nothing to keep is an
/// older one: that also ends the connection so when it lets the prompt come up, for somebody who just
/// opened the session, and the prompt must not stay hidden then.
fn allowed(input: impl Read, fleet_dir: &Path, limit: &Limit) -> Option<Out> {
    let on = || AgentConfig::load(fleet_dir).is_ok_and(|c| c.prompts.answers);
    let pause = || std::thread::sleep(PAUSE);
    allowed_while(on, input, fleet_dir, limit, pause)
}

/// How a connection to an agent ended, for a hook beside a permission prompt.
enum Heard {
    Verdict(Verdict, UnixStream),
    /// It ends here.
    LetGo,
    /// The agent stopped, once it had taken the prompt.
    Stopped,
    /// None took the prompt.
    Nobody,
}

/// [`allowed`], where `on` looks whether it is turned on, with a `pause` before each look for the next
/// agent.
fn allowed_while(
    on: impl Fn() -> bool,
    input: impl Read,
    fleet_dir: &Path,
    limit: &Limit,
    mut pause: impl FnMut(),
) -> Option<Out> {
    let (text, hook) = read(input)?;
    prompt::call(&hook)?;
    if !prompt::plain(&text) || !on() || !for_agent(&hook, fleet_dir, project()) {
        return None;
    }
    // A subagent's prompt isn't shown while this waits.
    let hides = hook.get("agent_id").is_some_and(|a| !a.is_null());
    let mut kept = None;
    // Until when it looks for another agent beside a prompt that is shown.
    let mut until = None;
    let mut idle = 0;
    loop {
        if kept.is_some() && !hides {
            // The one it finds may hang.
            limit.set(SILENT);
        }
        let (back, began) = (kept.is_some(), (limit.now)());
        match ask_agent(&on, &hook, &mut kept, fleet_dir, limit) {
            Heard::Verdict(verdict, agent) => {
                return Some(Out {
                    text: prompt::output(&hook, &verdict)?.to_string(),
                    tell: Some(agent),
                })
            }
            Heard::Nobody if kept.is_some() => {}
            Heard::LetGo | Heard::Nobody => return None,
            // One that hides its prompt has what is left of the last word's time.
            Heard::Stopped if hides => {
                if back && (limit.now)() < began + LASTS {
                    return None;
                }
            }
            Heard::Stopped => until = Some((limit.now)() + AWAY),
        }
        if !hides {
            limit.until(until);
        }
        pause();
        if limit.over() || !on() {
            return None;
        }
        // It may be between two prompts for a moment.
        idle = match !hides && at_a_prompt(&hook) == Some(false) {
            true => idle + 1,
            false => 0,
        };
        // Answered in the session: the next prompt there is another one.
        if idle > 1 {
            return None;
        }
    }
}

/// Whether the session of `hook` stands at a permission prompt, where that can be told.
fn at_a_prompt(hook: &Value) -> Option<bool> {
    let text = |k: &str| hook.get(k).and_then(Value::as_str);
    prompts::at_a_prompt(Path::new(text("transcript_path")?), text("session_id")?)
}

/// Hand `hook` to the agent that is there, with what is `kept` for it, and wait for its answer.
fn ask_agent(
    on: impl Fn() -> bool,
    hook: &Value,
    kept: &mut Option<Value>,
    fleet_dir: &Path,
    limit: &Limit,
) -> Heard {
    let conn = own_socket(fleet_dir).and_then(|at| UnixStream::connect(at).ok());
    let Some(mut conn) = conn else {
        return Heard::Nobody;
    };
    let hello = Hello {
        hook: hook.clone(),
        says: true,
        again: true,
        dialog: None,
        kept: kept.clone(),
        closes: false,
    };
    if hand_over(&mut conn, &hello).is_none() {
        return Heard::Nobody;
    }
    let Ok(agent) = conn.try_clone() else {
        return Heard::LetGo;
    };
    let mut said = BufReader::new(conn.take(MAX_LINE));
    // Whether it said anything, and whether it said what to keep.
    let (mut there, mut took) = (false, false);
    loop {
        let mut line = String::new();
        let read = said.read_line(&mut line);
        // Whole, or not at all.
        let Some(line) = read.ok().and_then(|_| line.strip_suffix('\n')) else {
            return match (took, there) {
                (true, _) => Heard::Stopped,
                (false, true) => Heard::LetGo,
                (false, false) => Heard::Nobody,
            };
        };
        // It may have been turned off since.
        if !on() {
            return Heard::LetGo;
        }
        there = true;
        if line.is_empty() {
            limit.set(SILENT);
            continue;
        }
        match serde_json::from_str(line) {
            Ok(Word::Kept(v)) => {
                *kept = Some(v);
                took = true;
            }
            Ok(_) => return Heard::LetGo,
            Err(_) => {
                return match serde_json::from_str(line) {
                    Ok(verdict) => Heard::Verdict(verdict, agent),
                    Err(_) => Heard::LetGo,
                }
            }
        }
    }
}

fn hand_over(conn: &mut UnixStream, hello: &Hello) -> Option<()> {
    let mut line = serde_json::to_vec(hello).ok()?;
    line.push(b'\n');
    conn.write_all(&line).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::agent::dialogs::socket;
    use serde_json::{json, Value};
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::Ordering;

    fn input() -> String {
        json!({"tool_name": "AskUserQuestion", "tool_input": {"questions": [
            {"question": "Which color?", "options": [{"label": "Red"}]}]}})
        .to_string()
    }

    /// An agent that reads the hook's line and says `reply`.
    fn against(reply: &'static str, input: &str) -> (Option<String>, Option<Value>) {
        let (d, l) = fleet("");
        let agent = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut line = String::new();
            BufReader::new(c.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let _ = c.write_all(reply.as_bytes());
            serde_json::from_str(&line).ok()
        });
        let hook = serde_json::from_str(input).unwrap();
        let out = answer(&hook, d.path(), &Limit::default(), (LONG, short));
        (out, agent.join().unwrap())
    }

    #[test]
    fn it_prints_the_agents_answer_and_nothing_else() {
        let (out, heard) = against("{\"answers\":{\"Which color?\":\"Red\"}}\n", &input());
        let out: Value = serde_json::from_str(&out.unwrap()).unwrap();
        let updated = &out["hookSpecificOutput"]["decision"]["updatedInput"];
        assert_eq!(updated["answers"], json!({"Which color?": "Red"}));
        assert_eq!(updated["questions"][0]["options"][0]["label"], "Red");
        assert_eq!(heard.unwrap()["hook"]["tool_name"], "AskUserQuestion");
    }

    #[test]
    fn anything_unexpected_prints_nothing() {
        for reply in [
            "",
            "\n",
            "nonsense\n",
            "{\"answers\":{\"Which color?\":\"Red\"}}", // cut short
            "{\"answers\":{\"Which color?\":1}}\n",
            "{\"answers\":{\"Another?\":\"Red\"}}\n",
            "{\"error\":\"no\"}\n",
        ] {
            assert_eq!(against(reply, &input()).0, None, "{reply}");
        }
        // No agent there.
        let d = tempfile::tempdir().unwrap();
        let hook = serde_json::from_str(&input()).unwrap();
        let to = (LONG, short);
        assert_eq!(answer(&hook, d.path(), &Limit::default(), to), None);
    }

    fn short() {
        std::thread::sleep(Duration::from_millis(20));
    }

    /// A session with the dialog `t1` open, and the fleet folder of its machine.
    struct Session {
        dir: tempfile::TempDir,
        transcript: PathBuf,
    }

    /// One agent: how it takes the hook.
    type Agent = Box<dyn FnOnce(&Session, &Value, &mut UnixStream) + Send>;

    impl Session {
        fn new() -> (Arc<Session>, UnixListener) {
            let (dir, l) = fleet("");
            let transcript = dir.path().join("t.jsonl");
            let s = Session { dir, transcript };
            s.asks("t1");
            (Arc::new(s), l)
        }

        fn row(&self, v: Value) {
            let mut all = std::fs::read_to_string(&self.transcript).unwrap_or_default();
            all.push_str(&format!("{v}\n"));
            std::fs::write(&self.transcript, all).unwrap();
        }

        fn asks(&self, id: &str) {
            let input: Value = serde_json::from_str(&input()).unwrap();
            self.row(json!({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": id, "name": "AskUserQuestion",
                 "input": input["tool_input"]}]}}));
        }

        fn answered(&self, id: &str) {
            self.row(
                json!({"type": "user", "toolUseResult": {"answers": {"Which color?": "Blue"}},
                "message": {"content": [{"type": "tool_result", "tool_use_id": id}]}}),
            );
        }

        fn hook(&self) -> Value {
            let mut hook: Value = serde_json::from_str(&input()).unwrap();
            hook["transcript_path"] = json!(self.transcript);
            hook
        }

        /// A new agent's socket in place of the last one's.
        fn listen(&self) -> UnixListener {
            let path = socket(self.dir.path());
            let _ = std::fs::remove_file(&path);
            UnixListener::bind(path).unwrap()
        }

        fn ends(&self) -> Option<String> {
            self.pausing(short)
        }

        /// What the hook prints, with `pause` before each look for an agent.
        fn pausing(&self, pause: impl FnMut()) -> Option<String> {
            let limit = Limit::default();
            answer(&self.hook(), self.dir.path(), &limit, (LONG, pause))
        }
    }

    /// What the hook prints when these agents run one after the other, each until it has done its
    /// part: and what the hook said to each. None listens after the last.
    fn one_after_another(s: &Arc<Session>, first: UnixListener, agents: Vec<Agent>) -> Ended {
        let its = s.clone();
        let run = std::thread::spawn(move || {
            let (mut said, mut next) = (Vec::new(), Some(first));
            for agent in agents {
                let l = next.take().unwrap_or_else(|| its.listen());
                let (mut c, _) = l.accept().unwrap();
                // Before its connection ends, or the hook could come back to this one.
                drop(l);
                let mut line = String::new();
                let mut from = BufReader::new(c.try_clone().unwrap());
                from.read_line(&mut line).unwrap();
                let hello: Value = serde_json::from_str(&line).unwrap();
                agent(&its, &hello, &mut c);
                said.push(hello);
            }
            said
        });
        let out = s.ends();
        (out, run.join().unwrap())
    }

    type Ended = (Option<String>, Vec<Value>);

    fn says(words: &'static str) -> Agent {
        Box::new(move |_, _, c| {
            let _ = c.write_all(words.as_bytes());
        })
    }

    /// Says `words` to every hook that comes, for as long as the tests run.
    fn answers(l: UnixListener, words: &'static str) {
        std::thread::spawn(move || {
            while let Ok((mut c, _)) = l.accept() {
                let mut from = BufReader::new(c.try_clone().unwrap());
                let _ = from.read_line(&mut String::new());
                let _ = c.write_all(words.as_bytes());
            }
        });
    }

    /// `agent`, which still listens at `l` afterwards and has an answer for whoever comes back.
    fn stays(l: &UnixListener, agent: Agent) -> Agent {
        let l = l.try_clone().unwrap();
        Box::new(move |s, hello, c| {
            answers(l, RED);
            agent(s, hello, c);
        })
    }

    const BESIDE: &str = "{\"beside\":\"t1\"}\n";
    const RED: &str = "{\"answers\":{\"Which color?\":\"Red\"}}\n";

    fn red(out: Option<String>) {
        assert!(out.expect("the answer").contains("\"Red\""));
    }

    /// Each agent that stops is followed by the next, of this version or an older one, and the
    /// answer of the last is the one that counts.
    #[test]
    fn a_hook_goes_from_an_agent_that_stopped_to_the_next() {
        let new = || says(BESIDE);
        let old = || says("");
        let cut = || says("{\"beside\":\"t1\"}\n{\"answers\":{\"Which color?\":\"Blue\"}}");
        let last = |new: bool| match new {
            true => says("{\"beside\":\"t1\"}\n{\"answers\":{\"Which color?\":\"Red\"}}\n"),
            false => says(RED),
        };
        for (before, new) in [
            (vec![new()], true),
            (vec![new()], false),
            (vec![old()], true),
            (vec![old()], false),
            (vec![cut()], true),
            (vec![new(), old(), old(), new(), new()], true),
        ] {
            let n = before.len();
            let (s, l) = Session::new();
            let agents = before.into_iter().chain([last(new)]).collect();
            let (out, said) = one_after_another(&s, l, agents);
            red(out);
            assert_eq!(said.len(), n + 1);
            for hello in &said {
                assert_eq!(hello["hook"], s.hook(), "the same input");
                assert_eq!(hello["again"], true);
            }
            assert_eq!(said[0].get("dialog"), None);
            for hello in &said[1..] {
                assert_eq!(hello["dialog"], "t1");
            }
        }
    }

    /// Its call is not in the transcript: the job's file has it.
    #[test]
    fn a_hook_stays_beside_a_dialog_that_is_not_written() {
        let d = tempfile::tempdir().unwrap();
        let (job, project) = (d.path().join("jobs/job1"), d.path().join("projects/w"));
        std::fs::create_dir_all(&job).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let (state, transcript) = (job.join("state.json"), project.join("s1.jsonl"));
        std::fs::write(&transcript, "").unwrap();
        let mut hook: Value = serde_json::from_str(&input()).unwrap();
        hook["transcript_path"] = json!(transcript);
        let questions = &hook["tool_input"]["questions"];
        let waits = unwritten::tests::state_at("s1", questions, "2026-12-28T10:00:00Z");
        std::fs::write(&state, waits.to_string()).unwrap();
        let mut own = Own::of(&hook);
        assert!(own.stands());
        std::thread::sleep(unwritten::AFTER);
        assert!(own.stands());
        assert!(own.dialog.as_deref().is_some_and(unwritten::is_stand_in));
        // Another agent may know its call by now.
        let row = json!({"type": "assistant", "message": {"content": [{"type": "tool_use",
            "id": "t1", "name": "AskUserQuestion", "input": hook["tool_input"]}]}});
        let mut came_back = Own::of(&hook);
        came_back.dialog = own.dialog.clone();
        std::fs::write(&transcript, format!("{row}\n")).unwrap();
        assert!(came_back.stands());
        assert_eq!(came_back.dialog.as_deref(), Some("t1"));
        std::fs::write(&transcript, "").unwrap();
        std::fs::write(&state, r#"{"sessionId": "s1"}"#).unwrap();
        assert!(own.stands(), "it may be between two waits");
        std::thread::sleep(GONE);
        assert!(!own.stands());
    }

    /// Only by an agent that said which dialog it is for.
    #[test]
    fn a_dialog_is_closed_by_the_agent_that_knows_it() {
        for (words, closes) in [
            (
                "{\"beside\":\"t1\"}\n{\"closed\":\"Nobody answered\"}\n",
                true,
            ),
            ("{\"closed\":\"Nobody answered\"}\n", false),
            (
                "{\"beside\":\"t1\"}\n{\"closed\":\"x\",\"answers\":3}\n",
                false,
            ),
        ] {
            let (s, l) = Session::new();
            let agent = stays(&l, says(words));
            let (out, said) = one_after_another(&s, l, vec![agent]);
            assert_eq!(said[0]["closes"], true);
            let decision = json!({"behavior": "deny", "message": "Nobody answered"});
            let out: Option<Value> = out.map(|o| serde_json::from_str(&o).unwrap());
            let got = out.map(|o| o["hookSpecificOutput"]["decision"].clone());
            assert_eq!(got, closes.then_some(decision), "{words}");
        }
    }

    /// The question came up while the agent was away.
    #[test]
    fn a_hook_waits_for_an_agent_that_is_not_there_yet() {
        let (s, l) = Session::new();
        drop(l);
        // It was asked before in the same words.
        s.answered("t1");
        s.asks("t2");
        let its = s.clone();
        let hook = std::thread::spawn(move || its.ends());
        let l = s.listen();
        let (mut c, _) = l.accept().unwrap();
        let mut from = BufReader::new(c.try_clone().unwrap());
        from.read_line(&mut String::new()).unwrap();
        c.write_all(RED.as_bytes()).unwrap();
        let _ = c.shutdown(std::net::Shutdown::Write);
        red(hook.join().unwrap());
    }

    /// Let go on purpose, it doesn't come back though that agent still listens.
    #[test]
    fn a_hook_that_is_let_go_ends() {
        for words in [
            "\"let_go\"\n",
            "{\"beside\":\"t1\"}\n\"let_go\"\n",
            // Told that it is beside another dialog, and what to say to that.
            "{\"beside\":\"t1\"}\n{\"beside\":\"t2\"}\n{\"answers\":{\"Which color?\":\"Red\"}}\n",
        ] {
            let (s, l) = Session::new();
            let agent = stays(&l, says(words));
            assert_eq!(one_after_another(&s, l, vec![agent]).0, None, "{words}");
        }
    }

    /// An older agent lets go without a word. It is still there then, and does so again.
    #[test]
    fn an_older_agent_that_ends_it_twice_let_it_go() {
        let (s, l) = Session::new();
        std::thread::spawn(move || {
            for _ in 0..2 {
                let (c, _) = l.accept().unwrap();
                let mut line = String::new();
                BufReader::new(c).read_line(&mut line).unwrap();
            }
            answers(l, RED);
        });
        assert_eq!(s.ends(), None);
    }

    /// The dialog was answered in the session as the agent stopped, or while none was there. One in
    /// the same words may be open by now, with a hook of its own.
    #[test]
    fn a_hook_does_not_come_back_for_a_dialog_that_is_over() {
        for (first, next) in [(BESIDE, true), (BESIDE, false), ("", true), ("", false)] {
            let (s, l) = Session::new();
            let over: Agent = Box::new(move |s, _, c| {
                s.answered("t1");
                if next {
                    s.asks("t2");
                }
                let _ = c.write_all(first.as_bytes());
            });
            let agent = stays(&l, over);
            let out = one_after_another(&s, l, vec![agent]).0;
            assert_eq!(out, None, "{first} {next}");
        }
    }

    /// An older agent goes by the words of the questions, and took another dialog for this one.
    #[test]
    fn an_older_agents_answer_is_not_used_once_the_dialog_is_over() {
        let (s, l) = Session::new();
        let late: Agent = Box::new(|s, _, c| {
            s.answered("t1");
            s.asks("t2");
            let _ = c.write_all(RED.as_bytes());
        });
        let (out, said) = one_after_another(&s, l, vec![says(BESIDE), late]);
        assert_eq!((out, said.len()), (None, 2));
    }

    /// The dialog is over, and another one in the same words is open, by the time that the hook has
    /// waited for an agent: that is not its own, and it doesn't ask.
    #[test]
    fn a_dialog_that_is_over_after_the_pause_is_not_asked_about() {
        const BOTH: &str = "{\"beside\":\"t1\"}\n{\"answers\":{\"Which color?\":\"Red\"}}\n";
        for (next, words) in [(true, RED), (false, BOTH)] {
            let (s, l) = Session::new();
            drop(l);
            let mut waits = true;
            let out = s.pausing(|| {
                if std::mem::take(&mut waits) {
                    s.answered("t1");
                    if next {
                        s.asks("t2");
                    }
                    answers(s.listen(), words);
                }
            });
            assert_eq!(out, None, "{next}");
        }
    }

    /// The time runs while no agent is there: not while one has the hook, whose dialog can be used
    /// meanwhile, and again once that one is gone.
    #[test]
    fn the_time_runs_only_while_no_agent_has_the_hook() {
        let (s, l) = Session::new();
        let limit = Arc::new(Limit::default());
        let (its, at) = (s.clone(), limit.clone());
        let hook = std::thread::spawn(move || {
            let hook = its.hook();
            answer(&hook, its.dir.path(), &at, (LONG, short))
        });
        let runs = |yes: bool| {
            let end = Instant::now() + LONG / 2;
            while limit.at().is_some() != yes {
                assert!(Instant::now() < end, "it runs: {}", !yes);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let (c, _) = l.accept().unwrap();
        drop(l);
        let mut line = String::new();
        BufReader::new(c.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        runs(false);
        drop(c);
        runs(true);
        // Over by now, as if all of it had passed.
        limit.set(Duration::ZERO);
        assert_eq!(hook.join().unwrap(), None);
    }

    /// What Claude Code gives a hook for its output is a socket, and may be a pipe.
    #[test]
    fn a_reader_that_is_gone_is_seen() {
        if !crate::test_support::alone("cli::dialog_hook::tests::a_reader_that_is_gone_is_seen") {
            return;
        }
        let (theirs, ours) = UnixStream::pair().unwrap();
        assert!(!unread(&ours));
        theirs.shutdown(std::net::Shutdown::Write).unwrap();
        assert!(!unread(&ours), "it still reads");
        drop(theirs);
        assert!(unread(&ours));
        let (theirs, ours) = std::io::pipe().unwrap();
        assert!(!unread(&ours));
        drop(theirs);
        assert!(unread(&ours));
        // Nothing that anybody reads as it comes.
        assert!(!unread(tempfile::tempfile().unwrap()));
        assert!(!unread(
            std::fs::File::options()
                .write(true)
                .open("/dev/null")
                .unwrap()
        ));
    }

    #[test]
    fn a_hook_ends_where_no_agent_is_to_come() {
        // Turned off, or gone from this machine.
        for toml in [Some("[dialogs]\nanswers = false"), None] {
            let (s, l) = Session::new();
            let path = AgentConfig::path(s.dir.path());
            let off: Agent = Box::new(move |_, _, c| {
                match toml {
                    Some(off) => {
                        let on = std::fs::read_to_string(&path).unwrap();
                        std::fs::write(&path, on + off).unwrap();
                    }
                    None => std::fs::remove_file(&path).unwrap(),
                }
                let _ = c.write_all(BESIDE.as_bytes());
            });
            let agent = stays(&l, off);
            assert_eq!(one_after_another(&s, l, vec![agent]).0, None, "{toml:?}");
        }
    }

    fn bash() -> Value {
        json!({"session_id": "s", "cwd": "/w", "permission_mode": "default",
            "hook_event_name": "PermissionRequest", "tool_name": "Bash",
            "tool_input": {"command": "git push"}})
    }

    /// A fleet folder whose agent has these settings, and a listener at its socket.
    fn fleet(prompts: &str) -> (tempfile::TempDir, UnixListener) {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let own = std::fs::Permissions::from_mode(0o700);
        std::fs::set_permissions(d.path(), own).unwrap();
        let toml = format!(
            "server = \"https://fleet.example\"\ntoken = \"t\"\nmachine = \"m\"\n\
             cert = \"cert.pem\"\n{prompts}\n"
        );
        std::fs::write(AgentConfig::path(d.path()), toml).unwrap();
        let l = UnixListener::bind(socket(d.path())).unwrap();
        (d, l)
    }

    const ON: &str = "[prompts]\nanswers = true";

    /// The agent has said its verdict, and hears the hook out. Where the hook waits for more, end the
    /// connection instead, as an agent does: to shut it only for writing doesn't always wake the
    /// hook's read on macOS (#636).
    fn hear(mut c: UnixStream) {
        let _ = c.read_to_end(&mut Vec::new());
    }

    /// What the hook prints for `input`, whose agent says `reply` once it has the input. It hears the
    /// hook out after a `verdict`, and is gone after anything else.
    fn beside(input: &str, reply: String, verdict: bool) -> Option<String> {
        let (d, l) = fleet(ON);
        let agent = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut line = String::new();
            let mut from = BufReader::new(c.try_clone().unwrap());
            from.read_line(&mut line).unwrap();
            let _ = c.write_all(reply.as_bytes());
            drop(from);
            if verdict {
                hear(c);
            }
        });
        let (input, at) = (input.to_owned(), d.path().to_owned());
        // One that is taken shows, also where the agent is gone and isn't told.
        let ask = move |l: &Limit| {
            let out = allowed(input.as_bytes(), &at, l)?;
            Some(out.told().unwrap_or_else(|| "taken, not told".into()))
        };
        let out = Clock::new().watching(ask, LONG).expect("it ends");
        agent.join().unwrap();
        out
    }

    fn verdict(allow: bool, digest: &str) -> String {
        format!("{}\n", json!({"allow": allow, "digest": digest}))
    }

    #[test]
    fn a_verdict_is_printed_for_the_very_call_it_is_for() {
        let own = prompt::digest(&bash()).unwrap();
        let printed = |reply, verdict| beside(&bash().to_string(), reply, verdict);
        for (allow, behavior) in [(true, "allow"), (false, "deny")] {
            for beats in ["", "\n", "\n\n\n"] {
                let out = printed(format!("{beats}{}", verdict(allow, &own)), true).unwrap();
                let out: Value = serde_json::from_str(&out).unwrap();
                let decision = &out["hookSpecificOutput"]["decision"];
                assert_eq!(decision["behavior"], behavior);
            }
        }
        for reply in [
            verdict(true, "another"),
            "{\"allow\":true}\n".into(),
            "{\"answers\":{\"Which color?\":\"Red\"}}\n".into(),
            "true\n".into(),
            "\n".into(),
            String::new(),
            // Cut short, and one after a line that is none.
            verdict(true, &own).trim_end().into(),
            format!("\n{}", verdict(true, &own).trim_end()),
            format!("no\n{}", verdict(true, &own)),
        ] {
            assert_eq!(printed(reply.clone(), false), None, "{reply:.60}");
        }
    }

    /// The agent is asked about nothing that it can't answer, which would only hold the prompt up.
    #[test]
    fn what_nothing_can_answer_never_reaches_the_agent() {
        let (d, l) = fleet(ON);
        l.set_nonblocking(true).unwrap();
        let with = |k: &str, v: Value| {
            let mut hook = bash();
            hook[k] = v;
            hook.to_string()
        };
        let calls = |input: &str| {
            bash()
                .to_string()
                .replace("{\"command\":\"git push\"}", input)
        };
        for input in [
            String::new(),
            "{".into(),
            "{}".into(),
            "[]".into(),
            "{\"tool_name\": \"EnterWorktree\",".into(),
            input(),
            with("tool_name", json!("AskUserQuestion")),
            with("tool_name", json!("ExitPlanMode")),
            with("permission_mode", json!("dontAsk")),
            with("hook_event_name", json!("PreToolUse")),
            with("tool_input", Value::Null),
            // Not the same to everybody.
            calls(r#"{"command": "ls", "command": "rm"}"#),
            calls(r#"{"a": {"$serde_json::private::RawValue": "1"}}"#),
            calls(r#"{"a": {"\u0024serde_json::private::Number": "1"}}"#),
        ] {
            assert_eq!(ends(&input, d.path()), Ok(None), "{input}");
            assert!(l.accept().is_err(), "{input}");
        }
        let one = calls(r#"{"a": 1}"#);
        let digest = prompt::digest(&serde_json::from_str(&one).unwrap()).unwrap();
        let out = beside(&one, verdict(true, &digest), true);
        assert!(out.is_some(), "any other does");
        // Without the flag, as an older plugin has it, it is for dialogs and worktrees alone.
        for input in ["", "{", "[]", "{}", &bash().to_string()] {
            let (text, at) = (input.to_owned(), d.path().to_owned());
            let ask = move |l: &Limit| respond(text.as_bytes(), &at, l);
            assert_eq!(watching(ask, false, LONG), Ok(None), "{input}");
            assert!(l.accept().is_err(), "{input}");
        }
    }

    /// Of the two hooks beside the prompt to enter a worktree one answers, never both.
    #[test]
    fn a_worktree_of_the_projects_own_is_left_to_the_hook_for_that() {
        let git = |dir: &Path, args: &[&str]| {
            let mut c = std::process::Command::new("git");
            for (k, _) in std::env::vars_os() {
                if k.to_string_lossy().starts_with("GIT_") {
                    c.env_remove(k);
                }
            }
            c.env("GIT_CEILING_DIRECTORIES", dir.parent().unwrap());
            c.arg("-C").arg(dir);
            c.args(["-c", "user.name=T", "-c", "user.email=user@example.com"]);
            // What `scripts/test-runner.sh` says of it went with the rest above.
            c.args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"]);
            assert!(c.args(args).output().unwrap().status.success(), "{args:?}");
        };
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().canonicalize().unwrap().join("shop");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let own = repo.join(".claude/worktrees/own");
        let at = own.to_str().unwrap();
        git(&repo, &["worktree", "add", "-q", "--detach", at]);
        let mut hook = bash();
        hook["cwd"] = json!(repo);
        hook["tool_name"] = json!("EnterWorktree");
        hook["tool_input"] = json!({"path": own});
        let project = Some(repo.into_os_string());
        for (worktrees, comes) in [(true, false), (false, true)] {
            let (d, l) = fleet(&format!("{ON}\nown_worktrees = {worktrees}"));
            l.set_nonblocking(true).unwrap();
            let yes = own_worktree::answer(&hook, d.path(), project.clone());
            assert_eq!(yes.is_some(), worktrees);
            assert_eq!(for_agent(&hook, d.path(), project.clone()), comes);
        }
    }

    /// Turned off while the hook waits: nothing is printed any more, and it goes.
    #[test]
    fn switching_it_off_counts_at_once() {
        let own = prompt::digest(&bash()).unwrap();
        for word in ["\n".to_owned(), verdict(true, &own), verdict(false, &own)] {
            let (d, l) = fleet(ON);
            let toml = AgentConfig::path(d.path());
            let agent = std::thread::spawn(move || {
                let (mut c, _) = l.accept().unwrap();
                BufReader::new(c.try_clone().unwrap())
                    .read_line(&mut String::new())
                    .unwrap();
                c.write_all(b"\n").unwrap();
                let on = std::fs::read_to_string(&toml).unwrap();
                std::fs::write(&toml, on.replace("true", "false")).unwrap();
                // It is well, until the hook is gone, which may be by now.
                while c.write_all(word.as_bytes()).is_ok() {
                    std::thread::sleep(SILENT / 8);
                }
            });
            assert_eq!(ends(&bash().to_string(), d.path()), Ok(None));
            agent.join().unwrap();
        }
    }

    /// Off is off, whatever listens there and says yes.
    #[test]
    fn where_it_is_off_the_prompt_is_as_it_is_without_pooltime() {
        for prompts in [
            "",
            "[prompts]\nown_worktrees = true",
            "[prompts]\nanswers = false",
            "[prompts]\nanswers = \"yes\"",
            "[prompts",
        ] {
            let (d, l) = fleet(prompts);
            l.set_nonblocking(true).unwrap();
            let input = bash().to_string();
            assert_eq!(ends(&input, d.path()), Ok(None), "{prompts}");
            assert!(l.accept().is_err(), "it isn't even asked: {prompts}");
        }
        let (d, l) = fleet(ON);
        std::fs::remove_file(AgentConfig::path(d.path())).unwrap();
        l.set_nonblocking(true).unwrap();
        let input = bash().to_string();
        assert_eq!(ends(&input, d.path()), Ok(None));
        assert!(l.accept().is_err(), "no settings");
    }

    /// The system takes the connection and the input for it, and the prompt may be hidden.
    #[test]
    fn an_agent_that_hangs_holds_no_prompt_up() {
        let asks = |d: &Path| {
            let d = d.to_owned();
            move |l: &Limit| text(bash().to_string().as_bytes(), &d, l)
        };
        // It never takes the connection.
        let (d, _l) = fleet(ON);
        assert_eq!(watching(asks(d.path()), false, SHORT), Ok(None));
        // It takes it, and hangs before its first word, or after some: those count from then on.
        for beats in [0, 3] {
            let (d, l) = fleet(ON);
            let clock = Clock::new();
            let time = clock.clone();
            let agent = std::thread::spawn(move || {
                let mut c = takes(&l);
                for _ in 0..beats {
                    time.beat(&mut c);
                    time.pass(SILENT / 4);
                }
                time.pass(if beats == 0 { LONG } else { SILENT });
                c
            });
            let out = clock.watching(asks(d.path()), LONG);
            assert_eq!(out, Ok(None), "after {beats}");
            drop(agent.join().unwrap());
        }
        // One that is only slow has the time it needs.
        let (d, l) = fleet(ON);
        let clock = Clock::new();
        let time = clock.clone();
        let agent = std::thread::spawn(move || {
            let mut c = takes(&l);
            for _ in 0..8 {
                time.beat(&mut c);
                time.pass(SILENT * 3 / 4);
            }
            let own = prompt::digest(&bash()).unwrap();
            c.write_all(verdict(true, &own).as_bytes()).unwrap();
            hear(c);
        });
        let out = clock.watching(asks(d.path()), SILENT).unwrap();
        assert!(out.expect("its answer").contains("allow"));
        agent.join().unwrap();
    }

    /// A look at the settings that never ends is no reason to wait either.
    #[test]
    fn settings_that_cant_be_read_any_more_hold_no_prompt_up() {
        let (d, l) = fleet(ON);
        let clock = Clock::new();
        let time = clock.clone();
        let (stuck, is_stuck) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let agent = std::thread::spawn(move || {
            let mut c = takes(&l);
            // The agent is well.
            c.write_all(b"\n").unwrap();
            is_stuck.recv().unwrap();
            time.pass(SILENT);
            c
        });
        // They can be read before the agent is asked, and not any more once it said something.
        let looks = std::cell::Cell::new(0);
        let on = move || {
            looks.set(looks.get() + 1);
            if looks.get() > 1 {
                stuck.send(()).unwrap();
                let _ = released.recv();
            }
            true
        };
        let at = d.path().to_owned();
        let ask = move |l: &Limit| {
            let input = bash().to_string();
            allowed_while(on, input.as_bytes(), &at, l, short).and_then(Out::told)
        };
        assert_eq!(clock.watching(ask, SILENT), Ok(None));
        drop(release);
        drop(agent.join().unwrap());
    }

    #[test]
    fn a_socket_that_another_user_could_have_put_there_is_not_asked() {
        use std::os::unix::fs::PermissionsExt;
        let open = |d: &Path| {
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        for input in [bash().to_string(), input()] {
            let (d, l) = fleet(ON);
            l.set_nonblocking(true).unwrap();
            let inner = d.path().join("fleet");
            std::fs::create_dir(&inner).unwrap();
            for f in ["agent.toml", "hook.sock"] {
                std::fs::rename(d.path().join(f), inner.join(f)).unwrap();
            }
            open(&inner);
            assert!(own_socket(&inner).is_some(), "the folder around it is ours");
            open(d.path());
            assert_eq!(own_socket(&inner), None);
            let dialog = input.contains("AskUser");
            let (said, at) = (input.clone(), inner.clone());
            let ask = move |l: &Limit| match dialog {
                true => respond(said.as_bytes(), &at, l),
                false => text(said.as_bytes(), &at, l),
            };
            assert_eq!(watching(ask, false, LONG), Ok(None));
            assert!(l.accept().is_err(), "{input}");
        }
        let d = tempfile::tempdir().unwrap();
        std::fs::write(socket(d.path()), "").unwrap();
        assert_eq!(own_socket(d.path()), None, "no socket");
    }

    /// [`watched`] over `ask`, or "still there" long after it should have ended.
    fn watching(
        ask: impl FnOnce(&Limit) -> Option<String> + Send + 'static,
        left: bool,
        reach: Duration,
    ) -> Result<Option<String>, &'static str> {
        watching_by(Arc::default(), ask, left, reach)
    }

    /// [`watching`], going by the time of `limit`.
    fn watching_by(
        limit: Arc<Limit>,
        ask: impl FnOnce(&Limit) -> Option<String> + Send + 'static,
        left: bool,
        reach: Duration,
    ) -> Result<Option<String>, &'static str> {
        let (say, said) = mpsc::channel();
        std::thread::spawn(move || {
            let look = Duration::from_millis(10);
            say.send(watched(ask, || left, (look, reach), limit))
        });
        said.recv_timeout(LONG / 2).map_err(|_| "still there")
    }

    /// The time a hook goes by, which stands still but for [`Clock::pass`]: how long the machine
    /// takes for anything makes no difference then.
    #[derive(Clone)]
    struct Clock {
        now: Arc<Mutex<Instant>>,
        limit: Arc<Limit>,
    }

    impl Clock {
        fn new() -> Clock {
            let now = Arc::new(Mutex::new(Instant::now()));
            let its = now.clone();
            let limit = Limit {
                at: Mutex::default(),
                now: Box::new(move || *its.lock().unwrap()),
            };
            Clock {
                now,
                limit: Arc::new(limit),
            }
        }

        fn time(&self) -> Instant {
            *self.now.lock().unwrap()
        }

        fn pass(&self, time: Duration) {
            *self.now.lock().unwrap() += time;
        }

        /// The agent says over `c` that it is there, and the hook has heard it.
        fn beat(&self, c: &mut UnixStream) {
            c.write_all(b"\n").unwrap();
            let next = *self.now.lock().unwrap() + SILENT;
            until("the beat counts", || *self.limit.at() == Some(next));
        }

        fn watching(
            &self,
            ask: impl FnOnce(&Limit) -> Option<String> + Send + 'static,
            reach: Duration,
        ) -> Result<Option<String>, &'static str> {
            watching_by(self.limit.clone(), ask, false, reach)
        }
    }

    fn until(what: &str, mut is: impl FnMut() -> bool) {
        let end = Instant::now() + LONG / 2;
        while !is() {
            assert!(Instant::now() < end, "never: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The next hook's connection, with what it says first read.
    fn takes(l: &UnixListener) -> UnixStream {
        let (c, _) = l.accept().unwrap();
        BufReader::new(c.try_clone().unwrap())
            .read_line(&mut String::new())
            .unwrap();
        c
    }

    /// [`allowed`], once it said that it prints it.
    fn text(input: impl Read, fleet_dir: &Path, limit: &Limit) -> Option<String> {
        allowed(input, fleet_dir, limit).and_then(Out::told)
    }

    /// The agent hears that its answer is used, and first: else the owner would be told something else
    /// than what happens.
    #[test]
    fn an_answer_is_printed_only_once_the_agent_knows() {
        let own = prompt::digest(&bash()).unwrap();
        for (digest, off, stays) in [
            (own.as_str(), false, true),
            (own.as_str(), false, false),
            (own.as_str(), true, true),
            ("another", false, true),
        ] {
            let (d, l) = fleet(ON);
            let toml = AgentConfig::path(d.path());
            let word = verdict(true, digest);
            let agent = std::thread::spawn(move || {
                let (mut c, _) = l.accept().unwrap();
                let mut from = BufReader::new(c.try_clone().unwrap());
                let mut said = String::new();
                from.read_line(&mut said).unwrap();
                if off {
                    std::fs::write(&toml, "").unwrap();
                }
                c.write_all(word.as_bytes()).unwrap();
                said.clear();
                if stays {
                    from.read_line(&mut said).unwrap();
                }
                said
            });
            let input = bash().to_string();
            let out = allowed(input.as_bytes(), d.path(), &Limit::default());
            if stays {
                let used = digest == own && !off;
                assert_eq!(out.and_then(Out::told).is_some(), used);
                assert_eq!(agent.join().unwrap(), if used { PRINTS } else { "" });
            } else {
                agent.join().unwrap();
                assert_eq!(out.expect("an answer").told(), None, "it is gone");
            }
        }
    }

    /// A session at a permission prompt, by its process's own file, in the folder of its agent.
    struct AtAPrompt {
        dir: tempfile::TempDir,
        input: Value,
        clock: Clock,
    }

    /// What an agent said so far to a hook that comes back: that it is there, and what to keep.
    const TOOK: &str = "\n{\"kept\":{\"id\":\"p1\"}}\n";
    const LET_GO: &str = "\"let_go\"\n";

    impl AtAPrompt {
        fn new(subagent: bool) -> (AtAPrompt, UnixListener) {
            let (dir, l) = fleet(ON);
            let mut input = bash();
            let profile = dir.path().join("claude");
            std::fs::create_dir_all(profile.join("sessions")).unwrap();
            input["transcript_path"] = json!(profile.join("projects/w/s.jsonl"));
            if subagent {
                input["agent_id"] = json!("a1");
            }
            let clock = Clock::new();
            let s = AtAPrompt { dir, input, clock };
            s.status("waiting");
            (s, l)
        }

        fn status(&self, status: &str) {
            let v = json!({"sessionId": "s", "status": status, "waitingFor": "permission prompt"});
            let dir = self.dir.path().join("claude/sessions");
            std::fs::write(dir.join("7.tmp"), v.to_string()).unwrap();
            std::fs::rename(
                dir.join("7.tmp"),
                dir.join(format!("{}.json", std::process::id())),
            )
            .unwrap();
        }

        fn listen(&self) -> UnixListener {
            let path = socket(self.dir.path());
            let _ = std::fs::remove_file(&path);
            UnixListener::bind(path).unwrap()
        }

        /// What the hook prints, on a thread of its own.
        fn hook(&self) -> std::thread::JoinHandle<Result<Option<String>, &'static str>> {
            let (input, at) = (self.input.to_string(), self.dir.path().to_owned());
            let (clock, toml) = (self.clock.clone(), at.clone());
            let on = move || AgentConfig::load(&toml).is_ok_and(|c| c.prompts.answers);
            let ask = move |l: &Limit| {
                allowed_while(on, input.as_bytes(), &at, l, short).and_then(Out::told)
            };
            std::thread::spawn(move || clock.watching(ask, REACH))
        }
    }

    /// The next hook's connection, and what it says first.
    fn hello(l: &UnixListener) -> (UnixStream, Value) {
        let (c, _) = l.accept().unwrap();
        let mut line = String::new();
        let mut from = BufReader::new(c.try_clone().unwrap());
        from.read_line(&mut line).unwrap();
        (c, serde_json::from_str(&line).unwrap())
    }

    #[test]
    fn a_hook_beside_a_prompt_goes_from_an_agent_that_stopped_to_the_next() {
        for subagent in [false, true] {
            let (s, l) = AtAPrompt::new(subagent);
            let hook = s.hook();
            let (mut c, first) = hello(&l);
            assert_eq!((&first["again"], first.get("kept")), (&json!(true), None));
            c.write_all(TOOK.as_bytes()).unwrap();
            // It stops, and so does the next one before it took the prompt.
            drop((c, l));
            let l = s.listen();
            drop((hello(&l), l));
            let l = s.listen();
            let (mut c, last) = hello(&l);
            assert_eq!(last["hook"], first["hook"]);
            assert_eq!(last["kept"], json!({"id": "p1"}), "as it was given");
            c.write_all(TOOK.as_bytes()).unwrap();
            let own = prompt::digest(&s.input).unwrap();
            c.write_all(verdict(true, &own).as_bytes()).unwrap();
            hear(c);
            let out = hook.join().unwrap().unwrap();
            assert!(out.expect("the answer").contains("allow"), "{subagent}");
        }
    }

    /// Whoever would have an answer for it afterwards: it doesn't ask.
    #[test]
    fn a_hook_beside_a_prompt_that_is_let_go_stays_away() {
        for (what, words) in [
            ("let go", format!("{TOOK}{LET_GO}")),
            ("let go at once", format!("\n{LET_GO}")),
            ("an older agent, which may show the prompt", "\n".into()),
            ("no agent took it", String::new()),
        ] {
            let (s, l) = AtAPrompt::new(true);
            let hook = s.hook();
            let (mut c, _) = hello(&l);
            c.write_all(words.as_bytes()).unwrap();
            drop(c);
            assert_eq!(hook.join().unwrap(), Ok(None), "{what}");
            l.set_nonblocking(true).unwrap();
            assert!(l.accept().is_err(), "{what}");
        }
    }

    /// While no agent is there.
    #[test]
    fn a_hook_beside_a_prompt_waits_no_longer_than_it_may() {
        type Event = fn(&AtAPrompt);
        let events: [(&str, bool, Event); 5] = [
            ("its prompt was answered", false, |s| s.status("busy")),
            ("turned off", false, |s| {
                std::fs::write(AgentConfig::path(s.dir.path()), "").unwrap();
            }),
            ("none comes", false, |s| s.clock.pass(AWAY)),
            ("it hides its prompt", true, |s| s.clock.pass(SILENT)),
            ("turned off, hidden", true, |s| {
                std::fs::write(AgentConfig::path(s.dir.path()), "").unwrap();
            }),
        ];
        for (what, subagent, happens) in events {
            let (s, l) = AtAPrompt::new(subagent);
            let hook = s.hook();
            let (mut c, _) = hello(&l);
            c.write_all(TOOK.as_bytes()).unwrap();
            drop((c, l));
            // It looks for the next one.
            std::thread::sleep(Duration::from_millis(200));
            assert!(!hook.is_finished(), "{what}: too soon");
            happens(&s);
            assert_eq!(hook.join().unwrap(), Ok(None), "{what}");
        }
    }

    /// Each of them says that it is there, and stops.
    #[test]
    fn agents_that_stop_one_after_another_hide_no_prompt_for_good() {
        for lasts in [false, true] {
            let (s, mut l) = AtAPrompt::new(true);
            let hook = s.hook();
            for agent in 0..2 {
                let (mut c, _) = hello(&l);
                c.write_all(TOOK.as_bytes()).unwrap();
                if agent == 1 && lasts {
                    let end = s.clock.time() + LASTS;
                    while s.clock.time() < end {
                        s.clock.pass(SILENT / 2);
                        s.clock.beat(&mut c);
                    }
                }
                drop((c, l));
                l = s.listen();
            }
            if lasts {
                // It comes to the next one.
                let (mut c, _) = hello(&l);
                c.write_all(LET_GO.as_bytes()).unwrap();
            }
            assert_eq!(hook.join().unwrap(), Ok(None), "{lasts}");
        }
    }

    /// The next agent takes the connection and says nothing. A prompt that is hidden has no more time
    /// for that than since the last word.
    #[test]
    fn a_hook_that_came_back_to_an_agent_that_hangs_goes() {
        for subagent in [false, true] {
            let (s, l) = AtAPrompt::new(subagent);
            let hook = s.hook();
            let (mut c, _) = hello(&l);
            c.write_all(TOOK.as_bytes()).unwrap();
            let next = s.listen();
            drop((c, l));
            let hangs = hello(&next);
            s.clock.pass(SILENT);
            assert_eq!(hook.join().unwrap(), Ok(None), "{subagent}");
            drop(hangs);
        }
    }

    /// What the hook beside a permission prompt prints for `input`, however long that takes.
    fn ends(input: &str, fleet: &Path) -> Result<Option<String>, &'static str> {
        let (input, fleet) = (input.to_owned(), fleet.to_owned());
        let ask = move |l: &Limit| text(input.as_bytes(), &fleet, l);
        Clock::new().watching(ask, LONG)
    }

    const LONG: Duration = Duration::from_secs(60);
    const SHORT: Duration = Duration::from_millis(100);

    #[test]
    fn it_ends_when_what_called_it_is_gone_or_nothing_is_reached() {
        // The listener takes connections and says nothing.
        let (d, _l) = fleet(ON);
        let waits = {
            let at = d.path().to_owned();
            move |l: &Limit| respond(input().as_bytes(), &at, l)
        };
        assert_eq!(watching(waits, true, LONG), Ok(None), "gone");
        // Gone as the answer comes, and there was no look before.
        let gone = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let goes = gone.clone();
        let answered = move |_: &Limit| {
            goes.store(true, Ordering::SeqCst);
            Some("yes")
        };
        let left = || gone.load(Ordering::SeqCst);
        assert_eq!(watched(answered, left, (LONG, LONG), Arc::default()), None);
        // The input never ends.
        let (stdin, _open) = UnixStream::pair().unwrap();
        for ask in [respond, text] {
            for (left, reach) in [(false, SHORT), (true, LONG)] {
                let (stdin, at) = (stdin.try_clone().unwrap(), d.path().to_owned());
                let reads = move |l: &Limit| ask(stdin, &at, l);
                assert_eq!(watching(reads, left, reach), Ok(None), "no input");
            }
        }
    }

    /// Once the agent has the input the owner may take their time: a dialog can be used meanwhile.
    #[test]
    fn there_is_no_limit_beside_a_dialog_once_the_agent_has_it() {
        let (d, l) = fleet("");
        let clock = Clock::new();
        let time = clock.clone();
        std::thread::spawn(move || {
            let mut c = takes(&l);
            until("no limit", || time.limit.at().is_none());
            time.pass(AWAY * 2);
            let _ = c.write_all(b"{\"answers\":{\"Which color?\":\"Red\"}}\n");
        });
        let at = d.path().to_owned();
        let ask = move |l: &Limit| respond(input().as_bytes(), &at, l);
        let out = clock.watching(ask, REACH).expect("it ends");
        assert!(out.expect("the answer it waited for").contains("Red"));
    }
}
