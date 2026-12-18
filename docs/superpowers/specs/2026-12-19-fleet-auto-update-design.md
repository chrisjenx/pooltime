# Fleet machines update themselves to the fleet server's version

Status: built. User docs: [fleet.md, Updates](../../fleet.md#updates).

## Problem

The fleet is a fleet server and pool on an always-on Linux host (release tarballs, user systemd
services), a laptop, and Mac minis running the fleet agent (Homebrew, launchd). Before this, each
agent updated itself to the newest GitHub release every 6 hours, on its own clock. Machines drifted
apart from each other and from the server, the server's host never updated by itself, and nobody
could see which machine ran what without logging in to it.

The owner wants the minis to update by themselves and stay in step with the fleet server and pool.

## Decisions

1. **The fleet server is the version authority.** It names a target version in every report's
   answer (`ReportAnswer.update`, a `FleetUpdate`) and in `whoami`. The target comes from the
   update policy, `pooltime server update-policy --target server|latest|X.Y.Z`:
   - `server` (default): the server's own version;
   - `latest`: the newest release, each agent asks GitHub;
   - a version: pinned; machines newer than the pin go back where they can.

   The policy lives in `<fleet dir>/update-policy.json`, read again when its mtime changes, so a
   running server applies a change at once. Pins below 1.20.0 (the first release with this change) are refused: agents before it
   change follow GitHub's newest release, so they would update past the pin, then back, forever.

   The report answer used to be `204` with the assistant off; it is now always `200` with a body.
   An older agent decodes the body as a `ReportAnswer` with no assistant, the same as a `204`.
   An older server sends no `update`: a new agent then follows the newest release, as before.

2. **Agents update themselves** (`auto_update`, on by default, `pooltime agent set --auto-update
   on|off`). The flow is `fleet::agent::update::check`, with every effect behind `UpdateSys`:
   - `plan(method, current, target, pinned)`: `Current` when equal, or ahead and not pinned
     (never downgrade); `Install`; or `Blocked` with a reason (a source build, a binary this
     user can't write — "needs root", never `sudo` — Homebrew asked to go back, a target below
     1.20.0).
   - **Homebrew:** `brew update` (left out when `HOMEBREW_NO_AUTO_UPDATE` is set in the agent's
     environment; the state then says Homebrew still offers the old version), then `brew upgrade
     chrisjenx/tap/pooltime` with `NONINTERACTIVE=1` and `HOMEBREW_NO_AUTO_UPDATE=1`. Homebrew
     only installs the tap's newest release, so a machine can overshoot the target. That is
     accepted: it never goes below.
   - **Tarball installs:** `crate::release` downloads `pooltime-X.Y.Z-<target>.tar.gz` and
     `SHA256SUMS`, refuses a mismatch or a list that doesn't name the asset, unpacks with `tar`,
     runs the new binary's `--version` and requires the exact version, keeps the old binary as
     `pooltime.previous` (hard link, else copy) and renames the new one into place in the same
     directory. No install script is run.
   - After installing, the binary's `--version` must show it arrived (the target, or newer than
     before on an upgrade). Then `pooltime update --service-only --yes` (a new flag) moves a local
     pool service onto it seamlessly, and the agent `exec`s itself from the new binary.
   - **Restart and sessions.** `exec` keeps the pid, so launchd/systemd see no restart and nothing
     kills the process group (a `launchctl kickstart -k` or `systemctl restart` would). Sessions
     are Claude Code background sessions owned by Claude Code's own supervisor, not children of
     the agent; they keep running. What an agent restart does interrupt is its own in-flight
     work: open tunnels, a command being executed.
   - **Answers.** Only a `204`, or a decoded answer without `update`, means an older server
     (follow the newest release). A body that can't be read or decoded changes nothing: the last
     target, a pin included, stays.
   - **One updater at a time.** The agent and `server self-update` take `.pooltime.update.lock`
     beside the binary (falling back to the fleet dir) around install, pool move, rollback and
     restart; a second updater defers. Stale `.pooltime.tmp.*` staging files are cleaned first,
     and an already-installed target isn't installed again, so `pooltime.previous` is never
     overwritten with the new binary.
   - **Timing.** A minute after start, whenever the target changes (the report loop wakes the
     update loop), and every hour. It waits while a session runs a turn (`activity.kind ==
     active`, else Claude Code's `working` + `busy`) or a session-changing command runs (a guard
     in the command loop), re-checking every 5 minutes, for at most 6 hours; then it goes ahead,
     because sessions survive the restart. `busy()` is checked again just before the restart:
     a turn that started during the install holds the restart (the next check finds the target
     installed and only restarts). `--version` probes, brew and `claude update` have timeouts.
   - The last attempt is saved in `<fleet dir>/update.json` before the restart, so the restarted
     agent reports "current, last result: updated A → B", and `agent doctor` can show it.

3. **The server's host: `pooltime server self-update`** (off by default; `--timer on` installs a
   systemd user `.timer` + oneshot `.service`, or a launchd `StartInterval` job, every 6 hours).
   The timer's oneshot runs in its own cgroup, so restarting the fleet server's unit does not kill
   it. The flow (`fleet::selfupdate::self_update`, effects behind `SelfSys`):
   1. tarball installs only (Homebrew: use `pooltime update`; read-only: "needs root", with the
      by-hand procedure: root installs the binary, the service user runs `pooltime update
      --service-only --yes` and restarts the fleet server unit). `--timer on` refuses installs it
      could never update. The target is the newest release, or with a pinned policy the pin (never
      past it, never back);
   2. install the newest release as above (verified and run before the swap, old binary kept);
   3. move the pool with the new binary's `update --service-only --yes` (supervisor re-exec in
      place, port kept). If that fails, `rollback` puts `pooltime.previous` back; the pool keeps
      serving the old version in memory and a later restart runs the old binary too;
   4. restart the fleet server's service (`systemctl --user restart` / `launchctl kickstart -k`;
      a headless macOS daemon needs root, so it only says how). No service: a server inside
      `pooltime serve` moved with the pool.
   With no pool service and no fleet server service to move it says what's left and doesn't
   record the attempt as done. The attempt is saved in `<fleet dir>/self-update.json`.

4. **Claude Code.** Per the current docs (code.claude.com/docs/en/setup): native installs update
   themselves in the background; `claude update` applies one now; `DISABLE_AUTOUPDATER` stops the
   background check, `DISABLE_UPDATES` blocks every path; `autoUpdatesChannel` picks latest or
   stable; Homebrew casks update with `brew upgrade` and `claude update` defers to it. The server
   tells agents the newest Claude Code any online machine reports (`claude_code_newest`). An agent
   behind it runs `claude update` at most every 6 hours, never while a turn runs, only with
   `auto_update` on, and not when it can't help: either variable set (environment or the default
   profile's `settings.json` `env`), `autoUpdatesChannel: "stable"`, or a Homebrew install (the
   resolved `claude` under `Caskroom`/`Cellar`). Then it logs why once. `agent doctor` reports
   this machine's Claude Code against the fleet's newest: a warning when it could update or its
   updates are off, a plain note on the stable channel or a cask.

5. **Visibility.** Reports carry `MachineUpdate` (auto_update, state `current|behind|deferred|
   updated|failed|blocked|off`, target, detail, last attempt time and result). The server shows
   it in snapshots (`MachineInfo.update`; the view's machines page notes behind/deferred/failed/
   blocked in amber) and keeps every machine's pooltime and Claude Code versions and update in
   `<fleet dir>/machine-versions.json` (written when they change, or hourly), which `pooltime
   server tokens` and `pooltime server update-policy` read without a running server.

## Tests (no network)

- `release`: `SHA256SUMS` parsing; a mismatched or unlisted asset refused; a tarball whose binary
  names another version or doesn't run refused with the old binary untouched; install keeps the
  previous binary; rollback.
- `fleet::agent::update`: semver comparison (numeric), never downgrading unless pinned, Homebrew
  can't go back, read-only means needs root; the brew path (`update` then `upgrade`, `update`
  skipped with `HOMEBREW_NO_AUTO_UPDATE`); the tarball path with the exact version; deferral
  while a turn or a command runs and going ahead past the cap; the restart invoked after the
  version check (and not when the install left the old version); off; older servers.
- `fleet::selfupdate`: install → pool → server order; a pool that can't move rolls back; a bad
  download changes nothing; `--check`, no consent and "needs root" change nothing; timer units.
- Server: the policy file round trip and live reload, the target and newest Claude Code,
  `machine-versions.json`; an integration test over TLS for the answer, `whoami` and the book.
- `agent doctor`'s lines; `server tokens` with versions; `update --service-only`.

## Not done

- No automatic rollback of an agent after a bad release: the agent's update keeps
  `pooltime.previous` (tarball) but nothing swaps it back by itself.
- Agents don't stagger their updates beyond the time each one checks.
