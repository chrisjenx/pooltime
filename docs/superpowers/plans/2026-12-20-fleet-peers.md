# Fleet Peers Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Sessions on other fleet machines appear in Claude Code's own `ListAgents`/`SendMessage`
as local peers (stand-in processes), messages relay through the fleet server, and sessions can
start fleet sessions through a `fleet_start` MCP tool.

**Architecture:** Each agent exports its live real sessions (read from `<config>/sessions/`) in
its report; the server computes a per-machine peer snapshot and pushes it as a `Peers` command;
the agent runs one `pooltime agent peer` child per remote peer. A message a stand-in receives is
POSTed to `/fleet/v1/peers/send`, queued to the target machine as `PeerDeliver`, rewritten there
to come `from` a stand-in for the sender, and written to the real session's socket by that
stand-in.

**Tech Stack:** Rust, tokio, axum, serde_json, existing fleet registry/long-poll.

**Spec:** `docs/superpowers/specs/2026-12-20-fleet-peers-design.md` (read it fully; its
"Verified facts" are the protocol reference; the two "builder check" sections override earlier
text where they differ).

## Global Constraints

- Gates before every commit: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`. No network in tests.
- Public repo: no hostnames, IPs, usernames, emails, session ids in code/tests/docs; placeholders (`mini-1`, `laptop`, `/Users/me`, `example.com`).
- Never touch `~/.claude-work`, `~/.claude`, `~/.claude-personal` in tests or manual checks; sandbox `CLAUDE_CONFIG_DIR` only.
- macOS only: the feature is off when `std::env::consts::OS != "macos"` (entry `pidDomain: "darwin"`).
- Claude Code version gate: ≥ `2.1.353`.
- Stand-in display name: `"<remote name> (<machine>)"`; remote name empty → first 8 chars of the session id.
- Stand-in entry marker: `"pooltimePeer": {"machine": "<m>", "v": 1}`; `peerFeatures: []`; `unwatched: true`; `cwd` = remote cwd verbatim.
- Limits: inbound line ≤ 1 MiB; route body 2 MiB; ≤ 64 stand-ins per profile; ≤ 16 concurrent stand-in connections; stand-in removal grace 15 s; target live-entry wait 20 s; server recent-session memory 30 s; route waits 75 s for the result; relay rate limit per sending machine: burst 30, refill 2/s; msg_id dedup LRU 1024 / 10 min; failure notice ≤ 1 per (sender, target) per 5 min; `fleet_start` ≤ 3/min and ≤ 20/h per machine, ≤ 8 running fleet-started sessions fleet-wide.
- Peer messages never count as owner activity and never trigger assistant/push paths, except that "needs input" still pushes.
- Conventional-commit messages; end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. A machine with two profiles both peered: stand-ins for profile A never land in profile B's `sessions/` (test in Task 6 asserts per-profile isolation).
2. Agent restarts with stand-ins still on disk from a SIGKILL'd child: start-up cleanup removes entries, keys and sockets before spawning (Task 5).
3. A remote session renamed to a name containing `"` `<` `&`: the display name in the entry is raw JSON-escaped, and `from-name` in the rewritten line is XML-escaped (Task 3 test).
4. The server restarts while agents keep running: `rev` is a content hash, agents report `peers_rev`, nothing duplicates or goes missing (Task 7 test).
5. Two quick messages to one target arrive in order even though commands run in parallel (Task 6 test).

---

## File map

- `src/fleet/proto.rs` — new types and commands (Task 1).
- `src/fleet/peers/mod.rs` (new module, shared by agent + stand-in): `entry.rs` (entry/key files, live-entry reader), `line.rs` (message parse/rewrite/notice), `standin.rs` (the child process loop) — Tasks 2–4.
- `src/fleet/agent/peers.rs` (new): `PeerManager` — Tasks 5–6.
- `src/fleet/agent/{config,report,runner,watch,profiles,doctor}.rs`, `src/cli/agent.rs` — wiring, Task 7.
- `src/fleet/agent/peer_settings.rs` (new): `crossSessionInbound` writer — Task 8.
- `src/fleet/server/peers.rs` (new): snapshot, recent memory, rate limiter, send validation; `src/fleet/server/routes.rs`, `registry.rs` — Task 9.
- `src/fleet/claude/prs.rs` (turn origin), `src/fleet/server/push/watch.rs` — Task 10.
- `src/fleet/server/routes/fleet_mcp.rs` (new), `src/fleet/agent/mcp.rs` — Task 11.
- `src/fleet/agent/peers_fleet_tests.rs`: multi-machine harness — Task 12.
- `docs/fleet.md`, `docs/spikes.md` — Task 13.

---

### Task 1: Protocol types

**Files:** Modify `src/fleet/proto.rs`.

**Interfaces — Produces:**
```rust
pub mod capability { pub const PEERS: &str = "peers"; pub const PEERS_INBOUND: &str = "peers_inbound"; pub const PEERS_STARTS: &str = "peers_starts"; }
/// One live session a machine exports as a peer (socket path never leaves the machine).
pub struct PeerEntry { pub profile: String, pub session_id: String, pub job_id: String, pub name: String,
    pub status: String, pub kind: String, pub cwd: String, pub started_at: Option<u64> }
/// A peer on another machine, as the server sends it.
pub struct RemotePeer { pub machine: String, #[serde(flatten)] pub entry: PeerEntry }
// MachineReport gains (both serde(default, skip_serializing_if)):
pub peers: Vec<PeerEntry>,
pub peers_rev: Option<String>,
// SessionInfo gains: #[serde(skip_serializing_if = "Option::is_none")] pub turn_origin: Option<String>,  // "peer" | "human"
// Command gains:
Peers { rev: String, peers: Vec<RemotePeer> },
PeerDeliver { profile: String, to_session: String, from_machine: String, from_session: String,
    from_name: String, hop: u32, line: String },
// Command::capability(): Peers | PeerDeliver => Some(capability::PEERS)
```
All structs: `#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)] #[serde(default)]`.

- [ ] **Step 1: Tests** in proto's test module: `peer_commands_round_trip` (serialize/deserialize `Peers` and `PeerDeliver`, equal), `peer_commands_need_the_peers_capability`, `older_report_without_peers_parses` (JSON without `peers`/`peers_rev` → empty/None), `remote_peer_flattens_entry` (JSON has `machine` and `session_id` at top level).
- [ ] **Step 2:** Run `cargo test -p pooltime proto::` → FAIL (types missing).
- [ ] **Step 3:** Add the types; fix every exhaustive `match` on `Command` the compiler flags (runner `session_of`/`session_of_mut`/`changes_sessions`/`kind_of`/`target_of`, server `mod.rs` read list): `Peers`/`PeerDeliver` have no session for routing, don't change sessions, kind `"peers"`/`"peer_deliver"`. Agent `handle` returns the existing "unsupported" error for them until Task 7.
- [ ] **Step 4:** Gates pass.
- [ ] **Step 5:** Commit `feat(fleet): peer protocol types`.

### Task 2: Stand-in entry files and the live-entry reader

**Files:** Create `src/fleet/peers/mod.rs`, `src/fleet/peers/entry.rs`; register `pub mod peers;` in `src/fleet/mod.rs`.

**Interfaces — Produces:**
```rust
pub const PEER_PROTOCOL: u64 = 1;
pub const MIN_CLAUDE_VERSION: &str = "2.1.353";
/// `ps -o lstart= -p PID` with TZ=UTC, trimmed. Err when the pid is gone.
pub fn proc_start(pid: u32) -> anyhow::Result<String>;
pub fn key_file_name(pid: u32, proc_start: &str) -> String;           // "<pid>.<sha256 hex>.key"
pub struct StandIn { pub pid: u32, pub proc_start: String, pub socket: PathBuf, pub machine: String,
    pub remote: PeerEntry /* from proto */, pub template: EntryTemplate }
/// Fields copied from a real local entry (kind, entrypoint, version, peerProtocol, pidDomain).
pub struct EntryTemplate { pub version: String, pub entrypoint: String, pub pid_domain: String }
impl StandIn { pub fn entry_json(&self, now_ms: u64, name_since: u64, status_since: u64) -> serde_json::Value;
    pub fn display_name(&self) -> String; }
/// Write key (0600, create_new) then `<pid>.json` (temp + rename, 0600).
pub fn write_files(sessions_dir: &Path, s: &StandIn, entry: &serde_json::Value) -> anyhow::Result<()>;
pub fn remove_files(sessions_dir: &Path, pid: u32);                    // entry, every `<pid>.*.key`; best effort
/// A real (not stand-in) live session entry.
pub struct LiveEntry { pub pid: u32, pub session_id: String, pub job_id: String, pub name: String,
    pub status: String, pub kind: String, pub cwd: String, pub started_at: Option<u64>,
    pub socket: PathBuf, pub peer_protocol: Option<u64>, pub version: Option<String>,
    pub entrypoint: Option<String>, pub pid_domain: Option<String> }
/// Reads `<dir>/<pid>.json` only; skips marker entries, `skip_pids`, dead pids (kill(pid,0)),
/// `procStart` != proc_start(pid), sockets not under a dir named `cc-socks` or `cc-socks-<n>`.
/// `proc_start_of` is injectable for tests.
pub fn read_live(dir: &Path, skip_pids: &HashSet<u32>, proc_start_of: &dyn Fn(u32) -> Option<String>) -> Vec<LiveEntry>;
/// Every `<pid>.json` carrying the marker: (pid, entry path).
pub fn marked_entries(dir: &Path) -> Vec<(u32, PathBuf)>;
pub fn template_from(live: &[LiveEntry]) -> EntryTemplate;            // falls back to verified constants
```

- [ ] **Step 1: Tests:** `entry_has_every_verified_field` (keys exactly fact 3's list + `pooltimePeer`, `peerFeatures == []`, `unwatched == true`, `name == "fix ci (mini-1)"`); `display_name_falls_back_to_short_id`; `key_file_is_0600_and_named_by_sha256_of_proc_start`; `read_live_skips_marked_dead_mismatched_and_foreign_sockets` (temp dir with 5 entries; uses own pid `std::process::id()` as the live pid and an injected `proc_start_of`); `remove_files_removes_entry_and_keys`; `proc_start_of_self_matches_ps_format` (regex `^[A-Z][a-z]{2} [A-Z][a-z]{2} [ 0-9]\d \d\d:\d\d:\d\d \d{4}$`, `#[cfg(target_os = "macos")]`).
- [ ] **Step 2:** Run `cargo test peers::entry` → FAIL.
- [ ] **Step 3:** Implement. `proc_start` runs `/bin/ps -o lstart= -p PID` with env cleared except `TZ=UTC`, `PATH=/bin:/usr/bin`.
- [ ] **Step 4:** Gates pass. **Step 5:** Commit `feat(fleet): peer entry files`.

### Task 3: Message line parse, rewrite, notice

**Files:** Create `src/fleet/peers/line.rs`.

**Interfaces — Produces:**
```rust
pub struct PeerLine { pub msg_id: String, pub from: String /* "uds:/…sock" */, pub from_mode: Option<String>, pub value: serde_json::Value }
/// Accepts only: JSON object, msgV == 1, type == "user", message.content a string starting with
/// `<cross-session-message ` whose opening tag has from="uds:…", and top-level from == that value.
pub fn parse(line: &str) -> anyhow::Result<PeerLine>;
/// Replaces top-level `from`, the opening tag's `from="…"` and `from-name="…"` (XML-escaped);
/// every other byte of content (hop-chain, from-mode, body) and every other field unchanged.
/// Returns one line without the trailing newline.
pub fn rewrite(p: &PeerLine, new_sock: &Path, new_name: &str) -> anyhow::Result<String>;
/// A fresh message (new uuid msg_id, msgV 1, priority "next", no config_dir_id) from `from_sock`.
pub fn notice(from_sock: &Path, from_name: &str, from_mode: &str, text: &str) -> String;
pub fn socket_of(from: &str) -> Option<PathBuf>;                        // strips "uds:"
```

- [ ] **Step 1: Tests** using the spec's fact-5 line (with and without `hop-chain`): `parses_a_claude_code_line`; `rejects_other_shapes` (msgV 2, type "assistant", content array, mismatched from, no tag); `rewrite_changes_only_from_and_name` (assert `hop-chain`, `from-mode`, body, `msg_id`, `config_dir_id`, `priority` equal; `from == "uds:/tmp/cc-socks/42.sock"` in both places); `rewrite_escapes_names` (`a "b" <c> & d (mini-1)` → `a &quot;b&quot; &lt;c&gt; &amp; d (mini-1)` in the tag); `notice_parses_back` (`parse(notice(..))` ok, body ends with `this is an automatic notice, don't reply`—the caller supplies text; test passes it).
- [ ] **Step 2:** FAIL. **Step 3:** Implement (attribute replacement on the opening tag only, up to its first `>`). **Step 4:** Gates. **Step 5:** Commit `feat(fleet): peer message rewrite`.

### Task 4: The stand-in process (`pooltime agent peer`)

**Files:** Create `src/fleet/peers/standin.rs`; modify `src/cli/agent.rs` (hidden subcommand handled before config load, next to `Header`).

**Interfaces:**
- Consumes: Task 2 (`StandIn`, `write_files`, `remove_files`, `proc_start`), Task 1 `PeerEntry`.
- Produces:
```rust
// CLI: pooltime agent peer --sessions-dir DIR --sock-dir DIR   (hidden). Reads the first stdin line as Init.
#[derive(Serialize, Deserialize)] #[serde(rename_all = "snake_case")]
pub enum ToChild { Init { machine: String, remote: PeerEntry, template: EntryTemplate },
    Update { name: String, status: String }, Deliver { id: u64, socket: PathBuf, line: String }, Stop {} }
#[derive(Serialize, Deserialize)] #[serde(rename_all = "snake_case")]
pub enum FromChild { Ready { pid: u32, socket: PathBuf }, Inbound { line: String },
    Delivered { id: u64, ok: bool, error: Option<String> } }
/// The loop; generic over I/O so tests drive it in-process.
pub async fn run<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin>(sessions_dir: &Path, sock_dir: &Path, input: R, output: W) -> anyhow::Result<()>;
/// The real local entries' socket dir, else /tmp/cc-socks (create 0700; refuse if not owned by
/// us or mode & 0o022 != 0).
pub fn sock_dir(live: &[LiveEntry]) -> anyhow::Result<PathBuf>;
```
Behaviour per spec "Stand-in process": bind `<sock_dir>/<pid>.sock` 0600 before writing files; ignore empty connections; read ≤ 1 MiB + newline per connection (longer → drop, log to stderr); ≤ 16 concurrent connections (semaphore); `Deliver` connects with 5 s timeout, writes `line + "\n"`, closes; on stdin EOF/`Stop`/SIGTERM remove files + socket and exit 0.

- [ ] **Step 1: Tests** (`#[cfg(unix)]`, short temp dirs under `/tmp/ptp-<rand>` because of the 104-byte socket path limit): `child_publishes_entry_and_reports_ready`; `inbound_lines_are_forwarded_and_probes_ignored` (connect+close, then connect+write line); `oversized_line_is_dropped`; `deliver_writes_one_line_to_the_target_socket` (target = test listener); `update_rewrites_name_and_status_and_bumps_since_fields`; `eof_removes_files_and_socket`; `sock_dir_prefers_live_entries_dir_and_refuses_world_writable`.
- [ ] **Step 2:** FAIL. **Step 3:** Implement `run` and the CLI arm (`tokio::io::stdin/stdout`). **Step 4:** Gates. **Step 5:** Commit `feat(fleet): stand-in peer process`.

### Task 5: PeerManager core — registry, snapshot apply, start-up cleanup

**Files:** Create `src/fleet/agent/peers.rs`.

**Interfaces:**
- Consumes: Tasks 1, 2, 4.
- Produces:
```rust
/// Spawns stand-in children; the real one runs `<current_exe> agent peer …` with piped stdio,
/// process_group(0); tests use a fake that runs `standin::run` on in-memory pipes.
#[async_trait] pub trait Spawner: Send + Sync { async fn spawn(&self, sessions_dir: &Path, sock_dir: &Path, init: ToChild) -> anyhow::Result<ChildHandle>; }
pub struct ChildHandle { pub pid: u32, pub socket: PathBuf, pub tx: mpsc::Sender<ToChild>, pub events: mpsc::Receiver<FromChild> }
pub struct PeerProfile { pub id: String, pub sessions_dir: PathBuf }
pub struct PeerManager { /* profiles, spawner, registry: HashMap<(String,String,String), Child>, pids, state_file, grace */ }
impl PeerManager {
    pub fn new(profiles: Vec<PeerProfile>, spawner: Arc<dyn Spawner>, state_file: PathBuf) -> Self;
    /// SIGTERM `pooltime agent peer` pids from state_file / marked entries (check argv via `ps -o command=`), then remove their files and sockets.
    pub async fn cleanup_on_start(&mut self) -> anyhow::Result<usize>;
    /// Apply a `Peers` snapshot at `now`: spawn missing (cap 64/profile, newest `started_at` first,
    /// skipping ids that are live local sessions), Update changed name/status, stop ones missing for ≥ 15 s.
    pub async fn apply(&mut self, rev: &str, peers: &[RemotePeer], now: Instant) -> anyhow::Result<()>;
    pub fn applied_rev(&self) -> Option<String>;
    pub fn standin_pids(&self) -> HashSet<u32>;
    /// Live real entries per profile, minus stand-ins (for the report).
    pub fn export(&self) -> Vec<PeerEntry>;
}
```
`state_file` = `<fleet dir>/peers.json` `{ "pids": [..] }`, rewritten on every spawn/stop.

- [ ] **Step 1: Tests** (fake spawner): `apply_spawns_one_child_per_remote_peer_in_its_profile` (2 profiles; assert each entry file lands only in its own profile dir); `apply_updates_name_and_status_in_place`; `removed_peer_survives_the_grace_then_stops` (now+14 s kept, now+16 s gone); `cap_keeps_the_64_newest`; `never_publishes_a_live_local_session_id`; `cleanup_removes_marked_entries_and_sockets`; `export_skips_own_standins`; `applied_rev_is_none_until_first_apply`.
- [ ] **Step 2:** FAIL. **Step 3:** Implement. **Step 4:** Gates. **Step 5:** Commit `feat(fleet): peer manager`.

### Task 6: PeerManager messaging — inbound, deliver, notices

**Files:** Modify `src/fleet/agent/peers.rs`.

**Interfaces:**
- Consumes: Tasks 3, 5.
- Produces:
```rust
pub struct SendRequest { pub profile: String, pub to_machine: String, pub to_session: String, pub from_session: String, pub line: String }
#[async_trait] pub trait Relay: Send + Sync {
    /// POST /fleet/v1/peers/send; Ok(()) delivered, Err(RelayError).
    async fn send(&self, req: SendRequest) -> Result<(), RelayError>; }
pub enum RelayError { UnknownSender, Refused(String), Timeout, Unreachable(String) }
impl PeerManager {
    /// A line a stand-in got. Sender must be a real live local session of the stand-in's profile
    /// whose socket == line.from; else drop (log). UnknownSender → caller re-reports and retries once after 3 s.
    pub async fn on_inbound(&self, standin_key: &(String,String,String), line: &str, relay: &dyn Relay) -> InboundOutcome;
    /// Handle `Command::PeerDeliver`: hop == 1, profile peered, msg_id dedup, target live (wait ≤ 20 s,
    /// polling the sessions dir every 500 ms), stand-in for the sender (spawn on demand), rewrite, deliver
    /// through it; serialised per (profile, to_session). Never relays onward.
    pub async fn deliver(&self, cmd: &PeerDeliverArgs) -> anyhow::Result<()>;
}
pub enum InboundOutcome { Sent, Dropped(&'static str), Failed { notice_sent: bool } }
```
Notice text: `[pooltime] message to <display name> not delivered: <reason>. This is an automatic notice, don't reply.`; timeout reason: `not confirmed within 75 s; it may still arrive, don't resend`. Notice `from_mode` = the failed line's `from-mode` (default `"bypass"`). Rate cap 1 per (sender session, stand-in key) per 5 min.

- [ ] **Step 1: Tests:** `inbound_from_a_real_session_is_relayed_with_its_session_id`; `inbound_from_a_standin_socket_is_dropped`; `inbound_from_unknown_socket_is_dropped`; `failed_relay_sends_one_notice_per_five_minutes`; `deliver_rewrites_from_to_the_sender_standin` (assert the target socket got a line whose `from` is the S' socket and `hop-chain` kept); `deliver_spawns_sender_standin_on_demand`; `deliver_refuses_hop_2_and_unknown_profile`; `deliver_to_a_standin_session_id_is_refused` (target id only a stand-in → error, nothing written); `deliver_waits_for_a_restarting_target_then_errors_not_running` (tokio paused time); `duplicate_msg_id_is_delivered_once`; `two_messages_to_one_target_keep_order` (Review Focus 5).
- [ ] **Step 2:** FAIL. **Step 3:** Implement. **Step 4:** Gates. **Step 5:** Commit `feat(fleet): peer message relay on the agent`.

### Task 7: Agent wiring — config, report, watcher, commands, gate, CLI

**Files:** Modify `src/fleet/agent/config.rs`, `report.rs`, `runner.rs`, `watch.rs`, `profiles.rs`, `doctor.rs`, `src/cli/agent.rs`.

**Interfaces:**
- Consumes: Tasks 1, 5, 6.
- Produces:
```rust
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)] #[serde(default)]
pub struct PeersConfig { pub enabled: bool /* true */, pub profiles: Vec<String> /* empty = all */, pub accept_starts: bool /* true */, pub inbound: bool /* true */ }
// AgentConfig: #[serde(default, skip_serializing_if = "PeersConfig::is_default")] pub peers: PeersConfig,
pub fn peers_gate(profile_cc_version: Option<&str>, live: &[LiveEntry]) -> Result<(), String>;  // in agent/peers.rs
pub struct HttpRelay { link: Link /* runner's private Link: make it pub(crate) */ }  // impl Relay; 409 "unknown sender" → RelayError::UnknownSender
```
- Report: `peers` = `PeerManager::export()`, `peers_rev` = `applied_rev()`; capabilities add `peers` (any profile passes the gate), `peers_inbound` (`inbound`), `peers_starts` (`accept_starts`).
- `watch::start` also watches each peered profile's `sessions/`.
- Runner: `Command::Peers` → `apply`; `Command::PeerDeliver` → `deliver` (refused when `inbound = false`); child `Inbound` events → `on_inbound` with `HttpRelay` (on `UnknownSender`: trigger report resend, sleep 3 s, retry once). Peer commands are not recorded in the ledger as owner actions.
- `ProfileSet::list` drops rows whose `pid` ∈ `standin_pids()`.
- `pooltime agent set --peers on|off`; `agent doctor` prints per-profile gate result, stand-in count, last relay error.

- [ ] **Step 1: Tests:** `peers_config_defaults_and_round_trip`; `report_carries_peers_and_rev_and_capabilities` (gate on/off); `gate_refuses_old_claude_and_other_protocols` (`2.1.352` → Err, live entry with `peer_protocol: Some(2)` → Err, `2.1.353` + none → Ok); `peers_off_spawns_nothing_and_reports_no_capability`; `profile_list_drops_standin_pids`; runner test with the existing fake server: `peers_command_applies_and_next_report_carries_rev`.
- [ ] **Step 2:** FAIL. **Step 3:** Implement. **Step 4:** Gates. **Step 5:** Commit `feat(fleet): wire peers into the agent`.

### Task 8: `crossSessionInbound` in the default profile

**Files:** Create `src/fleet/agent/peer_settings.rs`; modify `runner.rs` (`share_loop`), `share.rs`/`sync` local keys.

**Interfaces — Produces:**
```rust
/// Set `"crossSessionInbound": "accept"` in the default profile's settings.json when `on`, with the
/// prior value recorded in `<fleet dir>/peer-settings-<profile>.json` before the write (like
/// sync::apply_secrets). When off: restore the recorded prior value (or remove the key) only if the
/// current value is still "accept" and we wrote it. An owner-set different value is left alone.
pub fn apply(settings: &Path, state: &Path, on: bool) -> anyhow::Result<SettingsOutcome>;
pub enum SettingsOutcome { Written, Unchanged, Restored, OwnerValueKept(String) }
pub const LOCAL_KEY: &str = "crossSessionInbound";
```
- [ ] **Step 1: Tests:** `writes_accept_and_records_absent_prior`; `restores_prior_value_when_turned_off`; `leaves_owner_value_alone`; `keeps_other_keys_and_order`; `key_is_machine_local_for_config_sync`.
- [ ] **Step 2–5:** FAIL → implement via `crate::claude_code::patch_json` → gates → commit `feat(fleet): accept cross-session messages when peered`.

### Task 9: Server — snapshot, `Peers` push, `/fleet/v1/peers/send`

**Files:** Create `src/fleet/server/peers.rs`; modify `registry.rs`, `routes.rs`, `mod.rs`.

**Interfaces:**
- Consumes: Task 1.
- Produces:
```rust
/// For machine `m`: other online peers-capable machines' entries in profiles both serve, never m's own.
pub fn snapshot_for(reg: &Registry, m: &str) -> Vec<RemotePeer>;
pub fn rev_of(peers: &[RemotePeer]) -> String;          // sha256 hex of canonical JSON, first 16 chars
pub struct Recent { /* (machine, profile, session) -> last seen */ }
impl Recent { pub fn note(&mut self, machine: &str, peers: &[PeerEntry], now: Instant); pub fn seen(&self, machine: &str, profile: &str, session: &str, now: Instant) -> bool; /* 30 s */ }
pub struct RateLimit { /* token bucket per machine: burst, per_sec */ } impl RateLimit { pub fn take(&mut self, key: &str, now: Instant) -> Result<(), Duration>; }
pub enum SendRefusal { SelfTarget, Profile, Inbound, UnknownTarget, UnknownSender, TooBig, BadLine }
pub fn validate_send(reg: &Registry, recent: &Recent, caller: &str, req: &SendBody, now: Instant) -> Result<(), SendRefusal>;
// Registry: fn enqueue_peers(&mut self, machine: &str, rev: String, peers: Vec<RemotePeer>, now) — drops any queued or in-flight Peers for that machine first.
```
- After every `report()` and machine expiry: for each peers-capable machine, if `rev_of(snapshot_for)` != its reported `peers_rev`, and != the rev last enqueued for it → `enqueue_peers`.
- Route `POST /fleet/v1/peers/send` (Machine role, version-gated, `DefaultBodyLimit::max(2 MiB)`): `validate_send` → HTTP 403 (`SelfTarget`/`Profile`/`Inbound`), 404 (`UnknownTarget`), 409 `{"error":"unknown sender"}`, 413, 400; `RateLimit` → 429 + `Retry-After`; enqueue `PeerDeliver { hop: 1, from_name: sender's name }` and wait ≤ 75 s → 200 `{ok:true}` / 502 `{error}` / 504 on timeout.
- The route and these commands never touch assistant, push, transcripts.

- [ ] **Step 1: Tests:** `snapshot_excludes_own_machine_other_profiles_and_offline`; `rev_is_stable_across_order_and_server_restart`; `peers_is_coalesced_in_queue_and_in_flight`; `report_with_stale_rev_gets_peers_again` (agent restart: `peers_rev: None`); `send_refusals` (one case per `SendRefusal`); `recent_memory_accepts_a_target_gone_for_29s_not_31s`; `rate_limit_429_after_burst`; `send_round_trip_enqueues_peer_deliver_and_returns_result` (existing route test harness).
- [ ] **Step 2–5:** FAIL → implement → gates → commit `feat(fleet): relay peer messages through the server`.

### Task 10: Turn origin, push, owner activity

**Files:** Modify `src/fleet/claude/prs.rs` (per-session transcript scan state), `src/fleet/server/push/watch.rs`, `src/fleet/claude/peek.rs` (test only).

**Interfaces — Produces:** `SessionInfo.turn_origin` = `Some("peer")` when the newest main-thread `type: "user"` row with `origin.kind` ∈ {`human`, `peer`} has kind `peer`, `Some("human")` when `human`, else `None`.
- Push `Detector::next`: skip `PushEvent::Finished` when `s.info.turn_origin.as_deref() == Some("peer")`; `NeedsInput` unchanged.

- [ ] **Step 1: Tests:** `turn_origin_follows_the_last_prompt_row` (human then peer → peer; peer then human → human; tool-result user rows ignored); `peer_started_turn_does_not_push_finished`; `peer_started_turn_still_pushes_needs_input`; `peer_row_is_not_owner_activity` (peek `last_user_at` unchanged by an `origin.kind: "peer"` row, using fact 13's row shape).
- [ ] **Step 2–5:** FAIL → implement → gates → commit `feat(fleet): peer-started turns don't push finished`.

### Task 11: `fleet_start` MCP

**Files:** Create `src/fleet/server/routes/fleet_mcp.rs`; modify `routes/mcp.rs` (`open_routes`), `routes.rs` (extract the dispatch body into `pub(crate) async fn start_session(state, StartRequest, origin: StartOrigin) -> Result<CommandOutcome, ApiError>` used by both), `src/fleet/agent/mcp.rs` (`header_json` allow-list + `fleet_entry`/`apply_fleet` writing `mcpServers["pooltime-fleet"]` in the default profile with ownership state `mcp-fleet-<profile>.json`, skipped when the server is pinned), `src/fleet/server/peers.rs` (start limits).

**Interfaces — Produces:**
- `POST /fleet/v1/fleet-mcp/{profile}` (machine token; JSON-RPC 2.0 one message per POST: `initialize`, `ping`, `tools/list`, `tools/call`, like `src/mcp/mod.rs`).
- Tool `fleet_start` input schema: `{ project: string (required; "owner/repo[/subdir]" or a repo name), prompt: string (required), name?: string, machine?: string, model?: string }`. Checks: caller serves `{profile}`; target (when given) lists `peers_starts`; placement only among `peers_starts` machines; limits 3/min, 20/h per caller; ≤ 8 running fleet-started sessions (server-side set of session ids from these starts, pruned when the session is no longer running in any report). Result text: `Started "<name>" on <machine> (session <id>). It shows in ListAgents as "<name> (<machine>)".` (same machine as caller → plain name).
- Tool `fleet_machines {}`: one line per online machine serving the profile: name, role, load summary, whether it accepts starts.
- Errors are tool results with `isError: true` and a sentence Claude can act on.

- [ ] **Step 1: Tests:** `tools_list_has_fleet_start_and_fleet_machines`; `fleet_start_places_and_dispatches_in_the_url_profile`; `fleet_start_refuses_profile_the_caller_does_not_serve`; `fleet_start_refuses_machine_without_peers_starts`; `fleet_start_rate_and_running_caps`; `header_helper_allows_the_fleet_mcp_path`; `agent_writes_pooltime_fleet_entry_and_releases_edited_one`; `fleet_entry_is_machine_local_for_config_sync`.
- [ ] **Step 2–5:** FAIL → implement → gates → commit `feat(fleet): fleet_start MCP tool`.

### Task 12: Multi-machine loop tests

**Files:** Create `src/fleet/agent/peers_fleet_tests.rs`, included from `agent/peers.rs` as `#[cfg(test)] #[path = "peers_fleet_tests.rs"] mod fleet_tests;`.

Harness: N `PeerManager`s (machines `a`, `b`, `c`) with temp profile dirs (same profile id `claude-personal` on each, plus `claude-work` on `a`), fake spawner running real `standin::run`, real socket dirs under `/tmp/ptp-<rand>-<m>`, fake "real sessions" = test listeners with entries written by `entry::write_files`-like helper (no marker), a `Relay` that runs `server::peers::validate_send` against a `Registry` built from each manager's `export()` and calls the target manager's `deliver`. Snapshots via `snapshot_for`.

- [ ] **Step 1: Tests:** `a_to_b_and_reply_back_to_a` (S@a → R'@a → R@b receives from S'@b; R replies via S' → S@a receives from R'@a; exactly two deliveries); `three_machines_never_forward` (a↔b↔c: b's exports never include stand-ins; a `PeerDeliver` to b for a session that lives on c is refused; total deliveries = sends); `profiles_never_cross` (claude-work on a gets no stand-ins; a send naming claude-work to b is refused); `restart_of_remote_session_keeps_standin` (entry gone 10 s then back with a new pid → same stand-in, message reaches new socket); `machine_offline_removes_its_standins`; `rename_reaches_the_standin_entry`.
- [ ] **Step 2–5:** FAIL → fix → gates → commit `test(fleet): peers across machines without loops`.

### Task 13: Docs

**Files:** Modify `docs/fleet.md` (new section "Sessions talking across machines": what appears, naming, `[peers]` config, `crossSessionInbound`, `fleet_start`/`fleet_machines`, trust and limits, macOS-only, doctor), `docs/spikes.md` (facts 1–16 with date and Claude Code version, placeholders only).

- [ ] Write; check no hostnames/IPs/ids; gates; commit `docs: fleet peers`.
