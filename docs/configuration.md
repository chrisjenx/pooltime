# Configuration reference

pooltime reads `~/.pooltime/config.toml` (mode 0600). A missing file means all defaults; a file that
does not parse or has an out-of-range value is an error. Precedence:

**built-in defaults < `config.toml` < `POOLTIME_*` environment variables**

Durations are strings: `"15m"`, `"2500ms"`, `"1h"`. Restart the daemon after editing
(`pooltime service restart`; a changed `port` or `host` needs `pooltime service install`, since
the service's supervisor keeps the socket it bound). Some values are also written by pooltime itself: `[[profiles]]` by
`connect`, `proxy_key` on first connect, `[routing]` tuning from the dashboard or `import bro`.

## Environment variables

Only the `POOLTIME_` prefix is read; generic `PORT`/`HOST` are ignored.

| Variable | Overrides / does |
|---|---|
| `POOLTIME_HOME` | data directory (default `~/.pooltime`) |
| `POOLTIME_HOST` | `host` |
| `POOLTIME_PORT` | `port` |
| `POOLTIME_PROXY_KEY` | `proxy_key` |
| `POOLTIME_ALERTS_NOTIFY` | `alerts.notify` (`1`/`true`/`on`, `0`/`false`/`off`) |
| `POOLTIME_LOG` | log filter, `tracing` syntax (default `info`) |
| `POOLTIME_NO_BROWSER` | `1`: never launch a browser; print the URL |
| `POOLTIME_NO_VERSION_CHECK` | `1`: `doctor` skips the GitHub release lookup |
| `POOLTIME_RELEASES_API` | where `doctor` and `update` look up the latest release (tests, mirrors) |
| `POOLTIME_RELEASE_BASE` | base URL that release files are downloaded from, by `install.sh`, `update` and fleet agents updating themselves (mirrors; default GitHub) |
| `POOLTIME_EXPORT_PASSPHRASE` | passphrase for `accounts export` and `import`, when no `--passphrase-file` is given ([Accounts](accounts.md)) |
| `POOLTIME_FIXTURE_STATE` | dev only: serve dashboard reads from a JSON fixture ([Dashboard](dashboard.md)) |

Documented elsewhere: the install script's `POOLTIME_INSTALL_DIR`, `POOLTIME_VERSION` and
`POOLTIME_ALLOW_UNSIGNED` ([Install](install.md)), and `POOLTIME_SETUP_*` of a fleet machine's setup
script ([Fleet rollout](fleet-rollout.md)).

The background service sets only `POOLTIME_HOME`; put anything else it needs in `config.toml`.

## Top level

| Key | Default | Meaning |
|---|---|---|
| `host` | `"127.0.0.1"` | IP address to bind (a non-loopback address needs a `proxy_key`, else the daemon refuses to start) |
| `port` | `3460` | port (must not be 0; bro uses 3456, so both can run side by side) |
| `proxy_key` | generated on first `connect` | key Claude Code sends as `ANTHROPIC_AUTH_TOKEN`; the running daemon enforces a key `connect` generates at once, no restart |

`pooltime serve --host/--port` override these for one run.

## `[timeouts]`

| Key | Default | Meaning |
|---|---|---|
| `request_timeout` | `"15m"` | whole-request deadline |
| `anthropic_idle` | `"10m"` | max silence on an Anthropic stream (at least 30 s, at most `request_timeout`) |
| `codex_idle` | `"5m"` | max silence on a Codex stream (at least 30 s) |
| `token_refresh_skew` | `"5m"` | refresh an access token this long before it expires |
| `token_refresh_timeout` | `"30s"` | token refresh request timeout |
| `inflight_wait` | `"90s"` | how long a request waits on an in-flight refresh of the same account |
| `stream_keepalive` | `"1s"` | SSE ping cadence before the first upstream byte (at least 100 ms) |
| `usage_window` | `"5h"` | rolling window of the per-account request counters. |
| `rate_limit_cooldown` | `"1h"` | bench time after a quota 429 with no reset time |
| `access_denied_cooldown` | `"1h"` | how long an access-denied or billing account waits before it is tried again. |
| `overload_retry_max` | `4` | retries on upstream overload (529) |
| `overload_retry_base` | `"500ms"` | first overload backoff (must not exceed the cap) |
| `overload_retry_cap` | `"8s"` | longest overload backoff |
| `session_idle` | `"30m"` | how long a conversation stays pinned to its account (at least 60 s) |

## `[routing]`

| Key | Default | Meaning |
|---|---|---|
| `min_headroom` | `0.1` | headroom (0–1) an account needs to stay in rotation |
| `five_hour_exp` | `1.0` | exponent on the five-hour headroom factor, 0–5 |
| `headroom_taper_start` | `0.2` | five-hour headroom below which an account's share tapers, (0, 1] |
| `anthropic_max_inflight` | `0` | concurrent requests per Claude account (0 = unlimited) |
| `codex_max_inflight` | `4` | concurrent requests per Codex account (0 = unlimited) |
| `classifier_route` | `"anthropic"` | Claude Code's auto-mode safety classifier: `anthropic` keeps it on Claude accounts even when its family is mapped; `default` routes it like any request |

Per-account priority and weight live with the account (`pooltime accounts set`), not here.

## `[retention]`

| Key | Default | Meaning |
|---|---|---|
| `logs_days` | `7` | delete log files older than this (0 = no age limit) |
| `logs_max_mb` | `50` | then delete oldest files until under this (at start and hourly; the file being written is kept; 0 = no size cap) |
| `journal_days` | `30` | journal, account timeline and alert records older than this are pruned |
| `journal_max_mb` | `200` | prune oldest journal rows while the database holds more than this |
| `journal_max_requests` | `100000` | ...or the journal holds more requests than this (0 = no row cap) |
| `history_hourly_days` | `30` | usage history: hourly rows kept, then rolled up to daily |
| `history_daily_days` | `365` | daily rows kept, then rolled up to weekly |
| `history_weekly_days` | `730` | weekly rows kept, then deleted |

See [Retention](retention.md).

## `[alerts]`

| Key | Default | Meaning |
|---|---|---|
| `warn_days` | `[3, 1]` | notify this many days before a login expires; the first entry is also the `expiring` window |
| `notify` | `true` | show desktop notifications (events are recorded either way) |
| `runway_warn_hours` | `6` | warn (notification, `⚠` in `pooltime status` and the status line) when the runway forecast has the pool out of 7-day quota at least this many hours before capacity comes back; `0` turns the warning off (the forecast is still shown). See [Runway forecast](relogin.md#runway-forecast) |

## `[fleet]`

The fleet server inside the daemon. See [Fleet mode](fleet.md#running-the-server-inside-pooltime-serve).

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `false` | run the fleet server with the daemon |
| `bind` | `127.0.0.1` | IP address the fleet server binds |
| `port` | `3470` | fleet server port |
| `advertise` | `[]` | hosts or IPs machines reach the server by; go into its certificate. Empty keeps the last list |
| `inference_url` | (none) | this pool's own inference URL on the network. Set: each joining machine gets its own proxy key and its Claude Code is pointed here; its agent then relays that inference through the fleet server over TLS ([fleet.md](fleet.md#inference-over-the-fleet-servers-tls)), so only machines outside the fleet need to reach this URL |
| `direct` | `false` | machines in the server's own network connect to it directly instead of by its name and the proxy behind that, when they can ([fleet.md](fleet.md#the-direct-path)). Needs `pooltime service restart` |
| `direct_addresses` | (found) | the addresses for that, as `"192.0.2.10"` or `"192.0.2.10:3470"`, when not the ones found: `bind`, or with `bind = "0.0.0.0"` this host's address in its network |
| `start_on` | `"remote"` | where a new session that names no machine starts: `remote`, `local` or `any` ([fleet.md](fleet.md#where-new-sessions-start)). Set it with `pooltime view start-on`; a running server re-reads it |
| `pool_mcp` | `"read"` | which of this pool's MCP tools machines get through the fleet server: `"read"` (the read-only ones), `"full"` (also `set_weight`) or `false`; `"off"` and `true` mean `false` and `"read"` ([fleet.md](fleet.md#the-pools-mcp-server-on-every-machine)) |
| `weights` | none | `[fleet.weights]`: what a session of each project costs a machine, by repo name or GitHub `owner/repo`: `"heavy"` (3), `"medium"` (2, also a project not listed), `"light"` (1) or a number above 0 and at most 10. A running server re-reads it ([fleet.md](fleet.md#placement-and-resources)) |
| `machines` | none | `[fleet.machines."NAME".cleanup]`: cleanup times for one machine, in place of the ones in its `agent.toml`: `unclaimed_hours`, `worktree_idle_hours`, `build_output_hours`, `old_days`. Set them with `pooltime server cleanup`; a running server re-reads them ([fleet.md](fleet.md#cleanup-times-from-the-fleet-server)) |
| `mcp_adopt_refuse` | `[]` | profile ids that no machine may hand MCP sign-ins of to the broker, besides `claude-work`, which is always refused |

### `[fleet.lists]`

What [assistants' lists](fleet.md#assistants-lists) keep, and when their assistants are left alone. Needs `pooltime service restart`.

| Key | Default | Meaning |
|---|---|---|
| `refuse_profiles` | `[]` | profile ids whose text must not be kept, besides `claude-work`, which is always refused: they get no list. A list that such a profile has is shut at once and deleted after 7 days |
| `keep_days` | `90` | how many days a request stays after it was closed, and an assistant's decisions and answered proposals (at least 30); 0: for good |
| `night` | `[22, 8]` | from and to which hour of your day an assistant isn't [woken to follow up](fleet.md#news-and-how-an-assistant-is-woken); `[]`: it always is |

### `[fleet.push]`

Push notifications to the phone app through your own Firebase project. See
[Push notifications](fleet.md#push-notifications).

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `false` | send pushes when a session needs input or you, has news for you, or finishes |
| `service_account` | (none) | path of the Firebase service account JSON (never its contents) |
| `events` | `["needs_input", "finished"]` | which transitions to announce |
| `include_names` | `false` | put the session name in the notification instead of generic wording, and the words of a flag or of an agent's news ([push.md](push.md#flags-and-news)) |
| `min_interval` | `60s` | at most one push per device, session and event this often: it delays flags and news, and drops repeated questions |
| `idle_after` | `5m` | hold pushes while you used a pooltime view less than this long ago; `"0s"` never holds ([push.md](push.md)) |
| `android` | (none) | table with the Firebase Android app's `app_id`, `api_key`, `project_id`, `sender_id`, served to views |
| `endpoint` | Google's FCM API | where pushes are sent; only tests change it |

## `[plugins]`

Plugins: out-of-process programs that see the Claude Code sessions (of every fleet machine, or
of this one) through a small JSON-RPC protocol. Manage them with `pooltime plugin install`,
`pooltime plugin enable` and `pooltime plugin disable`, which edit this table; the daemon
re-reads it every 5 s and starts, stops or restarts the plugins whose entry changed.

| Key | Default | Meaning |
|---|---|---|
| `source` | `"auto"` | where sessions come from: `auto` (the fleet server in this daemon, else the fleet this machine joined as a view, else this machine's Claude Code), `fleet-server`, `view` or `local` |

Each `[plugins.<name>]` (names: 1-32 of `a-z`, `0-9`, `-`):

| Key | Meaning |
|---|---|
| `enabled` | run it |
| `path` | the directory with its `plugin.toml`; absent for a built-in |
| `grant` | the capabilities the owner granted (`sessions:read`, `sessions:peek`, `sessions:reply`, `sessions:control`, `sessions:manage`, `sessions:start`, `files:read`, `pool:read`, `presence:read`); a plugin whose manifest asks for more does not start |
| `secrets` | `name = { file = "~/path" }` or `name = { keychain = { service = "…", account = "…" } }` (macOS). References only: a value in the file is refused, and so is any setting that looks like a token |
| `restart` | reserved; changing it restarts the plugin |
| anything else | the plugin's own settings, passed to it at start |

A plugin runs with a clean environment (`PATH`, `HOME`, `USER`, `LANG`, `LC_ALL`, `TMPDIR`,
`TERM=dumb`, `POOLTIME_PLUGIN`), in its own directory. Its files: `plugins/<name>/` (state and
`data/`), `logs/plugin-<name>.log` (masked, rotated at 5 MiB), `run/plugin-<name>.lock` (one
instance per machine) and `run/plugin-<name>.status.json` (what `pooltime plugin list` shows).

## `[[profiles]]`

Written by `pooltime connect`; one entry per connected Claude Code profile. Do not edit by hand
while connected; use `connect`/`disconnect`.

```toml
[[profiles]]
id = "default"
settings_dir = "/Users/you/.claude"
```

## `[anthropic]` and `[openai]`

Upstream URLs, OAuth client ids, scopes and user agents. They are configurable only because they
drift across Claude Code and Codex CLI releases; leave them alone unless a release note says
otherwise.

| Key | Default |
|---|---|
| `anthropic.api_base` | `"https://api.anthropic.com"` |
| `anthropic.token_url` | `"https://platform.claude.com/v1/oauth/token"` |
| `anthropic.authorize_url` | `"https://claude.com/cai/oauth/authorize"` |
| `anthropic.manual_redirect_url` | `"https://platform.claude.com/oauth/code/callback"` |
| `anthropic.profile_url` | `"https://api.anthropic.com/api/oauth/profile"` |
| `anthropic.client_id` | Claude Code's client id |
| `anthropic.scope` | Claude Code's scope set |
| `anthropic.user_agent` | `"claude-code/2.1.319"` |
| `anthropic.usage_refresh` | `true`: poll usage (Claude and Codex) |
| `anthropic.usage_ttl` | `"2m"`: how long a usage poll stays fresh (Claude and Codex) |
| `anthropic.usage_fetch_timeout` | `"2500ms"`: usage poll timeout, at least 250 ms (Claude and Codex) |
| `anthropic.compress_requests` | `true`: gzip request bodies of 1 KiB and up (cuts upload ~5-10x on long conversations) |
| `openai.api_base` | `"https://chatgpt.com/backend-api/codex"` |
| `openai.usage_url` | `"https://chatgpt.com/backend-api/wham/usage"` |
| `openai.token_url` | `"https://auth.openai.com/oauth/token"` |
| `openai.authorize_url` | `"https://auth.openai.com/oauth/authorize"` |
| `openai.client_id` | the Codex CLI's client id |
| `openai.scope` | `"openid profile email"` (refresh grant) |
| `openai.login_scope` | the Codex CLI's sign-in scopes |
| `openai.originator` | `"codex_cli_rs"` |
| `openai.callback_ports` | `[1455, 1457]`: sign-in redirect ports; only these are registered for the client id |
| `openai.user_agent` | `"codex-cli"` |
| `openai.compress_requests` | `true`: zstd request bodies of 1 KiB and up, as the Codex CLI does |

If an upstream ever refuses a compressed body, pooltime resends that request uncompressed and stops
compressing for that provider until the next restart, so a change upstream never fails a request.

## Other files

- `models.toml`: the model table and family mappings (Claude family → Codex route). The
  dashboard's **Mappings** view shows and edits the mappings; `pooltime models list` lists the
  models only.
- `accounts/<name>/account.toml`: per-account provider, email/identity, priority, weight.

## Example

```toml
port = 3465

[routing]
codex_max_inflight = 2

[retention]
journal_days = 14

[alerts]
warn_days = [5, 1]
```
