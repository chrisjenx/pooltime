//! Replies to a running background session through Claude Code's background service, the way
//! the agents view's peek box sends them: one JSON line `{"proto":1,"op":"reply",...}` on the
//! service's control socket, answered by one JSON line. Internal and unstable, like the job files.

use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

const PROTO: u32 = 1;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_ANSWER: u64 = 64 * 1024;
const RETRY_EVERY: Duration = Duration::from_millis(200);
/// Retries while the session starts or will not take a reply yet (`ESTARTING`, `ENOREPLY`).
const BUSY_RETRIES: u32 = 10;
/// Retries while the session restarts (`ERESPAWNING`), which takes longer.
const RESPAWN_RETRIES: u32 = 60;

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

async fn request(sock: &Path, body: &Value) -> Answer {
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
    match tokio::time::timeout(REQUEST_TIMEOUT, run).await {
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

/// Send `text` to job `job_id` as the user's next message.
pub async fn reply(config_dir: &Path, job_id: &str, text: &str) -> Delivery {
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    let sock = control_socket(config_dir, uid);
    // The folder is in shared /tmp: talk only to one that is ours alone, as Claude Code makes it.
    if let Some(top) = sock.parent().and_then(Path::parent) {
        use std::os::unix::fs::MetadataExt;
        let ours = std::fs::symlink_metadata(top)
            .is_ok_and(|m| m.is_dir() && m.uid() == uid && m.mode() & 0o077 == 0);
        if top.exists() && !ours {
            return Delivery::Unreachable(format!("{} is not private to this user", top.display()));
        }
    }
    send(&sock, config_dir, job_id, text, RETRY_EVERY).await
}

async fn send(
    sock: &Path,
    config_dir: &Path,
    job_id: &str,
    text: &str,
    retry_every: Duration,
) -> Delivery {
    let mut key = control_key(config_dir);
    let mut busy = 0;
    let mut respawning = 0;
    let mut reauthed = false;
    loop {
        let body = json!({
            "proto": PROTO, "op": "reply", "short": job_id, "text": text, "auth": key
        });
        let v = match request(sock, &body).await {
            Answer::Value(v) => v,
            Answer::NoAnswer {
                connected: false,
                error,
            } => return Delivery::Unreachable(error),
            Answer::NoAnswer {
                connected: true,
                error,
            } => {
                return Delivery::Failed(format!("{error}; the reply may or may not have arrived"))
            }
        };
        if v.get("ok").and_then(Value::as_bool) == Some(true) {
            return Delivery::Sent;
        }
        let code = v.get("code").and_then(Value::as_str).unwrap_or("");
        let error = v
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("the background service refused the reply")
            .to_owned();
        match code {
            "ENOJOB" => return Delivery::NotRunning,
            "ESTARTING" | "ENOREPLY" if busy < BUSY_RETRIES => busy += 1,
            "ERESPAWNING" if respawning < RESPAWN_RETRIES => respawning += 1,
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
        tokio::time::sleep(retry_every).await;
    }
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

    fn config_with_key(key: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("daemon")).unwrap();
        std::fs::write(dir.path().join("daemon/control.key"), format!("{key}\n")).unwrap();
        dir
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
        let got = send(&sock, cfg.path(), "aacb3435", "hi there", Duration::ZERO).await;
        assert_eq!(got, Delivery::Sent);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(
            seen[0],
            json!({"proto": 1, "op": "reply", "short": "aacb3435", "text": "hi there", "auth": "k1"})
        );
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
            send(&sock, cfg.path(), "a", "t", Duration::ZERO).await,
            Delivery::NotRunning
        );
        assert_eq!(
            send(&sock, cfg.path(), "a", "t", Duration::ZERO).await,
            Delivery::Failed("malformed request".into())
        );
        // Connected but no answer: the reply may have arrived, so it is not "unreachable".
        assert!(matches!(
            send(&sock, cfg.path(), "a", "t", Duration::ZERO).await,
            Delivery::Failed(e) if e.contains("may or may not")
        ));
        let missing = cfg.path().join("none.sock");
        assert!(matches!(
            send(&missing, cfg.path(), "a", "t", Duration::ZERO).await,
            Delivery::Unreachable(_)
        ));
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
            send(&sock, cfg.path(), "a", "t", Duration::ZERO).await,
            Delivery::Sent
        );
        assert_eq!(server.await.unwrap(), [json!("old"), json!("new")]);
    }
}
