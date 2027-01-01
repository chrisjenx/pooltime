//! Replies to a running background session through Claude Code's background service, the way
//! the agents view's peek box sends them: one JSON line `{"proto":1,"op":"reply",...}` on the
//! service's control socket, answered by one JSON line. Internal and unstable, like the job files.

use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use tokio::time::Instant;

use anyhow::{bail, Context};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use super::at_prompt::{Guard, Runs};

const PROTO: u32 = 1;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_ANSWER: u64 = 64 * 1024;
const RETRY_EVERY: Duration = Duration::from_millis(200);
/// Retries while the session starts or will not take a reply yet (`ESTARTING`, `ENOREPLY`).
const BUSY_RETRIES: u32 = 10;
// While the session restarts (`ERESPAWNING`), which takes longer, a reply retries until its
// deadline (`ClaudeCli::reply_session`'s, inside the server's wait for the answer).

/// How the error of a reply ends that nobody knows the end of: a dialog or the background service
/// may have it. Any other error means that nothing was delivered (but
/// [`REPLY_QUEUED`](super::actions::REPLY_QUEUED)).
pub const REPLY_UNSURE: &str = "the reply may or may not have arrived";

/// The service requests a reply made: each one's answer code (`ok`, the service's code, or
/// `unreachable` / `no-answer`) and how long it took. Never the text or the key.
#[derive(Debug, Default)]
pub struct Trace {
    tries: Vec<(String, u64)>,
}

impl Trace {
    fn push(&mut self, code: &str, took: Duration) {
        self.tries.push((
            code.to_owned(),
            took.as_millis().try_into().unwrap_or(u64::MAX),
        ));
    }

    /// The tries, a run of the same answer as one: `[ENOREPLY×12 0–3ms, ok 1ms]`.
    pub fn summary(&self) -> String {
        let mut runs: Vec<(&str, usize, u64, u64)> = Vec::new();
        for (code, ms) in &self.tries {
            match runs.last_mut() {
                Some((c, n, lo, hi)) if c == code => {
                    *n += 1;
                    *lo = (*lo).min(*ms);
                    *hi = (*hi).max(*ms);
                }
                _ => runs.push((code, 1, *ms, *ms)),
            }
        }
        let parts: Vec<String> = runs
            .iter()
            .map(|(c, n, lo, hi)| match (n, lo == hi) {
                (1, _) => format!("{c} {lo}ms"),
                (_, true) => format!("{c}×{n} {lo}ms"),
                _ => format!("{c}×{n} {lo}–{hi}ms"),
            })
            .collect();
        format!("[{}]", parts.join(", "))
    }
}

/// How a reply went.
#[derive(Debug, PartialEq, Eq)]
pub enum Delivery {
    Sent,
    /// The service has no live worker for the job: the session is not running.
    NotRunning,
    /// The service could not be reached, so nothing was delivered.
    Unreachable(String),
    /// The service answered with an error, or the reply may or may not have arrived.
    Failed(String),
    /// Not sent: the dialog open there is not the one it is for.
    MovedOn,
    /// Not sent: a permission prompt is open there, or nobody can say.
    AtPrompt,
}

/// What to send, and the one dialog it may answer, where that is known.
#[derive(Clone, Copy)]
pub struct Words<'a> {
    pub text: &'a str,
    pub only: Option<&'a ForDialog>,
    /// Set for words that must not go to a permission prompt.
    pub guard: Option<&'a Guard>,
}

impl<'a> From<&'a str> for Words<'a> {
    fn from(text: &'a str) -> Words<'a> {
        Words {
            text,
            only: None,
            guard: None,
        }
    }
}

/// The dialog of job `job_id` that a reply is for: the id of its call, empty for a reply that is
/// for none.
#[derive(Clone, Debug)]
pub struct ForDialog {
    pub config_dir: PathBuf,
    pub session_id: String,
    pub job_id: String,
    pub id: String,
    /// As in [`Target`].
    pub or_nowhere: bool,
}

/// The dialog a reply is for.
#[derive(Clone, Copy, Debug)]
pub struct Target<'a> {
    /// The id of its call, empty for a reply that is for none.
    pub id: &'a str,
    /// The words go into the process it has or nowhere: they never wait for the session to start, nor
    /// start it. For a question dialog they don't go either while something else is open in front of it
    /// (a permission prompt, say), which Claude Code would queue them behind.
    pub or_nowhere: bool,
}

impl<'a> From<&'a str> for Target<'a> {
    fn from(id: &'a str) -> Target<'a> {
        Target {
            id,
            or_nowhere: false,
        }
    }
}

impl ForDialog {
    /// Whether it is what is open there now.
    pub async fn open(&self) -> bool {
        let d = self.clone();
        let is = move || {
            let at = (&*d.config_dir, &*d.session_id, &*d.job_id);
            match d.or_nowhere && !d.id.is_empty() {
                true => super::peek::waits_at(at, &d.id),
                false => super::peek::dialog_is(at.0, at.1, at.2, &d.id),
            }
        };
        tokio::task::spawn_blocking(is).await.unwrap_or(false)
    }
}

/// `/tmp/cc-daemon-<uid>/<first 8 hex of sha256(absolute config dir)>/control.sock`.
pub fn control_socket(config_dir: &Path, uid: u32) -> PathBuf {
    let dir = absolute(config_dir);
    let hash = hex::encode(Sha256::digest(dir.to_string_lossy().as_bytes()));
    PathBuf::from("/tmp")
        .join(format!("cc-daemon-{uid}"))
        .join(&hash[..8])
        .join("control.sock")
}

/// Lexically absolute, like Node's `path.resolve`: joined onto the working directory when
/// relative, `.` and `..` folded, no trailing slash. Symlinks are not followed.
fn absolute(p: &Path) -> PathBuf {
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    let mut out = PathBuf::from("/");
    for c in joined.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(n) => out.push(n),
            Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
        }
    }
    out
}

/// The key the service wants with every reply, from `<config>/daemon/control.key`.
fn control_key(config_dir: &Path) -> Option<String> {
    let file = config_dir.join("daemon").join("control.key");
    let meta = std::fs::metadata(&file).ok()?;
    if !meta.is_file() || meta.len() > 4096 {
        return None;
    }
    let key = std::fs::read_to_string(file).ok()?.trim().to_owned();
    (!key.is_empty()).then_some(key)
}

/// The service's answer, or why there is none. `connected` says whether the request may have
/// reached the service.
#[derive(Debug)]
enum Answer {
    Value(Value),
    NoAnswer { connected: bool, error: String },
}

async fn request(sock: &Path, body: &Value, timeout: Duration) -> Answer {
    let mut connected = false;
    let run = async {
        let stream = UnixStream::connect(sock).await?;
        connected = true;
        let (read, mut write) = stream.into_split();
        let mut line = serde_json::to_vec(body)?;
        line.push(b'\n');
        write.write_all(&line).await?;
        let mut answer = String::new();
        BufReader::new(read.take(MAX_ANSWER))
            .read_line(&mut answer)
            .await?;
        if answer.is_empty() {
            bail!("the background service closed the connection without answering");
        }
        serde_json::from_str::<Value>(&answer).context("the background service's answer")
    };
    match tokio::time::timeout(timeout, run).await {
        Ok(Ok(v)) => Answer::Value(v),
        Ok(Err(e)) => Answer::NoAnswer {
            connected,
            error: format!("{e:#}"),
        },
        Err(_) => Answer::NoAnswer {
            connected,
            error: "the background service did not answer in time".into(),
        },
    }
}

/// The service's socket for `config_dir`, or why it must not be used: the folder is in shared
/// /tmp, so only one that is ours alone, as Claude Code makes it.
fn our_socket(config_dir: &Path) -> Result<PathBuf, String> {
    let sock = control_socket(config_dir, crate::fsutil::uid());
    if let Some(top) = sock.parent().and_then(Path::parent) {
        if top.exists() && !crate::fsutil::is_private_dir(top) {
            return Err(format!("{} is not private to this user", top.display()));
        }
    }
    Ok(sock)
}

/// Send `text` to job `job_id` as the user's next message, through the service socket `sock`,
/// answering by `deadline`. Each request goes in `trace`.
pub async fn reply_at(
    sock: &Path,
    config_dir: &Path,
    job_id: &str,
    words: Words<'_>,
    deadline: Instant,
    trace: &mut Trace,
) -> Delivery {
    send(
        sock,
        config_dir,
        job_id,
        words,
        RETRY_EVERY,
        deadline,
        trace,
    )
    .await
}

/// Whether the service has a live worker for job `job_id` (`has`: present and alive, even if it
/// is still loading), or `None` when it can't say (not reachable, or a service without `has`).
/// Once it has one, a reply goes to that worker (waiting while it starts) rather than finding no
/// job and restarting it a second time.
pub async fn present_at(sock: &Path, config_dir: &Path, job_id: &str) -> Option<bool> {
    let body = json!({
        "proto": PROTO, "op": "has", "short": job_id, "auth": control_key(config_dir)
    });
    match request(sock, &body, REQUEST_TIMEOUT).await {
        Answer::Value(v) if v.get("ok").and_then(Value::as_bool) == Some(true) => {
            let yes = |k: &str| v.get(k).and_then(Value::as_bool);
            Some(yes("present")? && yes("alive")?)
        }
        _ => None,
    }
}

/// How the background service takes a request that changes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Service {
    /// It answers, and runs since then (Unix ms).
    Up(u64),
    /// It takes the request and says nothing.
    Stuck,
    /// None is there.
    Gone,
}

async fn state_at(sock: &Path, config_dir: &Path, job_id: &str) -> Service {
    let body = json!({
        "proto": PROTO, "op": "has", "short": job_id, "auth": control_key(config_dir)
    });
    match request(sock, &body, REQUEST_TIMEOUT).await {
        Answer::NoAnswer {
            connected: true, ..
        } => Service::Stuck,
        Answer::NoAnswer { .. } => Service::Gone,
        // It makes its socket when it starts.
        Answer::Value(_) => {
            let made = std::fs::metadata(sock).and_then(|m| m.modified()).ok();
            let made = made.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
            Service::Up(made.map_or(0, |t| t.as_millis() as u64))
        }
    }
}

/// What became of one request to give a session words ([`super::say`]).
pub(super) enum Once {
    Sent,
    /// The session doesn't take any yet. Nothing was delivered, as with the next two.
    NotYet,
    /// The service has no process of it, or starts one now.
    NotRunning,
    Refused(String),
    /// It may have arrived.
    Unsure,
}

/// Whether the service at `sock` runs job `job_id`.
async fn runs_at(sock: &Path, config_dir: &Path, job_id: &str) -> Runs {
    match present_at(sock, config_dir, job_id).await {
        None => Runs::of(None, state_at(sock, config_dir, job_id).await),
        present => Runs::of(present, Service::Stuck),
    }
}

impl super::ClaudeCli {
    /// Whether the process of a session is gone, for sure ([`Guard::ended`]).
    pub(crate) async fn session_ended(&self, session_id: &str) -> bool {
        let dir = self.resolved_config_dir();
        let (d, sid) = (dir.clone(), session_id.to_owned());
        let job = tokio::task::spawn_blocking(move || super::peek::job_for_session(&d, &sid));
        let (Some(job_id), Ok(sock)) = (job.await.ok().flatten(), self.service_socket(&dir)) else {
            return false;
        };
        let guard = Guard {
            config_dir: dir.clone(),
            session_id: session_id.to_owned(),
            job_id: job_id.clone(),
        };
        guard.ended(|| runs_at(&sock, &dir, &job_id)).await
    }

    /// Whether `guard` lets words to its session now.
    pub(super) async fn guard_clear(&self, guard: &Guard) -> bool {
        let sock = self.service_socket(&guard.config_dir);
        let runs = || async {
            match &sock {
                Ok(sock) => runs_at(sock, &guard.config_dir, &guard.job_id).await,
                Err(_) => Runs::Maybe,
            }
        };
        guard.clear(runs).await
    }

    /// Whether the background service says that it runs the session: what can't be told counts as no.
    pub(super) async fn runs(&self, guard: &Guard) -> Result<(), super::say::No> {
        use super::say::No;
        let (dir, job) = (&guard.config_dir, &guard.job_id);
        let sock = self.service_socket(dir).map_err(|_| No::Stopped)?;
        match present_at(&sock, dir, job).await {
            Some(true) => Ok(()),
            Some(false) => Err(No::Stopped),
            None => match state_at(&sock, dir, job).await {
                Service::Stuck => Err(No::Busy),
                _ => Err(No::Stopped),
            },
        }
    }

    /// Ask the background service once to give `text` to job `job_id` as its user's next message.
    pub(super) async fn once(&self, config_dir: &Path, job_id: &str, text: &str) -> Once {
        let Ok(sock) = self.service_socket(config_dir) else {
            return Once::NotRunning;
        };
        let key = control_key(config_dir);
        let body = json!({
            "proto": PROTO, "op": "reply", "short": job_id, "text": text, "auth": key
        });
        let v = match request(&sock, &body, REQUEST_TIMEOUT).await {
            Answer::Value(v) => v,
            Answer::NoAnswer { connected, .. } if connected => return Once::Unsure,
            Answer::NoAnswer { .. } => return Once::NotRunning,
        };
        if v.get("ok").and_then(Value::as_bool) == Some(true) {
            return Once::Sent;
        }
        match v.get("code").and_then(Value::as_str) {
            Some("ENOJOB" | "ERESPAWNING") => Once::NotRunning,
            Some("ESTARTING" | "ENOREPLY") => Once::NotYet,
            // It may have changed since it was read: the next time has the new one.
            Some("EAUTH") if control_key(config_dir) != key => Once::NotYet,
            code => Once::Refused(code.unwrap_or("no reason").to_owned()),
        }
    }

    /// [`state_at`] for this CLI's service, before a reply that it may have goes again.
    pub(crate) async fn service_state(&self, session_id: &str) -> Service {
        let dir = self.resolved_config_dir();
        let Ok(sock) = self.service_socket(&dir) else {
            return Service::Gone;
        };
        let (d, sid) = (dir.clone(), session_id.to_owned());
        let job = tokio::task::spawn_blocking(move || super::peek::job_for_session(&d, &sid));
        let job = job.await.ok().flatten().unwrap_or_default();
        state_at(&sock, &dir, &job).await
    }

    /// The service socket to talk to: Claude Code's own for the config dir (or a test's).
    fn service_socket(&self, config_dir: &Path) -> Result<PathBuf, String> {
        #[cfg(test)]
        if let Some(sock) = &self.control_socket {
            return Ok(sock.clone());
        }
        our_socket(config_dir)
    }

    /// [`reply_at`] through this CLI's service.
    pub(crate) async fn deliver(
        &self,
        config_dir: &Path,
        job_id: &str,
        words: Words<'_>,
        deadline: Instant,
        trace: &mut Trace,
    ) -> Delivery {
        match self.service_socket(config_dir) {
            Ok(sock) => reply_at(&sock, config_dir, job_id, words, deadline, trace).await,
            Err(e) => Delivery::Unreachable(e),
        }
    }

    /// [`present_at`] on this CLI's service.
    pub(crate) async fn job_present(&self, job_id: &str) -> Option<bool> {
        let dir = self.resolved_config_dir();
        present_at(&self.service_socket(&dir).ok()?, &dir, job_id).await
    }
}

async fn send(
    sock: &Path,
    config_dir: &Path,
    job_id: &str,
    words: impl Into<Words<'_>>,
    retry_every: Duration,
    deadline: Instant,
    trace: &mut Trace,
) -> Delivery {
    let Words { text, only, guard } = words.into();
    let mut key = control_key(config_dir);
    let mut busy = 0;
    let mut reauthed = false;
    // Why the last try did not get through, for when time runs out.
    let mut last: Option<String> = None;
    let gave_up =
        |error: &str| Delivery::Failed(format!("{error} (gave up waiting for the session)"));
    loop {
        let body = json!({
            "proto": PROTO, "op": "reply", "short": job_id, "text": text, "auth": key
        });
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return match &last {
                Some(e) => gave_up(e),
                None => Delivery::Failed("no time left to send the reply".into()),
            };
        }
        // Before every try: the dialog may have been answered while the session was busy.
        if let Some(d) = only {
            if !d.open().await {
                trace.push("moved-on", Duration::ZERO);
                return Delivery::MovedOn;
            }
        }
        // Last, and before every try as well: one may have come up meanwhile.
        if let Some(g) = guard {
            if !g.clear(|| runs_at(sock, config_dir, job_id)).await {
                trace.push("at-prompt", Duration::ZERO);
                return Delivery::AtPrompt;
            }
        }
        let asked = Instant::now();
        let answer = request(sock, &body, REQUEST_TIMEOUT.min(left)).await;
        let took = asked.elapsed();
        let v = match answer {
            Answer::Value(v) => v,
            Answer::NoAnswer {
                connected: false,
                error,
            } => {
                trace.push("unreachable", took);
                return Delivery::Unreachable(error);
            }
            Answer::NoAnswer {
                connected: true,
                error,
            } => {
                trace.push("no-answer", took);
                return Delivery::Failed(format!("{error}; {REPLY_UNSURE}"));
            }
        };
        if v.get("ok").and_then(Value::as_bool) == Some(true) {
            trace.push("ok", took);
            return Delivery::Sent;
        }
        let code = v.get("code").and_then(Value::as_str).unwrap_or("");
        trace.push(if code.is_empty() { "error" } else { code }, took);
        let error = v
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("the background service refused the reply")
            .to_owned();
        match code {
            "ENOJOB" => return Delivery::NotRunning,
            "ESTARTING" | "ENOREPLY" if busy < BUSY_RETRIES => busy += 1,
            // It may take longer with a long conversation: that passes.
            "ESTARTING" | "ENOREPLY" => return gave_up(&error),
            "ERESPAWNING" => {}
            "EAUTH" if !reauthed => {
                // The service may have rotated its key since it was read.
                reauthed = true;
                let fresh = control_key(config_dir);
                if fresh == key {
                    return Delivery::Failed(error);
                }
                key = fresh;
                continue;
            }
            _ => return Delivery::Failed(error),
        }
        if Instant::now() + retry_every >= deadline {
            return gave_up(&error);
        }
        last = Some(error);
        tokio::time::sleep(retry_every).await;
    }
}

/// A background service on `sock` whose job takes the words it is given when `takes(job, words)`, and
/// runs no other (tests). Answers what was taken.
#[cfg(test)]
pub(crate) fn fake_service(
    sock: &Path,
    takes: impl Fn(&str, &str) -> bool + Send + 'static,
) -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
    let taken = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let listener = tokio::net::UnixListener::bind(sock).unwrap();
    let log = taken.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (read, mut write) = stream.into_split();
            let mut line = String::new();
            let _ = BufReader::new(read).read_line(&mut line).await;
            let req: Value = serde_json::from_str(&line).unwrap_or_default();
            let of = |k: &str| req[k].as_str().unwrap_or_default().to_owned();
            let answer = match of("op").as_str() {
                "reply" if takes(&of("short"), &of("text")) => {
                    log.lock().unwrap().push(of("text"));
                    json!({"ok": true})
                }
                "reply" => json!({"ok": false, "code": "ENOJOB", "error": "no such job"}),
                _ => json!({"ok": false, "code": "EUNKNOWN", "error": "malformed request"}),
            };
            let _ = write.write_all(format!("{answer}\n").as_bytes()).await;
        }
    });
    taken
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::net::UnixListener;

    #[test]
    fn socket_path_hashes_the_absolute_config_dir() {
        // sha256("/Users/x/.claude") starts c72cc1ce.
        let want = PathBuf::from("/tmp/cc-daemon-501/c72cc1ce/control.sock");
        assert_eq!(control_socket(Path::new("/Users/x/.claude"), 501), want);
        assert_eq!(
            control_socket(Path::new("/Users/x/./y/../.claude/"), 501),
            want
        );
    }

    /// A fake service answering each request with the next canned line; records the requests.
    fn serve(sock: PathBuf, answers: Vec<&'static str>) -> Arc<Mutex<Vec<Value>>> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let listener = UnixListener::bind(&sock).unwrap();
        let log = seen.clone();
        tokio::spawn(async move {
            for answer in answers {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                BufReader::new(read).read_line(&mut line).await.unwrap();
                log.lock()
                    .unwrap()
                    .push(serde_json::from_str(&line).unwrap());
                if !answer.is_empty() {
                    write.write_all(answer.as_bytes()).await.unwrap();
                    write.write_all(b"\n").await.unwrap();
                }
            }
        });
        seen
    }

    #[test]
    fn a_trace_sums_up_runs_of_the_same_answer() {
        let mut t = Trace::default();
        for ms in [0, 3, 1] {
            t.push("ENOREPLY", Duration::from_millis(ms));
        }
        t.push("ok", Duration::from_millis(1));
        assert_eq!(t.summary(), "[ENOREPLY×3 0–3ms, ok 1ms]");
        assert_eq!(Trace::default().summary(), "[]");
    }

    fn far() -> Instant {
        Instant::now() + Duration::from_secs(60)
    }

    #[tokio::test]
    async fn a_restarting_session_is_retried_until_the_deadline() {
        let cfg = config_with_key("k1");
        let sock = cfg.path().join("c.sock");
        serve(
            sock.clone(),
            vec![r#"{"ok":false,"code":"ERESPAWNING","error":"respawning"}"#; 200],
        );
        let started = Instant::now();
        let got = send(
            &sock,
            cfg.path(),
            "a",
            "t",
            Duration::from_millis(20),
            started + Duration::from_millis(400),
            &mut Trace::default(),
        )
        .await;
        assert!(
            matches!(&got, Delivery::Failed(e) if e.contains("respawning") && e.contains("gave up")),
            "{got:?}"
        );
        // The deadline is honoured; the last sleep may wake a little after it on a busy runner.
        assert!(
            started.elapsed() <= Duration::from_millis(400 + 200),
            "{:?}",
            started.elapsed()
        );
    }

    fn config_with_key(key: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("daemon")).unwrap();
        std::fs::write(dir.path().join("daemon/control.key"), format!("{key}\n")).unwrap();
        dir
    }

    /// While the session was busy its dialog was answered and another one opened: the retry sees it.
    #[tokio::test]
    async fn every_try_looks_whether_the_dialog_is_still_the_one() {
        let cfg = config_with_key("k1");
        let sock = cfg.path().join("c.sock");
        let project = cfg.path().join("projects/p");
        std::fs::create_dir_all(&project).unwrap();
        let ask = |id: &str| {
            json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": id,
                "name": "AskUserQuestion", "input": {"questions": []}}]}})
            .to_string()
        };
        let file = project.join("s-1.jsonl");
        std::fs::write(&file, ask("t1")).unwrap();
        let seen = serve(
            sock.clone(),
            vec![
                r#"{"ok":false,"code":"ESTARTING","error":"starting"}"#,
                r#"{"ok":true}"#,
            ],
        );
        let only = ForDialog {
            config_dir: cfg.path().to_path_buf(),
            session_id: "s-1".into(),
            job_id: "aacb3435".into(),
            id: "t1".into(),
            or_nowhere: false,
        };
        let words = Words {
            text: "Yes.",
            only: Some(&only),
            guard: None,
        };
        let mut trace = Trace::default();
        let wait = Duration::from_millis(400);
        let sent = send(
            &sock,
            cfg.path(),
            "aacb3435",
            words,
            wait,
            far(),
            &mut trace,
        );
        let next = async {
            while seen.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            std::fs::write(&file, ask("t2")).unwrap();
        };
        let (got, ()) = tokio::join!(sent, next);
        assert_eq!(got, Delivery::MovedOn);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    /// A permission prompt that came up while the service had the words wait gets none of them.
    #[tokio::test]
    async fn every_try_looks_for_a_permission_prompt() {
        let cfg = config_with_key("k1");
        let sock = cfg.path().join("c.sock");
        let sessions = cfg.path().join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let file = sessions.join(format!("{}.json", std::process::id()));
        std::fs::write(&file, r#"{"jobId":"aacb3435","status":"busy"}"#).unwrap();
        let seen = serve(
            sock.clone(),
            vec![
                r#"{"ok":false,"code":"ESTARTING","error":"starting"}"#,
                r#"{"ok":true}"#,
            ],
        );
        let guard = Guard {
            config_dir: cfg.path().to_path_buf(),
            session_id: "s-1".into(),
            job_id: "aacb3435".into(),
        };
        let words = Words {
            text: "Yes.",
            only: None,
            guard: Some(&guard),
        };
        let (mut trace, wait) = (Trace::default(), Duration::from_millis(400));
        let sent = send(
            &sock,
            cfg.path(),
            "aacb3435",
            words,
            wait,
            far(),
            &mut trace,
        );
        let next = async {
            while seen.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let at = r#"{"jobId":"aacb3435","status":"waiting","waitingFor":"permission prompt"}"#;
            std::fs::write(&file, at).unwrap();
        };
        let (got, ()) = tokio::join!(sent, next);
        assert_eq!(got, Delivery::AtPrompt);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn sends_one_line_with_the_key_and_retries_while_starting() {
        let cfg = config_with_key("k1");
        let sock = cfg.path().join("c.sock");
        let seen = serve(
            sock.clone(),
            vec![
                r#"{"ok":false,"code":"ESTARTING","error":"starting"}"#,
                r#"{"ok":true,"op":"reply"}"#,
            ],
        );
        let got = send(
            &sock,
            cfg.path(),
            "aacb3435",
            "hi there",
            Duration::ZERO,
            far(),
            &mut Trace::default(),
        )
        .await;
        assert_eq!(got, Delivery::Sent);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(
            seen[0],
            json!({"proto": 1, "op": "reply", "short": "aacb3435", "text": "hi there", "auth": "k1"})
        );
    }

    /// A long conversation takes its time to load: whoever sent the reply is to send it again.
    #[tokio::test]
    async fn one_that_starts_for_long_is_given_up_as_passing() {
        let cfg = config_with_key("k1");
        let sock = cfg.path().join("c.sock");
        let starting = r#"{"ok":false,"code":"ESTARTING","error":"starting"}"#;
        serve(sock.clone(), vec![starting; BUSY_RETRIES as usize + 1]);
        let mut trace = Trace::default();
        let got = send(
            &sock,
            cfg.path(),
            "a",
            "t",
            Duration::ZERO,
            far(),
            &mut trace,
        )
        .await;
        // The words the server knows it by.
        let want = "starting (gave up waiting for the session)";
        assert_eq!(got, Delivery::Failed(want.into()));
    }

    #[tokio::test]
    async fn not_running_unreachable_and_refusals_are_told_apart() {
        let cfg = config_with_key("k1");
        let sock = cfg.path().join("c.sock");
        serve(
            sock.clone(),
            vec![
                r#"{"ok":false,"code":"ENOJOB","error":"session not found"}"#,
                r#"{"ok":false,"code":"EUNKNOWN","error":"malformed request"}"#,
                "",
            ],
        );
        assert_eq!(
            send(
                &sock,
                cfg.path(),
                "a",
                "t",
                Duration::ZERO,
                far(),
                &mut Trace::default()
            )
            .await,
            Delivery::NotRunning
        );
        assert_eq!(
            send(
                &sock,
                cfg.path(),
                "a",
                "t",
                Duration::ZERO,
                far(),
                &mut Trace::default()
            )
            .await,
            Delivery::Failed("malformed request".into())
        );
        // Connected but no answer: the reply may have arrived, so it is not "unreachable".
        assert!(matches!(
            send(&sock, cfg.path(), "a", "t", Duration::ZERO, far(), &mut Trace::default()).await,
            Delivery::Failed(e) if e.contains("may or may not")
        ));
        let missing = cfg.path().join("none.sock");
        assert!(matches!(
            send(
                &missing,
                cfg.path(),
                "a",
                "t",
                Duration::ZERO,
                far(),
                &mut Trace::default()
            )
            .await,
            Delivery::Unreachable(_)
        ));
    }

    #[tokio::test]
    async fn has_says_whether_the_service_has_a_live_worker() {
        let cfg = config_with_key("k1");
        let sock = cfg.path().join("c.sock");
        let seen = serve(
            sock.clone(),
            vec![
                r#"{"ok":true,"op":"has","alive":false,"present":false,"ready":false}"#,
                r#"{"ok":true,"op":"has","alive":true,"present":true,"ready":false}"#,
                r#"{"ok":false,"code":"EUNKNOWN","error":"malformed request"}"#,
                r#"{"ok":true,"op":"has"}"#,
            ],
        );
        assert_eq!(present_at(&sock, cfg.path(), "a").await, Some(false));
        assert_eq!(present_at(&sock, cfg.path(), "a").await, Some(true));
        assert_eq!(present_at(&sock, cfg.path(), "a").await, None);
        assert_eq!(present_at(&sock, cfg.path(), "a").await, None);
        let missing = cfg.path().join("none.sock");
        assert_eq!(present_at(&missing, cfg.path(), "a").await, None);
        assert_eq!(
            seen.lock().unwrap()[0],
            json!({"proto": 1, "op": "has", "short": "a", "auth": "k1"})
        );
    }

    #[tokio::test]
    async fn a_rotated_key_is_reread_once() {
        let cfg = config_with_key("old");
        let sock = cfg.path().join("c.sock");
        let key_file = cfg.path().join("daemon/control.key");
        let listener = UnixListener::bind(&sock).unwrap();
        let server = tokio::spawn(async move {
            let mut auths = Vec::new();
            for answer in [
                r#"{"ok":false,"code":"EAUTH","error":"bad key"}"#,
                r#"{"ok":true}"#,
            ] {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                BufReader::new(read).read_line(&mut line).await.unwrap();
                auths.push(serde_json::from_str::<Value>(&line).unwrap()["auth"].clone());
                std::fs::write(&key_file, "new").unwrap();
                write
                    .write_all(format!("{answer}\n").as_bytes())
                    .await
                    .unwrap();
            }
            auths
        });
        assert_eq!(
            send(
                &sock,
                cfg.path(),
                "a",
                "t",
                Duration::ZERO,
                far(),
                &mut Trace::default()
            )
            .await,
            Delivery::Sent
        );
        assert_eq!(server.await.unwrap(), [json!("old"), json!("new")]);
    }
}
