# pooltime plugins, and Claude Jobs (Slack) as the first plugin

Status: built 2026-12-11 by the lead engineer without the owner in the loop; every decision below
records its reason so the owner can overturn it in review. Extends `2026-11-30-fleet.md`; nothing
here changes single mode or fleet mode unless a plugin is enabled.

## Goals

1. A **plugin system**: integrations (Slack, a pager, a dashboard, a bot) live outside pooltime's
   core, written in any language, and see every Claude Code session on every fleet machine through
   one small, versioned, documented protocol.
2. **Claude Jobs** (a standalone Slack notifier the owner used before: Slack DMs for Claude Code jobs that wait on
   you) rebuilt as the first plugin, using only that public protocol, and covering every machine
   and Claude config dir of a fleet instead of one.

**The plugin system belongs to pooltime, not to Slack.** It is a generic extension point: the host
API is fleet events, session queries and actions, pool data, per-plugin config, secrets and state.
Nothing in the host, the protocol or the SDK knows about Slack (no Slack types, methods, settings
or special cases); Claude Jobs is simply the first plugin and talks to pooltime only through the
public protocol, like any third-party plugin would. Every host feature is justified by being
useful to plugins in general (a pager, a dashboard, a chat bot for another service), and a test
for it never mentions Slack.

## Non-goals

- In-process plugins (dylibs, WASM). No stable Rust ABI, and a crashing plugin must not take the
  pool down.
- A plugin marketplace or remote install. `pooltime plugin install` takes a local directory.
- Plugins that change routing or inference. The protocol exposes sessions, a few pool read-outs
  and session actions only.
- Multi-user Slack apps. One Slack app per person stays the model (Socket Mode hands each event to
  one connection of an app, so a shared app would lose clicks; a lesson from the standalone notifier).
- Contacting real Slack in tests or during this build.

## Decisions

| # | Decision | Why |
|---|---|---|
| D1 | Plugins are **out-of-process executables** speaking **newline-delimited JSON-RPC 2.0 over stdio**. | Any language; a crash or leak stays in the child; stdio needs no ports, sockets or auth; JSON-RPC is familiar (LSP, MCP). |
| D2 | The **plugin host runs inside `pooltime serve`** (the daemon), started when at least one plugin is enabled; `pooltime plugin run NAME` runs one plugin in the foreground for development. | The daemon is already a supervised background service on every install (launchd/systemd), with logs and config; a second service would be one more thing to install and keep alive. |
| D3 | A **per-plugin lock file** (`run/plugin-<name>.lock`, `flock`) guarantees one instance per plugin on a machine. | The daemon hands over between worker generations (seamless restart): two generations overlap briefly, and two Slack plugins on one app would split Socket Mode events and double-post cards. The new generation waits for the lock. `plugin run` takes the same lock, so it can't race the daemon. |
| D4 | **Session source**, chosen by `[plugins] source = "auto"`: (a) the fleet server running in this daemon, reached over loopback HTTPS with a view token the daemon mints for itself (`plugins@<daemon>`); else (b) the fleet this machine joined as a view (`fleet/view.toml`); else (c) **local**: this machine's Claude Code directly, no fleet. Explicit `"fleet-server"`, `"view"`, `"local"` force one. | (a)/(b) use the fleet's public HTTP API, so the host is just another fleet client and needs no access to fleet internals (other teams are changing the registry and command delivery concurrently). (c) makes single-machine setups work with zero fleet setup, cheaply, by reusing the agent's Claude Code adapter. |
| D5 | The host **diffs snapshots into events** (added / changed / removed / waiting / finished, machine online/offline) once and fans them out per subscription. | The fleet's event stream sends whole snapshots; every plugin re-diffing would duplicate logic and bugs. |
| D6 | **Peek** (open question, latest assistant text, tool activity, presence hints) is a new fleet command `peek` (capability `peek`) answered by the agent from the transcript on its machine; route `POST /fleet/v1/sessions/{id}/peek` (body `{"tools": 12}`, optional) beside the other session actions. | Transcripts live on the session's machine. Additive: older agents don't list the capability, and the host then falls back to the `needs` line. |
| D7 | New sessions may name a **model**: optional `model` on the fleet `dispatch` command and route (`claude --bg --model`). | the standalone notifier's launch modal has a model picker; additive; a new `model` capability keeps it from agents that would ignore it (review fix: never start on the wrong model silently). |
| D8 | **Capabilities** are declared in the plugin manifest, **granted** by the owner at `install`/`enable` time (stored in `config.toml` as `grant = [...]`) and **enforced by the host** on every call. A manifest asking for more than its grant does not start until re-granted. | A read-only plugin can't reply or stop; an update can't silently escalate. |
| D9 | **Secrets by reference only**: `{ file = "…" }` or `{ keychain = { service, account } }` (macOS `security`). Inline values, and settings that look like tokens, are rejected at load. The plugin pulls them with `secrets.get`; the host never logs them and masks known token shapes in plugin logs. | Config files get pasted into issues; logs get shared. |
| D10 | A **plugin-scoped KV store**: one JSON file per plugin (`plugins/<name>/kv.json`, 0600), 1 MiB per value, 16 MiB per plugin. | Card ids, thread ts, reminders must survive restarts; a file is enough at this scale and easy to inspect. |
| D11 | **Claude Jobs is a separate workspace crate** (`crates/pooltime-plugin-slack`) that depends only on the SDK crate (`crates/pooltime-plugin`: protocol types + stdio client), **compiled into the pooltime binary** as the built-in plugin `slack`, run as `pooltime plugin exec slack` over stdio like any other plugin. | The compiler enforces that it uses only the public protocol (it cannot see pooltime internals), while users still get one binary and `pooltime plugin enable slack` with nothing else to install. The SDK crate is also the single source of truth for the protocol types the host uses. |
| D12 | Slack Web API through **reqwest** (already a dependency); Socket Mode through **tokio-tungstenite** (new, no TLS features) over **tokio-rustls** (existing) with the platform verifier. | No `curl` subprocesses (the standalone notifier passed the token on stdin to curl); one TLS stack (rustls/aws-lc) instead of pulling OpenSSL/native-tls. |
| D13 | Presence ("the owner is already in this session, don't ping") = the host machine had keyboard/mouse input in the last 3 min (`host.presence`, macOS HID idle) **and** either the session is attached somewhere (`claude attach` running on its machine, which is how fleet views open sessions over ssh) or the owner typed into it in the last 5 min. Off when HID idle is unknown (Linux, or a headless host) unless the session is attached *and* typed into. | the standalone notifier's heuristic, generalised: HID idle only means something on the machine the owner sits at (the host), attach and typing are per session and reported by the session's own machine. The fleet doesn't know which view has a session open beyond the attach process, so that is the "a view has it open" signal. |
| D14 | `expired_trigger_id` fix: every modal opens **immediately** with a "Loading…" view using the trigger id, then is filled with `views.update` once the peek arrives. | Slack trigger ids expire after 3 s; the standalone notifier read the transcript first. |

## Architecture

```
                    pooltime serve (daemon)
 ┌──────────────────────────────────────────────────────────────────┐
 │ plugin host                                                       │
 │   Source ── fleet server in-process (loopback HTTPS + view token)  │
 │          ├─ joined fleet (view.toml)                               │
 │          └─ local Claude Code (ClaudeCli, this machine only)       │
 │   Differ: snapshot → events                                        │
 │   Supervisor per plugin: lock, spawn, handshake, restart+backoff,  │
 │     stderr → logs/plugin-<name>.log, status file                   │
 │   Router: JSON-RPC calls → capability check → Source / KV / secrets│
 └──────────┬────────────────────────────────────────┬──────────────┘
      stdio │ NDJSON JSON-RPC                  stdio │
     ┌──────▼──────┐                           ┌──────▼──────────────┐
     │ example.py  │                           │ pooltime plugin exec │
     └─────────────┘                           │ slack (built-in)     │
                                               └──────────────────────┘
```

Code layout:

- `crates/pooltime-plugin/` — the SDK: protocol types (`Session`, `Machine`, `Peek`, events,
  method params/results, error codes, `PROTOCOL_VERSION`), a JSON-RPC line codec, and an async
  `Plugin` client (`connect_stdio()`, `call()`, event stream) for Rust plugins.
- `src/plugins/` — the host: `config.rs` (`[plugins]` in config.toml), `manifest.rs`, `secrets.rs`,
  `kv.rs`, `source/` (fleet client, local), `diff.rs`, `conn.rs` (one plugin connection, method
  router, capability checks), `supervisor.rs`, `presence.rs`, `builtin.rs`.
- `src/cli/plugin.rs` — `pooltime plugin list|install|enable|disable|logs|run|exec`.
- `crates/pooltime-plugin-slack/` — Claude Jobs.
- `examples/plugins/session-log/` — a ~50-line Python plugin.

## Protocol (version 1)

Transport: the host spawns the plugin's command with stdin/stdout piped. Each message is one line
of UTF-8 JSON (JSON-RPC 2.0, `"jsonrpc": "2.0"` optional on input, always sent), at most 8 MiB.
stderr is the plugin's log (one line = one entry). Either side may send requests; ids are
per-direction. Unknown fields are ignored; unknown notifications are ignored; unknown methods get
`-32601`.

### Lifecycle

1. Host → plugin `initialize` `{protocol_versions: [1], host: {name, version}, plugin: {name,
   data_dir}, config: {<settings table>}, granted: ["sessions:read", …], source: "fleet-server" |
   "view" | "local"}`.
2. Plugin → result `{protocol: 1, name, version}`. A `protocol` outside `protocol_versions`, or no
   answer in 10 s, fails the start (logged, retried with backoff).
3. The plugin calls methods and subscribes. The host sends `event` notifications.
4. Host → plugin `shutdown` (request, 5 s), then closes stdin, then `SIGTERM`, then `SIGKILL` after
   5 s more.

### Methods the host offers

| Method | Capability | Params → Result |
|---|---|---|
| `host.info` | — | → `{host, version, protocol, source, machine}` |
| `log` (notification) | — | `{level, message}` → written to the plugin log, masked |
| `kv.get` / `kv.set` / `kv.delete` / `kv.list` | — | `{key}` / `{key, value}` / `{key}` / `{prefix?}` |
| `secrets.get` | — (only secrets configured for this plugin) | `{name}` → `{value}` |
| `events.subscribe` | `sessions:read` | `{events: ["session.waiting", …] or ["*"]}` → `{sessions, machines}` (the baseline) |
| `sessions.list` | `sessions:read` | → `{sessions: [Session]}` |
| `sessions.get` | `sessions:read` | `{session_id}` → `{session}` |
| `machines.list` | `sessions:read` | → `{machines: [Machine]}` |
| `repos.list` | `sessions:read` | → `{repos: [{machine, name, path, project}]}` |
| `sessions.peek` | `sessions:peek` | `{session_id, tools?: 12}` → `Peek` |
| `sessions.reply` | `sessions:reply` | `{session_id, text}` → `{machine}` |
| `sessions.stop` / `sessions.remove` | `sessions:control` | `{session_id}` → `{machine}` |
| `sessions.pin` / `sessions.rename` | `sessions:manage` | `{session_id, pinned}` / `{session_id, name}` |
| `sessions.start` | `sessions:start` | `{prompt, repo, machine?, name?, model?}` → `{machine, session_id?, job_id?}` |
| `files.read` | `files:read` | `{machine, path}` → `{data (base64), bytes}` (the agent's file rules) |
| `pool.status` | `pool:read` | → the daemon's `/api/v1/status` JSON |
| `host.presence` | `presence:read` | → `{idle_secs?}` (host machine keyboard/mouse idle) |
| `host.push` | `presence:read` | → `{enabled, events, devices}` (whether the fleet's push notifications reach the owner's phone; added after v1.12) |

`Session` = the fleet session (`session_id`, `job_id`, `machine`, `name`, `cwd`, `project`,
`project_dir`, `kind`, `state`, `status`, `needs`, `detail`, `waiting_for`, `created_at`,
`finished_at`, `pinned`, `prs`, `worktree_branch`, …; unknown fields pass through). `waiting` is
derived: `state == "blocked"`.

`Peek` = `{session_id, machine, question?: {tool_use_id, questions: [{question, header?, multi_select, options: [{label,
description?}]}]}, said: [text…] (assistant text since the owner's last message, oldest first,
redacted), last_text?, tools: [{name, summary, status: running|ok|error}] (last N, redacted),
images: [path…] (local images mentioned since the owner's last message), last_user_at?,
attached: bool, suggested_reply?, transcript: bool}`. `transcript: false` means the agent could not read one (older
agent, missing file); the plugin falls back to `needs`.

### Events

`event` notification `{type, at, session?, previous?, machine?, peek?}`:

| type | When |
|---|---|
| `session.added` / `session.removed` | a session appears / disappears (machine going offline removes its sessions) |
| `session.changed` | any field changed (`previous` holds the old `state`/`status`/`needs`) |
| `session.waiting` | a session entered `blocked` (or its `needs` changed while blocked); carries `peek` when the plugin has `sessions:peek` |
| `session.finished` | a session entered `done`, `failed` or `stopped` |
| `machine.online` / `machine.offline` | a machine's `online` flipped |
| `source.status` | the host lost or regained the session source (`{ok, error?}`) |

### Errors

JSON-RPC codes: `-32700` parse, `-32600` invalid request, `-32601` unknown method, `-32602` bad
params, `-32001` capability not granted, `-32002` not found, `-32003` the fleet/source failed,
`-32004` limit exceeded (KV), `-32005` unsupported protocol.

### Versioning

`PROTOCOL_VERSION = 1`. Within a version, changes are additive only (new methods, events, optional
fields). A breaking change bumps the version; the host offers every version it still speaks in
`protocol_versions`, and the manifest's `protocol` says which one the plugin was built for.

## Manifest and configuration

`plugin.toml` next to the executable:

```toml
name = "session-log"            # [a-z0-9-], 1-32 chars
version = "0.1.0"
description = "Logs waiting sessions"
protocol = 1
command = ["python3", "plugin.py"]   # relative paths resolve against this directory
capabilities = ["sessions:read", "sessions:peek"]
```

`config.toml`:

```toml
[plugins]
source = "auto"                 # auto | fleet-server | view | local

[plugins.session-log]
enabled = true
path = "/Users/me/plugins/session-log"     # absent for built-ins
grant = ["sessions:read", "sessions:peek"]
some_setting = "passed to the plugin in initialize.config"

[plugins.session-log.secrets]
api_key = { file = "~/.config/session-log/key" }
other = { keychain = { service = "session-log", account = "api" } }
```

Host-reserved keys in a plugin table: `enabled`, `path`, `grant`, `secrets`, `restart`. Everything
else is the plugin's config. The daemon re-reads `config.toml` every 5 s and starts, stops or
restarts plugins whose entry changed, so `pooltime plugin enable` needs no daemon restart.

Files: `plugins/<name>/kv.json` (KV), `plugins/<name>/` (the plugin's `data_dir`),
`logs/plugin-<name>.log` (rotated at 5 MiB, one `.1` kept), `run/plugin-<name>.lock`,
`run/plugin-<name>.status.json` (state, pid, restarts, last error; `plugin list` reads it).

### Supervision

Restart on exit with backoff 1 s, doubling to 5 min, reset after 2 min of healthy running.
Configuration errors (bad manifest, grant missing a requested capability, unresolvable secret,
protocol mismatch) mark the plugin `failed` and wait for the config to change instead of looping.

### CLI

- `pooltime plugin list` — built-ins and configured plugins: enabled, state, restarts, grant.
- `pooltime plugin install DIR` — validate `DIR/plugin.toml`, show the capabilities it asks for,
  record `path` and `grant` (disabled). `--enable` enables it too.
- `pooltime plugin enable NAME` / `disable NAME` — for a built-in, `enable` records its manifest's
  capabilities as the grant.
- `pooltime plugin logs NAME [-f] [-n N]`.
- `pooltime plugin run NAME` — run one plugin in the foreground with this machine's session source
  (stops with Ctrl-C), logs to the terminal too.
- `pooltime plugin exec NAME` (hidden) — run a built-in plugin's code on stdio.

## Security model

- A plugin runs as the owner's user, so it is trusted code in the OS sense; capabilities limit what
  it can do **through pooltime** (reply, stop, start sessions, read files on other machines), which
  is the dangerous part: those reach every machine of the fleet.
- The host checks the grant on every call; the manifest only *asks*.
- Secrets never pass through argv or the environment, never sit in config, and are handed only to
  the plugin they're configured for. Plugin log lines are masked (`xoxb-`, `xapp-`, `xoxp-`,
  `sk-`, `ghp_`, `Bearer `, `token=`…).
- The view token the daemon mints for the host is stored only in memory; it is revoked and minted
  anew at each start.
- `files.read` goes through the agent's existing file rules (repos, repo roots, temp dirs only).

## Claude Jobs (`slack` built-in)

Configuration:

```toml
[plugins.slack]
enabled = true
grant = ["sessions:read", "sessions:peek", "sessions:reply", "sessions:control",
         "sessions:start", "files:read", "presence:read"]
user = "U0123456789"              # or user_email = "user@example.com"
# optional:
grace = "15s"                     # blocked this long before a card
remind_after = "3h"               # "0s" turns reminders off
quiet_hours = "slack"             # "slack" (DND, fallback 22:00-08:00), "22:00-08:00", or "off"
presence = true
self_check = "1h"
linear_workspace = "acme"         # with linear_prefix, ACME-123 links to Linear
linear_prefix = "ACME"
models = ["opus", "sonnet", "haiku"]

[plugins.slack.secrets]
bot_token = { keychain = { service = "pooltime-slack", account = "bot-token" } }
app_token = { keychain = { service = "pooltime-slack", account = "app-token" } }
user_token = { keychain = { service = "pooltime-slack", account = "user-token" } }   # optional
```

Module layout: `config`, `slack/api.rs` (Web API over reqwest, base URL configurable for tests),
`slack/socket.rs` (Socket Mode over a `Transport` trait; ack before handling, dedupe envelope ids,
reconnect with backoff, `disconnect` envelopes), `mrkdwn.rs`, `redact.rs`, `blocks.rs` (Block Kit
builders), `cards.rs` (the pure card lifecycle state machine with an injected clock), `quiet.rs`,
`app.rs` (wiring: events → state machine → effects → Slack; interactions → host calls).

### Card lifecycle (pure state machine, fake clock in tests)

Per session: `Idle → Pending(since) → Posted{ts, sig, posted_at, reminded} → Leaving(since) →
Idle`.

- `waiting` (blocked) starts `Pending`; after `grace` with the owner not present → post (unless
  quiet hours: then queued until they end). Present → re-checked every 30 s.
- While posted, a changed signature (question, needs, latest text) edits the card in place.
- Not waiting any more → `Leaving`; after 60 s → delete the card, its bot replies and uploads (and
  the owner's replies with the user token). Waiting again within 60 s → back to `Posted`, same card.
- Answered from Slack → delete at once.
- Posted and unanswered for `remind_after` → re-posted at the bottom once (outside quiet hours).
- Dismissed → no card until the session asks something new (new signature).
- Session removed → delete.

### Parity with the standalone notifier

| Standalone notifier | Claude Jobs plugin |
|---|---|
| One machine, `config_dirs` | Every fleet machine and each machine's Claude config dir (whatever its agent reports); card header carries the machine tag |
| kqueue on `jobs/*/state.json` | host events (fleet stream or local poll) |
| `tempo == "blocked"` 15 s | `session.waiting`, `grace` (15 s) |
| Presence: HID idle + typed + `claude attach` | D13 |
| Card: latest text tail + question / needs | same, from `sessions.peek` |
| Option buttons, Recommended first/primary | same |
| Answer… modal (radio / checkbox + own words), Go with recommended | same, composed "Q = A; …" |
| Other… / Reply modal, thread replies | same, via `sessions.reply` |
| Suggested reply button | same (`suggested_reply` in the peek, read from the job's `suggestedReply`) |
| Stop (confirm) → `claude stop` | `sessions.stop` |
| Dismiss | same |
| Watch / Stop watching (12 tools, 2 s, 30 min, redacted) | same, polling `sessions.peek` |
| Home tab: live list, Reply/Watch/Stop, Start a job… | same; repo picker lists `machine · repo`, plus "any machine" |
| `claude --bg` via `zsh -lic` | `sessions.start` (fleet placement or a chosen machine; model) |
| Reminders after 3 h | same |
| Quiet hours: Slack DND, fallback 22–08, override | same |
| Edit in place, delete 60 s after (with replies, uploads) | same |
| Image upload of local images | `files.read` + `files.getUploadURLExternal` / `completeUploadExternal` |
| mrkdwn + issue/PR links | same; PR links use the session's `project` (`owner/repo`); Linear optional, no default prefix |
| Hourly self-check DM / macOS notification | self-check DM (auth.test, Socket Mode, host source status); host log when Slack is unreachable |
| Socket Mode hand-written, dedupe, backoff | tokio-tungstenite, same behaviour, fake transport in tests |
| Web API via curl | reqwest |
| `views.open` after reading transcript (expired_trigger_id) | D14 |
| `--cleanup`, `--dry-run`, `--peek`, `--check` | `--check` and `--dry-run` as `pooltime plugin run slack --check` style flags are **dropped**; the plugin's self-check DM and `pooltime plugin logs slack` cover them. `--cleanup` dropped: cards are tracked in the KV store and cleaned on start |
| macOS notification when Slack is down | dropped (host log + `plugin list` state); a daemon must not pop notifications on a headless server |

## Testing (no network)

- SDK: protocol (de)serialization, version negotiation, line codec limits.
- Host: manifest/config/secret parsing and rejection of inline secrets; capability enforcement per
  method; KV limits; diff → events; supervisor restart/backoff and failed state (with a tiny shell
  plugin); integration test: host + the example Python plugin (skipped if `python3` is missing)
  against a fake session source.
- Fleet: `peek` command round trip, transcript parser on fixture lines, `model` on dispatch.
- Slack plugin: Block Kit builders (insta JSON snapshots), mrkdwn, redaction, card state machine
  with a fake clock (grace, presence, debounce delete, re-wait within 60 s, reminders, quiet hours,
  dismiss), Socket Mode envelope handling with a fake transport (ack, dedupe, disconnect,
  reconnect), Web API against a local fake Slack HTTP server, and an end-to-end run of the plugin
  against a fake host and fake Slack (modal opens before the peek: D14).
