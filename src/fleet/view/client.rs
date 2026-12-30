//! A view's connection to the fleet server: `view.toml`, requests, and the live event stream.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::fleet::join::redeem;
use crate::fleet::proto::{
    AttachRequest, CommandResult, PastedImage, Snapshot, TunnelGrant, PROTOCOL_VERSION,
    VERSION_HEADER,
};
use crate::fleet::server::moves::MoveRecord;
use crate::fleet::tls;
use crate::fsutil::atomic_write;
use crate::sse::SseParser;

const CERT_FILE: &str = "view-server.pem";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(70);
/// A start may clone its repo first: the server waits up to
/// [`crate::fleet::server::routes::CLONE_WAIT`] for that.
const DISPATCH_TIMEOUT: Duration =
    Duration::from_secs(crate::fleet::server::routes::CLONE_WAIT.as_secs() + 10);
const BACKOFF_MAX: Duration = Duration::from_secs(15);
/// Tries of a request the server's proxy rate limits (429). A 429 means the request never reached
/// pooltime (which answers none itself), so any request, a reply or a new session too, may go
/// again without running twice.
const RATE_LIMIT_TRIES: u32 = 3;
/// The wait before trying again when a 429 names none, and the longest wait taken.
const RATE_LIMIT_WAIT: Duration = Duration::from_secs(1);
const RATE_LIMIT_WAIT_MAX: Duration = Duration::from_secs(10);

/// Make `call` until it is not rate limited (429), up to [`RATE_LIMIT_TRIES`] times, waiting the server's `Retry-After` (else [`RATE_LIMIT_WAIT`]) between tries.
async fn retry_rate_limited<T, F, Fut>(mut call: F) -> anyhow::Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<T>>,
{
    let mut tries = 1;
    loop {
        let e = match call().await {
            Ok(v) => return Ok(v),
            Err(e) => e,
        };
        match crate::fleet::retry::rate_limited(&e) {
            Some(asked) if tries < RATE_LIMIT_TRIES => {
                tries += 1;
                let wait = asked.unwrap_or(RATE_LIMIT_WAIT).min(RATE_LIMIT_WAIT_MAX);
                tokio::time::sleep(wait).await;
            }
            _ => return Err(e),
        }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewConfig {
    pub server: String,
    /// A credential: never logged (see `Debug`).
    pub token: String,
    pub name: String,
    /// Pinned server certificate (read only under pinned trust).
    pub cert: PathBuf,
    /// How the server is trusted: absent (pinned to `cert`) unless the join code said `system`.
    #[serde(default, skip_serializing_if = "tls::Trust::is_pinned")]
    pub trust: tls::Trust,
}

impl std::fmt::Debug for ViewConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewConfig")
            .field("server", &self.server)
            .field("token", &"<redacted>")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl ViewConfig {
    pub fn path(fleet_dir: &Path) -> PathBuf {
        fleet_dir.join("view.toml")
    }

    pub fn load(fleet_dir: &Path) -> anyhow::Result<ViewConfig> {
        let path = Self::path(fleet_dir);
        let text = crate::fsutil::read_own_file(&path).with_context(|| {
            format!(
                "read {} (run `pooltime view join CODE` first)",
                path.display()
            )
        })?;
        toml::from_str(&text).with_context(|| format!("parse {}", path.display()))
    }

    fn save(&self, fleet_dir: &Path) -> anyhow::Result<()> {
        let text = toml::to_string_pretty(self).context("serialize view.toml")?;
        atomic_write(&Self::path(fleet_dir), text.as_bytes(), 0o600).context("write view.toml")
    }
}

/// Redeem a view or admin join code and store the result as `view.toml`.
pub async fn join(fleet_dir: &Path, code: &str) -> anyhow::Result<ViewConfig> {
    let joined = redeem(code).await?;
    if joined.role != "view" && joined.role != "admin" {
        bail!(
            "this join code is for a {}, not a view (create one with `pooltime server add-view`)",
            joined.role
        );
    }
    tls::create_private_dir(fleet_dir)?;
    let cert = fleet_dir.join(CERT_FILE);
    crate::fleet::agent::save_cert(&cert, joined.pem.as_deref())?;
    let cfg = ViewConfig {
        server: joined.server,
        token: joined.token,
        name: joined.name,
        cert,
        trust: joined.trust,
    };
    cfg.save(fleet_dir)?;
    Ok(cfg)
}

#[derive(Deserialize)]
struct Outcome {
    machine: String,
    result: CommandResult,
    /// A dispatch's placement (newer servers).
    #[serde(default)]
    placement: Option<crate::fleet::proto::Placement>,
}

/// The `/dispatch` body for `new`.
fn dispatch_body(new: &NewSession<'_>, model: Option<&str>) -> Value {
    let mut body = json!({
        "repo": new.repo, "subdir": new.subdir, "name": new.name, "prompt": new.prompt,
        "machine": new.machine, "attach": new.attach, "images": new.images
    });
    if let Some(m) = model {
        body["model"] = json!(m);
    }
    if let Some(r) = new.client_ref {
        body["client_ref"] = json!(r);
    }
    if let Some(p) = new.profile {
        body["profile"] = json!(p);
    }
    // `@home`: no project, a new folder of the session's own.
    if new.repo == crate::fleet::server::placement::FOLDER {
        body["repo"] = json!("");
        body["folder"] = json!(true);
        body["subdir"] = Value::Null;
    }
    body
}

/// A new session to start ([`Client::dispatch`]).
pub struct NewSession<'a> {
    pub repo: &'a str,
    pub subdir: Option<&'a str>,
    pub name: &'a str,
    pub prompt: &'a str,
    /// A machine to start it on; else the server places it.
    pub machine: Option<&'a str>,
    pub attach: bool,
    pub images: &'a [PastedImage],
    /// The caller's id for this start, which the new session's row carries back.
    pub client_ref: Option<&'a str>,
    /// The Claude Code profile to start it in (only for servers and machines that take one);
    /// `None` is the machine's default.
    pub profile: Option<&'a str>,
}

/// What `GET /fleet/v1/push` tells a view (the parts a client uses).
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct PushConfig {
    pub enabled: bool,
    pub events: Vec<String>,
    /// Devices this view registered.
    pub registered: usize,
    /// Devices every view registered together.
    pub devices: usize,
}

/// A machine join code from [`Client::machine_join_code`]: a secret until used, so its `Debug`
/// hides it.
#[derive(Clone, PartialEq, Eq)]
pub struct MachineCode(String);

impl MachineCode {
    pub fn new(code: String) -> MachineCode {
        MachineCode(code)
    }

    /// The code itself, to hand to the machine (never to print or log).
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for MachineCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MachineCode(<redacted>)")
    }
}

/// What [`Client::machine_join_code`] got: the server URL the code carries (or would), and
/// the code unless only checking.
pub struct JoinCodeAnswer {
    pub url: String,
    pub code: Option<MachineCode>,
    /// Where the code's setup script is (`/fleet/v1/join/<secret>/install.sh`): a secret too.
    pub script_path: Option<String>,
}

impl std::fmt::Debug for JoinCodeAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoinCodeAnswer")
            .field("url", &self.url)
            .field("code", &self.code)
            .finish_non_exhaustive()
    }
}

/// The server's answer to [`Client::move_session`]: the move's id and the machine it goes to
/// (`@remote` / `@local` resolved).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct MoveAccepted {
    pub move_id: String,
    pub to: String,
}

/// A field of a level or care change: leave it, clear it (back to the default), or set it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field<T> {
    Keep,
    Clear,
    Set(T),
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    server: String,
    token: String,
    /// See [`Client::unreadable`]; one for all clones.
    unreadable: Arc<AtomicBool>,
}

/// A file, or part of one, from a machine ([`Client::file_part`]).
#[derive(Clone, Debug)]
pub struct FilePart {
    pub bytes: bytes::Bytes,
    /// The file really read, when the agent found it elsewhere than asked.
    pub at: Option<String>,
    /// The whole file's size, when only a part was asked for and sent; `None` means `bytes` is
    /// the whole file.
    pub size: Option<u64>,
}

/// `images` in `body`, where there are any: an older server knows none.
fn with_images(body: &mut Value, images: &[PastedImage]) {
    if !images.is_empty() {
        body["images"] = json!(images);
    }
}

impl Client {
    pub fn new(cfg: &ViewConfig) -> anyhow::Result<Client> {
        Ok(Client {
            http: tls::client_for(cfg.trust, &cfg.cert)?,
            server: cfg.server.trim_end_matches('/').to_owned(),
            token: cfg.token.clone(),
            unreadable: Default::default(),
        })
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}/fleet/v1{path}", self.server))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(&self.token)
    }

    async fn check(resp: reqwest::Response) -> anyhow::Result<reqwest::Response> {
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        // A proxy in front of the server rate limits; the machine never saw the request.
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let busy = crate::fleet::retry::BUSY.to_owned();
            return Err(crate::fleet::retry::Refused::of(&resp, busy).into());
        }
        let mut refused = crate::fleet::retry::Refused::of(&resp, String::new());
        let body = resp.bytes().await.ok();
        let body = body.and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        let said = |k: &str| body.as_ref()?[k].as_str().map(str::to_owned);
        refused.message = said("error").unwrap_or_else(|| status.to_string());
        refused.code = said("code");
        Err(refused.into())
    }

    async fn decode<T: serde::de::DeserializeOwned>(resp: reqwest::Response) -> anyhow::Result<T> {
        let bytes = Self::check(resp).await?.bytes().await?;
        serde_json::from_slice(&bytes).context("decode the server's answer")
    }

    pub async fn snapshot(&self) -> anyhow::Result<Snapshot> {
        let resp = self
            .request(reqwest::Method::GET, "/sessions")
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("reach the fleet server")?;
        Self::decode(resp).await
    }

    /// `GET /prompts/counts`: how often each kind of permission prompt came up.
    pub async fn prompt_counts(&self) -> anyhow::Result<crate::fleet::proto::PromptCounts> {
        let resp = self
            .request(reqwest::Method::GET, "/prompts/counts")
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("reach the fleet server")?;
        Self::decode(resp).await
    }

    /// `GET /update` (an admin view): the fleet server's own version, where its host goes and
    /// the nudge it sends ([`crate::fleet::proto::ServerUpdate`]). A fresh connection each time:
    /// one kept alive could still be served by an old server while it hands over.
    pub async fn server_update(&self) -> anyhow::Result<crate::fleet::proto::ServerUpdate> {
        let resp = self
            .request(reqwest::Method::GET, "/update")
            .header(reqwest::header::CONNECTION, "close")
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .context("reach the fleet server")?;
        Self::decode(resp).await
    }

    /// `POST /update` (an admin view): update the server's host and hurry every agent (with
    /// `check`: only say what would happen).
    pub async fn update_fleet(
        &self,
        check: bool,
    ) -> anyhow::Result<crate::fleet::proto::ServerUpdate> {
        let body = crate::fleet::proto::UpdateRequest { check };
        let resp = self
            .request(reqwest::Method::POST, "/update")
            .header(reqwest::header::CONNECTION, "close")
            .timeout(Duration::from_secs(30))
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&body)?)
            .send()
            .await
            .context("reach the fleet server")?;
        Self::decode(resp).await
    }

    /// `GET /whoami`'s `update.server_version`: the fleet server's version (any token).
    pub async fn server_version(&self) -> anyhow::Result<Option<String>> {
        let resp = self
            .request(reqwest::Method::GET, "/whoami")
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .context("reach the fleet server")?;
        let v: Value = Self::decode(resp).await?;
        Ok(v["update"]["server_version"].as_str().map(str::to_owned))
    }

    /// `GET /push`: whether the server pushes, what, and to how many devices. A server older
    /// than the `devices` count answers 0 devices.
    pub async fn push_config(&self) -> anyhow::Result<PushConfig> {
        let resp = self
            .request(reqwest::Method::GET, "/push")
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .context("reach the fleet server")?;
        Self::decode(resp).await
    }

    /// `POST /presence`: whether the owner is here (see [`super::presence`]). `false` when the
    /// server is older than the route (404): it is not asked again.
    pub async fn presence(&self, r: &super::presence::Report) -> anyhow::Result<bool> {
        let resp = self
            .request(reqwest::Method::POST, "/presence")
            .timeout(Duration::from_secs(10))
            .header("content-type", "application/json")
            .body(serde_json::to_vec(r)?)
            .send()
            .await
            .context("reach the fleet server")?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(false);
        }
        Self::check(resp).await?;
        Ok(true)
    }

    async fn command(&self, path: &str, body: Option<Value>) -> anyhow::Result<Outcome> {
        self.command_within(path, body, COMMAND_TIMEOUT).await
    }

    async fn command_within(
        &self,
        path: &str,
        body: Option<Value>,
        timeout: Duration,
    ) -> anyhow::Result<Outcome> {
        let body = body.map(|b| serde_json::to_vec(&b)).transpose()?;
        retry_rate_limited(|| async {
            let mut req = self.request(reqwest::Method::POST, path).timeout(timeout);
            if let Some(b) = &body {
                req = req
                    .header("content-type", "application/json")
                    .body(b.clone());
            }
            let resp = req.send().await.context("reach the fleet server")?;
            Self::decode(resp).await
        })
        .await
    }

    /// `POST /machines/join-code` (an admin view): a single-use join code for machine `name`,
    /// carrying `url` (default: the server's own) and system trust when `system`. With `check`
    /// the server makes none, only says whether it would and with which URL. A refusal is a
    /// [`crate::fleet::retry::Refused`] with the server's status and message.
    pub async fn machine_join_code(
        &self,
        name: &str,
        check: bool,
        url: Option<&str>,
        system: bool,
        setup: &crate::fleet::setup::SetupOptions,
    ) -> anyhow::Result<JoinCodeAnswer> {
        let mut body = json!({ "name": name, "check": check, "setup": setup });
        if let Some(u) = url {
            body["url"] = json!(u);
        }
        if system {
            body["trust"] = json!("system");
        }
        let resp = self
            .request(reqwest::Method::POST, "/machines/join-code")
            .timeout(Duration::from_secs(15))
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&body)?)
            .send()
            .await
            .context("reach the fleet server")?;
        let status = resp.status();
        if !status.is_success() {
            // Not [`Self::check`]: this route's own 429 is a real limit, not a busy proxy.
            let mut refused = crate::fleet::retry::Refused::of(&resp, String::new());
            refused.message = resp
                .bytes()
                .await
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .and_then(|v| v["error"].as_str().map(str::to_owned))
                .unwrap_or_else(|| status.to_string());
            return Err(refused.into());
        }
        let v: Value =
            serde_json::from_slice(&resp.bytes().await?).context("decode the server's answer")?;
        let code = v["code"]
            .as_str()
            .filter(|c| !c.is_empty())
            .map(|c| MachineCode(c.to_owned()));
        if !check && code.is_none() {
            bail!("the server sent no join code");
        }
        Ok(JoinCodeAnswer {
            url: v["url"].as_str().unwrap_or_default().to_owned(),
            code,
            script_path: v["script_path"].as_str().map(str::to_owned),
        })
    }

    /// `GET <path>` on the server: a machine's setup script ([`JoinCodeAnswer::script_path`]).
    /// Fetching it doesn't use the code in it.
    pub async fn setup_script(&self, path: &str) -> anyhow::Result<String> {
        if !path.starts_with("/fleet/v1/join/") {
            bail!("the server named an odd script path");
        }
        let resp = self
            .http
            .get(format!("{}{path}", self.server))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("reach the fleet server")?;
        let status = resp.status();
        if !status.is_success() {
            bail!("the fleet server has no setup script for that code ({status}): update pooltime on the server");
        }
        String::from_utf8(resp.bytes().await?.to_vec()).context("the setup script isn't text")
    }

    /// The file at `path` on `machine` (only what its agent shares: repos and temp folders, plus
    /// what the transcript of `session`, when given, names), and the file really read when the
    /// agent found it elsewhere than asked (a name in the session's folder it wrote elsewhere).
    pub async fn file(
        &self,
        machine: &str,
        path: &str,
        session: Option<&str>,
    ) -> anyhow::Result<(bytes::Bytes, Option<String>)> {
        let got = self.file_part(machine, path, session, None).await?;
        Ok((got.bytes, got.at))
    }

    /// [`Self::file`], or with `part` (offset, most bytes) only that part of it, with the whole
    /// file's size. An older server or agent sends the whole file instead, without its size.
    pub async fn file_part(
        &self,
        machine: &str,
        path: &str,
        session: Option<&str>,
        part: Option<(u64, u64)>,
    ) -> anyhow::Result<FilePart> {
        let mut path = format!(
            "/files/{}?path={}",
            crate::cli::client::seg(machine),
            crate::cli::client::seg(path)
        );
        if let Some(s) = session.filter(|s| !s.is_empty()) {
            path += &format!("&session={}", crate::cli::client::seg(s));
        }
        if let Some((offset, len)) = part {
            path += &format!("&offset={offset}&len={len}");
        }
        retry_rate_limited(|| async {
            let resp = self
                .request(reqwest::Method::GET, &path)
                .timeout(COMMAND_TIMEOUT)
                .send()
                .await
                .context("reach the fleet server")?;
            let resp = Self::check(resp).await?;
            let header = |name: &str| {
                resp.headers()
                    .get(name)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned)
            };
            let at = header(crate::fleet::server::routes::FILE_PATH_HEADER)
                .as_deref()
                .and_then(percent_decoded);
            let size =
                header(crate::fleet::server::routes::FILE_SIZE_HEADER).and_then(|v| v.parse().ok());
            Ok(FilePart {
                bytes: resp.bytes().await?,
                at,
                size,
            })
        })
        .await
    }

    /// Start a session; returns the machine it was placed on and the agent's answer.
    pub async fn dispatch(&self, new: &NewSession<'_>) -> anyhow::Result<(String, CommandResult)> {
        self.dispatch_with_model(new, None).await
    }

    /// [`Self::dispatch`], with why the server picked the machine (newer servers say).
    pub async fn dispatch_placed(
        &self,
        new: &NewSession<'_>,
    ) -> anyhow::Result<(
        String,
        CommandResult,
        Option<crate::fleet::proto::Placement>,
    )> {
        let o = self
            .command_within(
                "/dispatch",
                Some(dispatch_body(new, None)),
                DISPATCH_TIMEOUT,
            )
            .await?;
        Ok((o.machine, o.result, o.placement))
    }

    /// [`Self::dispatch`] on a given model (`claude --bg --model`; only agents listing the `model` capability take it).
    pub async fn dispatch_with_model(
        &self,
        new: &NewSession<'_>,
        model: Option<&str>,
    ) -> anyhow::Result<(String, CommandResult)> {
        let o = self
            .command_within(
                "/dispatch",
                Some(dispatch_body(new, model)),
                DISPATCH_TIMEOUT,
            )
            .await?;
        Ok((o.machine, o.result))
    }

    /// `POST /attach`: a grant for one attach stream (a terminal into a session) to `machine`.
    /// A refusal (unknown, offline, no `attach`, at a limit) is a
    /// [`crate::fleet::retry::Refused`] with the server's status and message.
    pub async fn attach_grant(&self, machine: &str) -> anyhow::Result<TunnelGrant> {
        let resp = self
            .request(reqwest::Method::POST, "/attach")
            .timeout(Duration::from_secs(15))
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&AttachRequest {
                machine: machine.to_owned(),
            })?)
            .send()
            .await
            .context("reach the fleet server")?;
        Self::decode(resp).await
    }

    /// A session's open question, latest text and recent tool calls, read on its machine.
    pub async fn peek(
        &self,
        session_id: &str,
        tools: Option<u32>,
    ) -> anyhow::Result<(String, pooltime_plugin::Peek)> {
        let o = self
            .command(
                &format!("/sessions/{}/peek", crate::cli::client::seg(session_id)),
                Some(json!({ "tools": tools })),
            )
            .await?;
        if !o.result.ok {
            bail!(o.result.error.unwrap_or_else(|| "peek failed".into()));
        }
        let mut peek = o.result.peek.unwrap_or_default();
        peek.machine = o.machine.clone();
        Ok((o.machine, peek))
    }

    /// Files in a session's folder whose path contains `query`, relative to that folder (for
    /// `@` mentions in a reply). Only machines with the `list_files` capability answer.
    pub async fn files(&self, session_id: &str, query: &str) -> anyhow::Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Files {
            #[serde(default)]
            files: Vec<String>,
        }
        let resp = self
            .request(
                reqwest::Method::GET,
                &format!(
                    "/sessions/{}/files?q={}",
                    crate::cli::client::seg(session_id),
                    crate::cli::client::seg(query)
                ),
            )
            .timeout(COMMAND_TIMEOUT)
            .send()
            .await
            .context("reach the fleet server")?;
        Ok(Self::decode::<Files>(resp).await?.files)
    }

    /// `action` is `stop` or `remove`.
    pub async fn session_action(
        &self,
        session_id: &str,
        action: &str,
    ) -> anyhow::Result<(String, CommandResult)> {
        let o = self
            .command(&format!("/sessions/{session_id}/{action}"), None)
            .await?;
        Ok((o.machine, o.result))
    }

    /// Pin or unpin a session on the machine that holds it.
    pub async fn pin(
        &self,
        session_id: &str,
        pinned: bool,
    ) -> anyhow::Result<(String, CommandResult)> {
        let o = self
            .command(
                &format!("/sessions/{session_id}/pin"),
                Some(json!({ "pinned": pinned })),
            )
            .await?;
        Ok((o.machine, o.result))
    }

    /// Tag a session automated, or untag it.
    pub async fn set_automated(
        &self,
        session_id: &str,
        automated: bool,
    ) -> anyhow::Result<(String, CommandResult)> {
        let o = self
            .command(
                &format!("/sessions/{session_id}/automated"),
                Some(json!({ "automated": automated })),
            )
            .await?;
        Ok((o.machine, o.result))
    }

    /// Dismiss the flag of a session that began at `since`, if it still shows that one
    /// ([`crate::fleet::proto::SessionInfo::needs_you`]).
    pub async fn dismiss_flag(
        &self,
        session_id: &str,
        since: Option<u64>,
    ) -> anyhow::Result<(String, CommandResult)> {
        let path = format!("/sessions/{session_id}/needs-you");
        let mut body = json!({ "dismiss": true });
        if let Some(since) = since {
            body["since"] = json!(since);
        }
        let o = self.command(&path, Some(body)).await?;
        Ok((o.machine, o.result))
    }

    /// The owner saw the news of a session up to the one told at `at`
    /// ([`crate::fleet::proto::SessionInfo::news`]).
    pub async fn news_seen(&self, session_id: &str, at: u64) -> anyhow::Result<()> {
        let body = json!(crate::fleet::proto::NewsSeen { seen: at });
        let path = format!("/sessions/{session_id}/news");
        self.command(&path, Some(body)).await.map(|_| ())
    }

    /// Rename a session on the machine that holds it.
    pub async fn rename(
        &self,
        session_id: &str,
        name: &str,
    ) -> anyhow::Result<(String, CommandResult)> {
        if name.trim().is_empty() {
            bail!("a session name cannot be empty");
        }
        let o = self
            .command(
                &format!("/sessions/{session_id}/rename"),
                Some(json!({ "name": name })),
            )
            .await?;
        Ok((o.machine, o.result))
    }

    /// Move a pinned session to position `to` among the pins.
    pub async fn move_pin(
        &self,
        session_id: &str,
        to: u32,
    ) -> anyhow::Result<(String, CommandResult)> {
        let o = self
            .command(
                &format!("/sessions/{session_id}/pin_order"),
                Some(json!({ "to": to })),
            )
            .await?;
        Ok((o.machine, o.result))
    }

    /// Set a session's sort stamp (Claude Code's `stateOrder`; highest lists first).
    pub async fn set_order(
        &self,
        session_id: &str,
        order: u64,
    ) -> anyhow::Result<(String, CommandResult)> {
        let o = self
            .command(
                &format!("/sessions/{session_id}/order"),
                Some(json!({ "order": order })),
            )
            .await?;
        Ok((o.machine, o.result))
    }

    /// Send `text` to a session as the user's next message.
    pub async fn reply(
        &self,
        session_id: &str,
        text: &str,
        images: &[PastedImage],
    ) -> anyhow::Result<(String, CommandResult)> {
        if text.trim().is_empty() {
            bail!("a reply cannot be empty");
        }
        let o = self
            .command(
                &format!("/sessions/{session_id}/reply"),
                Some(json!({ "text": text, "images": images })),
            )
            .await?;
        Ok((o.machine, o.result))
    }

    /// What the session's permission prompts ask that can be answered from here.
    pub async fn prompts(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Vec<crate::fleet::proto::PermissionPrompt>> {
        #[derive(Deserialize)]
        struct Prompts {
            prompts: Vec<crate::fleet::proto::PermissionPrompt>,
        }
        let resp = self
            .request(
                reqwest::Method::GET,
                &format!("/sessions/{session_id}/prompt"),
            )
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .context("reach the fleet server")?;
        Ok(Self::decode::<Prompts>(resp).await?.prompts)
    }

    /// Allow or deny a permission prompt, and what came of it. Without a word from the server about
    /// that, nobody can say.
    pub async fn answer_prompt(&self, a: &super::allow::Answer) -> super::allow::Outcome {
        use super::allow::Outcome;
        let mut body = json!({
            "id": a.id,
            "digest": a.digest,
            "decision": if a.allow { "allow" } else { "deny" },
        });
        if let Some(w) = &a.words {
            body["words"] = json!(w);
        }
        let path = format!("/sessions/{}/prompt", a.session);
        let sent = self.write::<Value>(reqwest::Method::POST, &path, Some(body));
        let Err(e) = sent.await else {
            return Outcome::Taken;
        };
        let Some(r) = crate::fleet::retry::refused(&e) else {
            let never = |e: &reqwest::Error| e.is_connect() || e.is_builder();
            let never = (e.chain()).any(|c| c.downcast_ref::<reqwest::Error>().is_some_and(never));
            return match never {
                true => Outcome::NotSent("the fleet server can't be reached.".into()),
                false => Outcome::Unsure,
            };
        };
        match (r.code.as_deref(), r.status.as_u16()) {
            (Some("answered_first"), _) => Outcome::Late,
            (Some("moved_on"), _) => Outcome::Gone,
            (Some("no_hook"), _) => Outcome::NoHook,
            (Some("moving"), _) => Outcome::Moving,
            (Some("unsupported"), _) => Outcome::Unsupported,
            (Some("not_whole"), _) => Outcome::NotWhole,
            (Some("offline"), _) => Outcome::Offline,
            (_, 400 | 401 | 403 | 404 | 429) => Outcome::NotSent(format!("{}.", r.message)),
            _ => Outcome::Unsure,
        }
    }

    // ---- the assistant (`/fleet/v1/assistant/…`; Role::View). Each answer is the route's own
    // JSON, so `pooltime view assistant --json` can pass it through. ----

    async fn assistant_get(&self, path: &str) -> anyhow::Result<Value> {
        let resp = self
            .request(reqwest::Method::GET, path)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("reach the fleet server")?;
        Self::decode(resp).await
    }

    /// A write: sent again when a proxy rate limits it (it never reached the server then).
    async fn assistant_write(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> anyhow::Result<Value> {
        self.write(method, path, body).await
    }

    /// A write, its answer decoded as `T`: sent again when a proxy rate limits it.
    async fn write<T: serde::de::DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> anyhow::Result<T> {
        let body = body.map(|b| serde_json::to_vec(&b)).transpose()?;
        retry_rate_limited(|| async {
            let mut req = self.request(method.clone(), path).timeout(COMMAND_TIMEOUT);
            if let Some(b) = &body {
                req = req
                    .header("content-type", "application/json")
                    .body(b.clone());
            }
            let resp = req.send().await.context("reach the fleet server")?;
            Self::decode(resp).await
        })
        .await
    }

    /// `GET /assistant`: open items, handled ones since `since` (ms), budgets. `profile` limits
    /// it to one profile.
    pub async fn assistant_overview(
        &self,
        since: Option<u64>,
        profile: Option<&str>,
    ) -> anyhow::Result<Value> {
        let mut query = Vec::new();
        if let Some(s) = since {
            query.push(format!("since={s}"));
        }
        if let Some(p) = profile {
            query.push(format!("profile={}", crate::cli::client::seg(p)));
        }
        self.assistant_get(&with_query("/assistant", &query)).await
    }

    /// The newest `limit` entries of a session's transcript (`GET /sessions/{id}/transcript_page`,
    /// read on its machine).
    pub async fn transcript_tail(
        &self,
        session_id: &str,
        machine: Option<&str>,
        limit: u32,
    ) -> anyhow::Result<crate::fleet::transcript::TranscriptPage> {
        let on = machine.map_or_else(String::new, |m| {
            format!("&machine={}", crate::cli::client::seg(m))
        });
        let resp = self
            .request(
                reqwest::Method::GET,
                &format!(
                    "/sessions/{}/transcript_page?limit={limit}{on}",
                    crate::cli::client::seg(session_id)
                ),
            )
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("reach the fleet server")?;
        Self::decode(resp).await
    }

    /// `GET /assistant/items/{id}`.
    pub async fn assistant_item(&self, id: i64) -> anyhow::Result<Value> {
        self.assistant_get(&format!("/assistant/items/{id}")).await
    }

    /// `GET /assistant/projects`.
    pub async fn assistant_projects(&self, profile: Option<&str>) -> anyhow::Result<Value> {
        let query: Vec<String> = profile
            .map(|p| format!("profile={}", crate::cli::client::seg(p)))
            .into_iter()
            .collect();
        self.assistant_get(&with_query("/assistant/projects", &query))
            .await
    }

    /// `GET /assistant/activity`, newest first.
    pub async fn assistant_activity(
        &self,
        limit: Option<usize>,
        session: Option<&str>,
        profile: Option<&str>,
    ) -> anyhow::Result<Value> {
        let mut query = Vec::new();
        if let Some(n) = limit {
            query.push(format!("limit={n}"));
        }
        if let Some(s) = session {
            query.push(format!("session={}", crate::cli::client::seg(s)));
        }
        if let Some(p) = profile {
            query.push(format!("profile={}", crate::cli::client::seg(p)));
        }
        self.assistant_get(&with_query("/assistant/activity", &query))
            .await
    }

    /// `PUT /assistant/settings`: a project's or a session's level and care. `Clear` sends
    /// `null` (back to the default).
    pub async fn assistant_set(
        &self,
        scope: &super::assistant::Scope,
        level: Field<crate::config::Level>,
        care: Field<crate::config::Care>,
    ) -> anyhow::Result<Value> {
        use super::assistant::Scope;
        let mut body = match scope {
            Scope::Project { profile, project } => {
                json!({ "profile": profile, "project": project })
            }
            Scope::Session(id) => json!({ "session_id": id }),
        };
        match level {
            Field::Keep => {}
            Field::Clear => body["level"] = Value::Null,
            Field::Set(l) => body["level"] = json!(l.as_str()),
        }
        match care {
            Field::Keep => {}
            Field::Clear => body["care"] = Value::Null,
            Field::Set(c) => body["care"] = json!(c.as_str()),
        }
        self.assistant_write(reqwest::Method::PUT, "/assistant/settings", Some(body))
            .await
    }

    /// `POST /machines/{machine}/rename` (an admin view): what is left to do by hand.
    pub async fn rename_machine(&self, machine: &str, to: &str) -> anyhow::Result<Vec<String>> {
        #[derive(serde::Deserialize)]
        struct Renamed {
            left: Vec<String>,
        }
        let path = format!("/machines/{}/rename", crate::cli::client::seg(machine));
        let r: Renamed = self
            .write(reqwest::Method::POST, &path, Some(json!({ "to": to })))
            .await?;
        Ok(r.left)
    }

    /// `POST /start-on`: where sessions that name no machine start from now on.
    pub async fn set_start_on(&self, on: crate::fleet::proto::StartOn) -> anyhow::Result<()> {
        let _: Value = self
            .write(
                reqwest::Method::POST,
                "/start-on",
                Some(json!({ "start_on": on })),
            )
            .await?;
        Ok(())
    }

    /// `POST /assistant/pause`.
    pub async fn assistant_pause(&self, paused: bool) -> anyhow::Result<Value> {
        self.assistant_write(
            reqwest::Method::POST,
            "/assistant/pause",
            Some(json!({ "paused": paused })),
        )
        .await
    }

    /// `POST /assistant/items/{id}/answer`: the owner's own words. A 409 (the session moved on,
    /// or could not be checked) is refused until `force` is set.
    pub async fn assistant_answer(
        &self,
        id: i64,
        text: &str,
        images: &[PastedImage],
        force: bool,
    ) -> anyhow::Result<Value> {
        let mut body = json!({ "text": text, "force": force });
        with_images(&mut body, images);
        self.assistant_write(
            reqwest::Method::POST,
            &format!("/assistant/items/{id}/answer"),
            Some(body),
        )
        .await
    }

    /// The same with an answer for each question of the item's dialog. A server that takes them says
    /// `assistant_answers`.
    pub async fn assistant_answers(
        &self,
        id: i64,
        answers: &[crate::fleet::dialog::DialogAnswer],
        images: &[PastedImage],
        force: bool,
    ) -> anyhow::Result<Value> {
        let mut body = json!({ "answers": answers, "force": force });
        with_images(&mut body, images);
        self.assistant_write(
            reqwest::Method::POST,
            &format!("/assistant/items/{id}/answer"),
            Some(body),
        )
        .await
    }

    /// `POST /assistant/items/{id}/looked`: the owner opened something of what it has to look at,
    /// or (`job`) saw the steps of its job.
    pub async fn assistant_looked(&self, id: i64, job: bool) -> anyhow::Result<Value> {
        self.assistant_write(
            reqwest::Method::POST,
            &format!("/assistant/items/{id}/looked"),
            job.then(|| json!({ "job": true })),
        )
        .await
    }

    /// `POST /assistant/items/{id}/ask`: have the session asked for what its question lacks.
    pub async fn assistant_ask(&self, id: i64) -> anyhow::Result<Value> {
        self.assistant_write(
            reqwest::Method::POST,
            &format!("/assistant/items/{id}/ask"),
            None,
        )
        .await
    }

    /// `GET /assistant/rules` (an admin view): the profile's rules, `default`'s when none is
    /// named.
    pub async fn assistant_rules(&self, profile: Option<&str>) -> anyhow::Result<Value> {
        let query: Vec<String> = profile
            .map(|p| format!("profile={}", crate::cli::client::seg(p)))
            .into_iter()
            .collect();
        self.assistant_get(&with_query("/assistant/rules", &query))
            .await
    }

    /// `POST /assistant/rules/add` (an admin view): a rule of the profile, or of one `project`.
    pub async fn assistant_rule_add(
        &self,
        profile: Option<&str>,
        rule: &str,
        project: Option<&str>,
        always_ask: bool,
    ) -> anyhow::Result<Value> {
        self.assistant_write(
            reqwest::Method::POST,
            "/assistant/rules/add",
            Some(
                json!({ "profile": profile, "rule": rule, "project": project,
                "always_ask": always_ask }),
            ),
        )
        .await
    }

    /// The same for a rule a session asks for: it waits for the owner's yes.
    pub async fn assistant_rule_propose(
        &self,
        profile: Option<&str>,
        rule: &str,
        project: Option<&str>,
        always_ask: bool,
    ) -> anyhow::Result<Value> {
        let body = json!({ "profile": profile, "rule": rule, "project": project,
            "always_ask": always_ask, "proposed": true });
        let path = "/assistant/rules/add";
        self.assistant_write(reqwest::Method::POST, path, Some(body))
            .await
    }

    /// `POST /assistant/rules/accept` or `/decline` (an admin view): a proposed rule, by its words.
    pub async fn assistant_rule_settle(
        &self,
        profile: Option<&str>,
        (rule, project, always_ask): (&str, Option<&str>, bool),
        accept: bool,
    ) -> anyhow::Result<Value> {
        let what = if accept { "accept" } else { "decline" };
        self.assistant_write(
            reqwest::Method::POST,
            &format!("/assistant/rules/{what}"),
            Some(
                json!({ "profile": profile, "rule": rule, "project": project,
                "always_ask": always_ask }),
            ),
        )
        .await
    }

    /// `GET /assistant/trackers`: where the trackers of `profile`'s projects are.
    pub async fn assistant_trackers(&self, profile: Option<&str>) -> anyhow::Result<Value> {
        let query: Vec<String> = profile
            .map(|p| format!("profile={}", crate::cli::client::seg(p)))
            .into_iter()
            .collect();
        self.assistant_get(&with_query("/assistant/trackers", &query))
            .await
    }

    /// `POST /assistant/trackers` (an admin view): set one's address, or (`None`) forget it.
    pub async fn assistant_tracker_set(
        &self,
        profile: Option<&str>,
        project: &str,
        prefix: &str,
        address: Option<&str>,
    ) -> anyhow::Result<Value> {
        let body = json!({ "profile": profile, "project": project, "prefix": prefix,
            "address": address });
        let path = "/assistant/trackers";
        self.assistant_write(reqwest::Method::POST, path, Some(body))
            .await
    }

    /// `POST /assistant/rules/remove` (an admin view): the rule that says `rule`, word for word.
    pub async fn assistant_rule_remove(
        &self,
        profile: Option<&str>,
        rule: &str,
        project: Option<&str>,
        by_session: bool,
    ) -> anyhow::Result<Value> {
        self.assistant_write(
            reqwest::Method::POST,
            "/assistant/rules/remove",
            Some(
                json!({ "profile": profile, "rule": rule, "project": project,
                "proposed": by_session }),
            ),
        )
        .await
    }

    pub async fn assistant_undo(&self, id: i64) -> anyhow::Result<Value> {
        self.assistant_write(
            reqwest::Method::POST,
            &format!("/assistant/items/{id}/undo"),
            None,
        )
        .await
    }

    /// `POST /assistant/items/{id}/wrong`, with an optional note.
    pub async fn assistant_wrong(&self, id: i64, text: Option<&str>) -> anyhow::Result<Value> {
        self.assistant_write(
            reqwest::Method::POST,
            &format!("/assistant/items/{id}/wrong"),
            Some(json!({ "text": text })),
        )
        .await
    }

    /// `POST /assistant/items/{id}/confirm`: keep a sent reply, or call a would-reply right.
    pub async fn assistant_confirm(&self, id: i64) -> anyhow::Result<Value> {
        self.assistant_write(
            reqwest::Method::POST,
            &format!("/assistant/items/{id}/confirm"),
            None,
        )
        .await
    }

    /// `POST /assistant/projects/suggestion/dismiss`: hide a project's level suggestion until
    /// its figures change.
    pub async fn assistant_dismiss_suggestion(
        &self,
        profile: &str,
        project: &str,
    ) -> anyhow::Result<Value> {
        self.assistant_write(
            reqwest::Method::POST,
            "/assistant/projects/suggestion/dismiss",
            Some(json!({ "profile": profile, "project": project })),
        )
        .await
    }

    /// `POST /assistant/items/{id}/restore`: open a dismissed item again.
    pub async fn assistant_restore(&self, id: i64) -> anyhow::Result<Value> {
        self.assistant_write(
            reqwest::Method::POST,
            &format!("/assistant/items/{id}/restore"),
            None,
        )
        .await
    }

    pub async fn assistant_dismiss(&self, id: i64) -> anyhow::Result<Value> {
        self.assistant_write(
            reqwest::Method::POST,
            &format!("/assistant/items/{id}/dismiss"),
            None,
        )
        .await
    }

    /// `POST /sessions/{id}/driving`: take a session over or hand it back.
    pub async fn assistant_driving(
        &self,
        session_id: &str,
        driving: bool,
    ) -> anyhow::Result<Value> {
        self.assistant_write(
            reqwest::Method::POST,
            &format!(
                "/assistant/sessions/{}/driving",
                crate::cli::client::seg(session_id)
            ),
            Some(json!({ "driving": driving })),
        )
        .await
    }

    /// `POST /sessions/{id}/move`: ask for the session to move to `to` (a machine, `@remote` or
    /// `@local`). `force` skips the wind-down (whatever runs is stopped now, with no handover)
    /// and lets a machine with an older Claude Code take it. A refusal is a
    /// [`crate::fleet::retry::Refused`] saying why.
    pub async fn move_session(
        &self,
        session_id: &str,
        to: &str,
        force: bool,
    ) -> anyhow::Result<MoveAccepted> {
        self.write(
            reqwest::Method::POST,
            &format!("/sessions/{}/move", crate::cli::client::seg(session_id)),
            Some(json!({ "to": to, "force": force })),
        )
        .await
    }

    /// `POST /sessions/{id}/move` with `"check": true`: only check whether the session can
    /// move to `to`; the check's record once it has ended (`done`: it could go ahead; its
    /// `findings`). Only for a server listing
    /// [`crate::fleet::proto::server_capability::MOVE_CHECK`] (an older one would move it).
    pub async fn check_move(
        &self,
        session_id: &str,
        to: &str,
        force: bool,
    ) -> anyhow::Result<MoveRecord> {
        let body = serde_json::to_vec(&json!({ "to": to, "force": force, "check": true }))?;
        let path = format!("/sessions/{}/move", crate::cli::client::seg(session_id));
        let resp = self
            .request(reqwest::Method::POST, &path)
            // The server waits for each machine's answer, a minute at most.
            .timeout(2 * crate::fleet::server::moves::CHECK_TIMEOUT + Duration::from_secs(30))
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .context("reach the fleet server")?;
        Self::decode(resp).await
    }

    /// `GET /moves/{id}`: where the move is.
    pub async fn get_move(&self, move_id: &str) -> anyhow::Result<MoveRecord> {
        let resp = self
            .request(
                reqwest::Method::GET,
                &format!("/moves/{}", crate::cli::client::seg(move_id)),
            )
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("reach the fleet server")?;
        Self::decode(resp).await
    }

    /// `POST /moves/{id}/abort`: give the move up, the session staying where it was (refused
    /// once committed).
    pub async fn abort_move(&self, move_id: &str) -> anyhow::Result<MoveRecord> {
        self.write(
            reqwest::Method::POST,
            &format!("/moves/{}/abort", crate::cli::client::seg(move_id)),
            None,
        )
        .await
    }

    /// `POST /moves/{id}/cancel-check`: give the move up only if it is still checking (a passed
    /// check's move goes on); the record as it then is. An older server answers `404`.
    pub async fn cancel_check(&self, move_id: &str) -> anyhow::Result<MoveRecord> {
        self.write(
            reqwest::Method::POST,
            &format!("/moves/{}/cancel-check", crate::cli::client::seg(move_id)),
            None,
        )
        .await
    }

    /// Whether the server's latest list was one that this version can't read.
    pub(super) fn unreadable(&self) -> bool {
        self.unreadable.load(Ordering::Relaxed)
    }

    /// Follow `/events` forever, calling `on_event(Some(snapshot))` for each snapshot and
    /// `on_event(None)` whenever the stream is down; reconnects with backoff.
    pub async fn follow(&self, mut on_event: impl FnMut(Option<Snapshot>)) {
        let mut wait = Duration::from_secs(1);
        let mut compressed = true;
        loop {
            let ended = self.follow_once(&mut on_event, &mut wait, compressed).await;
            if ended.is_err_and(|e| e.is::<Unreadable>()) {
                compressed = false;
            }
            on_event(None);
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(BACKOFF_MAX);
        }
    }

    /// Lists are large and mostly the same as the one before, so they are asked for `compressed`;
    /// an older server sends them plain all the same. [`Unreadable`] when something on the way
    /// (a proxy) spoils that before the first list.
    async fn follow_once(
        &self,
        on_event: &mut impl FnMut(Option<Snapshot>),
        wait: &mut Duration,
        compressed: bool,
    ) -> anyhow::Result<()> {
        let req = if compressed {
            self.request(reqwest::Method::GET, "/events?encoding=zstd")
                .header("accept-encoding", "zstd")
        } else {
            self.request(reqwest::Method::GET, "/events")
        };
        let resp = Self::check(req.send().await?).await?;
        let encoding = resp.headers().get("content-encoding");
        let mut zstd = match encoding.map(|v| v.as_bytes()) {
            None | Some(b"identity") => None,
            Some(b"zstd") => Some(crate::compress::StreamDecoder::new()?),
            Some(_) => return Err(Unreadable.into()),
        };
        let mut stream = resp.bytes_stream();
        let mut parser = SseParser::new(crate::sse::DEFAULT_MAX_LINE);
        let (mut begun, mut listed) = (false, false);
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            if chunk.is_empty() {
                continue;
            }
            let first = !std::mem::replace(&mut begun, true);
            let events = match &mut zstd {
                Some(z) => match z.push(&chunk) {
                    Ok(text) => parser.push(&text)?,
                    Err(_) if !listed => return Err(Unreadable.into()),
                    Err(e) => return Err(e.into()),
                },
                // Compressed, and nothing says so: no event starts like this. (A later piece of a
                // plain one may.)
                None if first && chunk.starts_with(&[ZSTD_FIRST]) => return Err(Unreadable.into()),
                None => parser.push(&chunk)?,
            };
            for ev in events {
                if ev.event.as_deref() == Some("snapshot") {
                    let snap = serde_json::from_str(&ev.data);
                    self.unreadable.store(snap.is_err(), Ordering::Relaxed);
                    if let Ok(snap) = snap {
                        *wait = Duration::from_secs(1);
                        listed = true;
                        on_event(Some(snap));
                    }
                }
            }
        }
        Ok(())
    }
}

/// The first byte of every zstd frame.
const ZSTD_FIRST: u8 = 0x28;

/// The compressed event stream didn't arrive as the server sent it: ask for the plain one.
#[derive(Debug, thiserror::Error)]
#[error("the compressed event stream can't be read")]
struct Unreadable;

/// `path` with `query` (`name=value` items) after a `?`, when there are any.
fn with_query(path: &str, query: &[String]) -> String {
    if query.is_empty() {
        path.to_owned()
    } else {
        format!("{path}?{}", query.join("&"))
    }
}

/// `s` with its `%XX` escapes decoded; `None` when one is broken or the result is not UTF-8.
fn percent_decoded(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
pub(super) mod tests {

    #[test]
    fn view_toml_is_never_read_through_a_link() {
        use super::ViewConfig;
        let d = tempfile::tempdir().unwrap();
        let real = d.path().join("real");
        std::fs::create_dir(&real).unwrap();
        ViewConfig {
            server: "https://fleet.example.com".into(),
            token: "FAKE-TOKEN".into(),
            name: "laptop".into(),
            cert: "/c".into(),
            trust: Default::default(),
        }
        .save(&real)
        .unwrap();
        assert_eq!(ViewConfig::load(&real).unwrap().name, "laptop");
        let other = d.path().join("other");
        std::fs::create_dir(&other).unwrap();
        std::os::unix::fs::symlink(real.join("view.toml"), other.join("view.toml")).unwrap();
        let e = format!("{:#}", ViewConfig::load(&other).unwrap_err());
        assert!(e.contains("symlink"), "{e}");
        std::fs::remove_file(other.join("view.toml")).unwrap();
        std::fs::hard_link(real.join("view.toml"), other.join("view.toml")).unwrap();
        let e = format!("{:#}", ViewConfig::load(&other).unwrap_err());
        assert!(e.contains("hard links") && !e.contains("FAKE"), "{e}");
        assert!(
            ViewConfig::load(&real).is_err(),
            "the original has two names too"
        );
    }

    #[test]
    fn a_home_start_sends_folder_and_no_repo() {
        let new = |repo| NewSession {
            repo,
            subdir: Some("sub"),
            name: "n",
            prompt: "p",
            machine: Some("mini"),
            attach: false,
            images: &[],
            client_ref: None,
            profile: None,
        };
        let b = dispatch_body(&new("@home"), None);
        assert_eq!(b["folder"], true);
        assert_eq!(b["repo"], "");
        assert!(b["subdir"].is_null());
        let b = dispatch_body(&new("app"), None);
        assert!(b.get("folder").is_none());
        assert_eq!(b["repo"], "app");
    }
    use super::*;

    #[test]
    fn a_percent_encoded_path_decodes_back() {
        let p = "/Users/me/out/spec 2 é.md";
        assert_eq!(
            percent_decoded(&crate::cli::client::seg(p)).as_deref(),
            Some(p)
        );
        assert_eq!(percent_decoded("%2"), None);
        assert_eq!(percent_decoded("%zz"), None);
    }
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// A fleet server on loopback that rate limits the first `busy` requests (saying
    /// `Retry-After: 0`), then answers each command as done on `m`. Returns the client and the
    /// count of requests.
    async fn server(busy: usize) -> (Client, Arc<AtomicUsize>) {
        use axum::http::StatusCode;
        use axum::response::IntoResponse;
        let seen = Arc::new(AtomicUsize::new(0));
        let n = seen.clone();
        let app = axum::Router::new().fallback(move || {
            let n = n.clone();
            async move {
                if n.fetch_add(1, Ordering::SeqCst) < busy {
                    (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "0")], "").into_response()
                } else {
                    axum::Json(json!({"machine": "m", "result": {"ok": true}})).into_response()
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let client = Client {
            http: reqwest::Client::new(),
            server: format!("http://127.0.0.1:{port}"),
            token: "t".into(),
            unreadable: Default::default(),
        };
        (client, seen)
    }

    #[tokio::test]
    async fn a_rate_limited_order_change_is_sent_again() {
        let (c, seen) = server(2).await;
        let (m, r) = c.set_order("s1", 7).await.unwrap();
        assert!(r.ok);
        assert_eq!(m, "m");
        assert_eq!(seen.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn a_change_still_rate_limited_after_three_tries_says_the_server_is_busy() {
        let (c, seen) = server(usize::MAX).await;
        let e = c.move_pin("s1", 1).await.unwrap_err();
        assert_eq!(seen.load(Ordering::SeqCst), RATE_LIMIT_TRIES as usize);
        assert_eq!(format!("{e:#}"), crate::fleet::retry::BUSY);
    }

    #[tokio::test]
    async fn a_rate_limited_reply_goes_through_once() {
        // The proxy turned the first away, so pooltime saw the reply only once.
        let (c, seen) = server(1).await;
        let (_, r) = c.reply("s1", "hello", &[]).await.unwrap();
        assert!(r.ok);
        assert_eq!(seen.load(Ordering::SeqCst), 2);
    }

    /// What came of an answer to a prompt is only what the server said. Where it said nothing of it,
    /// nobody knows, and only one that never left is known not to have been sent.
    #[tokio::test]
    async fn an_answer_to_a_prompt_is_said_to_be_what_the_server_says() {
        use super::super::allow::{Answer, Outcome};
        let answer = Answer {
            session: "s1".into(),
            id: "p1".into(),
            digest: "d1".into(),
            allow: false,
            words: Some("no".into()),
        };
        let not = |why: &str| Outcome::NotSent(format!("{why}."));
        for (status, code, want) in [
            (200, None, Outcome::Taken),
            (409, Some("answered_first"), Outcome::Late),
            (409, Some("moved_on"), Outcome::Gone),
            (409, Some("no_hook"), Outcome::NoHook),
            (409, Some("moving"), Outcome::Moving),
            (409, Some("unsupported"), Outcome::Unsupported),
            (409, Some("not_whole"), Outcome::NotWhole),
            (409, Some("offline"), Outcome::Offline),
            (404, Some("offline"), Outcome::Offline),
            (504, Some("unsure"), Outcome::Unsure),
            (404, None, not("why")),
            (403, None, not("why")),
            (409, Some("a new one"), Outcome::Unsure),
            (500, None, Outcome::Unsure),
            (502, None, Outcome::Unsure),
        ] {
            let heard = Arc::new(std::sync::Mutex::new(Value::Null));
            let at = heard.clone();
            let app = axum::Router::new().fallback(move |body: axum::Json<Value>| {
                *at.lock().unwrap() = body.0;
                let mut said = json!({"ok": status == 200, "error": "why"});
                if let Some(c) = code {
                    said["code"] = json!(c);
                }
                async move {
                    (
                        axum::http::StatusCode::from_u16(status).unwrap(),
                        axum::Json(said),
                    )
                }
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move { axum::serve(listener, app).await });
            let c = at_port(port);
            assert_eq!(c.answer_prompt(&answer).await, want, "{status} {code:?}");
            let sent = json!({"id": "p1", "digest": "d1", "decision": "deny", "words": "no"});
            assert_eq!(*heard.lock().unwrap(), sent);
        }
        // It hangs up without a word: the session may have it.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hangs_up = tokio::spawn(async move {
            let (mut c, _) = listener.accept().await.unwrap();
            let _ = tokio::io::AsyncReadExt::read(&mut c, &mut [0; 64]).await;
        });
        let c = at_port(port);
        assert_eq!(c.answer_prompt(&answer).await, Outcome::Unsure);
        hangs_up.await.unwrap();
        // Nobody is there.
        let none = matches!(c.answer_prompt(&answer).await, Outcome::NotSent(_));
        assert!(none, "nothing left this machine");
    }

    fn at_port(port: u16) -> Client {
        at(format!("http://127.0.0.1:{port}"), "t".into())
    }

    #[tokio::test(start_paused = true)]
    async fn a_429_without_retry_after_waits_a_second() {
        let start = tokio::time::Instant::now();
        let tries = std::sync::Mutex::new(Vec::new());
        let r: anyhow::Result<()> = retry_rate_limited(|| {
            tries.lock().unwrap().push(start.elapsed());
            async { Err(crate::fleet::retry::refusal(429, None)) }
        })
        .await;
        assert!(r.is_err());
        let secs = |s| Duration::from_secs(s);
        assert_eq!(*tries.lock().unwrap(), [secs(0), secs(1), secs(2)]);
        // Other refusals are final at once.
        tries.lock().unwrap().clear();
        let _ = retry_rate_limited(|| {
            tries.lock().unwrap().push(start.elapsed());
            async { Err::<(), _>(crate::fleet::retry::refusal(504, None)) }
        })
        .await;
        assert_eq!(tries.lock().unwrap().len(), 1);
    }

    /// A client of the server at `server` (`http://host:port`) with `token`, as the view has one.
    pub(crate) fn at(server: String, token: String) -> Client {
        Client {
            // Loopback: never through a proxy the environment names.
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            server,
            token,
            unreadable: Default::default(),
        }
    }

    /// A server on loopback answering every request with `status` and `body`, remembering the
    /// last request's method, path and body.
    pub(crate) async fn echo(
        status: u16,
        body: Value,
    ) -> (Client, Arc<std::sync::Mutex<Vec<(String, String, String)>>>) {
        use axum::body::Bytes;
        use axum::http::{Method, StatusCode, Uri};
        use axum::response::IntoResponse;
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        let app = axum::Router::new().fallback(move |m: Method, u: Uri, b: Bytes| {
            let (log, body) = (log.clone(), body.clone());
            async move {
                log.lock().unwrap().push((
                    m.to_string(),
                    u.to_string(),
                    String::from_utf8_lossy(&b).into_owned(),
                ));
                (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let client = Client {
            http: reqwest::Client::new(),
            server: format!("http://127.0.0.1:{port}"),
            token: "t".into(),
            unreadable: Default::default(),
        };
        (client, seen)
    }

    #[tokio::test]
    async fn the_assistant_methods_call_the_routes_with_their_shapes() {
        use crate::config::{Care, Level};
        use crate::fleet::view::assistant::Scope;
        let (c, seen) = echo(200, json!({"ok": true})).await;
        c.assistant_overview(Some(5), Some("claude work"))
            .await
            .unwrap();
        c.assistant_projects(None).await.unwrap();
        c.assistant_answer(3, "use B", &[], true).await.unwrap();
        let image = PastedImage {
            id: 1,
            ext: "png".into(),
            data: "AA==".into(),
        };
        let answers = [Default::default()];
        c.assistant_answers(4, &answers, &[image], false)
            .await
            .unwrap();
        let body: Value = serde_json::from_str(&seen.lock().unwrap().pop().unwrap().2).unwrap();
        assert_eq!(
            body["images"],
            json!([{"id": 1, "ext": "png", "data": "AA=="}])
        );
        c.assistant_set(
            &Scope::Project {
                profile: "default".into(),
                project: "me/app".into(),
            },
            Field::Clear,
            Field::Set(Care::Strict),
        )
        .await
        .unwrap();
        c.assistant_set(
            &Scope::Session("s1".into()),
            Field::Set(Level::Safe),
            Field::Keep,
        )
        .await
        .unwrap();
        c.assistant_pause(true).await.unwrap();
        c.assistant_driving("s 1", false).await.unwrap();
        c.assistant_wrong(3, None).await.unwrap();
        let got = seen.lock().unwrap().clone();
        let body = |i: usize| serde_json::from_str::<Value>(&got[i].2).unwrap();
        assert_eq!(got[0].0, "GET");
        assert_eq!(
            got[0].1,
            "/fleet/v1/assistant?since=5&profile=claude%20work"
        );
        assert_eq!(got[1].1, "/fleet/v1/assistant/projects");
        assert_eq!(got[2].1, "/fleet/v1/assistant/items/3/answer");
        assert_eq!(body(2), json!({"text": "use B", "force": true}));
        assert_eq!(
            (got[3].0.as_str(), got[3].1.as_str()),
            ("PUT", "/fleet/v1/assistant/settings")
        );
        // `default` is a null, an absent field is left out.
        assert_eq!(
            body(3),
            json!({"profile": "default", "project": "me/app", "level": null, "care": "strict"})
        );
        assert_eq!(body(4), json!({"session_id": "s1", "level": "safe"}));
        assert_eq!(body(5), json!({"paused": true}));
        assert_eq!(got[6].1, "/fleet/v1/assistant/sessions/s%201/driving");
        assert_eq!(body(6), json!({"driving": false}));
        assert_eq!(body(7), json!({"text": null}));
    }

    #[tokio::test]
    async fn a_conflict_carries_the_servers_words_and_status() {
        let msg = "the session has moved on: send with \"force\": true to answer anyway";
        let (c, _) = echo(409, json!({ "error": msg })).await;
        let e = c.assistant_answer(1, "x", &[], false).await.unwrap_err();
        let refused = e.downcast_ref::<crate::fleet::retry::Refused>().unwrap();
        assert_eq!(refused.status, reqwest::StatusCode::CONFLICT);
        assert_eq!(refused.message, msg);
        assert_eq!(
            crate::fleet::view::assistant::force_reason(&refused.message).as_deref(),
            Some("the session has moved on")
        );
    }
}
