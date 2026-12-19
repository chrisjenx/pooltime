# Fleet attach relay Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `pooltime view` opens remote sessions through the fleet server (view ⇄ server ⇄ agent websockets, agent-side
PTY running `claude attach`), with no ssh, falling back to ssh only for agents without the `attach` capability.

**Architecture:** The view runs a hidden helper `pooltime view attach-pty` where it ran `ssh`, inside the same local
PTY, so relay.rs is untouched apart from argv and spare handoff. The helper and the agent exchange binary frames
(terminal bytes) and JSON text frames (start/size/exit/error), spliced unmodified by the server's existing tunnel
pairing, extended with an `Attach` kind and its own routes, limits and faster pings.

**Tech Stack:** Rust, tokio, axum websockets (server), tokio-tungstenite (clients), libc PTYs, serde_json.

**Spec:** `docs/specs/2026-12-18-fleet-attach-relay.md`

## Global Constraints

- Gates before every commit: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`. No
  network in tests (loopback only).
- Public repo: no hostnames, IPs, usernames, emails, tokens or real session ids in code, tests or docs (use `mini-1`,
  `example.lan`, `/Users/me`).
- Never log session bytes, session ids or tokens. Log open/close with view name, machine, byte counts.
- Nothing a view sends becomes a shell word or argv on the agent except the job id resolved by the agent itself.
- Commits are conventional and end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Values pinned by the spec: attach limits 16 per view, 32 per machine (agent: 32 at once); attach ping 5 s, dead
  15 s; idle spare closed after 30 min; frames ≤ 1 MiB; output read chunk 16 KiB; TERM default `xterm-256color`,
  plain = `[A-Za-z0-9._+-]{1,64}`; reconnect backoff 0.2, 0.5, 1, 2, 4, 4… s, give up after 60 s; hangup = SIGHUP
  then SIGKILL after 2 s.

## Review Focus

1. A view sends a `start` for a session in another profile, a duplicate id, or an id with shell characters → `error`
   frame, nothing spawned (Task 3 `start_for_unknown_or_bad_session_is_refused`).
2. Typing right after open with Nagle on any leg → echo stays fast (Task 1 `accepted_sockets_have_nodelay`, Task 6
   `keystroke_echo_is_fast`).
3. The agent restarts mid-session → the helper reconnects and the new attach draws; keys typed while down are
   dropped (Task 4 `reconnects_after_the_agent_restarts`).
4. The view is killed mid-session → the keeper's Ctrl+Z still reaches `claude attach` through the helper (Task 5
   `keeper_key_reaches_remote_attach`).
5. Old agent without `attach` → view falls back to ssh; neither ssh target nor capability → clear status message
   (Task 5 `remote_launch_prefers_attach_then_ssh`).

---

### Task 1: Server — nodelay, attach pairing, routes, command, capability

**Files:**
- Modify: `src/fleet/server/mod.rs` (`serve`: `tcp.set_nodelay(true)` right after accept)
- Modify: `src/fleet/server/tunnel.rs` (pairing kind, per-kind limits, attach handlers)
- Modify: `src/fleet/server/routes.rs:131` (three routes)
- Modify: `src/fleet/server/registry.rs` (`attach_allowed`, `TunnelRefusal::NoAttach`)
- Modify: `src/fleet/proto.rs` (`capability::ATTACH = "attach"`, `AttachRequest`, `Command::OpenAttach { id }`,
  its capability mapping, serde round-trip test)
- Test: `src/fleet/server/tunnel.rs` unit tests, new `tests/it/attach.rs` (+ `mod attach;` in `tests/it/main.rs`)

**Interfaces:**
- Produces: `proto::AttachRequest { machine: String }`; `Command::OpenAttach { id: String }` (cap `attach`);
  `capability::ATTACH`; routes `POST /fleet/v1/attach` → `TunnelGrant`, `GET /fleet/v1/attach/{id}/view`,
  `GET /fleet/v1/attach/{id}/agent`; consts in `tunnel.rs`: `ATTACH_PER_VIEW = 16`, `ATTACH_PER_MACHINE = 32`,
  `ATTACH_PING = 5s`, `ATTACH_DEAD_AFTER = 15s`.
- `Tunnels::grant` takes a `Kind` (`Kind::Port { port, any_port }` | `Kind::Attach`) instead of `port, any_port`;
  limits count only grants of the same kind (Port keeps `PER_VIEW`/`PER_MACHINE`). `Claimed` carries `kind`.

- [ ] **Step 1: Failing tests**
  - unit `attach_limits_are_separate_from_port_tunnels`: 32 port grants for view `phone` then an attach grant for
    `phone` succeeds; 16 attach grants then the 17th is `Err(Limit::View)`; 32 attach grants to `laptop` from
    several views then `Err(Limit::Machine)`.
  - unit `claim_reports_kind`: an attach grant's `claim_view` has `kind == Kind::Attach`.
  - proto `open_attach_round_trips_and_needs_attach_capability`.
  - it `attach_grant_refusals`: unknown machine → 404; offline → 409; machine without `attach` cap → 409 with
    "does not open sessions"; internal token → 403; ok → 200 with 32-hex id.
  - it `attach_pairs_view_and_agent`: view ws to `/attach/{id}/view`, a fake agent polls commands, sees
    `open_attach` with that id, dials `/attach/{id}/agent` with its machine token; a text frame and a binary frame
    pass each way unmodified.
  - it `accepted_sockets_have_nodelay`: connect a raw TCP socket to the scratch server and assert, via a
    test-only accessor (`fleet::server::last_accept_nodelay()` behind `#[cfg(any(test, feature = "test-hooks"))]`,
    or by unit-testing a small `fn accept_tuned(tcp: &TcpStream)` helper that sets nodelay), that nodelay is set.
    Prefer the helper unit test: `accept_tuned_sets_nodelay` with a loopback pair, `tcp.nodelay() == true`.
- [ ] **Step 2: Run, expect failures** — `cargo test attach -- --nocapture`, `cargo test --test it attach`.
- [ ] **Step 3: Implement.** `attach_create` mirrors `create` (internal token refused, `attach_allowed` checks known,
  online, `attach` cap). `attach_view` mirrors `view` but queues `Command::OpenAttach { id }` and splices with
  `ATTACH_PING`/`ATTACH_DEAD_AFTER`; logs `attach open`/`attach closed` with view, machine, byte counts. Share the
  pairing body with `view_side` via a parameter (command + ping/dead + log label) rather than copying it.
- [ ] **Step 4: Run, expect pass**; run full gates.
- [ ] **Step 5: Commit** `feat(fleet): the server pairs attach streams to a machine, with nodelay on its sockets`

### Task 2: Shared attach protocol and PTY module

**Files:**
- Create: `src/fleet/attach/mod.rs`, `src/fleet/attach/frame.rs`, `src/fleet/attach/pty.rs`
- Modify: `src/fleet/mod.rs` (`pub mod attach;`), `src/fleet/view/relay.rs` (use `attach::pty::{open_pty, spawn}`
  in place of its private copies; behavior unchanged)

**Interfaces:**
- Produces (`frame.rs`):
  `enum Control { Start { session: String, cols: u16, rows: u16, term: String }, Size { cols: u16, rows: u16 },
  Exit { code: i32 }, Error { message: String }, Other }` with `#[serde(tag = "t", rename_all = "snake_case")]`,
  unknown `t` → `Other`; `fn plain_term(t: &str) -> &str` (returns `t` when plain else `"xterm-256color"`);
  `fn plain_session_id(s: &str) -> bool` (`[A-Za-z0-9-]{1,64}`).
- Produces (`pty.rs`): `fn open_pty(size: Option<libc::winsize>) -> io::Result<(OwnedFd, OwnedFd)>`;
  `fn spawn_in_pty(cmd: &mut std::process::Command, slave: OwnedFd) -> io::Result<Child>` (setsid + controlling
  tty, stdio = slave, close-on-exec handling as relay does today); `fn set_size(master: RawFd, cols: u16, rows: u16)`;
  `fn winsize(cols: u16, rows: u16) -> libc::winsize`.

- [ ] **Step 1: Failing tests** in `frame.rs`/`pty.rs`: `control_json_shapes` (exact JSON of each variant, e.g.
  `{"t":"size","cols":80,"rows":24}`), `unknown_t_is_other`, `plain_term_falls_back` (`"xterm;rm"` →
  `xterm-256color`, 65 chars → fallback, `screen-256color` kept), `session_id_must_be_plain` (`../x`, `a b`, empty,
  65 chars refused); `pty_child_sees_its_size_and_tty` (spawn `sh -c 'stty size; tty -s && echo tty'` in a 30×100
  PTY, read `30 100` and `tty`).
- [ ] **Step 2: Run, expect failures.**
- [ ] **Step 3: Implement**; move relay.rs's `open_pty`/`spawn` bodies into `pty.rs` and call them from relay.rs.
- [ ] **Step 4: Run, expect pass** — including all existing relay tests unchanged.
- [ ] **Step 5: Commit** `refactor(fleet): share PTY spawning and add the attach frame protocol`

### Task 3: Agent — open attach, resolve the session, run `claude attach` in a PTY

**Files:**
- Create: `src/fleet/attach/host.rs` (the agent's attach task)
- Modify: `src/fleet/agent/config.rs` (`[attach] enabled = true` default, `AttachConfig`, skip when default)
- Modify: `src/fleet/agent/report.rs:91` (push `capability::ATTACH` when enabled)
- Modify: `src/fleet/agent/runner.rs` (`Link` gets `attaches: TunnelLimit::new(32)`; `Command::OpenAttach` arm;
  the sync-dispatch `bail!` list)
- Modify: `src/fleet/agent/profiles.rs` (`pub async fn session(&self, session_id: &str) ->
  anyhow::Result<(SessionInfo, ProfileCli)>`: last good listings first, else one `list()`, refusing duplicates as
  `route` does)
- Test: unit tests in `host.rs`; `tests/it/attach.rs` with the real agent and a fake Claude Code

**Interfaces:**
- Consumes: Task 1 routes/command, Task 2 `Control`, `pty::*`, `tunnel::client::Dialer`.
- Produces: `pub async fn host::run(ws: Ws, profiles: Arc<ProfileSet>, place: OwnedSemaphorePermit)`;
  `fn host::attach_command(cli: &ClaudeCli, job_id: &str, cwd: &Path, term: &str) -> std::process::Command`
  (argv + `attach` + job, `envs(cli.env)`, `TERM`, cwd falling back to home when missing; no shell).

- [ ] **Step 1: Failing tests**
  - unit `attach_command_has_no_shell_and_its_profile_env`: argv `[claude-wrapper, attach, <job>]`, env has the
    profile's `CLAUDE_CONFIG_DIR`, `TERM=screen-256color` when asked, cwd falls back to home for a missing folder.
  - unit `session_lookup_refuses_bad_job_ids` (listing row with job id `a;b` → error).
  - it (rig from `tests/it/tunnel.rs`, fake claude gains an `attach)` arm that prints
    `argv=$* cwd=$PWD term=$TERM size=$(stty size)` then echoes stdin lines as `got:<line>` and exits 3 on `q`):
    - `attach_runs_the_sessions_own_command`: grant + view ws + `start` (cols 100 rows 30, term
      `screen-256color`) → output contains `argv=attach aaaa1111`, `term=screen-256color`, `size=30 100`;
      send `hi\r` → `got:hi`; send `{"t":"size","cols":120,"rows":40}` then a line that triggers `stty size` →
      `40 120`; send `q\r` → text frame `{"t":"exit","code":3}` then close.
    - `start_for_unknown_or_bad_session_is_refused`: `start` with an unknown id → `error` frame mentioning
      "unknown session", nothing spawned (fake claude writes a marker file on `attach`; assert absent).
    - `attach_off_in_config_is_refused`: `[attach] enabled = false` → the agent doesn't report `attach`; grant → 409.
    - `link_loss_hangs_up_the_child`: close the view ws mid-session → the fake's `trap 'echo hup > $FAKE_DIR/hup' HUP`
      file appears within 3 s.
- [ ] **Step 2: Run, expect failures.**
- [ ] **Step 3: Implement.** `host::run`: wait up to 30 min for `Start` (binary frames before it are dropped; any
  other text ignored); validate id; resolve; spawn; two blocking threads bridge the PTY master to the ws via
  `tokio::sync::mpsc` (reads up to 16 KiB → one binary frame each, sent at once); `Size` → `pty::set_size`; child
  exit → `Exit{code}` (signal → 128+sig) then close; ws closed or silent 15 s → SIGHUP, wait 2 s, SIGKILL, reap.
  Log `attach started`/`attach ended` with machine and duration only.
- [ ] **Step 4: Run, expect pass**; gates.
- [ ] **Step 5: Commit** `feat(fleet): agents open their sessions' claude attach for a view, with no ssh`

### Task 4: View helper `pooltime view attach-pty`

**Files:**
- Create: `src/fleet/view/attach_pty.rs`
- Modify: `src/cli/view.rs` (hidden `ViewCmd::AttachPty { machine: String, session: Option<String>, spare: bool }`,
  `#[command(hide = true)]`, `--session` xor `--spare`, dispatched before the TUI)
- Modify: `src/fleet/view/client.rs` (`Client::attach_grant(&self, machine: &str) -> anyhow::Result<TunnelGrant>`)
- Test: unit tests in `attach_pty.rs`; `tests/it/attach.rs` (helper run as the built binary in a PTY:
  `env!("CARGO_BIN_EXE_pooltime")`, `POOLTIME_HOME` scratch with `view.toml`)

**Interfaces:**
- Consumes: Task 1 routes, Task 2 `Control`/`plain_session_id`, `ViewConfig::load`, `Dialer`.
- Produces: `pub async fn run(cfg: ViewConfig, machine: &str, session: Option<&str>) -> anyhow::Result<i32>`
  (None = spare); `fn backoff(attempt: u32) -> Duration` (0.2, 0.5, 1, 2, 4, 4… s); exit codes: the session's
  code; 1 on `error` (message printed as the last line, `\r\n`-terminated); 1 after giving up reconnecting
  ("lost the connection to <machine>").

- [ ] **Step 1: Failing tests**
  - unit `backoff_schedule` (attempts 0..7 → 200ms, 500ms, 1s, 2s, 4s, 4s, 4s).
  - unit `spare_line_must_be_a_plain_id` (`"abc-123\n"` ok; `"a b\n"`, `"\x1b[A\n"` refused).
  - it `helper_relays_a_session` (Task 3's rig + helper in a PTY): output shows `argv=attach aaaa1111`; typing
    `hi\r` shows `got:hi`; resizing the outer PTY (TIOCSWINSZ + SIGWINCH to the helper) then asking `stty size`
    shows the new size; `q\r` → helper exits 3.
  - it `helper_spare_waits_for_its_session`: `--spare`, wait 500 ms, write `<session id>\n` → same as above.
  - it `helper_shows_an_error_and_exits_1` for an unknown session.
  - it `reconnects_after_the_agent_restarts`: stop the rig's agent mid-session, start a new one; the helper is still
    running and the second `attach` output (`argv=attach …` again) appears; a line typed while the agent was down
    never shows as `got:`.
- [ ] **Step 2: Run, expect failures.**
- [ ] **Step 3: Implement.** Load `view.toml` (token never in argv); set stdin raw/no-echo first (tcgetattr/cfmakeraw,
  restored on exit); `--spare` dials first then reads one line; stdin reader thread → channel → one binary frame per
  read; SIGWINCH (signal-hook or `tokio::signal::unix`) → `Size`; binary frames → stdout `write_all` + flush per
  frame; reconnect loop per spec, dropping stdin bytes while disconnected; treat 15 s of silence (no frame, no ping)
  as lost.
- [ ] **Step 4: Run, expect pass**; gates.
- [ ] **Step 5: Commit** `feat(view): attach-pty relays a session through the fleet server and reconnects`

### Task 5: View wiring — choose attach over ssh, spares

**Files:**
- Modify: `src/fleet/view/relay.rs` (`pub fn attach_argv(exe: &Path, machine: &str, session: Option<&str>) ->
  Vec<String>`; `Spare` keeps a `Handoff` (`Handoff::Ssh` writes `"{cwd}\n{job}\n"`, `Handoff::Attach` writes
  `"{session_id}\n"`); `keep_spares` takes `&[SpareWant]` with `{ key: String, argv: Vec<String>, handoff:
  Handoff }`; `take_spare(key)`; `Spare::start(size, cwd, job_id, session_id)` picks per handoff)
- Modify: `src/fleet/view/mod.rs` (`warm_machines`, `attach_session`: local → `local_argv`; remote with `attach` cap
  → `attach_argv`; else ssh as today; spares/warm_ssh accordingly)
- Test: relay.rs unit tests; `src/fleet/view/tests.rs`

**Interfaces:**
- Consumes: Task 4 CLI shape (`pooltime view attach-pty --machine M --session S | --spare`).
- Produces: `fn remote_launch(m: &MachineInfo, s: &FleetSession, local: bool, exe: &Path) -> Result<Vec<String>,
  &'static str>` in `view/mod.rs` (pure, testable).

- [ ] **Step 1: Failing tests**
  - `remote_launch_prefers_attach_then_ssh`: machine with `attach` cap and ssh → attach argv
    (`[exe, view, attach-pty, --machine, mini-1, --session, <sid>]`); without cap but ssh → ssh argv as today;
    neither → `Err("it reports no ssh target …")`; local → `local_argv`.
  - `attach_spare_hands_over_the_session_id`: a `Spare` running `sh -c 'stty -echo; read l; echo got:$l'` with
    `Handoff::Attach` started for session `s-1` prints `got:s-1`; with `Handoff::Ssh` the existing behavior holds.
  - `keeper_key_reaches_remote_attach`: relay with child = `sh -c 'stty raw -echo; od -An -c'` replaced by a helper
    stand-in that forwards stdin to a file; kill the relay's input; the file gets `\032` (Ctrl+Z) — reuse the
    existing keeper test pattern with the new argv shape.
- [ ] **Step 2: Run, expect failures.**
- [ ] **Step 3: Implement**; spares for attach machines keyed `attach\n{machine}`; `warm_ssh` only for ssh-launched
  machines; status text unchanged for errors.
- [ ] **Step 4: Run, expect pass**; gates.
- [ ] **Step 5: Commit** `feat(view): open remote sessions through the fleet server, ssh only for older agents`

### Task 6: Latency guard, docs, end-to-end

**Files:**
- Modify: `tests/it/attach.rs` (`keystroke_echo_is_fast`)
- Modify: `docs/fleet.md`, `docs/fleet-rollout.md` (opening sessions no longer needs ssh; `[attach] enabled`;
  `--ssh` only for older agents and `pooltime fleet onboard`)

- [ ] **Step 1:** `keystroke_echo_is_fast`: through the rig (server + agent + fake attach that echoes bytes raw via
  `stty raw -echo; cat`), send 200 one-byte frames one at a time, waiting for each echo; assert the median < 10 ms and
  p95 < 25 ms on loopback. Must fail if nodelay is removed from `serve` (check once by hand, note it in the commit).
- [ ] **Step 2:** Docs updated; `cargo test --test it docs` passes.
- [ ] **Step 3: End-to-end (manual, before rollout):** scratch `POOLTIME_HOME`s on this machine — a private fleet
  server (`pooltime server` with fleet on a free loopback port), an agent joined to it serving a scratch Claude Code
  profile with a real background session, and a view joined to it. Open the session in `pooltime view` with
  `POOLTIME_VIEW_LOG`; check typing, resize, Ctrl+], `←` leave, agent restart and server restart mid-session; measure
  open and echo times, against ssh to the same machine. The live fleet server, pool and profiles are not touched; if a real session can only come from a live profile,
  ask the owner before pointing the scratch agent at it.
- [ ] **Step 4:** Gates; commit `docs(fleet): opening sessions goes through the fleet server`; push; PR
  `feat(fleet): open fleet sessions through the server, no ssh needed`; merge on green CI.
