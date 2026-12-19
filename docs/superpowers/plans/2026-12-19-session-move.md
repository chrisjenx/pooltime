# Session move and `@remote` / `@local` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Move a fleet background session (conversation, code, ignored non-build files, schedules) from one machine to another and resume it there; add `local`/`remote` machine tags with `@remote`/`@local` targets.

**Architecture:** The fleet server runs a persisted per-move state machine. Agents do the work as long-lived background tasks driven by on-disk move records, start each step on a command and report progress in their regular `MachineReport`. Packs (tar.zst: git bundle + WIP commit, ignored files, conversation files, durable crons) travel through the server's upload store, made durable and machine-uploadable. Ownership changes only at the server's commit; the target resumes with `claude --bg --resume <sid>` (same ids, spike-proven).

**Tech Stack:** Rust (tokio, axum, serde, git CLI), new crate `tar` (pack archive, zstd already a dependency); Kotlin Multiplatform app in `apps/mobile`.

**Spec:** `docs/superpowers/specs/2026-12-19-session-move-design.md` — the "Spike results" section at its end overrides earlier steps where they differ.

## Global Constraints

- Public repo: no real hostnames, IPs, user names, emails, tokens or `/Users/<name>` paths in code, tests, docs or commits. Tests use `mini-1`, `laptop`, `/Users/me`, `example.lan`.
- No network in tests. Gates before every commit: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.
- Every persisted file is written atomically (`fsutil::atomic_write`, 0600); private dirs via `tls::create_private_dir`.
- Never log prompt/transcript content, file names of carried ignored files, or `.env` contents. Packs stored 0600.
- Conventional commits ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Never edit versions or `CHANGELOG.md`.
- Older agents/views/servers must keep working: new fields `#[serde(default, skip_serializing_if = …)]`; new command kinds gated by capability `move`; `MachineLocation` has `#[serde(other)]`.
- Claude Code tested range for move = rewind's (`claude::rewind::TESTED_FROM`..`TESTED_BELOW`); refuse outside it and when target CC < source CC.
- Spec values: wind-down limit 10 min; ignored file ≤ 5 MiB each, ≤ 50 MiB total (session-written files exempt from per-file limit); pack cap 200 MiB; pack deleted at commit/abort else 2 h after upload; prepare timeout 15 min after upload (extended while target reports clone/fetch progress).

## Review Focus

1. **Session asks a question during wind-down** → the owner's reply goes through (replies are not blocked by the moving marker) and wind-down continues. Test: Task 8 `reply_allowed_while_marked_moving`.
2. **Moving a session back to a machine that hosted it before** (stale `jobs/<job>` record there) → target runs `claude rm <job>` before resuming, resume keeps ids. Test: Task 10 `go_removes_stale_job_record_first`.
3. **Target already has the session's branch checked out** → new worktree on `<branch>-moved-<n>`, owner's checkout untouched. Test: Task 10 `unpack_uses_new_branch_when_checked_out`.
4. **Laptop sleeps right after the upload** → server still commits and the target resumes; source cleanup runs when the laptop next reports. Test: Task 11 `source_offline_after_upload_still_completes`.
5. **Unknown big build folder that's git-ignored** → skipped by the size limits, listed in the skipped list, pack under cap. Test: Task 9 `large_unknown_ignored_dir_is_skipped_and_listed`.

---

## Part 1 — `@remote` / `@local` (own PR: `feat(fleet): @remote and @local machine targets`)

### Task 1: Machine location tag

**Files:**
- Modify: `src/fleet/proto.rs` (next to `MachineRole` ~187; `MachineReport` ~502; `MachineInfo` ~616)
- Modify: `src/fleet/agent/config.rs` (`AgentConfig` ~12), `src/fleet/agent/report.rs` (`build` ~18, `same_ignoring_jitter` ~115)
- Modify: `src/fleet/server/registry.rs` (`machine_infos` ~392)
- Modify: `src/cli/agent.rs` (`AgentCmd::Set` ~70, handler ~1123), `src/fleet/service.rs` (headless install ~85)

**Interfaces:**
- Produces: `pub enum MachineLocation { Local, #[default] #[serde(other)] Remote }` (`snake_case`, `as_str()`); `MachineReport.location: Option<MachineLocation>`; `MachineInfo.location: Option<MachineLocation>`; `AgentConfig.location: Option<MachineLocation>` (unset = not written); `fn effective_location(r: &MachineReport) -> MachineLocation` in `proto.rs` (`None` → `Remote`).

- [ ] **Step 1: Tests** in `proto.rs` tests: `location_parses_unknown_as_remote` (`"local"`→Local, `"remote"`→Remote, `"moon"`→Remote); `report_without_location_is_remote` (`effective_location` of a report with `location: None` == Remote). In `config.rs`: `location_round_trips_and_unset_is_omitted` (save/load; `None` writes no `location` key). In `cli/agent.rs` tests (or config): `headless_install_sets_remote_when_unset` and `…keeps_explicit_local`.
- [ ] **Step 2:** Run `cargo test location` — fails (types missing).
- [ ] **Step 3:** Implement. `agent set --location local|remote` (value parser like `parse_role`); printing the new placement summary includes `location`. Headless service install sets `location = remote` in `agent.toml` only when unset; a non-headless install leaves it unset. `report::build` reports `cfg.location` as is (`None` → the server treats it as Remote). The owner sets the laptop to `local` explicitly; docs say so.
- [ ] **Step 4:** `cargo test location` passes; full gates.
- [ ] **Step 5:** Commit `feat(fleet): machines carry a local/remote location tag`.

### Task 2: `@remote` / `@local` targets in placement, view and CLI

**Files:**
- Modify: `src/fleet/server/placement.rs` (`Request` ~48, `choose` ~410), `src/fleet/server/registry.rs` (`place` ~569), `src/fleet/server/routes.rs` (dispatch ~750)
- Modify: `src/fleet/view/model.rs` (`NewSession` ~761, `parse` ~835, `mention_suggestions` ~1008), `src/fleet/view/app.rs` (`placement` ~2224, hint), `src/fleet/view/ui.rs` (`place_spans` ~894)

**Interfaces:**
- Consumes: Task 1 `effective_location`.
- Produces: `pub enum Target<'a> { Auto, Machine(&'a str), Location(MachineLocation) }` in `placement.rs`; `Request.requested: Target<'a>` (replaces `Option<&str>`); `Registry::place(&mut self, repo: &str, requested: Target<'_>, needs: &str, now: Instant)`; `pub fn parse_target(s: Option<&str>) -> Target<'_>` (`"@remote"`/`"remote"`-with-`@` → Location; anything else Machine; None → Auto). Wire: dispatch `machine` may be `"@remote"` / `"@local"`. New `placement_rule::LOCATION = "location"`; `PlacementError::NoLocation { location: MachineLocation }` → 409 "no online remote machine can take this session".
- View: `NewSession.location: Option<MachineLocation>`; `@remote`/`@local` are checked before machine names; a machine literally named `remote`/`local` is matched by name only when no machine has that tag.

- [ ] **Step 1: Tests** in `placement.rs`: `location_target_only_considers_tagged_machines` (laptop Local + mini-1 Remote, laptop least loaded → `@remote` picks mini-1, rule `location`, summary starts `mini-1:`); `location_target_without_candidates_errors` (all Local → `NoLocation`); `location_target_uses_clone_fallback_like_requested` (only remote machine lacks the repo but can clone → chosen with clone). In `model.rs`: `parse_takes_remote_and_local_words` (`"@remote fix it"` → location Remote, prompt `"fix it"`); `machine_named_remote_wins_only_without_tags`; `mention_suggestions_lists_remote_and_local_first_for_at`.
- [ ] **Step 2:** Run them — fail.
- [ ] **Step 3:** Implement. Location branch of `choose`: candidates = online with `effective_location == loc`, then the automatic pipeline (repo / clone fallback as the requested branch allows, disk, pressure, score, role). Hint line: `@remote → mini-1 (least loaded …)` using the placement summary the view already computes; when no machine is tagged, hint says `no remote machine online`. `pooltime view start --machine @remote` works through the same server path.
- [ ] **Step 4:** Tests pass; gates.
- [ ] **Step 5:** Commit `feat(fleet): @remote and @local pick a machine by location`.

### Task 3: App targets and docs for locations

**Files:**
- Modify: `apps/mobile/core/src/commonMain/kotlin/dev/pooltime/core/sessions/NewSession.kt` (`Targets`, `NewSessionRequest.parse` ~69), `apps/mobile/core/src/commonMain/kotlin/dev/pooltime/core/proto/Proto.kt` (`location` on machine)
- Modify: app's `@` completion source (same file family as `NewSessionScreen.kt`), its tests under `apps/mobile/core/src/commonTest`
- Modify: `docs/fleet.md` (agent setup ~151, New sessions ~618, Targeting ~1496), `docs/mobile.md`

- [ ] **Step 1:** Kotlin tests `parsesRemoteAndLocal`, `machineNamedRemoteOnlyWithoutTags` mirroring Task 2.
- [ ] **Step 2:** Run `cd apps/mobile && ./gradlew :core:allTests` (or the repo's documented JVM test task) — fail.
- [ ] **Step 3:** Implement; request sends `machine: "@remote"`.
- [ ] **Step 4:** Tests pass. Docs: `agent set --location`, default (unset = remote; set the laptop to `local`), `@remote`/`@local` in New sessions.
- [ ] **Step 5:** Commit `feat(app): @remote and @local targets`. Open PR 1, CI green, merge.

---

## Part 2 — Moving a session (PR 2: `feat(fleet): move a session to another machine`)

### Task 4: Move protocol types

**Files:**
- Modify: `src/fleet/proto.rs` (`capability` ~19-58, `Command` ~1182, `Command::capability` ~1356, `MachineReport`, `SessionInfo` ~391)
- Modify: `src/fleet/agent/runner.rs` (`session_of`, `session_of_mut`, `changes_sessions`, `kind_of`, `target_of`, `canonical_command` ~2364-2490), `src/fleet/agent/report.rs` (`capabilities` ~68)
- Modify: `Cargo.toml` (add `tar = "0.4"`)

**Interfaces (Produces, all in `proto.rs`):**
- `capability::MOVE = "move"`.
- `pub enum MoveStep { Requested, WindingDown, Stopping, Packing, Uploading, Uploaded, Downloading, Cloning, Unpacking, Prepared, Committed, Resuming, Running, CleaningUp, Done, Aborting, Aborted, Failed }` plus a last `#[serde(other)] Unknown` variant (`snake_case`).
- `pub struct MoveProgress { pub move_id: String, pub session_id: String, pub side: MoveSide, pub step: MoveStep, pub detail: Option<String>, pub error: Option<String>, pub pack: Option<PackRef>, pub skipped: Vec<Skipped>, pub started_job: bool }` with `pub enum MoveSide { Source, Target }`, `pub struct PackRef { pub upload_id: String, pub size: u64, pub sha256: String }`, `pub struct Skipped { pub path: String, pub bytes: u64, pub why: String }` (≤ 50 entries, biggest first).
- `MachineReport.moves: Vec<MoveProgress>` (default, skip if empty).
- `pub struct Moving { pub move_id: String, pub to: String, pub from: String, pub step: MoveStep, pub error: Option<String>, pub started_at: String }`; `SessionInfo.moving: Option<Moving>`, `SessionInfo.moved_from: Option<String>`.
- Commands (`capability()` → `MOVE`): `MoveStart { move_id, session_id, to: String, force: bool }`, `MoveUnpack { move_id, session_id, from: String, pack: PackRef, name: String, model: Option<String>, profile: Option<String>, repo: Option<String>, clone: Option<String> }`, `MoveGo { move_id }`, `MoveFinish { move_id }`, `MoveAbort { move_id }`. Agent maps them: `changes_sessions` true for all; `session_of` → `session_id` where present.
- `pub fn valid_move_id(s: &str) -> bool` (`m` + 16 lowercase hex).

- [ ] **Step 1: Tests** in `proto.rs`: `move_commands_round_trip_and_need_move_capability`; `old_report_without_moves_parses`; `unknown_move_step_parses_as_unknown`; `session_info_moving_skipped_when_none` (serialised JSON has no `moving` key).
- [ ] **Step 2:** Run — fail.
- [ ] **Step 3:** Implement; agent advertises `move` only when its Claude Code version passes the rewind gate (`claude::rewind::supported`). `handle` arms return `CommandResult::err("not implemented")` until Task 8.
- [ ] **Step 4:** Pass; gates.
- [ ] **Step 5:** Commit `feat(fleet): move protocol types`.

### Task 5: Durable, machine-uploadable upload store

**Files:**
- Modify: `src/fleet/server/uploads.rs`, `src/fleet/server/routes/uploads.rs`, `src/fleet/server/mod.rs` (`start_upload_sweeps` ~457)
- Test: `src/fleet/server/uploads.rs` tests, `tests/it/fleet_uploads.rs`

**Interfaces:**
- Produces: index persisted at `<dir>/index.json` (atomic, 0600; written on create/complete/fetched/delete, not per chunk — `received` is rebuilt from a sidecar bitmap or re-requested: on reload, an incomplete upload keeps its chunks and `status` reports missing ones); `Uploads::new` no longer wipes `dir`, it loads the index and deletes orphan `.part` files not in it. Data files created 0600.
- `pub enum UploadKind { Session, MovePack }` on each upload; `MovePack` uses `max_file = MOVE_PACK_MAX (200 << 20)` and `ttl_after_complete = 2 h`; `Session` unchanged.
- `Uploads::create_pack(owner: &str /* "machine:<name>" */, move_id: &str, fetcher: &str /* target machine */, req: &UploadRequest, now) -> Result<UploadState, UploadError>`; `content(machine, id, …)` allows the upload's `machine` (= fetcher) in state `Complete` or `Fetching` for packs.
- Routes: `POST /fleet/v1/moves/{move_id}/pack` (Machine role; only the move's source machine — checked via Task 6 store), chunk `PUT /fleet/v1/uploads/{id}/chunks/{i}` and `GET …/status` accept a Machine owner for packs; `GET /fleet/v1/uploads/{id}/content` unchanged.

- [ ] **Step 1: Tests:** `index_survives_restart` (create, put all chunks, check → Complete; new `Uploads::new` on same dir → status Complete, content readable); `incomplete_upload_resumes_after_restart` (2 of 3 chunks, restart, status lists chunk 2 missing, put it, check ok); `orphan_parts_removed_on_start`; `pack_over_200_mib_refused`; `pack_files_are_0600`; `pack_fetchable_only_by_target`; `pack_swept_two_hours_after_complete`.
- [ ] **Step 2:** Run — fail.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Pass; existing `fleet_uploads` integration tests still pass; gates.
- [ ] **Step 5:** Commit `feat(fleet): uploads survive a server restart and machines can upload move packs`.

### Task 6: Server move store and state machine

**Files:**
- Create: `src/fleet/server/moves.rs` (store + pure state machine), `src/fleet/server/routes/moves.rs`
- Modify: `src/fleet/server/mod.rs` (`Settings` ~41, `FleetState` ~196, `Hosted::open` ~756), `src/fleet/server/routes.rs` (router ~75), `src/fleet/server/registry.rs` (holder switch, session overlay), `src/fleet/server/placement.rs` (target resolution reuse)

**Interfaces:**
- Consumes: Task 2 `Target`, `Registry::place`; Task 4 types; Task 5 `create_pack`, `delete`.
- Produces:
  - `pub struct MoveRecord { id, session_id, profile: Option<String>, from: String, to: String, state: MoveStep, detail: Option<String>, error: Option<String>, pack: Option<PackRef>, created_at: SystemTime, updated_at: SystemTime, committed_at: Option<SystemTime>, target_started: bool, source_done: bool, target_done: bool, force: bool }` (serde).
  - `pub struct MoveStore` — `open(fleet_dir: Option<&Path>) -> MoveStore` (file `moves.json`, `VersionBook` pattern), `get`, `by_session`, `active()`, `put(rec)` (atomic). Done/Aborted/Failed kept 7 days.
  - Pure: `pub fn advance(rec: &MoveRecord, ev: MoveEvent, now: SystemTime) -> (MoveRecord, Vec<MoveAction>)` with `pub enum MoveEvent { SourceReport(MoveProgress), TargetReport(MoveProgress), AbortRequested, Tick }` and `pub enum MoveAction { Send { machine: String, command: Command }, DeletePack(String), SwitchHolder { session_id, to: String } , Notify }`.
  - Rules: source `Uploaded` (with pack) → `Send MoveUnpack` to target; target `Prepared` → state `Committed` (persist **before** any action), `SwitchHolder`, `DeletePack`, `Send MoveGo`; target `Running` → `Send MoveFinish` to source (re-sent on Tick until source reports `Done`); `AbortRequested` or Tick past deadline (15 min after `Uploaded`, extended while target step is `Downloading`/`Cloning`/`Unpacking` with fresh `updated_at` ≤ 5 min old) → if not committed: `Send MoveAbort` to both, `DeletePack`, state `Aborting` → `Aborted` when source reports `Aborted`; if committed: AbortRequested refused (`error: "already moved"`), no deadline back to source. Source/target `Failed` before commit → abort path; target `Failed` after commit → state stays `Committed` with error shown, Tick re-sends `MoveGo` every 2 min while target online and `target_started == false`.
  - Routes: `POST /fleet/v1/sessions/{id}/move {"to": "<machine>|@remote|@local", "force": bool}` (View) → `202 {"move_id", "to"}`; refusals 409 with message: same machine, target offline, profile not served, either side lacks `move`, target CC < source CC (from `MachineReport.cc_version`), session already moving. `GET /fleet/v1/moves/{id}` (View) → `MoveRecord` JSON. `POST /fleet/v1/moves/{id}/abort` (View).
  - Registry: `SessionInfo.moving` filled from active records when building snapshots; `SwitchHolder` makes the target the claimed holder of `session_id` (source rows for that id dropped from snapshots after commit).
  - A driver task: on every machine report with `moves`, feed matching records through `advance` and execute actions (`Registry::enqueue`); a 30 s Tick timer.

- [ ] **Step 1: Tests** (pure, in `moves.rs`): `uploaded_sends_unpack_to_target`; `prepared_commits_before_go` (returned record `committed_at.is_some()` and actions order `SwitchHolder, DeletePack, Send MoveGo`); `abort_before_commit_aborts_both_sides`; `abort_after_commit_refused`; `deadline_aborts_uncommitted_move`; `deadline_extended_while_target_cloning`; `source_offline_after_upload_still_completes` (no source events after Uploaded; target Prepared → Committed → Running; MoveFinish resent on Tick); `failed_go_after_commit_retries_not_source`; `store_survives_reopen`. Routes (`tests/it/fleet_server.rs` style): `move_refused_to_same_machine`, `move_refused_without_capability`, `move_returns_202_with_id`.
- [ ] **Step 2:** Run — fail.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Pass; gates.
- [ ] **Step 5:** Commit `feat(fleet): server drives session moves with a commit point`.

### Task 7: Agent move records, moving marker and update hold

**Files:**
- Create: `src/fleet/agent/moves/mod.rs` (records, registry of running moves), `src/fleet/agent/moves/record.rs`
- Modify: `src/fleet/claude/actions.rs` (`stop_session` ~152, `remove_session` ~158), `src/fleet/claude/rewind.rs` (`rewind` ~814), `src/fleet/claude/lock.rs` (message parameter), `src/fleet/agent/update.rs` (`Shared` ~75, `busy` ~136), `src/fleet/agent/runner.rs` (`run` ~209 load records; report `moves`)

**Interfaces:**
- Produces: `pub struct AgentMove { pub id: String, pub session_id: String, pub side: MoveSide, pub step: MoveStep, pub peer: String /* other machine */, pub detail, pub error, pub pack: Option<PackRef>, pub job_id: Option<String>, pub was_running: bool, pub workdir: Option<PathBuf>, pub ref_name: Option<String>, pub skipped: Vec<Skipped>, pub started_job: bool, pub updated_at: SystemTime }` saved at `<state_dir>/moves/<id>.json`.
- `pub struct Moves` (Arc): `load(state_dir) -> Moves`, `put(&AgentMove)`, `get(id)`, `moving(session_id) -> Option<String /*peer*/>`, `progress() -> Vec<MoveProgress>` (for the report), `prune(7 days, finished only)`.
- `pub fn moving_marker(session_id) -> Option<String>` hook used by `ClaudeCli`: a process-global `static MOVING: Mutex<HashMap<String,String>>` in `lock.rs` with `set_moving(sid, to)`, `clear_moving(sid)`, `moving_to(sid)`; `stop_session`, `remove_session`, `rewind` check it **before** `lock::wait` and fail with `"the session is being moved to {to}"`; `reply_session` does not check it.
- `update::Shared::hold_move() -> MoveGuard` counted in `busy()` (`"a session is moving"`).

- [ ] **Step 1: Tests:** `records_survive_reload_and_rebuild_marker` (put source record at `WindingDown`, new `Moves::load` → `moving_to(sid) == Some("mini-1")`); `stop_refused_while_marked_moving` (fake claude, stop errors with the move text, no `stop` call made); `reply_allowed_while_marked_moving`; `update_waits_while_a_move_runs`; `finished_records_pruned_after_seven_days`.
- [ ] **Step 2:** Run — fail.
- [ ] **Step 3:** Implement. On load, unfinished records resume their driver (Tasks 8–10 supply drivers; here, a record in a non-terminal step re-sets the marker and holds updates).
- [ ] **Step 4:** Pass; gates.
- [ ] **Step 5:** Commit `feat(fleet): agents keep move records on disk and mark moving sessions`.

### Task 8: Pack and unpack the code (git)

**Files:**
- Create: `src/fleet/agent/moves/git.rs`
- Modify: `src/fleet/claude/rewind.rs` (`safety_ref` ~574 → generalise)

**Interfaces:**
- Consumes: `rewind::checkout_top`, `rewind::safety_ref`.
- Produces:
  - `rewind.rs`: `pub fn snapshot_ref(top: &Path, cwd: &Path, ref_name: &str, message: &str, files: &[String]) -> Result<Option<(String /*ref*/, String /*commit*/)>>`; `safety_ref` becomes a call to it with today's prefix/message (rewind tests unchanged).
  - `pub struct CodeState { pub top: PathBuf, pub rel_cwd: PathBuf, pub branch: Option<String>, pub head: String, pub upstream: Option<String>, pub remote_url: Option<String>, pub github: Option<String> /* owner/repo */, pub wip: Option<String> /* commit */, pub other_unpushed: Vec<String> }`.
  - `pub fn refuse_reason(top: &Path) -> Option<String>` — mid rebase/merge/cherry-pick/revert (`.git` state files), submodules with commits not on their remote, LFS-tracked changed files (`git lfs` attributes on a changed path). Messages name the condition.
  - `pub fn capture(top: &Path, cwd: &Path, move_id: &str, session_id: &str) -> Result<CodeState>` — WIP via `snapshot_ref` at `refs/pooltime/moving/<session>/<move_id>` (tracked + untracked not-ignored; no forced ignored files — those travel in Task 9).
  - `pub fn bundle(state: &CodeState, out: &Path) -> Result<()>` — `git bundle create out <wip or HEAD> [branch] ^<merge-base of HEAD with the remote default branch>`; with no remote default branch known, `^<upstream>` else full history (refused at Task 6 request time when the target lacks the repo and there is no GitHub remote).
  - `pub fn apply(repo: &Path, bundle: &Path, state: &CodeState, worktree_root: &Path, name: &str) -> Result<PathBuf /* new worktree */>` — `git bundle verify` (error "the target can't use this bundle: <git message>"), `git fetch <bundle> <refs>:refs/pooltime/incoming/<name>/*`, `git worktree add <repo>/.claude/worktrees/<name> -b <branch or <branch>-moved-<n> when checked out elsewhere> <HEAD>`, then put the WIP tree in the work tree as unstaged changes (`git read-tree` + `checkout-index` from the WIP tree, then `git reset` to HEAD's index so all changes are unstaged; untracked files stay untracked).
  - `pub fn keep_source(top: &Path, state: &CodeState, session_id: &str) -> Result<String>` — renames `refs/pooltime/moving/...` to `refs/pooltime/moved/<session>/<UTC>`.

- [ ] **Step 1: Tests** (temp repos with a bare "origin"): `capture_records_wip_without_touching_index` (staged + unstaged + untracked; index file bytes and work tree unchanged after); `bundle_contains_only_unpushed_commits` (pushed branch → bundle verifies against a clone of origin and lists only the new commit); `apply_restores_tree_as_unstaged` (clone of origin + bundle → new worktree has identical file contents, `git diff --cached` empty, untracked file present); `unpack_uses_new_branch_when_checked_out` (target's main checkout on that branch → worktree branch `<b>-moved-1`, main checkout unchanged); `refuses_mid_rebase`; `bundle_verify_failure_is_reported`; `safety_ref_unchanged_for_rewind` (existing rewind tests pass).
- [ ] **Step 2:** Run — fail.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Pass; gates.
- [ ] **Step 5:** Commit `feat(fleet): carry a session's code as a git bundle and work-in-progress commit`.

### Task 9: Pack the rest: ignored files, conversation, durable crons

**Files:**
- Create: `src/fleet/agent/moves/pack.rs`, `src/fleet/agent/moves/ignored.rs`, `src/fleet/agent/moves/conversation.rs`, `src/fleet/agent/moves/crons.rs`
- Modify: `src/fleet/agent/cleanup.rs` (export `BUILD_DIR_NAMES` use), `src/fleet/claude/activity.rs` (`CronTracker` ~300)

**Interfaces:**
- Produces:
  - `ignored.rs`: `pub const SKIP_DIRS: &[&str] = &["target","node_modules","build","dist","out",".gradle",".kotlin","DerivedData","Pods",".next",".nuxt",".turbo",".cache",".venv","venv","__pycache__",".build",".swiftpm",".idea"]` (plus `cleanup::BUILD_DIR_NAMES`); skip `.DS_Store`, `*.log`; `pub const FILE_MAX: u64 = 5 << 20; pub const TOTAL_MAX: u64 = 50 << 20;` `pub fn select(top: &Path, written: &[PathBuf]) -> Selection` where `Selection { files: Vec<PathBuf /* rel */>, skipped: Vec<Skipped> }`. Source list: `git ls-files --others --ignored --exclude-standard -z`. Rules in order: `.pooltime/move` (gitignore syntax via `git check-ignore --no-index` against a temp exclude file, or a small matcher: `+pattern` always carry, `-pattern` never) → skip dirs → session-written files always (up to pack cap) → `.env*`/`*.local*` always → per-file and total limits (smallest first until total; rest skipped `why: "over 50 MiB total"`). Skipped sorted biggest first, capped at 50 entries.
  - `conversation.rs`: `pub fn slug(path: &Path) -> String` (every non-ASCII-alphanumeric char → `-`); `pub fn find(config_dir: &Path, session_id: &str) -> Option<PathBuf /* transcript */>` (search `projects/*/<sid>.jsonl`, newest mtime); `pub fn files(config_dir, session_id) -> Vec<(PathBuf /*abs*/, PathBuf /*name in pack*/)>` covering `projects/<slug>/<sid>.jsonl`, `projects/<slug>/<sid>/**`, `tasks/<sid>/**` (no `.lock`), `file-history/<sid>/**`, `session-env/<sid>/**`; `pub fn written_paths(transcript: &Path, cwd_top: &Path) -> Vec<PathBuf>` (Write/Edit/NotebookEdit `file_path` inputs inside the checkout, relative); `pub fn install(config_dir, session_id, new_cwd: &Path, pack_dir: &Path) -> Result<()>` (transcript + sidecars under `projects/<slug(new_cwd)>/`, others at their names).
  - `crons.rs`: `pub struct DurableTask` (serde, unknown fields kept via `#[serde(flatten)]`); `pub fn take_for(project: &Path, session_id) -> Vec<DurableTask>` (entries with `createdBySessionId == sid`); `pub fn write_into(project: &Path, tasks: &[DurableTask], new_project: &Path) -> Result<()>` (merge by `id`, set `createdInProject`, atomic); `pub fn remove_from(project: &Path, ids: &[String]) -> Result<()>`.
  - `activity.rs`: `CronTracker::live_jobs(&self) -> Vec<LiveCron>` with `pub struct LiveCron { pub id: Option<String>, pub cron: String, pub prompt: String, pub recurring: bool }` (extend `feed` to keep prompt/recurring from the CronCreate input).
  - `pack.rs`: `pub struct Manifest { version: u32 /* 1 */, move_id, session_id, name, model: Option<String>, from_machine, old_cwd: PathBuf, code: Option<CodeState>, ignored: Vec<PathBuf>, skipped: Vec<Skipped>, conversation: Vec<PathBuf>, durable_crons: Vec<DurableTask>, session_crons: Vec<LiveCron>, in_flight: Vec<InFlightCmd>, handover: Option<String> }`; `pub struct InFlightCmd { kind: String /* bash|monitor|mcp */, what: String }` (from transcript: background Bash `command` with `run_in_background`, `Monitor` inputs, MCP tool calls whose result says a task started, with no later completion row); `pub fn write(manifest: &Manifest, bundle: Option<&Path>, top: Option<&Path>, conv: &[(PathBuf,PathBuf)], out: &Path) -> Result<u64>` (tar + zstd level 3; entries `manifest.json`, `code.bundle`, `ignored/<rel>`, `conversation/<name>`; files 0600); `pub fn read(pack: &Path, into: &Path) -> Result<Manifest>` (rejects absolute paths and `..`). Pack cap `PACK_MAX = 200 << 20` checked after writing; error names the three biggest parts.

- [ ] **Step 1: Tests:** `large_unknown_ignored_dir_is_skipped_and_listed` (ignored `weird-out/` with a 6 MiB file → skipped `over 5 MiB`, appears first in `skipped`); `skip_dirs_never_carried` (`node_modules/x.js`); `ignored_docs_carried` (`docs/plans/p.md` ignored → carried); `session_written_file_carried_past_file_limit`; `pooltime_move_file_plus_and_minus`; `env_local_always_carried`; `slug_matches_claude_code` (`/Users/me/git/a.b` → `-Users-me-git-a-b`); `conversation_files_found_under_worktree_slug`; `durable_crons_filtered_by_session_and_ids_kept`; `cron_tracker_keeps_prompt_and_recurring`; `pack_round_trip` (write → read → same manifest and files); `pack_rejects_path_traversal`; `pack_over_cap_names_biggest_parts`.
- [ ] **Step 2:** Run — fail.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Pass; gates.
- [ ] **Step 5:** Commit `feat(fleet): pack a session's conversation, ignored files and schedules`.

### Task 10: Agent source and target drivers

**Files:**
- Create: `src/fleet/agent/moves/source.rs`, `src/fleet/agent/moves/target.rs`, `src/fleet/agent/moves/transfer.rs`
- Modify: `src/fleet/agent/runner.rs` (`handle` arms for the five commands; `fetch_upload` ~1818 shared download helper), `src/fleet/claude/actions.rs` (add `resume_bg`), `src/fleet/agent/clone.rs`, `src/fleet/agent/trust.rs`

**Interfaces:**
- Consumes: Tasks 4, 7, 8, 9; `ClaudeCli::{stop, remove, reply_session}`, rewind's private `restart_after_rewind` (make `pub(crate) async fn respawn_job(&self, job: &str) -> bool`), `clone::clone`, `trust::grant`.
- Produces:
  - `ClaudeCli::resume_bg(&self, dir: &Path, session_id: &str, name: &str, model: Option<&str>, prompt: &str) -> Result<Dispatched>` (`claude --bg --resume <sid> --name=<name> [--model=<m>] -- <prompt>`; verifies printed job id == first 8 hex of sid else error "Claude Code started a copy").
  - `ClaudeCli::remove_discarding(&self, job: &str) -> Result<()>` (`claude rm`; if it refuses with a `--discard-unpushed <value>` hint, rerun with that value).
  - `transfer.rs`: `pub async fn upload_pack(link: &Link, move_id: &str, path: &Path) -> Result<PackRef>` (create via `POST /fleet/v1/moves/{id}/pack`, 4 MiB chunks, resume using `status` missing chunks, 5 tries per chunk); `pub async fn download_pack(link, pack: &PackRef, to: &Path) -> Result<()>` (shared Range-resume code with `fetch_upload`, sha256 check).
  - `source.rs`: `pub async fn start(ctx: &MoveCtx, cmd: MoveStart)` spawns the driver: marker → wind-down (if busy or has background work or crons: `reply_session` with the spec's wind-down text; wait until `activity` shows idle with only wake kinds in flight, poll 5 s, limit 10 min; `force` skips) → capture handover (the last assistant text after the wind-down message, ≤ 2 000 chars) → `stop` (+`was_running`) → `refuse_reason` → `capture` → `select` → `pack::write` → `upload_pack` → step `Uploaded` with `pack`. Failure before upload: respawn if `was_running`, clear marker, step `Failed` with error. `pub async fn finish(ctx, id)`: `keep_source`, `remove_discarding(job)`, remove the worktree when its path is under `<repo>/.claude/worktrees/` and the moved ref holds HEAD and the WIP (else keep, detail says why), `crons::remove_from` moved ids, clear marker → `Done`. `pub async fn abort(ctx, id)`: delete moving ref, respawn when `was_running` and not respawned, clear marker → `Aborted`.
  - `target.rs`: `pub async fn unpack(ctx, cmd: MoveUnpack)`: `Downloading` → `pack::read` → find repo by `repo`/GitHub (`Cloning` + `clone::clone` when missing, `remember`) → `git::apply` into `<repo>/.claude/worktrees/<name>` (`name` = `moved-<first 8 of sid>`; existing → `-2`…) → ignored files → `conversation::install` (new cwd = worktree + `rel_cwd`) → `crons::write_into` → `trust::grant` for the worktree → `Prepared`. Never starts a process. `pub async fn go(ctx, id)`: if `jobs/<job>` exists for that id → `claude rm <job>` first; `resume_bg` with the resume note (spec text: old/new folder, branch and `-moved-n` note, all changes unstaged, schedules list, in-flight commands, handover, skipped list summary, rebuild note) → `started_job = true` persisted **before** reporting → verify: when the manifest had `session_crons`, poll `state.json` up to 90 s for `inFlight.kinds` containing `session_cron`; missing → reply once with "Re-create these schedules exactly with CronCreate: …", poll again, still missing → `Running` with `detail: "schedule not restored"` → `Running`. `pub async fn abort(ctx, id)`: if `started_job` refuse (report it); else remove worktree, incoming refs, installed conversation files (only ones it wrote) → `Aborted`.
  - Idempotency: each driver step checks the record's step and skips completed ones; a re-delivered command for a finished step re-reports the record.

- [ ] **Step 1: Tests** (fake claude script like `rewind/tests.rs` `SCRIPT`, extended with `--bg --resume` and `rm` refusal output): `source_winds_down_then_stops_and_uploads` (fake server link stub records chunks); `wind_down_timeout_fails_and_unlocks`; `force_skips_wind_down`; `source_failure_after_stop_respawns`; `go_removes_stale_job_record_first`; `go_detects_copy_started` (fake prints a different job id → error); `go_flags_schedule_not_restored`; `target_abort_after_start_refused`; `finish_keeps_owner_checkout_and_removes_claude_worktree`; `finish_passes_discard_unpushed_after_ref_saved`; `redelivered_unpack_does_not_redo_steps`.
- [ ] **Step 2:** Run — fail.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Pass; gates.
- [ ] **Step 5:** Commit `feat(fleet): agents move sessions out and in`.

### Task 11: Two-machine end-to-end test

**Files:**
- Create: `tests/it/fleet_move.rs`; Modify: `tests/it/main.rs`, `tests/it/fleet_agent.rs` (make `FAKE_CLAUDE` support `--bg --resume`, write `jobs/<job>/state.json`, `rm`)

- [ ] **Step 1: Tests:** `moves_a_session_between_two_agents` (server + agents `laptop` and `mini-1`, each with its own fake claude and a clone of one bare origin; laptop session with a WIP change, an ignored `docs/plan.md`, a durable cron entry; `POST …/move {"to":"@remote"}` with laptop `local`, mini-1 `remote` → eventually move `done`; mini-1's calls include `--bg --resume <sid>`; mini-1 worktree has the WIP change unstaged and `docs/plan.md`; `scheduled_tasks.json` there has the cron with the same id; laptop's call log has `rm`, ref `refs/pooltime/moved/<sid>/…` exists, laptop main checkout byte-identical); `abort_before_commit_restores_source`; `source_offline_after_upload_still_completes` (stop the laptop agent after `uploaded`, move reaches `running`; restart laptop agent → `done`); `server_restart_mid_move_resumes` (restart server after `uploaded`).
- [ ] **Step 2:** Run `cargo test --test it fleet_move` — fail until wiring is right; fix wiring gaps (not behaviour) found here.
- [ ] **Step 3:** Pass; gates.
- [ ] **Step 4:** Commit `test(fleet): two-machine session move end to end`.

### Task 12: View and CLI

**Files:**
- Modify: `src/fleet/view/app.rs` (`list_key` ~1692, `enum Action`), `src/fleet/view/mod.rs` (actions ~455), `src/fleet/view/client.rs` (~518), `src/fleet/view/ui.rs` (`row` ~181, `footer_text` ~499, `help_cells` ~606), `src/cli/fleet.rs` (`FleetCmd` ~16)

**Interfaces:**
- Produces: `Client::move_session(&self, session_id: &str, to: &str, force: bool) -> Result<MoveAccepted>`, `Client::abort_move(&self, move_id: &str)`, `Client::get_move(&self, move_id) -> Result<MoveRecord>`; view key **`ctrl+g`** on a selected session opens a picker (`@remote`, `@local`, then online machines serving the session's profile with their placement summary line; the session's own machine not listed); on a moving session `ctrl+g` offers "abort move"; row text while moving: `moving → mini-1 · packing` (error in red: `move failed: <error>`); help cell `ctrl+g move`. CLI: `pooltime fleet move <session-id-or-name> <machine|@remote|@local> [--force]` prints progress lines until done/failed (poll `GET /fleet/v1/moves/{id}` every 2 s), and `pooltime fleet move --abort <session>`.

- [ ] **Step 1: Tests** (view `tests.rs` style, and CLI arg parsing): `ctrl_g_opens_move_picker_without_own_machine`; `picker_choice_sends_move`; `moving_row_shows_step`; `ctrl_g_on_moving_session_offers_abort`; `cli_move_parses_target_and_force`.
- [ ] **Step 2:** Run — fail.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Pass; gates.
- [ ] **Step 5:** Commit `feat(view): move a session from pooltime view and the CLI`.

### Task 13: App: move action and progress

**Files:**
- Modify: `apps/mobile/core/.../net/FleetApi.kt` (~283), `core/.../proto/Proto.kt` (`moving`, `movedFrom`, `MoveRecord`), `core/.../repo/SessionsRepository.kt`, `core/.../vm/SessionDetailViewModel.kt`, `ui/.../screens/SessionDetailScreen.kt` (menu ~332-362, sheets ~411), session list row component
- Test: `apps/mobile/core/src/commonTest/...`

- [ ] **Step 1:** Tests: `moveSendsTargetAndForce`, `movingSessionShowsStep`, `abortMoveCallsAbort`.
- [ ] **Step 2:** Run the core tests — fail.
- [ ] **Step 3:** Implement "Move to…" in the session menu (bottom sheet: Remote, Local, machines), step chip on the session row/detail, "Abort move" while moving; push on done/failed uses the existing session push (`Notify` action from Task 6 → existing push path with title "Moved to mini-1" / "Move failed").
- [ ] **Step 4:** Tests pass; `./gradlew :app:assembleDebug` (or the repo's documented build) succeeds.
- [ ] **Step 5:** Commit `feat(app): move a session to another machine`.

### Task 14: Docs

**Files:** `docs/fleet.md` (new "Moving a session" section after "Rewinding a session"; Keys; Command delivery; What leaves a machine — packs hold `.env` files and transcripts, 0600, deleted at commit/abort or 2 h; Known limits), `docs/mobile.md`, `README.md` feature list line.

- [ ] **Step 1:** Write the section from the spec: steps the owner sees, what moves / what doesn't, ignored-file rules and `.pooltime/move`, schedules, limits (code rewind to before the move, MCP tasks restarted from handover, repos the target can't clone refused, mid-rebase etc. refused), abort, routes and CLI.
- [ ] **Step 2:** Commit `docs: moving a session between machines`. Open PR 2; CI green; merge.

---

## Ship and install (after both PRs merge)

- [ ] Release: merge the release-please PR once CI is green; confirm the tag, GitHub release and Homebrew tap update.
- [ ] Laptop: `brew upgrade pooltime`, restart the fleet agent; `pooltime agent set --location local`.
- [ ] Fleet server (LXC): owner-run deploy per the host's infra repo (bump the pinned version); minis update via fleet auto-update; set `location = remote` on minis if unset.
- [ ] Live check: start a throwaway session on the laptop (`@laptop`), move it `@remote`, confirm it resumes, remembers, has its WIP and a session cron; move it back; clean up.
