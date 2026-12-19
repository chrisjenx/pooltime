# `pooltime fleet update`: update the whole fleet from any admin view

Status: design, 2026-12-19. Builds on [fleet auto-update](2026-12-19-fleet-auto-update-design.md).

## Problem

After a release the owner wants every machine on it without logging in to each one. Agents
already follow the fleet server's version (by default the server's own) and re-check the moment
the target changes, but:

1. **The server host never moves unless someone runs `pooltime server self-update` on it** (or
   its 6-hourly timer fires, if it was turned on). Until it moves, the target doesn't change and no
   agent updates. A session on a mini can't reach that host.
2. **An agent defers its update while any session is running a turn**, for up to 6 hours. On a
   busy machine that means hours, although restarting the agent never stops a session.
3. With `--target latest` there is no target change to react to: agents notice a new release
   within the hour.

## Goal

One command from any joined admin view:

```sh
pooltime fleet update            # server first, then every machine, with progress
pooltime fleet update --check    # what would happen, changing nothing
pooltime fleet update --no-wait  # ask, print what the server said, don't follow progress
```

## Design

Reviewed by Fable (2026-12-19); its findings are folded in below.

### 1. Server

**One target, computed once.** The version self-update installs and the version the CLI waits
for come from one function, `selfupdate::server_target(policy, latest)`: the pin under a pinned
policy (self-update installs a pin above the current version and never goes past it), else the
newest release. Agents' target stays `FleetUpdate.version` (the server's own version, or the pin)
or, under `latest`, the newest release.

**`GET /fleet/v1/update`** (any admin view): what the CLI polls.

```json
{
  "running": "1.23.1",          // this server process's version
  "installed": "1.23.1",        // the binary on disk now (--version, cached by mtime)
  "target": "1.24.0",           // server_target(); null when GitHub couldn't be asked
  "policy": "server",
  "attempt": { "at_ms": 0, "from": "", "to": "", "result": "", "ok": false },  // self-update.json
  "nudge_ms": 1766130000000     // null when none in the last 30 minutes
}
```

**`POST /fleet/v1/update`** (admin views only; plugin tokens refused, as `machines/join-code`
does). Request `{ "check": bool }`. Answer: the status above plus `action`:

- `current`: running = installed = target.
- `updating`: a self-update was started (with `check`: would be).
- `restarting`: the binary is already the target but this process is older (an earlier restart
  failed, or someone ran `pooltime update`): the self-update is started with `--restart-stale`,
  which skips the install and only moves the pool and restarts the server.
- `blocked` with `reason`: Homebrew, a binary it can't write, a source build
  (`cannot_update`); nothing that could restart it (no live pool supervisor and no installed
  non-daemon fleet-server service: the self-update would say "nothing runs it yet"); a macOS
  headless daemon; the detached start failed (its exit status and stderr line).
- `unknown` with `reason`: GitHub couldn't be asked (10 s timeout).

Not `check`: the request records a nudge (below) in every case except `blocked` on a failed
start, so `current`/`blocked` still hurry the agents (the main use under `latest`, under a pin, or
after the timer already moved the server). Rate limit: one non-`check` request per 60 s; a second
in the window gets the first answer. The newest release is cached 10 minutes for status
(unauthenticated GitHub allows 60 lookups an hour); an update request (`check` or not) asks
afresh, at most every 2 minutes, so a release that just landed is seen, and a failed lookup falls
back to the cached answer. Logged as a fleet audit line.

**Starting it detached** (behind a `Starter` trait; tests never run either):

- Linux: with the timer unit installed, `systemctl --user start --no-block
  pooltime-self-update.service` (its unit already has the service's environment). Otherwise
  `systemd-run --user --no-block --collect --unit=pooltime-self-update-now --setenv=POOLTIME_HOME=…
  --setenv=PATH=… <bin> server self-update --yes [--restart-stale]`. Either runs in the user
  manager's own cgroup, so restarting the server's unit doesn't kill it. Non-zero exit: `blocked`.
- macOS: `launchctl kickstart gui/<uid>/dev.pooltime.self-update` when the timer job is
  installed and the domain exists; non-zero exit or no job: `blocked` ("turn the timer on once:
  `pooltime server self-update --timer on`").
- `<bin>` is the stable path captured at server start (on Linux a binary renamed over leaves
  `/proc/self/exe` "(deleted)", so it can't be looked up later).

The self-update's own lock keeps a timer run and a requested one from overlapping.

**The nudge.** `nudge_ms` (now) is written to `<fleet dir>/update-nudge.json` (0600), so it
survives the restart the self-update causes. While it is under 30 minutes old every report
answer carries `FleetUpdate.nudge_ms`; after that, none. Older agents ignore the field.

### 2. Agent: hurry while nudged

`FleetUpdate` gains `nudge_ms: Option<u64>` (serde default, skipped when `None`).

- `Shared` remembers when it last heard an answer with a nudge (`Instant`, this process). The
  agent is **hurried** while that was under 10 minutes ago. No server clocks are compared. The
  `Instant` is lost on exec, which is fine: the server keeps sending the nudge for 30 minutes, so
  a restarted agent is hurried again at its first answer.
- `heard` wakes the update loop when `nudge_ms` changes, as for a target change.
- `check` decides "hurried" once at its start and keeps it through the second hold before the
  restart (a brew install can take up to 40 minutes).
- While hurried, `hold` doesn't defer for session turns. It still waits for a running command that
  changes sessions (`busy` is split into turns and commands); it never waits past `MAX_DEFER`, as
  today.
- While hurried, `Behind` (Homebrew still offers the old version), `Failed` and command-`Deferred`
  are retried every 60 s instead of hourly or every 5 minutes.
- A nudge never changes the target or `plan()`: never downgrade, Homebrew overshoot accepted,
  `auto_update = false` means no update.

What a nudged restart still cuts, as `MAX_DEFER` already does: the agent's open port tunnels,
image uploads in flight and transcript watches. Turns keep running (they belong to Claude Code's
supervisor). The fleet server's own restart briefly breaks brokered MCP calls on every machine.

### 3. CLI: `pooltime fleet update`

In `src/cli/fleet.rs`, beside `onboard`, using the joined view's config. Each request uses a fresh
connection (a kept-alive one could still be served by the old process while it drains).

1. Take a snapshot first: **the machines to watch** are the ones it lists, fixed now. A machine
   that joins later isn't waited for.
2. `POST /fleet/v1/update`. On a `404`: `GET whoami` for the server's version and print "the fleet
   server runs X, which can't be updated from here; on its host run `pooltime server self-update`
   once"; exit 1. `blocked`/`unknown`: print the reason; agents are still nudged; go on to watch
   them (exit 1 at the end if the server didn't move and should have).
3. Unless `--no-wait` or `--check`: poll `GET /fleet/v1/update` and the snapshot every 3 s.
   Connection errors while the server restarts print "server restarting…" and are retried (up to
   2 minutes in a row, then exit 1). The server is done when `running == target`. It has **failed**
   when an attempt newer than the nudge has `ok: false`: print its result and exit 1 at the end.
4. Each watched machine is in one of these states, printed on change:
   - waiting (not reported since the restart, or still on the old version and updating/deferred);
   - done: its version ≥ the agents' target;
   - terminal, listed but not waited for: auto-update off, `blocked`, `failed` with an attempt
     newer than the nudge, no update info (an old agent), offline (not seen for 2 minutes).
5. Done when the server is done (or wasn't updating) and every watched machine is done or
   terminal: exit 0 if none failed. After 20 minutes: list who is behind and why, exit 1.

The progress logic is a pure function of `(watched, status, machines, now)`, unit tested.

### Known gap (follow-up)

If the fleet server won't start on the new binary, nothing rolls it back: the unit crash-loops
and `fleet update` can't reach it. That's true with the timer today. Follow-up: after restarting
the server, self-update probes its port and, on failure, puts `pooltime.previous` back, restarts
it and moves the pool back.

## Bootstrap

The server learns the route in the release that adds it. Until the server host runs that release,
`fleet update` gets a `404` and says so (step 3.1). One manual `pooltime server self-update` on
the host bootstraps it; after that every release ships with one command.

## Security

- Admin views only; machine tokens and plugin tokens are refused. An admin can already do much
  more (join codes, pool admin), so updating to an official release adds no new power.
- No version can be named in the request: the server installs only what `server_target` names
  (the newest official release, or the host's pin), checked against `SHA256SUMS` as
  `self-update` already does. Pinning stays `update-policy`'s job on the host.
- Rate limited and audited.

## Not in scope

- Updating a Homebrew- or root-installed server host (blocked, with the manual steps).
- Updating machines with `auto_update = false`.
- Claude Code updates (agents already handle them separately).

## Testing

- Server: route tests with a fake `Starter` and fake latest-release lookup: admin only (view
  and plugin tokens refused), `check` writes and starts nothing and takes no rate slot, rate
  limit, each `action`, pin vs latest target, nudge recorded (also when `current`/`blocked`),
  carried in `FleetUpdate` for 30 minutes and reloaded after a restart.
- Self-update: `--restart-stale` skips the install and restarts; `server_target` under each
  policy.
- Agent: `heard` wakes on a nudge change; hurried for 10 minutes after an answer with a nudge;
  hurried `hold` skips turns but waits for a command; the decision holds through a long install;
  hurried retries come every 60 s; not hurried behaves as before.
- CLI: the progress function: an empty or shrunken machine list after the restart is not done;
  terminal states; server failure detection; the 404 bootstrap message.
- Live (after release): bootstrap the server host once, then on the next release run `pooltime
  fleet update` from an admin view and watch every machine move.
