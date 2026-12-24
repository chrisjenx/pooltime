# Cross-machine session messaging ("fleet peers")

Status: approach A approved by the owner; spec reviewed by a builder check (resolutions folded in, see the end).
Sleeping sessions, a non-goal here, are now listed and woken: `2026-12-24-wake-sleeping-sessions-design.md`.

## Intent

A Claude Code session on one fleet machine can see and message sessions on the other fleet
machines **through Claude Code's own tools**, exactly as it does local sessions: they appear in
`ListAgents`, take `SendMessage`, wake when idle, answer back, and autocomplete as `@"Name"`.
Claude must not need to know the fleet exists. Sessions can also start new fleet sessions.

Own MCP messaging tools (`fleet_sessions`/`fleet_send`/`fleet_peek`) are the fallback only if
the native path breaks; they are **not** built now. `fleet_start` is built, because Claude Code
has no native tool that starts a session.

## Goals

- Remote sessions of the **same profile** appear as peers on every other machine running the
  agent, with live name and status.
- A message to such a peer reaches the real session on its machine and wakes it like a local
  message; the reply comes back the same way.
- Everything stays in step with the remote side: renames, status, restarts (pid changes), stops,
  machine going offline.
- Sessions can start a session on a chosen machine or let the server place it.

## Non-goals

- Peers across profiles (personal ↔ work). Never.
- Reaching stopped sessions through the peer list. Claude Code removes a stopped session's
  peer entry and its own SendMessage can't reach it, so a stopped remote session has no
  stand-in either (parity).
- Linux agents. Only macOS (`pidDomain: "darwin"`) was verified; elsewhere the feature stays off.
- Showing stand-ins or peer messages in `pooltime view`, the phone app, push or the assistant.

## Anti-goals (failure even if it "works")

- Message loops or stand-ins of stand-ins (a machine re-exporting peers it only mirrors).
- A stand-in reported to the server as a real session.
- A delivered message pointing at a socket path that only exists on another machine.
- Peer messages counting as owner activity (assistant `owner_quiet`) or causing phone push.
- Touching a profile's files beyond `sessions/` (stand-in entries) and, in the default profile
  only, `settings.json` `crossSessionInbound` and the `fleet_start` MCP entry.

## Verified facts (Claude Code 2.1.353, sandbox `CLAUDE_CONFIG_DIR`, 2026-12-18/19)

1. Peers come from `<config>/sessions/<pid>.json` plus `<pid>.<sha256 hex of procStart>.key`
   (`{peerToken: 32 hex, procStart, pidDomain: "darwin"}`, mode 0600). Only `<pid>.json` is read,
   so each stand-in needs its own live process.
2. An entry is listed when its pid is alive and `procStart` equals `ps -o lstart= -p PID` run with
   `TZ=UTC`. Process name doesn't matter. No `jobs/` folder needed.
3. Entry fields: `pid, sessionId, cwd, startedAt, procStart, version, peerProtocol: 1,
   peerFeatures: ["notify_idle","reply_across_default_dirs","artifact_yield"], kind, entrypoint,
   pidDomain, messagingSocketPath (under /tmp/cc-socks/ or /tmp/cc-socks-N/), name, nameSince,
   jobId, nameSource, updatedAt, status ("idle"/"busy"/…), statusUpdatedAt, unwatched`.
   Names may contain spaces and brackets (`remote helper (mini-1)` listed fine).
4. `ListAgents` connects to `messagingSocketPath` and closes without sending (liveness probe).
5. `SendMessage` writes one newline-terminated JSON line, then closes, no auth token:
   `{"msgV":1,"msg_id":"<uuid>","type":"user","message":{"role":"user","content":"<cross-session-message from=\"uds:<sock>\" [hop-chain=\"<24 hex>\"] from-name=\"<name>\" from-mode=\"<mode>\">\n<text>\n</cross-session-message>"},"priority":"next","from":"uds:<sock>","config_dir_id":"<64 hex>"}`.
6. The receiver **holds** (does not deliver) a message whose `from-mode` class differs from its own
   permission mode, unless the profile's `settings.json` has `"crossSessionInbound": "accept"`.
   The class comes from the attribute. With `accept`, a `prompting` message reached a `bypass`
   session, which woke and answered.
7. The receiver records the connecting process's pid ("verified pid") next to the claimed `from`.
8. Replies carry `hop-chain="…"`: Claude Code's own loop guard. Relays keep it byte-for-byte.
9. A foreign `config_dir_id` and unknown top-level JSON fields are accepted.
   `config_dir_id` is opaque (not a hash of the path).
10. `claude agents --json --all` does **not** list a stand-in.
11. A stopped bg session's `sessions/<pid>.json` is removed; it drops out of `ListAgents`.
12. No native session-spawn tool (`Agent` = subagents / cloud only).
13. A delivered peer message is a transcript `user` row with `isMeta: true` and
    `origin: {kind: "peer", from, verifiedPeerPid, msg_id, name, fromMode, body}`, never
    `kind: "human"`.
14. Claude replies first to the `uds:` address in `from`; if that socket is gone the send fails
    and Claude retries **by name**, reaching a restarted stand-in with a new pid.
15. A stand-in advertising `peerFeatures: []` receives messages and its replies work; with the
    full feature set no other line types arrived during a session's life.
16. A stand-in whose `cwd` doesn't exist locally (and `peerFeatures: []`) is listed and takes
    `SendMessage` (checked 2026-12-20).

The build re-checks 2, 3, 5 and 10 against the installed Claude Code in its first task
(sandbox config dir, never a live profile) and adds a check that a stand-in whose `cwd` does not
exist locally is still listed and messageable (see "Entry contents").

## Approach (picked: A)

| | How | Trade-off |
|-|-----|-----------|
| **A (picked)** | Messages and peer lists ride the agent's existing acked long-poll as new commands; a new machine-token route takes messages in. | Reuses delivery, acks, retries, the inbox de-dup and the wake path; sub-second already. |
| B | Persistent per-pair stream through the tunnel broker. | Slightly faster; new connection lifecycle, reconnects and auth per machine pair. |
| C | Dedicated SSE feed per agent for peers + messages. | Clean separation; re-implements acked delivery. |

## Design

```
 machine A                                     server                       machine B
 real session S --SendMessage--> stand-in R'                                 real session R
   (A, profile p)   (for R@B)      | inbound line                              ^
                                   v                                           | line, from = S'
                            agent A --POST /fleet/v1/peers/send--> registry    | (S' connects)
                                                                    | PeerDeliver (long poll)
                                                                    v
                                                                  agent B --> stand-in S' (for S@A)
```

R's reply is the mirror image: R → S' (stand-in on B) → agent B → server → agent A → R' connects
to S's socket with `from` = R'.

### Stand-in process

- Hidden subcommand `pooltime agent peer` (handled before config load, like `agent mcp header`).
  The agent spawns one per published peer with stdin/stdout pipes and `process_group(0)`.
- On start it: computes its own `procStart` (`TZ=UTC ps -o lstart= -p <self>`), binds
  `<sock dir>/<own pid>.sock` (0600; `<sock dir>` = the directory of a real local entry's
  `messagingSocketPath` in that profile when one exists, else `/tmp/cc-socks`, created 0700 if
  missing and refused if it isn't ours or is group/world-writable), writes the `.key` (0600) and then `<pid>.json` (atomic
  temp + rename) into the profile's `sessions/` dir, and reports `{"ready":{pid,sock}}` on stdout.
- Pipe protocol (one JSON object per line):
  - agent → child: `{"update":{name,status}}` (rewrites the entry; bumps `updatedAt`,
    `nameSince` on a name change, `statusUpdatedAt` on a status change);
    `{"deliver":{"id","socket","line"}}` (connect to a **local** real session's socket, write
    `line`, close); `{"stop":{}}`.
  - child → agent: `{"ready":…}`, `{"inbound":{"line"}}` (each line read from its socket; empty
    connections are probes and are ignored), `{"delivered":{"id","ok","error"}}`.
- Stdin EOF (agent exited, crashed or re-exec'd for an update; pipes are CLOEXEC) or `stop`:
  remove `<pid>.json`, the key and the socket, exit. SIGTERM does the same.
- Caps: inbound line ≤ 1 MiB (longer → drop + log); at most 16 concurrent connections.
- Runs nothing else: no network, no config, no tokens.

### Entry contents

`kind`, `entrypoint`, `version`, `peerProtocol`, `pidDomain` are copied from a real local entry
in the same profile when one exists, else from the verified constants above. `peerFeatures` is
`[]` (fact 15): we relay only the verified `type: "user"` message line, so we claim nothing whose
wire behaviour we haven't seen.
`sessionId` = the remote session id. `jobId` = the remote job id (or 8 hex from the session id).
`name` = `"<remote name> (<machine>)"` (remote name empty → short session id).
`status` = the remote entry's status, verbatim. `cwd` = the remote session's `cwd` verbatim (fact 16). `startedAt` = remote
`startedAt`. `unwatched: true`. Plus the marker `"pooltimePeer": {"machine": "<m>", "v": 1}`.

### Agent: exporting live sessions

- New per-profile reader of `<config>/sessions/*.json` → `LivePeer { session_id, job_id, name,
  status, kind, started_at, project, socket }`. Skips: entries with the `pooltimePeer` marker;
  pids in the agent's own stand-in registry; dead pids; `procStart` mismatch; sockets not under a
  `cc-socks` dir. All kinds are exported (interactive sessions are peers locally too).
- The report gains `peers: Vec<PeerEntry>` per profile (`profile`, the fields above minus the
  socket path, which never leaves the machine). The watcher adds each profile's `sessions/` dir
  next to `jobs/`, so a rename or status change reaches the server within the report debounce.
- Stand-ins are keyed on `(profile, machine, session_id)` everywhere. No stand-in is published for
  a session id that is also a live local session (a session moving machines); the local one
  wins. Defense in depth against fact 10 changing: `ProfileSet::list` drops rows whose `pid` is a
  registered stand-in pid (never by session id, which could hide a real session).

### Server

- Capability `peers` (agent advertises it when the feature is on for at least one profile).
- **Peer snapshot.** On every report (and when a machine goes offline), compute for each
  `peers`-capable machine M: every other online machine's `peers` entries in profiles M serves,
  never M's own, never anything carrying the marker. `rev` is a hash of the snapshot's
  content (so it survives a server restart). Each report carries the `peers_rev` the agent last
  applied (none after the agent starts, including an in-place re-exec); whenever it differs from
  M's current `rev`, enqueue `Command::Peers { rev, peers }` to M, **replacing** any queued or in-flight `Peers` for M
  (coalesced; only the newest matters). Also sent after M's first report following a (re)connect.
- **Route** `POST /fleet/v1/peers/send` (Machine role, version-gated, 2 MiB body limit):
  `{ profile, to_machine, to_session, from_session, line }`.
  - Refuse: `to_machine` = caller; `profile` not served by both machines; `to_machine` reports
    `[peers] inbound = false`; `to_session` not seen in `to_machine`'s `peers` for `profile`
    within the last 30 s; `from_session` likewise for the caller; line > 1 MiB; line not valid
    JSON with `msgV: 1`. (The 30 s memory covers a target restarting between reports and a
    sender started moments ago. The sending agent, on "unknown sender", posts a fresh report and
    retries once after 3 s.)
  - Rate limit per sending machine (token bucket: 30 burst, 2/s refill) → 429 + Retry-After.
  - Enqueue `Command::PeerDeliver { profile, to_session, from_machine, from_session,
    from_name, hop: 1, line }` to `to_machine` and wait up to 75 s for the result; answer
    `{ok}` or `{error}`.
  - Peer messages are not owner input. Owner activity (`peek` `last_user_at`) counts only
    `origin.kind == "human"` rows; a test pins that a `peer` row never counts.
  - Push: a turn started by a peer message does not push "finished" to the phone (sessions
    talking to each other would otherwise buzz the phone on every exchange). The agent reports
    per session whether its latest turn began with a `peer` row (`turn_origin: "peer"`), and the
    push watcher skips the done transition for those. "Needs input" still pushes: a question
    needs the owner no matter who woke the session.

### Agent: peer manager

One task per agent (`peers.rs`), driven by `Peers` commands and child events:

- **Registry**: `(profile, machine, session_id) → child` plus `pid → key`; persisted to
  `<fleet dir>/peers.json` (pids) so a start can reap.
- **Lifetime**: stand-ins die with their agent (pipe EOF), including the in-place re-exec of a
  self-update, and are respawned with new pids. Accepted: per fact 14 a reply to an old address
  fails once and Claude retries by name, which stays stable.
- **Start-up cleanup** (before spawning anything): for each served profile, every
  `sessions/*.json` with the marker or whose pid is in `peers.json`: if the pid is alive and is a
  `pooltime agent peer` process, SIGTERM it; then remove its entry, key and socket.
- **Applying a snapshot**: spawn missing (≤ 64 per profile, most recently updated first), send
  `update` for changed name/status, stop removed ones after a 15 s grace (a restarting remote
  session briefly loses its entry and keeps the same session id, so it keeps its stand-in; its
  new pid on the remote side doesn't matter here). Machine offline → its peers leave the snapshot
  → their stand-ins go.
- **Inbound** from stand-in R' (for R@M): parse; `from` must be `uds:` + a socket owned by a
  **real local session** in the same profile (looked up live from `sessions/`). From a stand-in
  socket or unknown → drop and log (loop guard). POST `/fleet/v1/peers/send`. On an error
  answer (or no answer within 75 s, worded "not confirmed; it may still arrive, don't resend"),
  write a notice back to the sender through R' (at most one per (sender, target) per 5 min, so a
  persistent failure can't ping-pong; the text ends "this is an automatic notice, don't reply"):
  `<cross-session-message from="uds:<R'>" from-name="<R'>" from-mode="<sender's mode>">[pooltime] message to <R'> not delivered: <reason></cross-session-message>`.
- **PeerDeliver** on machine B (hop rule: only ever delivered locally, never relayed):
  1. `hop` must be 1 and `profile` served with peers on. Dedup by `msg_id` (LRU 1024 / 10 min;
     the inbox already drops redelivered command ids).
  2. `to_session` must be a real local session of that profile with a live entry. If it has none
     (it stopped or is restarting after the last snapshot) wait up to 20 s for one, then error
     "session is not running". No wake of stopped sessions (non-goal, parity with local).
  3. Find or spawn the stand-in S' for `(from_machine, from_session)` (normally present from the
     snapshot; spawned on demand from `from_name` otherwise).
  4. Rewrite the line: top-level `from` and the opening tag's `from="…"` → `uds:<S' sock>`,
     `from-name` → S''s display name (XML-escaped). Everything else byte-for-byte (`hop-chain`,
     `from-mode`, `msg_id`, `config_dir_id`). If the content doesn't start with a
     `<cross-session-message ` tag carrying those attributes → refuse ("unknown format").
  5. `deliver` through S' to R's current socket; result → command result.
  Deliveries to one target are serialised (one queue per `(profile, to_session)`), so two quick
  messages keep their order even though commands run in parallel tasks.
- **Version gate**: on when the profile's Claude Code version ≥ 2.1.353 and (if any real entry
  exists) its `peerProtocol` is 1 and its socket is under a `cc-socks` dir; else the profile is
  skipped and `agent doctor` says why. Any format surprise at runtime is logged and the message
  refused, never half-delivered.

### Settings: `crossSessionInbound`

Peer messages often cross permission modes (an interactive laptop session vs. bypass minis).
The owner chose `accept` (only our own sessions message each other). The agent writes
`"crossSessionInbound": "accept"` into the **default profile's** `settings.json` when peers are
on, through `patch_json` with the prior value recorded first (like `apply_secrets`), restored when
peers are turned off; an owner-set different value is left alone and noted in `doctor`. The key
is machine-local for config sync. Non-default profiles are not written (existing invariant); in
them mismatched-mode messages are held for review, as Claude Code does locally.

### `fleet_start` (MCP)

- New server endpoint `/fleet/v1/fleet-mcp/{profile}` in `open_routes`, machine token (via the
  existing `headersHelper`, whose allow-list gains this path), hand-rolled stateless
  Streamable-HTTP like `src/mcp/mod.rs`.
- Tools:
  - `fleet_start { project, prompt, name?, machine?, model? }`: `project` is the fleet's
    `owner/repo[/subdir]` (Claude gets it from `git remote`); `profile` from the URL. Goes through
    the same path as `POST /fleet/v1/dispatch` (placement, clone). Answers machine, session id
    and the peer name it will show as (`<name> (<machine>)`; same machine → plain name).
  - `fleet_machines {}`: online machines serving that profile, role and load, so Claude can
    choose.
- The agent writes the MCP entry (name `pooltime-fleet`) into the default profile like the pool
  entry, with ownership tracking. Skipped when the server is pinned (Claude Code needs a publicly
  trusted URL), as the broker is.
- The server checks `{profile}` is one the calling machine reports serving.
- Trust: this is a new grant (dispatch was view-only). A machine opts out with
  `[peers] accept_starts = false` (reported; server refuses `fleet_start` to it).
- Bounds (sessions can start sessions that start sessions): per calling machine at most 3 starts
  per minute and 20 per hour (429 with a message Claude can read); at most 8 sessions started
  through `fleet_start` running fleet-wide at once (the server remembers which session ids it
  started this way; finished or stopped ones stop counting). Sessions started this way push like
  any other.

### Config

```toml
[peers]
enabled = true            # default on (macOS only)
# profiles = ["claude-personal"]   # default: every served profile
accept_starts = true      # others may start sessions here through fleet_start
inbound = true            # sessions on other machines may message sessions here
```

`pooltime agent set --peers on|off`, `agent doctor` gets a peers section (gate, counts,
last error).

## Tests (no network; fake child spawner + temp socket dirs)

- Entry/key file format; procStart formatting; marker; cleanup reaps stale entries.
- Exporter skips marked entries, registry pids, dead pids, mismatched procStart.
- Server: snapshot excludes own machine, other profiles and marked entries; `Peers` coalescing;
  route refusals (self, unknown target, unknown sender, size, rate limit).
- Rewrite: `from`, `from=` attr, `from-name` replaced; `hop-chain`, `from-mode`, rest unchanged;
  unknown format refused.
- **A→B→A**: S@A messages R@B; R replies to S'; S receives with `from` = R' on A; no third hop.
- **A↔B↔C**: B never forwards a `PeerDeliver` whose target isn't a real local session; a stand-in
  on B for C is never exported to A; inbound from a stand-in socket is dropped.
- Stopped target → "not running" notice to sender; unknown target → error notice; notice rate cap.
- Agent restart with an unchanged snapshot gets `Peers` again (rev mismatch).
- Rename/status/restart/offline updates flow through to the child.
- Peer messages leave assistant and push untouched.

## Left to the builder

Module layout, crate choices, exact limits within the stated bounds, test harness design, doc wording in `docs/fleet.md`.

## Builder check resolutions (2026-12-20)

A fresh builder read the spec against the code. Its questions and the answers now in the text:

1. Owner activity / push: fact 13 and the Server section (`origin.kind` "peer"; no "finished"
   push for peer-started turns, "needs input" still pushes). *My call.*
2. Stand-in lifetime across agent restarts: die and respawn; fact 14 makes it safe. *Spiked.*
3. Stopped sessions: not reachable (parity); only a 20 s wait for a restarting one. *Spiked.*
4. `crossSessionInbound` in the default profile only: every machine's default profile is
   `~/.claude-personal` (the laptop serves only that one), which the owner told us to set.
5. `peerFeatures`: `[]`. *Spiked.*
6. Same session id on two machines: keyed on (machine, session); the local session wins.
7. `fleet_start` bounds: rate limits plus an 8-session cap. *My call.*
8. Ordering and timeouts: serialised per target; timeout notice says it may still arrive.

## Second builder check (2026-12-20)

1. Trust: any machine token can now reach sessions elsewhere. Accepted by design (the owner asked
   for exactly this); bounded by `[peers] inbound` / `accept_starts` per machine, the server's
   profile checks and rate limits, and documented in `docs/fleet.md`. *My call.*
2. Agent restarts the server can't see: reports carry `peers_rev`; mismatch → resend.
3. Races at the route: 30 s memory of recently seen sessions; sender retries once after a report.
4. Notice loops: one notice per (sender, target) per 5 min, "don't reply" wording.
5. Socket directory: copied from real local entries; the first build task checks it.
6. Stale text about waking stopped sessions removed.
