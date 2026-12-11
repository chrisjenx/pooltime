# Plan: plugins and Claude Jobs

Spec: `docs/specs/2026-12-11-plugins-and-claude-jobs.md`. TDD throughout; gates before every
commit: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`. No network
in tests. Public repo hygiene: grep each diff for real hostnames, ids, tokens and names before
committing (fixtures use `xoxb-FAKE`, `U0123456789`, `mini-1`, `user@example.com`, `/Users/me`).

## Global constraints

- Fleet changes are additive (new command kind, capability, route, optional fields) and small:
  other work touches `proto.rs`, `routes.rs`, `registry.rs` and `agent/runner.rs` concurrently.
- Plugins see pooltime only through the protocol in `crates/pooltime-plugin`. The Slack crate must
  not depend on the `pooltime` crate.
- Secrets never appear in config, argv, env, logs, test fixtures or snapshots.

## PR 1 — `feat/plugins-host`: protocol, host, CLI, example

| # | Task | Files | Tests |
|---|---|---|---|
| 1 | Spec and plan | `docs/specs/…`, `docs/plans/…` | — |
| 2 | SDK crate: wire types, capabilities per method, JSON-RPC codec, `Peer`, `Plugin`/`Host` client | `crates/pooltime-plugin/` | codec, limits, handshake/version, typed calls |
| 3 | Fleet `peek`: agent transcript reader (open question, said, tools, images, last typed, attach, suggested reply) with redaction; `Command::Peek` + capability; `GET /fleet/v1/sessions/{id}/peek`; `Client::peek`. Optional `model` on dispatch (proto, route, agent, `claude --bg --model`) | `src/fleet/claude/peek.rs`, `proto.rs`, `routes.rs`, `agent/runner.rs`, `claude/actions.rs`, `view/client.rs` | fixture transcripts, round trips, route test |
| 4 | Host config: `[plugins]` in `Config` (source, entries with reserved keys + settings), manifest parsing/validation, secret refs (file, keychain) with inline/token-shaped rejection, KV store with limits | `src/plugins/{config,manifest,secrets,kv}.rs`, `src/config.rs` | parse/reject, KV limits/persistence |
| 5 | Sources: trait `Source` (snapshot, changes, peek, actions, start, files, pool); fleet client impl; local impl (ClaudeCli + peek reader); daemon fleet-server impl (mint view token, loopback); differ → events | `src/plugins/source/*.rs`, `src/plugins/diff.rs` | differ cases; local source with a fake claude script |
| 6 | Connection + router: handshake, capability enforcement, per-subscription fan-out (waiting events carry peek), log masking | `src/plugins/conn.rs`, `src/plugins/presence.rs` | every method's capability, denial codes, masking |
| 7 | Supervisor: lock, spawn, restart with backoff, failed state on config errors, log file with rotation, status file, config reload every 5 s | `src/plugins/supervisor.rs`, `src/plugins/mod.rs` | restart after crash (shell plugin), backoff growth, failed state, lock exclusivity |
| 8 | CLI `plugin list|install|enable|disable|logs|run|exec`; daemon starts the host | `src/cli/plugin.rs`, `src/cli/mod.rs`, `src/main.rs`, `src/server/daemon.rs` | CLI tests with a temp `POOLTIME_HOME` |
| 9 | Example plugin (Python, ~50 lines) + `docs/plugins.md`; integration test host + example against a fake source | `examples/plugins/session-log/`, `docs/plugins.md`, `tests/it/plugins.rs` | integration (skips without `python3`) |

## PR 2 — `feat/plugins-slack`: Claude Jobs

| # | Task | Files | Tests |
|---|---|---|---|
| 10 | Crate skeleton, config parsing (durations, quiet hours, user/user_email), redaction, mrkdwn + links | `crates/pooltime-plugin-slack/src/{config,redact,mrkdwn}.rs` | unit |
| 11 | Block Kit builders: card, answer modal, compose answers, reply modal, loading modal, watch message, Home tab, launch modal | `blocks.rs` | insta JSON snapshots |
| 12 | Card lifecycle state machine with injected clock; quiet hours (DND windows + fallback) | `cards.rs`, `quiet.rs` | grace, presence recheck, edit, debounce delete, re-wait, reminders, quiet, dismiss, removal |
| 13 | Slack Web API client (reqwest; base URL setting; rate-limit retry) | `slack/api.rs` | fake HTTP server |
| 14 | Socket Mode client over a `Transport` trait (ack, dedupe, disconnect, reconnect backoff); tokio-tungstenite + tokio-rustls transport | `slack/socket.rs` | fake transport |
| 15 | App wiring: events → cards → Slack; interactions (buttons, modals with loading-first, thread replies, Home tab, launch, watch, stop, dismiss); image upload; self-check; KV persistence | `app.rs`, `lib.rs` | end-to-end against fake host + fake Slack |
| 16 | Built-in registration (`pooltime plugin exec slack`), manifest yaml, `docs/plugins-slack.md` incl. the standalone notifier migration | `src/plugins/builtin.rs`, `packaging/slack-app-manifest.yaml`, docs | CLI test lists the built-in |
