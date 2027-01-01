# Plugins

Plugins extend pooltime with integrations: a chat bot that pings you when a Claude Code session
waits on you, a pager, a dashboard, a logger. A plugin is any executable. pooltime starts it,
restarts it when it exits, and talks to it over its stdin and stdout with a small JSON-RPC
protocol. Through that protocol a plugin sees every Claude Code session (on every machine of a
[fleet](fleet.md), or on this machine without one), reads what a session is asking, and, if you
allow it, answers, stops or starts sessions.

> **Preview.** The protocol is versioned (this is version 1) and changes within a version only by
> adding things, but the plugin system is new.

pooltime ships one plugin: [Claude Jobs](plugins-slack.md), which brings waiting sessions to
Slack. It uses the same protocol as any other plugin.

## Quick start

Try the example plugin in [`examples/plugins/session-log`](../examples/plugins/session-log)
(Python 3, about 60 lines). It writes a line for each session that waits on you or finishes.

```sh
pooltime plugin install examples/plugins/session-log --enable
pooltime plugin list
pooltime plugin logs session-log -f
```

`install` shows the capabilities the plugin asks for and records them as granted. The running
daemon (`pooltime serve` or the background service) starts the plugin within a few seconds; no
restart is needed. To try a plugin in the foreground instead:

```sh
pooltime plugin run session-log
```

## Where plugins run

Plugins run inside the pool's daemon (`pooltime serve`), which is already a background service on
most installs. Each enabled plugin runs once per machine: a lock file keeps a second copy (another
daemon generation during a restart, or `pooltime plugin run`) from starting.

Where the sessions come from is set by `[plugins] source` in `config.toml`:

| `source` | Sessions | When `auto` picks it |
|---|---|---|
| `fleet-server` | every machine of the fleet whose server runs in this daemon | `[fleet] enabled = true` here |
| `view` | every machine of the fleet this machine joined as a view (`pooltime view join`) | `fleet/view.toml` exists |
| `local` | this machine's Claude Code only | otherwise |
| `auto` (default) | the first that applies, in this order | |

With `fleet-server`, the daemon gives itself a view token named `plugins:daemon` while plugins run (listed by
`pooltime server tokens`). Peeking at a session (its open question, latest text and tool calls)
needs pooltime 1.5 or newer on the session's machine; older agents only give the `needs` line.

## Commands

| Command | Does |
|---|---|
| `pooltime plugin list` | built-in and installed plugins: enabled, state, restarts, granted capabilities |
| `pooltime plugin install DIR [--enable]` | check `DIR/plugin.toml`, show what it asks for, grant it, record it in `config.toml` |
| `pooltime plugin enable NAME` | enable it (for a built-in, grants what it asks for) |
| `pooltime plugin disable NAME` | stop it and keep its settings |
| `pooltime plugin logs NAME [-f] [-n N]` | its log: its stderr, its `log` calls and pooltime's notes about it |
| `pooltime plugin run NAME` | run it in the foreground (Ctrl-C stops it), log on the terminal too |

## Configuration

```toml
[plugins]
source = "auto"

[plugins.session-log]
enabled = true
path = "/Users/me/plugins/session-log"
grant = ["sessions:read", "sessions:peek"]
# Every other key is the plugin's own setting, passed to it at start:
verbose = true

[plugins.session-log.secrets]
api_key = { file = "~/.config/session-log/api-key" }
token = { keychain = { service = "session-log", account = "token" } }
```

- `enabled`, `path`, `grant`, `secrets` and `restart` belong to pooltime; everything else in the
  table is the plugin's.
- **Secrets are references, never values.** A secret is a file (mode 0600; pooltime refuses one
  others can read) or a macOS Keychain item. A secret written inline, or a setting that looks like
  a token, is an error. pooltime reads a secret only when the plugin asks for it, never logs it,
  and masks token-shaped text in plugin logs.
- The daemon re-reads `config.toml` every 5 seconds and starts, stops or restarts plugins whose
  table changed.

Files, under the pooltime home (`~/.pooltime`):

| Path | What |
|---|---|
| `plugins/NAME/data/` | the plugin's own directory (`data_dir` at start) |
| `plugins/NAME/kv.json` | its key-value store |
| `logs/plugin-NAME.log` | its log (rotated at 5 MiB, one old file kept) |
| `run/plugin-NAME.status.json` | state, pid, restarts, last error (what `plugin list` shows) |

When a plugin exits, pooltime starts it again after 1 s, then 2, 4, … up to 5 minutes; two
minutes of running resets the wait. A plugin that can't start because of its configuration (a
broken manifest, a capability it asks for but wasn't granted, a secret that can't be read, a
protocol version pooltime doesn't speak) is marked failed and waits until its table in
`config.toml` changes. Fixing `plugin.toml`, the secret's file or the code alone doesn't start it
again, and a running plugin keeps its old code: give `restart` in its table a new value
(`restart = 2`, say).

## Writing a plugin

### The manifest

`plugin.toml` sits next to the executable:

```toml
name = "session-log"                # lowercase letters, digits and -, up to 32
version = "0.1.0"
description = "Writes a line for each session that waits on you or finishes"
protocol = 1                        # the protocol version it was written for
command = ["python3", "plugin.py"]  # run in this directory
capabilities = ["sessions:read", "sessions:peek"]
```

The plugin runs in its directory with a clean environment: `PATH`, `HOME`, `USER`, `LANG`,
`LC_ALL`, `TMPDIR`, `TERM=dumb` and `POOLTIME_PLUGIN=<name>`. Nothing of the daemon's environment
(its keys, say) reaches it.

### Capabilities

A plugin asks for capabilities in its manifest; you grant them when you install or enable it.
pooltime checks every call against the grant. If an update asks for more, the plugin doesn't start
until you grant it again (`pooltime plugin install DIR` once more).

| Capability | Allows |
|---|---|
| `sessions:read` | `events.subscribe`, `sessions.list`, `sessions.get`, `machines.list`, `repos.list` |
| `sessions:peek` | `sessions.peek`: the open question, the session's latest text, its recent tool calls (summaries, never output) |
| `sessions:reply` | `sessions.reply`: send text to a session as your next message |
| `sessions:control` | `sessions.stop`, `sessions.remove` |
| `sessions:manage` | `sessions.pin`, `sessions.rename` |
| `sessions:start` | `sessions.start`: start a new session |
| `files:read` | `files.read`: a file from a machine (only from repos, temp folders, sessions' job folders and the work trees running sessions work in, as its agent allows) |
| `pool:read` | `pool.status`: accounts, usage, health |
| `presence:read` | `host.presence`: seconds since the last keyboard or mouse input on the daemon's machine; `host.push`: whether the owner's phone gets the fleet's push notifications |

Every plugin may log, use its key-value store and read the secrets configured for it.

### The protocol

Each message is one line of JSON on stdin (from pooltime) or stdout (to pooltime): JSON-RPC 2.0.
Write logs to stderr or send `log` notifications; never print anything else to stdout. Either side
can send requests, each numbering its own ids. Ignore fields and notifications you don't know;
answer unknown requests with error `-32601`.

1. pooltime sends `initialize`:

   ```json
   {"jsonrpc":"2.0","id":1,"method":"initialize","params":{
     "protocol_versions":[1], "host":{"name":"pooltime","version":"1.5.0"},
     "plugin":{"name":"session-log","data_dir":"/Users/me/.pooltime/plugins/session-log/data"},
     "config":{"verbose":true}, "granted":["sessions:read","sessions:peek"], "source":"fleet-server"}}
   ```

   Answer within 10 seconds with the version you speak:

   ```json
   {"jsonrpc":"2.0","id":1,"result":{"protocol":1,"name":"session-log","version":"0.1.0"}}
   ```

2. Call methods and subscribe to events.
3. At the end pooltime sends `shutdown`; answer it and exit. After 5 seconds pooltime closes
   stdin, then sends `SIGTERM`, then `SIGKILL`.

#### Methods

| Method | Params | Result |
|---|---|---|
| `host.info` | | `{host, version, protocol, source, machine}` |
| `log` (notification) | `{level, message}` | |
| `kv.get` | `{key}` | `{value}` (`null` when unset) |
| `kv.set` | `{key, value}` (any JSON; key ≤ 256 bytes, value ≤ 1 MiB, 16 MiB in all) | `null` |
| `kv.delete` | `{key}` | `{deleted}`: whether it was set |
| `kv.list` | `{prefix?}` | `{keys}` |
| `secrets.get` | `{name}` | `{value}` |
| `events.subscribe` | `{events: [type…]}` or `["*"]` | `{sessions, machines}` now; both empty until pooltime has first heard from its session source, whose sessions then come as events |
| `sessions.list` | | `{sessions}` |
| `sessions.get` | `{session_id}` | `{session}` |
| `machines.list` | | `{machines}` |
| `repos.list` | | `{repos: [{machine, name, path, project}]}` |
| `sessions.peek` | `{session_id, tools?}` | a peek (below) |
| `sessions.reply` | `{session_id, text}` | `{machine}` |
| `sessions.stop`, `sessions.remove` | `{session_id}` | `{machine}` |
| `sessions.pin` | `{session_id, pinned}` | `{machine}` |
| `sessions.rename` | `{session_id, name}` | `{machine}` |
| `sessions.start` | `{prompt, repo, machine?, name?, model?}` (`repo`: one from `repos.list`; without a fleet also a folder a session already runs in) | `{machine, session_id, job_id}` |
| `files.read` | `{machine, path}` | `{data (base64), bytes}` |
| `pool.status` | | the pool's status JSON (as `pooltime status --json`) |
| `host.presence` | | `{idle_secs}` (`null` when unknown) |
| `host.push` | | `{enabled, events, devices}`: the fleet pushes `events` (`needs_input`, `finished`) to `devices` devices of any of the owner's views; `enabled: false` without a fleet. A source error when the fleet can't be reached. Counts only, never tokens |

A **session** is the fleet's session: `session_id` (its identity), `machine`, `name`, `state`
(`working`, `blocked` = waiting on you, `done`, `failed`, `stopped`, `unknown`), `status`, `needs` (what a
waiting session asks, one line), `detail`, `cwd`, `project` (`owner/repo` for a GitHub checkout),
`prs`, `created_at`, … New fields may appear.

A **peek** is `{session_id, machine, question, belongs, said, said_at, said_ats, asks, last_text, last, tools, images, last_user_at,
answered_at, asked_in_dialog, folder, owner_said,
asked_at, attached, suggested_reply, transcript, shown}`: `question` is the open question prompt (`questions`, each
with `question`, `header`, `multi_select` and `options` of `{label, description, preview}`, and `at`, when it was opened; Claude Code marks
its recommendation with "(Recommended)" in the label), `belongs` what belongs to each of its questions, in their order
(`{said, at, shown}`: the one message the session wrote for it, whole up to 20,000 characters, and the pictures and files that it or the question names, as in `shown`;
where Claude Code kept only a summary of that message, `said` is the summary, with a first line that says so;
absent when nothing does), `said` what the session wrote since your
last message, `said_at` when it wrote the last of that and `said_ats` when each (Unix ms), `asks` its newest message since then
that asks you something (`{text, at}`; absent when none does), `last` its last message whole (`{id, text}`; absent when it isn't known), `tools` its last tool calls (`{name, summary, status: running|ok|error}`), `images`
local image files it mentioned, `last_user_at` when you last typed into it (Unix ms), `answered_at` when you last answered a dialog there
that asked all its text did by then (Unix ms; absent when you did not), `asked_in_dialog` the times
(Unix ms) of its messages that led straight into a dialog that is open or was answered in full, and read as its question, `folder` the folder it was in when it asked (paths in its question are from there; absent from an older agent), `attached`
whether a terminal or view has it open, `owner_said` what you last said to it, typed or in a dialog
(`{text, at}`, the start of it), `asked_at` when the removed Assistant last asked the session for something, and
`shown` what it linked to or made that you could open (empty unless asked for). `transcript: false` means only the session's `needs` is
known. Text is redacted (token-shaped strings are masked).

#### Events

pooltime sends `{"method":"event","params":{"type":…, "at":…, …}}` for the types you subscribed to:

| `type` | When | Carries |
|---|---|---|
| `session.added`, `session.removed` | a session appears or goes (a machine going offline takes its sessions) | `session` |
| `session.changed` | anything about it changed | `session`, `previous` (`state`, `status`, `needs`) |
| `session.waiting` | it started waiting on you, or asks something new | `session`, `previous`, and `peek` with `sessions:peek` |
| `session.finished` | it became `done`, `failed` or `stopped` | `session`, `previous` |
| `machine.online`, `machine.offline` | a machine came or went | `machine` |
| `source.status` | pooltime lost or regained its session source | `ok`, `error` |

#### Errors

| Code | Meaning |
|---|---|
| `-32700`, `-32600` | not JSON-RPC |
| `-32601` | unknown method |
| `-32602` | bad params |
| `-32001` | capability not granted (the message names it) |
| `-32002` | not found (session, secret, machine); with a fleet, acting on an unknown session gives `-32003` |
| `-32003` | the fleet or Claude Code failed (the message says why) |
| `-32004` | a limit: the key-value store's, more than 64 requests at once, or an answer too long for one line (8 MiB, so `files.read` gives files up to about 6 MB) |
| `-32005` | protocol version not supported |
| `-32603` | pooltime itself failed, e.g. on a secret or key-value file it can't read |

### In Python

[`examples/plugins/session-log/plugin.py`](../examples/plugins/session-log/plugin.py) is a complete
plugin without dependencies: a `call()` that sends a request and waits for its answer (keeping
messages that arrive meanwhile), a loop over messages, and handlers for `initialize`, `event` and
`shutdown`.

### In Rust

The [`pooltime-plugin`](../crates/pooltime-plugin) crate has the protocol types and a client:

```rust
#[tokio::main]
async fn main() -> Result<(), pooltime_plugin::Error> {
    let mut plugin = pooltime_plugin::Plugin::start("my-plugin", "0.1.0").await?;
    plugin.subscribe(&["session.waiting"]).await?;
    while let Some(event) = plugin.next_event().await {
        if let Some(s) = event.session {
            let peek = plugin.host.peek(&s.session_id, None).await?;
            plugin.log("info", &format!("{} on {} asks {:?}", s.name, s.machine, peek.question));
        }
    }
    Ok(())
}
```

## Security

- A plugin runs as you, so install only plugins you trust. Capabilities limit what it can do
  *through pooltime*, which is what reaches every machine: answering, stopping or starting
  sessions, reading files.
- Secrets live in files or the Keychain, are handed only to the plugin they're configured for and
  are never logged.
- pooltime's own keys stay out of the plugin's environment.
