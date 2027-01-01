//! What the way to an assistant asks of the fleet server and of this computer.

use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Value};

use super::super::client::Client;
use crate::fleet::claude::prs::parse_remote;
use crate::fleet::git::git_out;
use crate::fleet::list::Running;
use crate::fleet::proto::valid_github_project;
use crate::fleet::retry;

const GH_TIMEOUT: Duration = Duration::from_secs(20);
/// Making a repository pushes what is in it.
const PUSH_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// What the folder is that the view was started in.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Here {
    /// No repository.
    #[default]
    None,
    /// One on GitHub: `owner/repo`.
    Repo(String),
    /// One that has no other place yet, and who is signed in to GitHub here.
    Only {
        dir: PathBuf,
        name: String,
        commits: bool,
        login: Option<String>,
    },
    /// One that has its place on GitHub, `owner/repo`, but nothing of it was pushed there.
    Unpushed { dir: PathBuf, repo: String },
    /// One whose remote is somewhere else.
    Elsewhere {
        dir: PathBuf,
        name: String,
        host: String,
    },
}

impl Here {
    /// The folder of one that isn't on GitHub.
    pub(super) fn dir(&self) -> Option<PathBuf> {
        match self {
            Here::Only { dir, .. } | Here::Unpushed { dir, .. } | Here::Elsewhere { dir, .. } => {
                Some(dir.clone())
            }
            _ => None,
        }
    }

    /// What it would be called on GitHub, where that can be made from here.
    pub(super) fn would_be(&self) -> Option<String> {
        match self {
            Here::Only {
                name,
                commits: true,
                login: Some(login),
                ..
            } => Some(format!("{login}/{name}")).filter(|r| valid_github_project(r)),
            _ => None,
        }
    }

    /// `owner/repo` on GitHub.
    pub(super) fn project(&self) -> Option<&str> {
        match self {
            Here::Repo(p) | Here::Unpushed { repo: p, .. } => Some(p),
            _ => None,
        }
    }

    /// Who is signed in to GitHub here, once that is known.
    pub(super) fn login(&self) -> Option<String> {
        match self {
            Here::Only { login, .. } => login.clone(),
            _ => None,
        }
    }

    /// Its name.
    pub(super) fn name(&self) -> Option<&str> {
        match self {
            Here::None => None,
            Here::Repo(p) | Here::Unpushed { repo: p, .. } => Some(super::short(p)),
            Here::Only { name, .. } | Here::Elsewhere { name, .. } => Some(name),
        }
    }
}

/// Where a remote is, without who signs in there.
fn host(url: &str) -> String {
    let rest = url.trim().split_once("://").map_or(url.trim(), |(_, r)| r);
    let rest = rest.split('/').next().unwrap_or(rest);
    let rest = rest.rsplit('@').next().unwrap_or(rest);
    let host = rest.split(':').next().unwrap_or(rest);
    match host.contains('.') {
        true => super::plain(host),
        false => "another place".into(),
    }
}

/// What `dir` is. Blocking; asks nobody but git.
pub fn here(dir: &Path) -> Here {
    let root = git_out(dir, &["rev-parse", "--show-toplevel"]);
    let Some(root) = root.map(|r| PathBuf::from(r.trim())) else {
        return Here::None;
    };
    let home = crate::config::home_dir().map(|h| h.canonicalize().unwrap_or(h));
    if home.is_some_and(|h| h == root.canonicalize().unwrap_or_else(|_| root.clone())) {
        return Here::None;
    }
    let name = root.file_name().map(|n| super::plain(&n.to_string_lossy()));
    let name = name.unwrap_or_default();
    let Some(remotes) = git_out(&root, &["remote"]) else {
        return Here::None;
    };
    let all: Vec<&str> = remotes.lines().collect();
    let of = (all.iter().find(|r| **r == "origin")).or(all.first());
    let url = of.map(|r| git_out(&root, &["remote", "get-url", "--", r]).unwrap_or_default());
    match url {
        Some(url) => match parse_remote(&url) {
            Some(repo) => {
                // What was never pushed nor fetched isn't there, as far as this folder knows.
                let any = git_out(&root, &["for-each-ref", "--count=1", "refs/remotes"]);
                // A bare clone with worktrees keeps no record of that.
                let fetch = format!("remote.{}.fetch", of.unwrap_or(&"origin"));
                let keeps = git_out(&root, &["config", "--get-all", &fetch]).is_some();
                match keeps && any.is_some_and(|r| r.trim().is_empty()) {
                    true => Here::Unpushed { dir: root, repo },
                    false => Here::Repo(repo),
                }
            }
            None => Here::Elsewhere {
                dir: root,
                name,
                host: host(&url),
            },
        },
        None => Here::Only {
            commits: git_out(&root, &["rev-parse", "--verify", "-q", "HEAD"]).is_some(),
            dir: root,
            name,
            login: None,
        },
    }
}

/// What is to be done.
#[derive(Clone, Debug, PartialEq)]
pub enum Do {
    /// What a start would do, and what is missing for it.
    Check {
        n: u64,
        project: String,
        profile: Option<String>,
        machine: Option<String>,
    },
    /// What the folder is by now, and who is signed in to GitHub, if that isn't known to be `login`.
    Look {
        n: u64,
        dir: PathBuf,
        login: Option<String>,
    },
    Begin {
        project: String,
        body: Value,
    },
    /// Make a private repository on GitHub of the one in `dir`. `repo` is its whole name there.
    Publish {
        dir: PathBuf,
        repo: String,
    },
    Stop {
        list: String,
    },
    /// Pause the assistant of a list, let it go on or turn it off.
    Turn {
        list: String,
        to: Running,
    },
}

/// What came of it.
#[derive(Debug)]
pub enum Came {
    Checked {
        n: u64,
        got: Result<Value, String>,
    },
    Looked {
        n: u64,
        got: Here,
    },
    /// The list's id, or why not: none when nobody said.
    Begun {
        project: String,
        got: Result<String, Option<String>>,
    },
    Published {
        dir: PathBuf,
        why: Option<String>,
    },
    /// Whether the list is gone too, or why it wasn't stopped.
    Stopped {
        list: String,
        got: Result<bool, String>,
    },
    /// Why its machine hasn't done so yet, if it hasn't; or why it isn't so: none when nobody said.
    Turned {
        list: String,
        to: Running,
        got: Result<Option<String>, Option<String>>,
    },
}

/// What the server said, or that it said nothing.
fn why(e: &anyhow::Error) -> String {
    let said = retry::refused(e).map(|r| super::shown(r.message.trim_end_matches('.')));
    said.unwrap_or_else(|| "the fleet server doesn't answer".into())
}

pub async fn ask(c: &Client, what: Do) -> Came {
    match what {
        Do::Check {
            n,
            project,
            profile,
            machine,
        } => {
            let body = json!({ "project": project, "profile": profile, "machine": machine });
            let got = c.assistant_check(body).await;
            let got = got.map_err(|e| format!("It can't be looked up: {}", why(&e)));
            Came::Checked { n, got }
        }
        Do::Begin { project, body } => {
            let got = match c.assistant_start(body).await {
                Ok(v) => v["id"].as_str().map(str::to_owned).ok_or(None),
                // Of a gateway's error nobody knows whether it arrived; the server's own says why.
                Err(e) => Err(sure(&e).then(|| why(&e))),
            };
            Came::Begun { project, got }
        }
        Do::Stop { list } => {
            let got = c.setup_stop(&list).await.map_err(|e| why(&e));
            Came::Stopped { list, got }
        }
        Do::Turn { list, to } => {
            let got = match c.assistant_turn(&list, to).await {
                Ok(waits) => Ok(waits.map(|w| super::shown(w.trim_end_matches('.')))),
                Err(e) => Err(sure(&e).then(|| why(&e))),
            };
            Came::Turned { list, to, got }
        }
        Do::Look { n, dir, login } => {
            let got = apart(move || look(&dir, login, Path::new("gh"))).await;
            let got = got.unwrap_or_default();
            Came::Looked { n, got }
        }
        Do::Publish { dir, repo } => {
            let at = dir.clone();
            let made = move || publish(&at, &repo, Path::new("gh"));
            let why = match apart(made).await {
                Some(r) => r.err(),
                None => Some("it ended too early".into()),
            };
            Came::Published { dir, why }
        }
    }
}

/// `work` on a thread of its own, which the end of the view doesn't wait for.
async fn apart<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(work());
    });
    rx.await.ok()
}

/// Whether the fleet server itself said why it didn't start: a proxy before it gives up on a long one.
fn sure(e: &anyhow::Error) -> bool {
    let own = |r: &retry::Refused| r.message != r.status.to_string();
    retry::refused(e).is_some_and(|r| !r.status.is_server_error() || own(r))
}

/// `gh` with `args` in `dir`: what it printed, or the last line of why not.
fn gh(gh: &Path, dir: &Path, args: &[&str], timeout: Duration) -> Result<String, String> {
    let mut cmd = std::process::Command::new(gh);
    cmd.args(args)
        .current_dir(dir)
        .env("GH_HOST", "github.com")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // A session of its own: ssh can't ask anything on the terminal that the view draws on, and what it
    // starts ends with it.
    // SAFETY: setsid is async-signal-safe, and touches nothing of this process.
    unsafe {
        cmd.pre_exec(|| match libc::setsid() {
            -1 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
    let mut child = crate::util::spawn_retrying(&mut cmd)
        .map_err(|_| "gh, GitHub's command, isn't installed here".to_owned())?;
    let read = |from: Option<Box<dyn std::io::Read + Send>>| {
        std::thread::spawn(move || {
            let mut text = Vec::new();
            if let Some(mut f) = from {
                let _ = f.read_to_end(&mut text);
            }
            String::from_utf8_lossy(&text).into_owned()
        })
    };
    let out = read(child.stdout.take().map(|o| Box::new(o) as _));
    let err = read(child.stderr.take().map(|o| Box::new(o) as _));
    let ended = crate::util::wait_with_deadline(&mut child, timeout, Duration::from_millis(50));
    match ended {
        Ok(Some(s)) if s.success() => Ok(out.join().unwrap_or_default()),
        Ok(None) => {
            // What it started ends with it, a push say.
            // SAFETY: a plain call, for the group that this child leads.
            unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL) };
            Err("it took too long".into())
        }
        _ => {
            let text = err.join().unwrap_or_default();
            let last = text.lines().rev().find(|l| !l.trim().is_empty());
            let last = last.map(|l| super::plain(l.trim()).trim_end_matches('.').to_owned());
            Err(last.unwrap_or_else(|| "gh didn't say why".into()))
        }
    }
}

/// What `dir` is by now, with who is signed in to GitHub where that matters.
pub(super) fn look(dir: &Path, known: Option<String>, gh_bin: &Path) -> Here {
    let mut is = here(dir);
    if let Here::Only { login, .. } = &mut is {
        if known.is_some() {
            *login = known;
            return is;
        }
        let got = gh(gh_bin, dir, &["api", "user", "--jq", ".login"], GH_TIMEOUT);
        let name = got.ok().map(|t| t.trim().to_owned());
        let valid = |n: &String| {
            let ok = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
            !n.is_empty() && n.chars().all(ok)
        };
        *login = name.filter(valid);
    }
    is
}

/// Make the private repository `repo` (`owner/name`) on GitHub for the one in `dir`, and push its branch
/// there.
pub(super) fn publish(dir: &Path, repo: &str, gh_bin: &Path) -> Result<(), String> {
    let source = dir.to_string_lossy();
    #[rustfmt::skip]
    let args = [
        "repo", "create", repo, "--private", "--source", &source, "--remote", "origin", "--push",
    ];
    gh(gh_bin, dir, &args, PUSH_TIMEOUT).map(drop)
}
