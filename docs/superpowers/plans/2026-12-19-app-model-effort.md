# Plan: see and change a session's model and effort

Spec: `docs/superpowers/specs/2026-12-19-app-model-effort-design.md` (restart mechanism, placement A,
no note line). Gates before every commit: `cargo fmt --check`, `cargo clippy --all-targets -- -D
warnings`, `cargo test`, and for app changes `cd apps/mobile && ./gradlew -q
:ui:testAndroidHostTest :androidApp:assembleDebug` (with `ANDROID_HOME`). No network in tests.

The Rust tasks (1-4) and the app tasks (5-6) only share the protocol below, so they run in two
tracks and meet at the end.

## Protocol (both tracks)

- Agent capability `session_model`; server capability `session_model`.
- `SessionInfo.model_info` (optional object): `model`, `effort` (last answer's), `model_flag`,
  `effort_flag` (job `respawnFlags`), `effort_fixed_by` (`"CLAUDE_CODE_EFFORT_LEVEL"` when the
  job's `providerEnv` sets it), `pending` {`model`, `effort`, `since` (unix ms), `error`}. Every
  field optional; absent fields are omitted.
- `ProfileInfo.default_model` (optional string): the profile's `settings.json` `model`.
- `POST /fleet/v1/sessions/{id}/model` body `{"model": "sonnet"|null, "effort": "low"|null}`; at
  least one set. Model: `valid_model` or `default`; effort: `low|medium|high|xhigh|max|default`.
  Answer: the usual `CommandOutcome`; `result.model_change` is `applied`, `next_start` or
  `after_turn`. 400 for bad values, 409-style refusal (the registry's "does not support") for an
  agent without the capability.
- `POST /fleet/v1/dispatch` gains `effort`.

## Task 1: proto (Rust)

`src/fleet/proto.rs`: `capability::SESSION_MODEL`, `server_capability::SESSION_MODEL`,
`ModelInfo`, `PendingModel`, `SessionInfo.model_info` (skip if none, in `Default`),
`ProfileInfo.default_model`, `Command::SetModel { session_id, model, effort }` (capability
`session_model`; in `session_of`/`session_of_mut`), `Command::Dispatch.effort` (its capability:
`session_model`, checked first), `CommandResult.model_change`. Round-trip tests.

## Task 2: agent observes (Rust)

- `src/fleet/claude/model.rs` (new): `Flags` read/replace for `respawnFlags` (both `--x v` and
  `--x=v` forms, `"default"` removes), `last_answer(transcript) -> (model, effort)` reading only
  the file's tail (last 256 KiB, widened once to 2 MiB when no assistant row is found), cached by
  (path, len, mtime). `model_info(config_dir, job_id, transcript)`.
- `list.rs` `entry()` fills `model_info` (job state already read there; read `respawnFlags` and
  `providerEnv` in `state.rs`).
- `profiles.rs` `infos()` fills `default_model` from each profile's `settings.json`.
- Capability listed in `report.rs`.
- Tests: flags parsing/replacing, tail reader with sidechain and `<synthetic>` rows, list fixture.

## Task 3: agent changes (Rust)

- `jobfiles::set_flags(config_dir, job, model, effort)`: guarded patch of `respawnFlags`.
- `ClaudeCli::set_model(session_id, model, effort) -> Result<ModelChange>` in
  `src/fleet/claude/model.rs`: validate; under the session lock; find the job; read the row's
  state and whether it runs (`session_row`); stopped → patch → `next_start`; running idle →
  `claude stop`, patch, `claude respawn` (wait like `restart_after_rewind`) → `applied`;
  working/blocked → record pending (static map by session id, with profile config dir) →
  `after_turn`.
- `apply_pending(cli, sessions)`: called from the report loop per profile after listing; for each
  pending whose session is now idle, apply in a spawned task; on error keep it with `error`, on
  success drop it. `model_info.pending` comes from the map.
- `dispatch_with_model` takes `effort` too (`--effort=`); runner passes `Command::Dispatch.effort`.
- Runner: `Command::SetModel` → `CommandResult { model_change }`.
- Tests with a fake `claude` script (see existing `actions.rs` tests) and job files: stopped,
  idle (stop+respawn called, flags patched), working (pending, then applied by `apply_pending`),
  default removes, invalid refused, failure kept.

## Task 4: server (Rust)

- `routes.rs` `session_action`: `"model"` → `SetModel` (validation as above).
- `server_capability::SESSION_MODEL` listed in `registry.rs`.
- `StartRequest.effort` → `Command::Dispatch.effort`; validated.
- `place_among` takes a set of needed capabilities; `start_session` builds it from folder,
  profile, model, effort, images.
- `tests/it/`: model route reaches the agent and answers; old agent refused; dispatch with effort
  places only on a capable agent.

## Task 5: app core (Kotlin)

- `Proto.kt`: `ModelInfo`, `PendingModel`, `SessionInfo.modelInfo`, `ProfileInfo.defaultModel`,
  `CommandResult.modelChange`, capability constants.
- `FleetApi.setModel(sessionId, model, effort)`; `dispatch(..., model, effort)`.
- `core/.../model/ModelLabels.kt`: alias list, `label("claude-opus-5-5") == "Opus 5.5"`, aliases
  `Opus`, route ids as is, family of an id, button label rules, effort levels.
- `SessionDetailViewModel`: `ModelControl` state (`Hidden`, `Idle`, `Pending`, `Failed`) derived
  from the session row, capabilities and the last `setModel` outcome; `changeModel(model, effort)`.
- `commonTest`: labels, decoding old/new agent fixtures, state machine.

## Task 6: app UI (Kotlin)

- `ModelButton` in the composer's `extra` slot (idle/pending/failed, 48 dp target, semantics).
- `ModelSheet` (`ModalBottomSheet`, effort segments or radio rows, model radios, pinned Switch,
  pending and error lines).
- Details section, list pill, New session pickers.
- Roborazzi tests: button idle/pending/failed, sheet (light and dark), sheet pending and failed.

## Task 7: docs

`docs/mobile.md`, `docs/fleet.md`; `scripts/check-docs.sh`.
