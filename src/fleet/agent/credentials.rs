//! Publishing this machine's command-line sign-ins to the fleet (`pooltime agent credentials
//! adopt`, or every minute with `[credentials] adopt = true`), so a tool the owner signed in to
//! on the laptop works in every session on every machine, with no sign-in there.
//!
//! A tool is a command that prints its current credential (`gh auth token`) and the environment
//! variables that credential goes into (`GH_TOKEN`, …). The agent runs the command, and sends
//! what it printed to the fleet server (`POST /fleet/v1/secrets/adopt`), which stores it as
//! secrets; every machine that takes secrets then puts them in its Claude Code settings' `env`,
//! as for `pooltime server secret set`. pooltime knows `gh`; any other tool is a few lines of
//! `agent.toml`:
//!
//! ```toml
//! [credentials]
//! adopt = true
//!
//! [[credentials.tools]]
//! name = "mytool"
//! command = ["mytool", "auth", "print-token"]
//! env = ["MYTOOL_TOKEN"]
//! ```
//!
//! This is a copy, so it suits credentials that stay valid while copied (an API key, a GitHub
//! OAuth token); a rotating refresh token would sign the copies out (MCP sign-ins move instead,
//! [`super::adopt`]). A tool that isn't installed or isn't signed in is skipped: nothing on the
//! server changes. A sign-in is sent again only when it changed (or every 6 hours, in case the
//! server lost it). Values are never logged or printed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::fleet::proto::{SecretAdoptAnswer, SecretAdoptRequest};

/// A command gets this long to print its credential.
const READ_TIMEOUT: Duration = Duration::from_secs(20);
/// A sign-in unchanged is sent again after this long, in case the server lost it.
const RESEND_AFTER_MS: u64 = 6 * 60 * 60 * 1000;
/// Longest value accepted (the server's limit too).
const MAX_VALUE: usize = 8 << 10;
/// What this machine published, per tool (digests, never values).
const STATE_FILE: &str = "credentials-adopted.json";
/// Where command-line tools usually live when the agent's own PATH is short (a service's).
const EXTRA_DIRS: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"];

/// `[credentials]` in `agent.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CredentialsConfig {
    /// Publish this machine's sign-ins every minute (`pooltime agent credentials adopt --auto
    /// on`): the machine you sign in on (the seed).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub adopt: bool,
    /// Tools (built in or not) never published from here.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skip: Vec<String>,
    /// More tools, or a built-in one changed (same name).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<Tool>,
}

impl CredentialsConfig {
    pub fn is_default(&self) -> bool {
        self == &CredentialsConfig::default()
    }
}

/// A command-line tool whose sign-in can be published.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tool {
    pub name: String,
    /// Prints the credential on stdout (one word) and exits 0 when signed in.
    pub command: Vec<String>,
    /// The environment variables it goes into on every machine.
    pub env: Vec<String>,
    /// More variables taken out of the command's environment (besides `env`): others the tool
    /// would print instead of its own sign-in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unset: Vec<String>,
}

/// The tools pooltime knows.
pub fn builtin() -> Vec<Tool> {
    vec![Tool {
        name: "gh".into(),
        command: vec!["gh".into(), "auth".into(), "token".into()],
        // gh and git (through `gh auth setup-git`) read GH_TOKEN; the github MCP plugin reads
        // GITHUB_PERSONAL_ACCESS_TOKEN.
        env: vec!["GH_TOKEN".into(), "GITHUB_PERSONAL_ACCESS_TOKEN".into()],
        // `gh auth token` prints any of these when set, not the login.
        unset: vec![
            "GITHUB_TOKEN".into(),
            "GH_ENTERPRISE_TOKEN".into(),
            "GITHUB_ENTERPRISE_TOKEN".into(),
        ],
    }]
}

/// Every tool this machine would publish: the built-in ones, replaced or added to by
/// `[[credentials.tools]]`, without `skip`.
pub fn tools(cfg: &CredentialsConfig) -> Vec<Tool> {
    let mut out = builtin();
    for t in &cfg.tools {
        match out.iter_mut().find(|b| b.name == t.name) {
            Some(b) => *b = t.clone(),
            None => out.push(t.clone()),
        }
    }
    out.retain(|t| !cfg.skip.contains(&t.name));
    out
}

/// Why a tool can't be used as configured, if it can't.
pub fn invalid(t: &Tool) -> Option<String> {
    if t.name.is_empty()
        || t.name.len() > 40
        || !t
            .name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Some(format!(
            "{:?}: a tool name is 1 to 40 letters, digits, - or _",
            t.name
        ));
    }
    if t.command.first().is_none_or(|c| c.is_empty()) {
        return Some(format!("{}: no command", t.name));
    }
    if t.env.is_empty() || t.env.len() > 16 {
        return Some(format!("{}: env names 1 to 16 variables", t.name));
    }
    if let Some(bad) = t
        .env
        .iter()
        .find(|n| !crate::fleet::sync::valid_secret_name(n))
    {
        return Some(format!(
            "{}: {bad} can't be a secret (an environment variable name, not one that changes what programs run)",
            t.name
        ));
    }
    None
}

/// Runs a tool's command.
#[async_trait]
pub trait Reader: Send + Sync {
    /// The credential the tool printed, or why there is none.
    async fn read(&self, tool: &Tool) -> Result<String, String>;
}

/// Sends a sign-in to the fleet server.
#[async_trait]
pub trait Sender: Send + Sync {
    async fn send(&self, req: &SecretAdoptRequest) -> Result<SecretAdoptAnswer, String>;
}

/// What happened to one tool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Sent: the names the server stored anew (none: it had them already), and those it left
    /// as an admin chose on the fleet server.
    Published {
        changed: Vec<String>,
        kept: Vec<String>,
    },
    /// The same as published last time: not sent.
    Unchanged,
    /// `--dry-run`: these names would be sent.
    WouldPublish(Vec<String>),
    /// Not installed, not signed in, or printed nothing usable.
    NotSignedIn(String),
    /// Configured wrong (see [`invalid`]).
    Invalid(String),
    /// The server refused it or couldn't be reached.
    Failed(String),
}

/// One pass over the tools.
pub struct Pass<'a> {
    pub tools: Vec<Tool>,
    pub state_dir: &'a Path,
    pub reader: &'a dyn Reader,
    pub sender: &'a dyn Sender,
    pub now_ms: u64,
    pub dry_run: bool,
    /// Send even an unchanged sign-in (a run from the terminal).
    pub force: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Published {
    /// sha256 of the names and values sent (never the values).
    digest: String,
    at_ms: u64,
    names: Vec<String>,
}

fn state_path(state_dir: &Path) -> PathBuf {
    state_dir.join(STATE_FILE)
}

fn load(state_dir: &Path) -> BTreeMap<String, Published> {
    std::fs::read(state_path(state_dir))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save(state_dir: &Path, st: &BTreeMap<String, Published>) {
    if let Ok(b) = serde_json::to_vec_pretty(st) {
        let _ = crate::fsutil::atomic_write(&state_path(state_dir), &b, 0o600);
    }
}

/// When each tool was last published from here, and under which names.
pub fn published(state_dir: &Path) -> BTreeMap<String, (u64, Vec<String>)> {
    load(state_dir)
        .into_iter()
        .map(|(k, p)| (k, (p.at_ms, p.names)))
        .collect()
}

/// A random key of this machine's, so the digests on disk can't be checked against guesses
/// of a short credential.
const KEY_FILE: &str = "credentials-adopted.key";

fn local_key(state_dir: &Path) -> Vec<u8> {
    let p = state_dir.join(KEY_FILE);
    if let Ok(k) = std::fs::read(&p) {
        if k.len() == 32 {
            return k;
        }
    }
    let mut k = vec![0u8; 32];
    if aws_lc_rs::rand::fill(&mut k).is_err() {
        return Vec::new();
    }
    let _ = crate::fsutil::atomic_write(&p, &k, 0o600);
    k
}

fn digest(key: &[u8], values: &BTreeMap<String, String>) -> String {
    let mut text = String::new();
    for (k, v) in values {
        text.push_str(k);
        text.push('=');
        text.push_str(v);
        text.push('\n');
    }
    let tag = aws_lc_rs::hmac::sign(
        &aws_lc_rs::hmac::Key::new(aws_lc_rs::hmac::HMAC_SHA256, key),
        text.as_bytes(),
    );
    hex::encode(tag.as_ref())
}

/// Read every tool and publish the sign-ins that changed.
pub async fn run(p: &Pass<'_>) -> Vec<(String, Outcome)> {
    let mut st = load(p.state_dir);
    let key = local_key(p.state_dir);
    let mut out = Vec::new();
    for tool in &p.tools {
        if let Some(why) = invalid(tool) {
            out.push((tool.name.clone(), Outcome::Invalid(why)));
            continue;
        }
        let value = match p.reader.read(tool).await {
            Ok(v) => v,
            Err(why) => {
                out.push((tool.name.clone(), Outcome::NotSignedIn(why)));
                continue;
            }
        };
        let values: BTreeMap<String, String> = tool
            .env
            .iter()
            .map(|n| (n.clone(), value.clone()))
            .collect();
        let d = digest(&key, &values);
        let fresh = st.get(&tool.name).is_some_and(|prev| {
            prev.digest == d && p.now_ms.saturating_sub(prev.at_ms) < RESEND_AFTER_MS
        });
        if fresh && !p.force {
            out.push((tool.name.clone(), Outcome::Unchanged));
            continue;
        }
        if p.dry_run {
            out.push((tool.name.clone(), Outcome::WouldPublish(tool.env.clone())));
            continue;
        }
        let req = SecretAdoptRequest {
            tool: tool.name.clone(),
            values,
        };
        match p.sender.send(&req).await {
            Ok(a) => {
                st.insert(
                    tool.name.clone(),
                    Published {
                        digest: d,
                        at_ms: p.now_ms,
                        names: tool.env.clone(),
                    },
                );
                save(p.state_dir, &st);
                out.push((
                    tool.name.clone(),
                    Outcome::Published {
                        changed: a.changed,
                        kept: a.kept,
                    },
                ));
            }
            Err(e) => out.push((tool.name.clone(), Outcome::Failed(e))),
        }
    }
    out
}

/// One line per tool, for the terminal and the agent's log (never a value).
pub fn describe(r: &[(String, Outcome)]) -> Vec<String> {
    r.iter()
        .map(|(name, o)| match o {
            Outcome::Published { changed, kept } => {
                let mut l = if changed.is_empty() {
                    format!("{name}: published (the fleet already had it)")
                } else {
                    format!("{name}: published as {}", changed.join(", "))
                };
                if !kept.is_empty() {
                    l.push_str(&format!(
                        "; {} left as set or removed by an admin on the fleet server",
                        kept.join(", ")
                    ));
                }
                l
            }
            Outcome::Unchanged => format!("{name}: unchanged since it was published"),
            Outcome::WouldPublish(names) => {
                format!("{name}: would be published as {}", names.join(", "))
            }
            Outcome::NotSignedIn(why) => format!("{name}: skipped ({why})"),
            Outcome::Invalid(why) => format!("skipped: {why}"),
            Outcome::Failed(why) => format!("{name}: not published: {why}"),
        })
        .collect()
}

/// [`Reader`] that runs the command, with the tool's own variables taken out of its
/// environment (so it reports its own sign-in, not one published before).
pub struct CommandReader {
    /// Where to look for a bare command name besides `PATH`.
    pub extra_dirs: Vec<PathBuf>,
}

impl CommandReader {
    pub fn new(home: &Path) -> CommandReader {
        let mut extra_dirs: Vec<PathBuf> = vec![home.join(".local/bin"), home.join("bin")];
        extra_dirs.extend(EXTRA_DIRS.iter().map(PathBuf::from));
        CommandReader { extra_dirs }
    }

    fn resolve(&self, cmd: &str) -> Option<PathBuf> {
        if cmd.contains('/') {
            let p = PathBuf::from(cmd);
            return p.is_file().then_some(p);
        }
        let path = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&path)
            .chain(self.extra_dirs.iter().cloned())
            .map(|d| d.join(cmd))
            .find(|p| p.is_file())
    }
}

#[async_trait]
impl Reader for CommandReader {
    async fn read(&self, tool: &Tool) -> Result<String, String> {
        let shown = tool.command.join(" ");
        let bin = self
            .resolve(&tool.command[0])
            .ok_or_else(|| format!("{} isn't installed here", tool.command[0]))?;
        let mut cmd = tokio::process::Command::new(bin);
        cmd.args(&tool.command[1..])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        for n in tool.env.iter().chain(&tool.unset) {
            cmd.env_remove(n);
        }
        let out = tokio::time::timeout(READ_TIMEOUT, cmd.output())
            .await
            .map_err(|_| format!("`{shown}` didn't finish within 20 seconds"))?
            .map_err(|e| format!("`{shown}` couldn't run: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "not signed in: `{shown}` exited {}",
                out.status.code().unwrap_or(-1)
            ));
        }
        one_word(&out.stdout).ok_or_else(|| format!("`{shown}` didn't print one credential"))
    }
}

/// The single word `stdout` holds (surrounding blank space allowed), if it is one.
fn one_word(stdout: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(stdout).ok()?.trim();
    (!s.is_empty()
        && s.len() <= MAX_VALUE
        && !s.chars().any(|c| c.is_whitespace() || c.is_control()))
    .then(|| s.to_owned())
}

/// [`Sender`] over this machine's own authenticated channel to its fleet server.
pub struct HttpSender<'a> {
    pub cfg: &'a super::AgentConfig,
}

#[async_trait]
impl Sender for HttpSender<'_> {
    async fn send(&self, req: &SecretAdoptRequest) -> Result<SecretAdoptAnswer, String> {
        use crate::fleet::proto::{PROTOCOL_VERSION, VERSION_HEADER};
        let http = crate::fleet::tls::client_for(self.cfg.trust, &self.cfg.cert)
            .map_err(|e| e.to_string())?;
        let body = serde_json::to_vec(req).map_err(|e| e.to_string())?;
        let r = http
            .post(format!(
                "{}/fleet/v1/secrets/adopt",
                self.cfg.server.trim_end_matches('/')
            ))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .header("content-type", "application/json")
            .bearer_auth(&self.cfg.token)
            .timeout(Duration::from_secs(30))
            .body(body)
            .send()
            .await
            .map_err(|e| format!("the fleet server can't be reached ({})", e.without_url()))?;
        let status = r.status();
        let b = r.bytes().await.unwrap_or_default();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err("the fleet server can't take sign-ins yet: update pooltime on it".into());
        }
        if !status.is_success() {
            let msg = serde_json::from_slice::<serde_json::Value>(&b)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned))
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(msg);
        }
        serde_json::from_slice(&b).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests;
