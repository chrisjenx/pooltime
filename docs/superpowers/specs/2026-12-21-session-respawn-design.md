# Sessions pick up a new Claude Code by themselves

Approved 2026-12-21.

**Why.** Claude Code updates itself on every machine, but a background session keeps running the
version it started on until someone types `claude respawn <id>` there. Nobody sits at the remote
machines, so their sessions stay on old versions.

**Goal.** Sessions move to the installed version unattended, without losing work. **Not a goal:**
downgrades, interactive (terminal) sessions, restarting pooltime itself.

## Approaches

1. **Each machine's agent respawns its own outdated sessions once they are idle, plus a command
   (picked).** The agent already knows when a restart would cut something off (`claude/model.rs`,
   `busy`).
2. A command only: every update still needs someone to run it.
3. `claude respawn --all` over SSH: cuts off running turns, subagents and shells.

## What was measured (Claude Code 2.1.354)

- `claude respawn` restarts a session in under a second. When it can't (the session's folder is
  gone), it exits 1 and leaves the session running, so no `claude stop` goes before it.
- Session crons and self-paced `/loop` wake-ups survive: both fired on time after a respawn. So
  sessions with schedules are not left out.
- `cliVersion` in `jobs/<id>/state.json` changes only with the session's next turn; `version` in
  `sessions/<pid>.json` is what the process really runs. Going by the first would respawn an idle
  session again and again.

## Behaviour

- **Automatic**, on by default (`[respawn] enabled`, `idle_minutes = 10` in `agent.toml`;
  `pooltime agent set --auto-respawn on|off`). A session is respawned when it runs an older version
  than the installed one, no turn or background work runs, it is not waiting for an answer, nothing
  was written for `idle_minutes`, no terminal is attached, its folder is there and it isn't moving.
- One at a time. The next one in a profile waits until the last has been seen on the new version for a
  minute. A respawn that fails, or a session not running or still on its old version by then, stops
  the automatic ones on that profile until a newer version is installed (or the agent restarts), so
  a broken release costs one session at most. Anything that only kept a respawn from being tried (a
  move, a listing that failed) stops nothing.
- The session's lock is held until `claude respawn` ends, so a reply meanwhile waits. Everything that
  made it due is checked again under that lock.
- **By hand:** `pooltime fleet respawn <session>` (whatever its version), `--all` (every outdated
  one), `Ctrl+L` in the view, `POST /fleet/v1/sessions/{id}/respawn`. A busy session is respawned
  when its work ends; a stopped one already starts on the new version.
- Sessions report `claude: {version, update, pending, error}`; the view marks outdated ones.

## Left to the builder

Names, where the mark goes in the view. The phone app is a follow-up (it ignores the new field).
