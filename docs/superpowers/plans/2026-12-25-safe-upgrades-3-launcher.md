# Launcher and two slots: implementation plan (part 3 of #422)

**Goal:** a machine's old agent keeps running until the new one has signed in, and comes back by
itself when the new one fails.

**Spec:** `docs/superpowers/specs/2026-12-25-safe-upgrades-design.md`, "Launcher and slots" and
"Moving a service to the launcher".

**How it differs from the spec's words:** the old worker is not parked in place. It exits, and a
fresh process from its slot waits on standby during the trial, loaded and signed in. A worker so
goes one way only (standby, active, gone), and nothing it left running can act twice. That standby
is also the judge of whether the server answers.

**Constraints:** the launcher has no fleet logic, tokens or network. Both sides ignore lines they
don't know. Tests use temporary homes, made-up workers and made-up service labels.

## Pieces

- `src/fleet/launcher/proto.rs`: the lines. To a worker: `active`, `ready V`, `failed V WHY`. From
  one: `ready V`, `try V`, `switch`, `heard`, `answers`, `silent`.
- `src/fleet/launcher/slots.rs`: `launcher/`, `slots/<version>/`, `slots.json`, `launcher.json`.
- `src/fleet/launcher/state.rs`: `Machine::on(Event, Instant) -> Vec<Do>`, no I/O.
- `src/fleet/launcher/mod.rs`: runs it with real processes (`pooltime agent launch`).
- `src/fleet/agent/launched.rs`: the worker's side (standby, `heard`, `switch`).
- `src/fleet/agent/update.rs`: trial instead of re-execution; refused versions; the command put
  back; the pool moved only after the trial.
- `src/fleet/launcher/adopt.rs`: moving a service to the launcher, and back.
- `src/fleet/service.rs`, `src/cli/agent.rs`, `src/fleet/agent/doctor.rs`: install, run, doctor.

## Tasks

- [x] 1. Lines, slots and the state machine, each event tested.
- [x] 2. The process layer, tested with made-up workers (shell scripts): exits at once, hangs before
  ready, never reports, crashes later, server down in the trial, launcher killed.
- [x] 3. The worker's side and the update.
- [x] 4. Install, move and back, doctor.
- [x] 5. Docs; a made-up agent under a made-up launchd label, two versions, one broken.
- [ ] 6. Fresh review, then ask the owner.

## Watch for

- systemd sends SIGTERM to every process of the unit: a worker that leaves cleanly in a trial, or
  on standby, is no proof against its version.
- A Mac asleep during a trial: the clock must not run on.
- A config the agent can't read, or a second agent holding the lock, is not the version's fault.
- `pooltime fleet update` on a refused version tries it once, not for as long as it hurries.
- A worker in a slot must still know how pooltime was installed.
