# Architecture

One Rust binary. `pooltime serve` is a tokio/axum daemon on `127.0.0.1:3460` that exposes:

| Path | What |
|---|---|
| `POST /v1/messages` | Anthropic Messages API (what Claude Code calls); the proxy key is optional in config, but `connect` generates one and the running daemon enforces it at once |
| `POST /v1/messages/count_tokens` | token counting: forwarded to Anthropic with a pooled account for Claude models, a local estimate for Codex-served models (see below); same Host/Origin guard and proxy key as `/v1/messages` |
| `GET /v1/models` | the model list Claude Code sees |
| `GET`/`HEAD /api/hello` | Claude Code's connectivity probe: an empty 200, not logged or journaled as an unknown endpoint |
| `GET /health` | identity check (so nobody trusts or kills a foreign listener) |
| `/api/v1/*` | management API: the one layer the dashboard, CLI and MCP all call |
| `GET /api/v1/routing/preview?model=<id>` | read-only routing preview (management key): which account the next request for a model goes to and why, per-account eligibility and score factors (see [below](#routing-preview)) |
| `GET /` | embedded dashboard (`web/`, compiled in) |
| `POST /mcp` | MCP server (Streamable HTTP, its own token) |

The CLI commands that show or change a running pool (`status`, `accounts`, `models`, `open`, bare
`pooltime`, ...) are thin clients of the management API. Others are not: they work on files, the
background service, releases or the fleet (`logs`, `disconnect`, `statusline`, `import bro`,
`doctor`, `secrets`, `service`, `update`, `plugin`, `server`, `agent`, `view`, `fleet`, `ssh`,
sign-in when no daemon runs).

## Module map (`src/`)

| Module | Responsibility |
|---|---|
| `main.rs`, `cli/` | clap entry point; one file per command (`setup`, `doctor`, `accounts`, ...); `cli/client.rs` finds the daemon (or the remote pool set up with `pool use-remote`) and talks to it; `cli/overview.rs` is bare `pooltime`; `cli/alone.rs` turns the fleet on for one Mac alone (`pooltime assistant` with only the pool) and off again (`pooltime fleet off`) |
| `config.rs` | `config.toml`, `POOLTIME_*` overlay, defaults, data-dir `Paths` |
| `server/` | `daemon` (boot), `router` (routes + middleware), `auth`, `inference` (`/v1/messages` and the failover loop), `count_tokens`, `fallback` (cross-provider), `classifier`, `models_route`, `health`, `shutdown` (drain, handoff), `handoff` (a supervised worker's side), `mgmt` (management API), `journal_api`, `analytics_api`, `routing_preview`, `dashboard` |
| `providers/` | the `Provider` trait; `anthropic/` (passthrough proxy, OAuth refresh, rate-limit headers, usage poll, catalog) and `openai/` (Codex: request/stream translation, OAuth, usage, catalog); `stream_guard` (shared stream pump) |
| `signin/` | OAuth PKCE sign-in flows (`claude`, `openai`), the localhost `callback` listener, paste-code mode |
| `accounts/` | account ids, `account.toml` registry, credentials (0600), identity verification, the runtime `StateBook` (availability per account), the `accounts export`/`import` bundle (`transfer.rs`) |
| `health/` | display states on top of availability (`expiring`, `erroring`), alert events, desktop notifiers |
| `routing/` | weighted account choice, in-flight reservations, sticky sessions, tuning |
| `models/` | model table (`models.toml`), id resolution, family mappings to Codex routes |
| `claude_code/` | Claude Code profiles: discover, connect/disconnect, guarded JSON writes, snapshots, status line wrapper, MCP registration, profiles pointed at a pool on another machine and the way back (`remote.rs`: `connect --remote/--local/--direct`) |
| `store/` | SQLite (one writer thread): migrations, request journal, account timeline, usage history, retention |
| `analytics/` | usage sampler, weekly burn report, runway forecast, usage attribution (a session's project) and usage by project/session |
| `mcp/` | MCP JSON-RPC transport and the eight tools |
| `plugins/` | the plugin host: `[plugins]` config, `plugin.toml` manifests, secret references and log masking, per-plugin KV store, session sources (`source/`: fleet server, joined fleet, local Claude Code), the snapshot differ and event hub, the connection router (capability checks), the supervisor (lock, restart backoff, status file) and built-ins; the protocol types live in `crates/pooltime-plugin` |
| `secrets/` | deploy keys from a Bitwarden collection, read through `bw` in a private state folder (`bw.rs`) with the fleet account's login kept in a private file, `~/.pooltime/secrets/creds` (`store.rs`); `run.rs` runs a command with them, its output masked (`mask.rs`); `guard.rs` the guard rules for Claude Code profiles (kept current by the fleet agent, `fleet/agent/guard_rules.rs`); `home.rs` whose home that is (the user database's, never `$HOME` alone); `fleet_login.rs` saves the fleet server's login there (the fleet agent's side is `fleet/agent/secrets_login.rs`); `Secret`, the value type that never prints. The command is `pooltime secrets setup`, `share`, `list`, `run` and `guard` (`cli/secrets.rs`, no async runtime); see [Deploy keys](secrets.md) |
| `service/` | launchd and systemd unit rendering and control; `service restart`; `service install`'s in-place vs full-restart decision (`install`); the shared in-place supervisor upgrade (`upgrade`) |
| `supervisor/` | `serve --supervise`: owns the port, runs worker generations, hands over on `SIGHUP`, respawns crashed workers; `proto` (control messages, `run/supervisor.json`) |
| `import/` | `bro.rs`: plan and apply a bro-cli import |
| `upstream.rs` | HTTP client with header-wait, per-read idle and per-attempt deadlines; no decompression |
| `dnswatch.rs` | per-host DNS health of upstream sends: after a host's lookup fails, fail fast but let one real lookup through every 2 s (at most 5 s of skipping), one log line per host outage, lasting outages for `doctor` and the status API |
| `sse.rs` | SSE parser (observer for Anthropic, parser for Codex translation) |
| `fsutil.rs` | atomic writes, guarded read-modify-write (under Claude Code's own lock where it has one, `fsutil/claude_lock.rs`), flock |
| `logging.rs` | tracing setup, log pruning, request ids, header redaction, debug mode |
| `errors.rs` | classified failure kinds (never upstream text) |
| `client_keys.rs`, `remote_admin.rs` | keys for Claude Code outside the fleet (`pooltime keys`); the key that manages this pool from another machine |
| `redact.rs` | masks credentials in free text (transcripts, plugins) |
| `compress.rs` | compressed request bodies, inbound and upstream |
| `release.rs`, `brew.rs`, `version.rs` | installing a signed release, running Homebrew, comparing versions |
| `background.rs`, `util.rs` | the daemon's blocking background work; small shared helpers |
| `fleet/` | fleet mode: `server/` (registry, placement, routes), `agent/` (the machine's side: reports, commands, moves, cleanup), `view/` (the `pooltime view` screen), `claude/` (reading and driving Claude Code), `proto.rs` (what they say to each other), `route.rs` (by the server's name or directly), `ssh/` and `tunnel/`; see [Fleet mode](fleet.md) |

Outside `src/`: `web/` (dashboard), `harness/` (differential harness against bro; see
[harness report](harness-report.md)), `tests/it/` (integration tests in one binary, in-process
fake upstreams in `tests/support/`), `crates/` (the plugin protocol, the Slack plugin, release
signing), `apps/mobile/` (the [phone app](mobile.md)), `plugins/` (pooltime's Claude Code plugin),
`deploy/ansible/` ([fleet rollout](fleet-rollout.md)), `scripts/`, `packaging/homebrew/`,
`install.sh`.

## Request flow (`POST /v1/messages`)

1. **Router middleware** assigns a request id (`x-pooltime-request-id`), opens the journal row,
   refuses browser traffic (any `Origin` header, or a non-loopback `Host` on a loopback bind:
   403), and checks the proxy key.
2. **Resolve the route** from the model id (`models/`): an OpenAI route goes to Codex only; an
   unmapped Claude model to Anthropic only; a family mapped to Codex picks a provider by weighted
   ranking with cross-provider fallback (`server/fallback.rs`). Claude Code's safety classifier
   starts on Claude accounts (`routing.classifier_route`).
3. **Per provider, loop** (`server/inference.rs`): use the conversation's sticky account if it is
   usable and in the active priority tier, else `routing::choose` (lowest priority tier, then
   weight × headroom); reserve an in-flight slot; get an access token (single refresh per account,
   flock across processes); call `Provider::attempt`.
4. **Attempt outcome**: `Done` (a committed response is streamed back), `Terminal` (send this
   error to the client), or `Retry` (record the classified reason, bench the account if it was a
   quota/access problem, try the next account). When a provider runs out, a mapped request may hop
   to the other provider.
5. **Streaming**: Anthropic SSE bytes are forwarded unchanged once committed (`message_start`,
   or 64 KiB buffered); Codex streams are translated to Anthropic events with 1 s keep-alive pings
   from a timer that never waits on upstream. A spawned task pumps the body; if the client
   disconnects, the reservation is released by `Drop`, the journal records `client_cancelled`, and
   nothing is held against the account.
6. **Journal**: when the last handle drops, the row (attempts, outcome, timing, tokens) is queued to
   the SQLite writer; never on the request path, never with bodies.

## Background tasks in the daemon

Usage polling and rate-limit tracking, profile sync (every minute), health/alerts evaluation,
status-line cache, usage sampler, session pruning (every minute), retention (hourly), the plugin
host (re-reads `[plugins]` every 5 s; idle while no plugin is enabled). Exactly one
process runs them: under the supervisor, only the active worker generation.

## Processes and restarts

`pooltime serve` alone is one process that binds the port and serves until `SIGTERM`/`SIGINT`,
then drains (in-flight requests finish, up to 10 minutes, while new ones get 503).

The background service runs `pooltime serve --supervise` instead
([design](specs/2026-11-13-seamless-restart.md)). The supervisor binds the port once and runs
`pooltime serve --listen-fd N --control-fd M` workers that inherit the listening socket and an
anonymous `socketpair` (no filesystem path, nothing another user can connect to). Protocol, one
line each: worker `ready <version>` / `released` / `lingering`, supervisor `active` / `handoff` / `stop` /
`force`. Workers ignore OS signals while the socket is open.

1. `service restart` sends the supervisor `SIGHUP` (`launchctl kill SIGHUP`; `systemctl reload`,
   whose `ExecReload` runs the binary itself: `<bin> service signal-reload $MAINPID`, a hidden
   subcommand).
2. It starts a new worker from the configured binary path (the Homebrew symlink, so upgrades take
   effect). The worker skips the "already running" preflight and serves at once.
3. On `ready`, the old worker gets `handoff`: it stops accepting, closes its copy of the socket
   (queued connections stay in the shared backlog), stops its background tasks and waits for
   their blocking work (not a request's), flushes its database queue, stops persisting account
   state (rows still queued then are dropped, never committed later), answers
   `released`, serves its open connections for a 2 s grace and drains.
   Drained, with every write on disk, it stays (`lingering`, for up to 12 hours) while its fleet
   server still carries ssh connections or port tunnels: spliced sockets of that process, which
   its exit would cut. It holds no fleet state by then (`Hosted::linger`), so the loops
   that act for the fleet (moves, push) never run twice. The supervisor kills a draining worker after 12 minutes, a
   lingering one after 12 hours more; a supervisor older than `lingering` ignores the line and
   keeps to the 12 minutes. `stop` ends it at once.
4. On `released` (or after 10 s) the new worker gets `active`: it reloads account state from the
   database and starts the background tasks.

A worker that dies is respawned at once (1, 2, 4, 8 s backoff after repeated failures; after 5,
or if the first worker never starts, the supervisor exits non-zero for launchd/systemd to
restart). A new worker that fails during a restart leaves the old one serving. `SIGTERM`/`SIGINT`
to the supervisor becomes `stop` for every worker (again: `force`); if the control socket closes
(supervisor gone) a worker hands off and drains on its own. State for the CLI:
`run/supervisor.json` (0600).

The supervisor itself is replaced in place on `SIGUSR2` (`pooltime update`, `src/cli/update.rs`;
`src/supervisor/resume.rs`): it runs `<bin> serve --reexec-probe` (the new binary must accept its
hand-over format, load `config.toml` and write the log dir), waits until no restart is under way, clears
`FD_CLOEXEC` on the listener and the workers' control sockets, blocks the stop/restart signals (only its main thread takes them) and
`execve`s `<bin> serve --supervise ... --resume <json>` (fd numbers, worker pids and generations,
counters). Same pid, so launchd/systemd see nothing; the workers stay its children. The new
process adopts the workers (reaping them by pid), unblocks the signals and starts a generation
from the new binary with the usual handoff. A failed probe or `exec` leaves the old supervisor
running; `run/supervisor.json` records `upgrades` / `last_upgrade` for the CLI.

`pooltime service install` over a running service uses the same in-place upgrade
(`src/service/upgrade.rs`) when the definition it would write is unchanged and the supervisor can
take it (`src/service/install.rs` decides: same file, same loaded unit, main pid = the supervisor,
same binary path and listen address); otherwise it is a full stop and start, which it warns about
and asks before ([design](specs/2026-11-13-seamless-restart.md#service-install-over-a-running-service)).

## Data

`~/.pooltime/`: `config.toml`, `models.toml`, `accounts/<name>/{account.toml,credentials.json,lock}`,
`pooltime.db`, `logs/`, `run/{mgmt.key,mcp.key,status-cache.json,supervisor.json,profiles/,remote-profiles.json,remote-health.json}`,
`remote-admin.toml` / `remote-pool.toml` (managing a pool from another machine, `src/remote_admin.rs`),
`transferred/<time>/<name>/` (accounts an `export --transfer` took out). See
[Install](install.md#data-directory).

Related: [Adding a provider](adding-a-provider.md), [`AGENTS.md`](../AGENTS.md), [parity](parity.md),
[performance](perf.md).

## `POST /v1/messages/count_tokens`

Claude Code asks this for context accounting. It reuses the `/v1/messages` plumbing but is not an
inference:

- **Claude models** are forwarded to Anthropic's `/v1/messages/count_tokens` through the same
  account loop (`server/inference.rs` `serve_provider`, `Op::CountTokens`) and the same upstream
  request shaping (client `authorization`/`x-api-key` stripped, the account's bearer set,
  `anthropic-version`/`anthropic-beta` passed through as sent). A 401 refreshes and retries once;
  a quota 429 benches the account and fails over; other refusals are replayed.
- **Codex-served models** (an OpenAI model id, or a Claude id mapped to Codex when no Claude
  account can answer) get a local estimate, `{"input_tokens": ceil(request bytes / 4)}` with
  `x-pool-estimate: 1`. OpenAI has no counting endpoint and another tokenizer would not match the
  Claude count anyway; a clean 200 keeps Claude Code from logging a failure every turn.
- **No inference side effects**: no sticky session is read or written, the account records no
  success, token usage or request (so `last used`, counters and the utilization-based burn
  analytics are unaffected), and a plain upstream 4xx is not held against the account.
- **Journal**: the request gets a row (`path`, model, status, outcome, `provider`) so failures are
  visible, but no attempt rows, so per-account attempt counts and error rates stay about real
  inference.

## Routing preview

`GET /api/v1/routing/preview?model=<id>` (management key or dashboard session; the dashboard's
Routing view and the MCP `explain_routing` tool) answers "where would the next request for this
model go, and why?" for a **new** session. It runs the live router's own steps, not a copy of the
formula (`server/routing_preview.rs`):

- the route from `inference::resolve_routes`; for a family mapped to Codex, the provider from
  `inference::mapped_provider` (`fallback::pick_provider_explained`, the decision
  `pick_provider` returns);
- the account from `inference::candidates` + `inference::pick_account` (so `routing::choose`), in
  `serve_provider`'s order: accounts under their in-flight cap first, all of them when every one is
  busy (the request would wait for a slot);
- the per-account factors from `routing::rank`, the ranking `choose` itself decides on (expiry
  rank and share, 5-hour headroom and taper, effective weight, pinned sessions, score, viability);
  `choose` only adds the round-robin tie-break.

It changes nothing: account state, sessions and in-flight counts are only read, the tie cursor is
copied (never advanced), no pin is set and nothing is journaled. Without `model` it previews the
most requested Claude model of the past week; the picker fields (`default_model`, `models`) are
only returned then or with `models=true`, and the model usage behind them is read from the journal
at most once a minute. The answer has `summary` (one plain-English line),
`next` (`account`, `score`, `reason`: `highest_score | tie_break | only_candidate | best_effort`,
`runner_up`, `tied_with`, `waits_for_slot`), `provider` / `mapped_to` / `provider_choice` for mapped
families, `sticky.pinned_sessions` and one row per account: `eligible` or
`excluded` (`reason`: `needs_login | rate_limited | billing | access_denied | family_limit |
provider_mismatch | provider_unavailable | at_capacity | reserve_tier | below_min_headroom |
fallback_provider`, a `detail` sentence and `until` when known), `factors`
(`five_hour_used`, `seven_day_used`, `expiry`, `expiry_reset`, `expiry_share`, `taper`, `viable`,
`priority`, `weight`, `weight_override`, `effective_weight`, `sessions`, `in_flight`, `cap`),
`score`, `tied` and `next`. Two picks are snapshots, not promises: on a `tie_break` the
round-robin cursor is shared by all traffic, so any request in between moves whose turn it is; with
`waits_for_slot` the live request waits for a free slot and then picks again, so it may go to
whichever account frees up. Unit tests in `routing_preview.rs` check that its pick equals the live
pick (`Reservations::reserve` over `serve_provider`'s pick closure) across ties, exclusions,
overrides, caps, sticky load and mapped families.
