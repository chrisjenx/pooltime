//! Wire types of plugin protocol version 1 (JSON, snake_case). Every struct tolerates unknown
//! fields, and the ones that mirror fleet data keep them (`extra`) so nothing is lost when a newer
//! pooltime adds a field.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The protocol version this crate speaks.
pub const PROTOCOL_VERSION: u32 = 1;

/// Longest line either side accepts (one JSON-RPC message).
pub const MAX_LINE: usize = 8 << 20;

/// Capabilities a plugin asks for in its manifest and the owner grants.
pub mod caps {
    /// `events.subscribe`, `sessions.list`, `sessions.get`, `machines.list`, `repos.list`.
    pub const SESSIONS_READ: &str = "sessions:read";
    /// `sessions.peek`: the open question, the session's latest text and tool activity.
    pub const SESSIONS_PEEK: &str = "sessions:peek";
    /// `sessions.reply`: send text to a session as the owner's next message.
    pub const SESSIONS_REPLY: &str = "sessions:reply";
    /// `sessions.stop`, `sessions.remove`.
    pub const SESSIONS_CONTROL: &str = "sessions:control";
    /// `sessions.pin`, `sessions.rename`.
    pub const SESSIONS_MANAGE: &str = "sessions:manage";
    /// `sessions.start`: start a new session on some machine.
    pub const SESSIONS_START: &str = "sessions:start";
    /// `files.read`: a file from a machine (only what its agent shares).
    pub const FILES_READ: &str = "files:read";
    /// `pool.status`: the pool's accounts, usage and health.
    pub const POOL_READ: &str = "pool:read";
    /// `host.presence`: keyboard/mouse idle time of the machine the host runs on.
    pub const PRESENCE_READ: &str = "presence:read";

    pub const ALL: &[&str] = &[
        SESSIONS_READ,
        SESSIONS_PEEK,
        SESSIONS_REPLY,
        SESSIONS_CONTROL,
        SESSIONS_MANAGE,
        SESSIONS_START,
        FILES_READ,
        POOL_READ,
        PRESENCE_READ,
    ];
}

/// Method names.
pub mod methods {
    // host -> plugin
    pub const INITIALIZE: &str = "initialize";
    pub const SHUTDOWN: &str = "shutdown";
    pub const EVENT: &str = "event";
    // plugin -> host
    pub const LOG: &str = "log";
    pub const HOST_INFO: &str = "host.info";
    pub const HOST_PRESENCE: &str = "host.presence";
    pub const HOST_PUSH: &str = "host.push";
    pub const KV_GET: &str = "kv.get";
    pub const KV_SET: &str = "kv.set";
    pub const KV_DELETE: &str = "kv.delete";
    pub const KV_LIST: &str = "kv.list";
    pub const SECRETS_GET: &str = "secrets.get";
    pub const EVENTS_SUBSCRIBE: &str = "events.subscribe";
    pub const SESSIONS_LIST: &str = "sessions.list";
    pub const SESSIONS_GET: &str = "sessions.get";
    pub const SESSIONS_PEEK: &str = "sessions.peek";
    pub const SESSIONS_REPLY: &str = "sessions.reply";
    pub const SESSIONS_STOP: &str = "sessions.stop";
    pub const SESSIONS_REMOVE: &str = "sessions.remove";
    pub const SESSIONS_PIN: &str = "sessions.pin";
    pub const SESSIONS_RENAME: &str = "sessions.rename";
    pub const SESSIONS_START: &str = "sessions.start";
    pub const MACHINES_LIST: &str = "machines.list";
    pub const REPOS_LIST: &str = "repos.list";
    pub const FILES_READ: &str = "files.read";
    pub const POOL_STATUS: &str = "pool.status";

    /// The capability a plugin needs for `method`; `None` when every plugin may call it (or it
    /// is not a plugin -> host method).
    pub fn capability(method: &str) -> Option<&'static str> {
        use super::caps;
        Some(match method {
            EVENTS_SUBSCRIBE | SESSIONS_LIST | SESSIONS_GET | MACHINES_LIST | REPOS_LIST => {
                caps::SESSIONS_READ
            }
            SESSIONS_PEEK => caps::SESSIONS_PEEK,
            SESSIONS_REPLY => caps::SESSIONS_REPLY,
            SESSIONS_STOP | SESSIONS_REMOVE => caps::SESSIONS_CONTROL,
            SESSIONS_PIN | SESSIONS_RENAME => caps::SESSIONS_MANAGE,
            SESSIONS_START => caps::SESSIONS_START,
            FILES_READ => caps::FILES_READ,
            POOL_STATUS => caps::POOL_READ,
            HOST_PRESENCE | HOST_PUSH => caps::PRESENCE_READ,
            _ => return None,
        })
    }
}

/// Event `type`s.
pub mod events {
    pub const SESSION_ADDED: &str = "session.added";
    pub const SESSION_CHANGED: &str = "session.changed";
    pub const SESSION_REMOVED: &str = "session.removed";
    pub const SESSION_WAITING: &str = "session.waiting";
    pub const SESSION_FINISHED: &str = "session.finished";
    pub const MACHINE_ONLINE: &str = "machine.online";
    pub const MACHINE_OFFLINE: &str = "machine.offline";
    pub const SOURCE_STATUS: &str = "source.status";

    pub const ALL: &[&str] = &[
        SESSION_ADDED,
        SESSION_CHANGED,
        SESSION_REMOVED,
        SESSION_WAITING,
        SESSION_FINISHED,
        MACHINE_ONLINE,
        MACHINE_OFFLINE,
        SOURCE_STATUS,
    ];
}

/// JSON-RPC error codes.
pub mod codes {
    pub const PARSE: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL: i64 = -32603;
    pub const CAPABILITY: i64 = -32001;
    pub const NOT_FOUND: i64 = -32002;
    pub const SOURCE: i64 = -32003;
    pub const LIMIT: i64 = -32004;
    pub const UNSUPPORTED_PROTOCOL: i64 = -32005;
}

/// A pull request a session linked.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pr {
    pub number: u64,
    pub url: String,
    pub title: String,
    /// `open`, `merged`, `closed`, `draft`, or empty when unknown.
    pub state: String,
}

/// One Claude Code session on one machine. `session_id` is the identity.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub session_id: String,
    /// Claude Code's job id: only meaningful on `machine`.
    pub job_id: String,
    /// The machine running it (`local` in a single-machine setup).
    pub machine: String,
    pub name: String,
    pub cwd: String,
    pub project_dir: String,
    /// `owner/repo[/subfolder]` of a GitHub checkout, else `~/…`.
    pub project: String,
    /// `background`, `interactive`, …
    pub kind: String,
    /// `working`, `blocked` (waiting on the owner), `done`, `failed`, `stopped`, `unknown`.
    pub state: String,
    /// `busy`, `waiting`, `idle`.
    pub status: Option<String>,
    pub waiting_for: Option<String>,
    /// What a blocked session needs from the owner (one line).
    pub needs: Option<String>,
    /// The row summary (what it is doing).
    pub detail: Option<String>,
    /// Unix milliseconds.
    pub started_at: Option<u64>,
    pub created_at: Option<u64>,
    pub finished_at: Option<u64>,
    pub pinned: bool,
    /// Newest first.
    pub prs: Vec<Pr>,
    pub worktree_branch: Option<String>,
    /// The Claude Code profile it runs in (its settings dir's id, `claude-work`); `None` from
    /// agents that don't report profiles.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The profile's display name ("Work").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_label: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Session {
    /// Waiting on the owner.
    pub fn waiting(&self) -> bool {
        self.state == "blocked"
    }

    /// Done, failed or stopped.
    pub fn finished(&self) -> bool {
        matches!(self.state.as_str(), "done" | "failed" | "stopped")
    }

    /// `owner/repo` of its GitHub project, when it has one.
    pub fn github_repo(&self) -> Option<String> {
        let mut parts = self.project.split('/');
        let (owner, repo) = (parts.next()?, parts.next()?);
        (!owner.is_empty() && !owner.starts_with('~') && !repo.is_empty())
            .then(|| format!("{owner}/{repo}"))
    }
}

/// A repo a machine can start sessions in.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Repo {
    /// Set in `repos.list`; omitted inside [`Machine::repos`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    pub name: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

/// One machine of the fleet (`local` alone without one).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Machine {
    pub name: String,
    pub host: String,
    pub online: bool,
    pub repos: Vec<Repo>,
    /// Fleet commands its agent runs (`reply`, `stop`, `peek`, …).
    pub capabilities: Vec<String>,
    pub cc_version: Option<String>,
    pub pooltime_version: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One option of an open question.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuestionOption {
    pub label: String,
    pub description: Option<String>,
    /// What the option would look like, where Claude Code shows that beside it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

impl QuestionOption {
    /// Claude Code marks its recommendation in the label.
    pub fn recommended(&self) -> bool {
        self.label.contains("(Recommended)")
    }
}

/// One question of an open `AskUserQuestion` prompt.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Question {
    pub question: String,
    pub header: Option<String>,
    pub multi_select: bool,
    pub options: Vec<QuestionOption>,
}

/// The question prompt a session has open (no answer in the transcript yet).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenQuestion {
    pub tool_use_id: String,
    pub questions: Vec<Question>,
    /// When it was opened (Unix milliseconds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    #[default]
    Running,
    Ok,
    Error,
}

/// One tool call, summarised and redacted (never its output).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolCall {
    pub name: String,
    pub summary: String,
    pub status: ToolStatus,
}

/// What a session shows right now, read from its transcript on its machine.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Peek {
    pub session_id: String,
    pub machine: String,
    pub question: Option<OpenQuestion>,
    /// What belongs to each question of `question`, in their order. Empty: nothing does, or an older
    /// agent.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub belongs: Vec<Belongs>,
    /// The session's text since the owner's last message, oldest first (redacted).
    pub said: Vec<String>,
    /// When the last of `said` was written (Unix milliseconds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub said_at: Option<u64>,
    /// When each of `said` was written, in the same order (none from an older agent).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub said_ats: Vec<Option<u64>>,
    /// The newest message since the owner's last one that asks them something, also when so much
    /// was said since that `said` no longer has it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asks: Option<AskingMessage>,
    /// Its latest text (the last of `said`, or before the last message when `said` is empty).
    pub last_text: Option<String>,
    /// Its last message whole; `None` when it isn't known, or too long to be shown whole.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last: Option<LastMessage>,
    /// The most recent tool calls, oldest first.
    pub tools: Vec<ToolCall>,
    /// Local image files the session mentioned since the owner's last message.
    pub images: Vec<String>,
    /// Unix milliseconds of the owner's last typed message.
    pub last_user_at: Option<u64>,
    /// Unix milliseconds of the owner's last answer in a dialog that asked all its text did by
    /// then: a question from before that is answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answered_at: Option<u64>,
    /// What the owner last said to it there: typed, or as the answer to a dialog. Never a message
    /// pooltime wrote.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_said: Option<OwnerWords>,
    /// When its messages were written that went straight into a dialog, with nothing between, which
    /// is open or had every question answered, and whose question reads as that dialog's own; and of
    /// those whose question a later dialog had answered while an older one waits on (Unix
    /// milliseconds).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub asked_in_dialog: Vec<u64>,
    /// The folder the session was in when it asked what it asks (else for its last text): paths in
    /// that are from there. It may be a worktree of the session's own folder, or a folder in that. From
    /// `~/` in its own home. None from an older agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Unix milliseconds of the assistant's last message asking the session for something.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asked_at: Option<u64>,
    /// A `claude attach` for this session runs on its machine (a terminal or view has it open).
    pub attached: bool,
    /// The reply Claude Code suggests, when it offers one.
    pub suggested_reply: Option<String>,
    /// The transcript was read; `false` = older agent or no transcript, only `needs` is known.
    pub transcript: bool,
    /// What it showed or made lately that its owner could open, oldest first, also from before
    /// the owner's last message; only where that was asked for.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shown: Vec<Shown>,
    /// The plan that waits to be approved there, whole where a list of sessions has only its start. Only
    /// where `shown` was asked for; none from an older agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<WholePlan>,
    /// What its last message asks, as its machine reads it, for a view that has no reader of its own. Only
    /// where `shown` was asked for and no dialog is open; none from an older agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wrote: Option<PeekWrote>,
}

/// A message, read for what it asks (redacted, as all of a peek).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PeekWrote {
    /// What it asks last, in its own words. `None`: nothing in it asks.
    pub asks: Option<String>,
    /// The whole line that asks, where just one does and an answer can quote it.
    pub line: Option<String>,
    /// The choices it lists for that, each as it stands there, without its mark.
    pub choices: Vec<String>,
    /// All the rest of it.
    pub rest: String,
}

/// A plan as its session proposed it (redacted).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WholePlan {
    /// The id of its call.
    pub id: String,
    pub text: String,
    /// Even so it is only the start.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
}

/// What a session said and showed before it asked a question that belongs to the question. Never its
/// notes on its work.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Belongs {
    /// The one message, whole up to 20,000 characters (redacted). Empty: none belongs to it. Where Claude
    /// Code kept only a summary of it, that, with a first line that says so.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub said: String,
    /// When that was written (Unix milliseconds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// The pictures and files that the question or the message names, or that the session showed where
    /// the question is about a look; where none is linked, those it drew or looked at (`said` tells). Only
    /// what opens, and a picture that is named and doesn't ([`Shown::wont`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shown: Vec<Shown>,
}

/// A session's last message: all the texts of it (Claude Code writes each on a row of its own) with a
/// blank line between two.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LastMessage {
    /// The `uuid` of the transcript's row with the last of its texts.
    pub id: String,
    /// Redacted, as all of a peek.
    pub text: String,
    /// The pictures and files that it names, or that the session showed where it is about a look: those that
    /// open. Only with [`Peek::shown`], where no dialog is open; an older agent says none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shown: Vec<Shown>,
}

/// Something a session linked to, named or made.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Shown {
    /// What it was called.
    pub label: String,
    /// An `https://` address, or a path on the session's machine (from `/` or `~/`).
    pub target: String,
    /// When it was written or made (Unix milliseconds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// `message` (in the session's text), `dialog` (in a question), `made` (written by a tool),
    /// `sent` (to the owner), `seen` (looked at by the session itself), `used` (an issue or pull request of the session's own repository
    /// that it worked with, `#12`) or `typed` (an issue's address, by the owner).
    pub from: String,
    /// Why it does not open: `gone`, `folder`, `big` or `refused`. None where it does, or where
    /// nobody looked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wont: Option<String>,
    /// Nobody looked, as its machine may ask someone there before it opens that folder.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unchecked: bool,
    /// The line it stood in, without its links' addresses (cut).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub said: String,
    /// A link or the session's own calls show that there was such a file: a name alone may be of one that is
    /// still to be made. Never sent.
    #[serde(skip)]
    pub had: bool,
}

/// Something the owner said to a session.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OwnerWords {
    /// The start of it (redacted).
    pub text: String,
    /// When (Unix milliseconds).
    pub at: u64,
}

/// A message in which a session asks its owner something.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AskingMessage {
    /// All of it (redacted).
    pub text: String,
    /// When it was written (Unix milliseconds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
}

/// Previous values in a `session.changed` / `session.waiting` / `session.finished` event.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Previous {
    pub state: String,
    pub status: Option<String>,
    pub needs: Option<String>,
}

/// An `event` notification.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Event {
    #[serde(rename = "type")]
    pub kind: String,
    /// Unix milliseconds.
    pub at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<Session>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<Previous>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<Machine>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peek: Option<Peek>,
    /// `source.status`: whether the session source works.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ok: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostInfo {
    pub name: String,
    pub version: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginInfo {
    pub name: String,
    /// A private directory the plugin may write to.
    pub data_dir: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InitializeParams {
    pub protocol_versions: Vec<u32>,
    pub host: HostInfo,
    pub plugin: PluginInfo,
    /// The plugin's settings from `config.toml` (`[plugins.<name>]` minus the host's keys).
    pub config: Map<String, Value>,
    pub granted: Vec<String>,
    /// `fleet-server`, `view` or `local`.
    pub source: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InitializeResult {
    pub protocol: u32,
    pub name: String,
    pub version: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostInfoResult {
    pub host: String,
    pub version: String,
    pub protocol: u32,
    pub source: String,
    /// The machine the host runs on, as the fleet names it when known.
    pub machine: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogParams {
    /// `error`, `warn`, `info`, `debug`.
    pub level: String,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubscribeParams {
    /// Event types, or `["*"]`.
    pub events: Vec<String>,
}

/// `events.subscribe`'s answer: the state the events that follow change.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubscribeResult {
    pub sessions: Vec<Session>,
    pub machines: Vec<Machine>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionsResult {
    pub sessions: Vec<Session>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionResult {
    pub session: Session,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MachinesResult {
    pub machines: Vec<Machine>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReposResult {
    pub repos: Vec<Repo>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionRef {
    pub session_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PeekParams {
    pub session_id: String,
    /// How many recent tool calls (default 12, at most 50).
    pub tools: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplyParams {
    pub session_id: String,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PinParams {
    pub session_id: String,
    pub pinned: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RenameParams {
    pub session_id: String,
    pub name: String,
}

/// The machine that ran an action.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActionResult {
    pub machine: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StartParams {
    pub prompt: String,
    /// A repo name (or path) from `repos.list`.
    pub repo: String,
    /// Where to start it; the fleet places it when absent.
    pub machine: Option<String>,
    pub name: Option<String>,
    /// `opus`, `sonnet`, `haiku` or a model id.
    pub model: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StartResult {
    pub machine: String,
    pub session_id: Option<String>,
    pub job_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileReadParams {
    pub machine: String,
    pub path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileReadResult {
    /// Base64.
    pub data: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyParams {
    pub key: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KvSetParams {
    pub key: String,
    pub value: Value,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KvValue {
    /// `None` when the key is not set.
    pub value: Option<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KvListParams {
    pub prefix: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KvKeys {
    pub keys: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretParams {
    pub name: String,
}

#[derive(Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretValue {
    pub value: String,
}

/// Never prints the value.
impl std::fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretValue(<redacted>)")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PresenceResult {
    /// Seconds since the last keyboard/mouse input on the host's machine; `None` when unknown.
    pub idle_secs: Option<u64>,
}

/// `host.push`: whether the fleet sends the owner's phone push notifications, so a notifier can
/// leave those events to the app. Counts only, never device tokens.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PushResult {
    /// The fleet server sends pushes (on, and its service account loaded). `false` without a
    /// fleet.
    pub enabled: bool,
    /// What a push announces: `needs_input`, `finished`.
    pub events: Vec<String>,
    /// Devices registered by any of the owner's views: how many a push reaches.
    pub devices: u64,
}

impl PushResult {
    /// A push for `event` reaches at least one device.
    pub fn reaches(&self, event: &str) -> bool {
        self.enabled && self.devices > 0 && self.events.iter().any(|e| e == event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_push_reaches_a_device_only_when_on_for_the_event_with_one_registered() {
        let on = PushResult {
            enabled: true,
            events: vec!["needs_input".into(), "finished".into()],
            devices: 1,
        };
        assert!(on.reaches("needs_input") && on.reaches("finished"));
        assert!(!on.reaches("test"));
        assert!(!PushResult {
            enabled: false,
            ..on.clone()
        }
        .reaches("needs_input"));
        assert!(!PushResult {
            devices: 0,
            ..on.clone()
        }
        .reaches("needs_input"));
        assert!(!PushResult {
            events: vec!["finished".into()],
            ..on
        }
        .reaches("needs_input"));
        let old: PushResult = serde_json::from_value(json!({})).unwrap();
        assert!(!old.reaches("needs_input"), "an older host answers nothing");
    }

    #[test]
    fn session_keeps_unknown_fields_and_derives_waiting() {
        let v = json!({"session_id": "s1", "machine": "mini-1", "state": "blocked",
                       "needs": "pick one", "future": {"x": 1}});
        let s: Session = serde_json::from_value(v).unwrap();
        assert!(s.waiting() && !s.finished());
        assert_eq!(serde_json::to_value(&s).unwrap()["future"], json!({"x": 1}));
    }

    #[test]
    fn github_repo_only_for_github_projects() {
        let mut s = Session {
            project: "acme/app/backend".into(),
            ..Session::default()
        };
        assert_eq!(s.github_repo().as_deref(), Some("acme/app"));
        s.project = "~/scratch".into();
        assert_eq!(s.github_repo(), None);
        s.project = String::new();
        assert_eq!(s.github_repo(), None);
    }

    #[test]
    fn event_type_is_renamed_and_empty_parts_are_omitted() {
        let e = Event {
            kind: events::SESSION_WAITING.into(),
            at: 5,
            ..Event::default()
        };
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v, json!({"type": "session.waiting", "at": 5}));
        assert_eq!(serde_json::from_value::<Event>(v).unwrap(), e);
    }

    #[test]
    fn every_plugin_method_maps_to_a_known_capability_or_none() {
        use methods::*;
        for m in [
            KV_GET,
            KV_SET,
            KV_DELETE,
            KV_LIST,
            SECRETS_GET,
            LOG,
            HOST_INFO,
        ] {
            assert_eq!(capability(m), None, "{m}");
        }
        for m in [
            EVENTS_SUBSCRIBE,
            SESSIONS_LIST,
            SESSIONS_GET,
            SESSIONS_PEEK,
            SESSIONS_REPLY,
            SESSIONS_STOP,
            SESSIONS_REMOVE,
            SESSIONS_PIN,
            SESSIONS_RENAME,
            SESSIONS_START,
            MACHINES_LIST,
            REPOS_LIST,
            FILES_READ,
            POOL_STATUS,
            HOST_PRESENCE,
        ] {
            let c = capability(m).unwrap_or_else(|| panic!("{m} needs a capability"));
            assert!(caps::ALL.contains(&c));
        }
        assert_eq!(capability(SESSIONS_STOP), Some(caps::SESSIONS_CONTROL));
    }

    #[test]
    fn recommended_option_is_found_in_the_label() {
        let o = QuestionOption {
            label: "Yes (Recommended)".into(),
            description: None,
            preview: None,
        };
        assert!(o.recommended());
    }

    #[test]
    fn secret_value_debug_is_redacted() {
        let s = SecretValue {
            value: "xoxb-FAKE".into(),
        };
        assert!(!format!("{s:?}").contains("FAKE"));
    }

    #[test]
    fn peek_round_trips() {
        let p = Peek {
            session_id: "s".into(),
            machine: "m".into(),
            question: Some(OpenQuestion {
                tool_use_id: "t".into(),
                at: None,
                questions: vec![Question {
                    question: "Which?".into(),
                    header: Some("Pick".into()),
                    multi_select: true,
                    options: vec![QuestionOption {
                        label: "A".into(),
                        description: Some("first".into()),
                        preview: None,
                    }],
                }],
            }),
            belongs: vec![Belongs {
                said: "The prices".into(),
                at: Some(1),
                shown: Vec::new(),
            }],
            said: vec!["hi".into()],
            said_at: Some(2),
            said_ats: vec![Some(2)],
            shown: vec![Shown {
                label: "the cart".into(),
                target: "~/cart.png".into(),
                at: Some(1),
                from: "message".into(),
                wont: Some("gone".into()),
                unchecked: true,
                said: "see the cart".into(),
                had: false,
            }],
            asks: Some(AskingMessage {
                text: "ok?".into(),
                at: Some(1),
            }),
            last_text: Some("hi".into()),
            last: Some(LastMessage {
                id: "u".into(),
                text: "hi".into(),
                shown: Vec::new(),
            }),
            tools: vec![ToolCall {
                name: "Bash".into(),
                summary: "run tests".into(),
                status: ToolStatus::Error,
            }],
            images: vec!["/tmp/a.png".into()],
            last_user_at: Some(1),
            answered_at: None,
            owner_said: Some(OwnerWords {
                text: "go on".into(),
                at: 1,
            }),
            asked_in_dialog: Vec::new(),
            folder: Some("~/shop".into()),
            asked_at: None,
            attached: true,
            suggested_reply: Some("yes".into()),
            transcript: true,
            plan: Some(WholePlan {
                id: "t2".into(),
                text: "1. Draw it".into(),
                cut: true,
            }),
            wrote: Some(PeekWrote {
                asks: Some("ok?".into()),
                line: Some("ok?".into()),
                choices: vec!["A".into()],
                rest: "hi".into(),
            }),
        };
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["tools"][0]["status"], "error");
        assert_eq!(serde_json::from_value::<Peek>(v).unwrap(), p);
    }
}
