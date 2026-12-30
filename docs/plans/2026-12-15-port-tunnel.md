# Port tunnels — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Open a machine's loopback dev server in the phone's in-app browser, through the fleet server, with HTTP, forms, cookies and websockets (HMR) working.

**Architecture:** The agent discovers loopback listeners owned by each session and reports them. The app listens on the same port numbers on the phone's loopback; each accepted connection becomes a websocket pair (app ↔ server ↔ agent) that the server splices byte-for-byte; the agent re-checks ownership and connects to the machine's `127.0.0.1:<port>`.

**Tech Stack:** Rust (axum `ws`, tokio-tungstenite + rustls with the fleet's pinned trust), Kotlin Multiplatform (Ktor websockets on OkHttp), Android WebView.

**Spec:** `docs/superpowers/specs/2026-12-15-port-tunnel-design.md`

## Global Constraints

- Base on `main` after the profiles PRs (#84, #89, #87) merge; reuse `Snapshot.server_capabilities`.
- Capabilities: agent `tunnel`, agent `tunnel_any_port` (only when its config allows), server `tunnel`.
- Tunnel ids: 128-bit random, single-use, pair within 30 s.
- Limits: 32 concurrent tunnels per view, 64 per machine; ping every 20 s; close a half whose pings go unanswered 60 s; no byte-idle timeout on the server.
- Targets: only `127.0.0.1` then `[::1]` on the agent's machine.
- Never log tunnel bytes; log open/close with machine, port, byte counts.
- Agent config `[tunnel] enabled = true`, `any_port = false`.
- Android first; iOS is a later phase (no iOS work here beyond compiling).
- Gates: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`; app `./gradlew :core:testAndroidHostTest :ui:testAndroidHostTest`. No network in tests (loopback only).
- Public repo: no personal paths, hosts, names or tokens. Trailer `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. A tunnel request for a port the session no longer owns (server stale) → the agent refuses without connecting (Task 4).
2. The dev server closes mid-stream / the phone backgrounds → both websocket halves and the TCP socket close, no task leak (Tasks 3, 4).
3. A slow phone downloading a large asset → backpressure, bounded memory on the server (Task 3).
4. A port number already in use on the phone → shown unavailable; the tapped port failing shows a clear message (Task 7).
5. Many parallel browser connections (asset bursts) → under the 32 cap, extra ones queue or fail cleanly, no deadlock (Tasks 3, 6).

---

### Task 1: Protocol

**Files:** Modify `src/fleet/proto.rs`. Test there.
**Produces:** `SessionInfo.ports: Vec<PortInfo>` (`PortInfo { port: u16, process: String }`, omitted when empty); `capability::{TUNNEL, TUNNEL_ANY_PORT}`; `server_capability::TUNNEL`; `Command::OpenTunnel { id: String, port: u16, any_port: bool }` (requires `TUNNEL`); `TunnelRequest { machine: String, port: u16, session_id: Option<String>, any_port: bool }`, `TunnelGrant { id: String, expires_in: u64 }`.
- [ ] Tests: `ports_omitted_when_empty_and_round_trip`; `open_tunnel_requires_tunnel_capability`; `old_session_json_has_no_ports`. Run → FAIL. Implement. Run → PASS; gates. Commit `feat(fleet): tunnel protocol`.

### Task 2: Port discovery on the agent

**Files:** Create `src/fleet/tunnel/discover.rs` (+ `src/fleet/tunnel/mod.rs`); modify the agent's listing/report to fill `ports`. Fixtures under `tests/fixtures/tunnel/` (made-up `lsof` and `/proc/net/tcp` text).
**Produces:** `pub fn parse_lsof(text: &str) -> Vec<Listener>`; `pub fn parse_proc_net_tcp(text: &str, inode_to_pid: &HashMap<u64,u32>) -> Vec<Listener>`; `Listener { port: u16, pid: u32, process: String, loopback_reachable: bool }`; `pub fn owned_ports(listeners: &[Listener], tree: &ProcTree, session_pid: u32, session_cwd: &Path, cwd_of: impl Fn(u32)->Option<PathBuf>) -> Vec<PortInfo>`; `pub async fn listeners() -> Vec<Listener>` (macOS `lsof -nP -iTCP -sTCP:LISTEN`, Linux `/proc`).
- Only binds on 127.0.0.1, ::1, 0.0.0.0, :: count. Run discovery only when `tunnel.enabled` and the machine has sessions.
- [ ] Tests: `lsof_lines_parse_to_listeners`; `proc_net_tcp_parses_loopback_and_any`; `remote_only_binds_are_ignored`; `descendant_process_owns_its_port`; `cwd_inside_session_folder_owns_port`; `unrelated_port_is_not_owned`. FAIL → implement → PASS; gates. Commit `feat(agent): discover the ports sessions listen on`.

### Task 3: Server pairing and splice

**Files:** `Cargo.toml` (axum `ws`); create `src/fleet/tunnel/splice.rs`, `src/fleet/server/tunnel.rs`; register routes in `src/fleet/server/routes.rs`; advertise `server_capability::TUNNEL` in the snapshot.
**Produces:** `POST /fleet/v1/tunnels` (view token) → `TunnelGrant` | 403 (port not owned, or `any_port` without `tunnel_any_port`) | 409 (machine lacks `tunnel`) | 429 (limit); `GET /fleet/v1/tunnels/{id}/view` (view token, ws); `GET /fleet/v1/tunnels/{id}/agent` (machine token of the named machine, ws). On view connect, queue `Command::OpenTunnel`; command result `ok:false` closes the view with the agent's message; unpaired after 30 s → close "the machine didn't answer". `pub async fn splice(a: WebSocket, b: WebSocket, ping: Duration, dead_after: Duration) -> SpliceStats`.
- [ ] Tests: `splice_copies_both_ways_unmodified`; `close_on_one_side_closes_the_other`; `slow_reader_applies_backpressure` (bounded); `unanswered_pings_close_after_dead_after`; `grant_refuses_unowned_port`; `grant_refuses_any_port_without_capability`; `agent_side_needs_that_machines_token`; `unknown_or_used_id_is_refused`; `limits_return_429`; `unpaired_view_closes_after_30s` (fake clock). FAIL → implement → PASS; gates. Commit `feat(server): tunnel pairing and splice`.

### Task 4: Agent tunnel client

**Files:** Create `src/fleet/tunnel/agent.rs`; config `[tunnel]` in `src/fleet/agent/config.rs`; handle `OpenTunnel` in `src/fleet/agent/runner.rs`; capabilities in `src/fleet/agent/report.rs`; `Cargo.toml` (tokio-tungstenite, rustls connector).
**Produces:** `pub async fn open(cfg: &AgentConfig, link: &Link, id: &str, port: u16, any_port: bool, owned: &[u16]) -> anyhow::Result<()>`: refuse unless `port ∈ owned` (fresh discovery) or (`any_port` && `cfg.tunnel.any_port`); TCP connect 127.0.0.1 then ::1 (error "nothing is listening on {port} on {machine}"); then dial the agent websocket with the agent's pinned TLS; pipe bytes; each tunnel its own task.
- [ ] Tests: `refuses_unowned_port_without_connecting` (Review Focus 1); `refuses_any_port_when_config_disallows`; `connect_refused_reports_a_clear_error`; `disabled_tunnel_config_advertises_nothing`; `tcp_close_closes_the_websocket` (Review Focus 2). FAIL → implement → PASS; gates. Commit `feat(agent): open tunnels to local ports`.

### Task 5: End-to-end through a scratch server

**Files:** `tests/it/tunnel.rs` (+ register in `tests/it/main.rs`).
- Scratch fleet server + agent on loopback; a local HTTP server that also upgrades `/ws` to an echo websocket; a test client acting as the app (POST grant, ws view).
- [ ] Tests: `http_get_and_post_round_trip_through_the_tunnel`; `websocket_upgrade_and_echo_through_the_tunnel`; `parallel_connections_under_the_limit` (Review Focus 5); `large_body_streams_with_bounded_memory` (Review Focus 3). FAIL → fix → PASS; gates. Commit `test(tunnel): end to end through a scratch fleet`.

### Task 6: App core — loopback listeners and tunnels

**Files:** `apps/mobile/gradle/libs.versions.toml` + core build (ktor-client-websockets); create `apps/mobile/core/src/commonMain/kotlin/dev/pooltime/core/tunnel/` (`TunnelClient.kt` common, `LoopbackForwarder.android.kt`); DTOs for `ports`, capabilities.
**Produces:** `class TunnelSession(machine: String, ports: List<Int>, primary: Int)` with `suspend fun start(): Map<Int, PortState>` (`Listening | Unavailable(reason)`), `fun stop()`; per accepted socket: grant → ws → pipe both ways; honours the server and machine capabilities.
- [ ] Tests (core): `starts_a_listener_per_port_on_loopback_only`; `taken_port_is_unavailable_not_remapped` (Review Focus 4); `each_connection_gets_its_own_grant_and_socket`; `stop_closes_listeners_and_sockets`; `no_tunnels_without_both_capabilities`. FAIL → implement → PASS. Commit `feat(app): loopback tunnel forwarder`.

### Task 7: App UI — Ports and the in-app browser

**Files:** `SessionDetailScreen.kt` (Ports chip row `5173 · node`), new `ui/.../screens/BrowserScreen.kt` (WebView reusing the file preview's setup; header "laptop · localhost:5173 via pooltime"; reload; error page for an unavailable primary port), navigation route, Android `network_security_config.xml` allowing cleartext only to `127.0.0.1`/`localhost`, "Open another port…" (only when machine has `tunnel_any_port`); background: stop after 10 min; `docs/mobile.md`.
- [ ] Tests (ui): `ports_chip_lists_session_ports`; `tapping_a_port_opens_the_browser_at_loopback`; `another_port_entry_only_with_any_port_capability`; `closing_the_browser_stops_the_tunnels`. FAIL → implement → PASS.
- [ ] Emulator check (own throwaway emulator only, never one another session uses, or a real phone) against a scratch server/agent and a host dev server with an HMR websocket: page loads, a form POSTs, editing a file hot-reloads. Screenshots to `.scratch/screens/tunnel-*`.
- [ ] Commit `feat(app): open session ports in the in-app browser`.

### Task 8: Docs

**Files:** `docs/fleet.md` (Tunnels: config, security, limits), `docs/remote-access.md` (reverse proxies such as Traefik pass websockets; idle timeouts), `CHANGELOG.md`.
- [ ] Commit `docs: port tunnels`.

## Suggested PRs

1. Tasks 1–5 (protocol, agent, server, e2e).
2. Tasks 6–8 (app + docs).
