# Cross-machine actions, phase 1: `fleet_fetch` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A session can copy a file from another fleet machine's shared folders into its own work
tree with the `fleet_fetch` MCP tool. The bytes go through the fleet server's upload store and
never through a transcript.

**Architecture:** `fleet_fetch` (server, `pooltime-fleet` MCP) creates an action row and sends
`Command::ActionFetch` to the target agent. The target checks its `[actions]` policy, uploads the
file as a new `UploadKind::Action` upload addressed to the requesting machine, and answers. The
server then sends `Command::ActionReceive` to the requester, whose agent downloads it into
`<to>/.pooltime-fetched/`. The tool waits up to 45 s and otherwise answers `in progress (<id>)`;
`fleet_action_status` reads the row later.

**Tech Stack:** Rust (tokio, axum, reqwest, serde), the existing fleet server, agent and upload
store.

**Spec:** `docs/specs/2026-12-19-cross-machine-actions.md` (phase 1, plus "Settled after the
builder check").

## Global Constraints

- Gates before every commit: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test`, and `scripts/check-docs.sh` (with `PATH=$HOME/.cargo/bin:$PATH`). No network in
  tests.
- Public repo: no real hostnames, IPs, usernames, emails, tokens or session ids. Use placeholders
  such as `mini-1`, `laptop`, `/Users/me`.
- Compatibility: older agents, views and apps must keep working against a newer server, and the
  other way round. New proto fields are additive and `skip_serializing_if` empty. New commands are
  gated by capabilities.
- Capabilities (exact strings): `actions.fetch` (the target serves fetches) and `actions.receive`
  (the requester can receive one).
- Largest fetched file: 25 MiB (`files::MAX_FILE`).
- The tool waits 45 s. Action rows are kept 1 hour. Action uploads are deleted once fetched, or 1
  hour after completion.
- Served silently: the target's repos and repo roots (`files::repo_roots`) plus
  `[actions] fetch_roots`. Never served: `files::sensitive` paths, the never-shared hidden folders
  and `.claude*`. Everything else is refused in phase 1 with a message starting `not shared:`
  (approvals come in phase 2).
- Destination: `<to>/.pooltime-fetched/<name>`. `to` must resolve inside a session place on the
  requester (`files::repo_roots`, or `files::session_roots` / `job_roots` of the running sessions)
  and not inside `.git`, `.claude*` or a `sensitive` path. `<name>` is the source's base name with
  path separators and a leading dot removed. Never overwrite: use the `name (2).ext` suffixes that
  `agent/uploads.rs` already uses.
- Errors are text the session reads. Every refusal names its reason. The server logs action,
  machines, path and outcome, never content.
- PR titles are conventional commits. Never write a bare @word in a PR title or body. Commit
  trailer: `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

- `path` given as `~/…`, relative, or through a symlink that points out of a shared root: it must
  be resolved first, then refused if it lands outside (Task 2 test
  `a_symlink_out_of_a_shared_root_is_refused`).
- `to` naming `.git/hooks`, `~/.claude-x`, or a folder outside every session place: refused (Task 2
  test `a_destination_in_git_or_claude_or_outside_session_places_is_refused`).
- The target goes offline mid-action, or the requester is offline when the upload completes: the
  row ends `failed` with a readable reason, and the upload is deleted (Task 4 test
  `an_action_whose_requester_went_offline_fails_and_frees_its_upload`).
- A third machine tries to download an action upload addressed to someone else: 403 (Task 1 test
  `an_action_upload_is_only_for_its_destination`).
- Two fetches of the same name into the same `to`: the second gets `name (2).ext` (Task 3 test
  `fetching_the_same_name_twice_keeps_both`).

---

### Task 1: Proto and server upload store

**Files:**
- Modify: `src/fleet/proto.rs` (capability consts, `Command` variants, `required_capability`,
  `CommandResult` fields if needed)
- Modify: `src/fleet/server/uploads.rs` (`UploadKind::Action`, `create_action`, `content` readiness)
- Test: `src/fleet/server/uploads.rs` tests, `src/fleet/proto.rs` tests

**Interfaces:**
- Produces:
  - `capability::ACTIONS_FETCH = "actions.fetch"` and `capability::ACTIONS_RECEIVE =
    "actions.receive"`.
  - `Command::ActionFetch { action_id: String, path: String }`, requiring `ACTIONS_FETCH`.
  - `Command::ActionReceive { action_id: String, upload_id: String, name: String, size: u64,
    sha256: String, to: String }`, requiring `ACTIONS_RECEIVE`.
  - `CommandResult` for `ActionFetch` carries `upload_id`, `name`, `size` and `sha256`. Reuse
    existing fields where they fit; otherwise add `Option` fields with `skip_serializing_if`.
  - `pub const ACTION_FILE_MAX: u64 = 25 << 20` in proto.
  - `UploadKind::Action` (serde `"action"`), with the upload's `move_id` slot generalised or a new
    `action_id: Option<String>`.
  - `Uploads::create_action(&self, owner: &str, action_id: &str, fetcher: &str, req:
    &UploadRequest, now: Instant) -> Result<UploadStatus, UploadError>`, with max file
    `ACTION_FILE_MAX`.
  - `Uploads::action_info(&self, owner, id, now) -> Result<(Option<String>, UploadStatus),
    UploadError>`, mirroring `pack_info`.
  - `content()` serves an `Action` upload to its `machine` once it is complete (like `MovePack`).
  - It is deleted once `fetched(...)` reports success, or 1 hour after completion (reuse
    `pack_ttl`'s mechanism with a 1 h value, `UploadSettings::action_ttl`).

- [ ] **Step 1: Write failing tests:**
  - `an_action_upload_is_only_for_its_destination`: create as `machine:laptop` for `mini-1`, put
    the chunks, `check`; then `content("mini-2", ..)` → `Forbidden` and `content("mini-1", ..)` →
    Ok.
  - `an_action_upload_over_25_mib_is_refused` (`TooBig`).
  - `a_complete_action_upload_goes_after_an_hour`.
  - A proto round-trip test that the new commands serialise and need their capabilities.
- [ ] **Step 2:** Run `cargo test --lib uploads` and confirm the new tests fail.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test --lib uploads proto` and confirm it passes.
- [ ] **Step 5:** Commit: `feat(fleet): action uploads and commands for cross-machine fetch`.

### Task 2: Agent `[actions]` config and policy

**Files:**
- Modify: `src/fleet/agent/config.rs` (`ActionsConfig`, field `actions` on `AgentConfig`, the
  `[actions]` table)
- Create: `src/fleet/agent/actions.rs` (policy only, pure functions)
- Modify: `src/fleet/agent/mod.rs` (declare the module)
- Test: in `actions.rs` and `config.rs`

**Interfaces:**
- Produces:
  - `pub struct ActionsConfig { pub fetch: bool /* default true */, pub fetch_roots:
    Vec<String> /* default empty */ }`, with serde defaults like `PeersConfig`.
  - `pub fn served_file(cfg: &AgentConfig, path: &str, home: Option<&Path>) -> Result<PathBuf,
    String>`: expand `~`, require absolute, canonicalize, and require a regular file of at most
    `ACTION_FILE_MAX` under `files::repo_roots(cfg)` or the expanded `fetch_roots`. Refuse
    `files::sensitive` and the never-shared or `.claude*` hidden folders (make `files::never_shared`
    `pub(crate)` if needed). Errors start `not shared:` or `too big:` or `no such file:`.
  - `pub fn destination(to: &str, places: &[PathBuf], name: &str, home: Option<&Path>) ->
    Result<(PathBuf, String), String>`: returns the folder `<to>/.pooltime-fetched` and the
    sanitised name. `places` are canonical session places. Refuse if `to`, once resolved, is not
    inside one of them, or is in `.git`, `.claude*` or a `sensitive` path, or if the sanitised name
    is empty.
  - `pub fn sanitize_name(name: &str) -> String`.

- [ ] **Step 1: Write failing tests** (tempdir homes, no network):
  - `a_file_in_a_repo_or_fetch_root_is_served`
  - `a_file_outside_shared_roots_is_not_shared`: the error starts with `not shared:`.
  - `a_symlink_out_of_a_shared_root_is_refused`
  - `credentials_in_a_repo_are_never_served` (`.env`, `id_rsa`)
  - `a_file_over_25_mib_is_too_big`
  - `fetch_off_refuses_everything`: `fetch = false`; the check lives in `served_file` or its caller.
    State which in the code.
  - `a_destination_in_git_or_claude_or_outside_session_places_is_refused`
  - `names_are_sanitised`: `"../a"` → `"a"`, `".env"` → `"env"`, `"a/b.txt"` → `"b.txt"`.
  - A config test: `[actions]` parses, and the defaults are `fetch = true` and empty roots.
- [ ] **Step 2:** Run `cargo test --lib actions config` and confirm the new tests fail.
- [ ] **Step 3:** Implement, reusing `files.rs` helpers (`expand_home`, `sensitive`, `covered` and
  the like). Don't copy them.
- [ ] **Step 4:** Run the same tests and confirm they pass.
- [ ] **Step 5:** Commit: `feat(fleet): [actions] config and fetch policy on the agent`.

### Task 3: Agent handlers and the generic upload

**Files:**
- Modify: `src/fleet/agent/moves/transfer.rs`: split `upload_pack` into a generic
  `upload_file(link, start_path: &str, finish_path: impl Fn(&str) -> String, name: &str, mime:
  &str, path: &Path, progress) -> Result<PackRef-like>`, keeping `upload_pack` as a thin wrapper.
  Behaviour is unchanged, and the move tests still pass.
- Modify: `src/fleet/agent/uploads.rs`: `Incoming::begin_in(folder: &Path, sub: &str, size, now)`,
  so the destination subfolder can be `.pooltime-fetched`. Its git-exclude handling applies to the
  new folder too.
- Modify: `src/fleet/agent/runner.rs`: handle `ActionFetch` (policy → `upload_file` to
  `/fleet/v1/actions/{action_id}/upload` → answer `upload_id`, name, size, sha256) and
  `ActionReceive` (session places from the running sessions of all profiles, as `fetch_upload`
  gathers them → `destination` → `fetch_content` → `finish`; answer the path, absolute).
- Modify: `src/fleet/agent/report.rs`: advertise `actions.fetch` when `cfg.actions.fetch`, and
  `actions.receive` always.
- Test: `runner.rs`, `uploads.rs` and `report.rs` tests

**Interfaces:**
- Consumes: Task 1's commands and consts, Task 2's `served_file`, `destination` and
  `sanitize_name`.
- Produces: the agent side of the routes `POST /fleet/v1/actions/{action_id}/upload` and
  `POST /fleet/v1/actions/{action_id}/upload/{upload_id}/finish`. Task 4 implements them on the
  server with the same request and response types as the move pack routes (`UploadRequest` →
  `UploadStatus`).

- [ ] **Step 1: Write failing tests:**
  - `fetching_the_same_name_twice_keeps_both`: `Incoming::begin_in` with `.pooltime-fetched`, run
    twice → `a.txt` and `a (2).txt`.
  - `capabilities_advertise_actions`: with `fetch = false`, only `actions.receive`.
  - `an_action_fetch_outside_shared_roots_is_refused_without_uploading`: the runner answers `ok:
    false` with `not shared:`. Use the existing fake-link test pattern in `runner.rs`; if there is
    none for uploads, test the decision function the handler calls.
- [ ] **Step 2:** Run `cargo test --lib` filtered to the new tests and confirm they fail.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test --lib`; the new tests and the move tests all pass.
- [ ] **Step 5:** Commit: `feat(fleet): agents serve and receive fetched files`.

### Task 4: Server action rows, routes and MCP tools

**Files:**
- Create: `src/fleet/server/actions.rs`: the in-memory action table on `FleetState`
- Create: `src/fleet/server/routes/actions.rs`: the upload start and finish routes for the action's
  target machine
- Modify: `src/fleet/server/routes.rs` (wire the routes), `src/fleet/server/mod.rs` (state field)
- Modify: `src/fleet/server/routes/fleet_mcp.rs`: the tools `fleet_fetch` and `fleet_action_status`
  in `tools()` and dispatch, and the `initialize` instructions text
- Test: `fleet_mcp.rs` tests; `tests/it/fleet_server.rs` if an end-to-end with fake agents fits
  there

**Interfaces:**
- Consumes: Tasks 1–3.
- Produces:
  - `pub struct ActionRow { id, kind: ActionKind::Fetch, profile, requester, target, path, to,
    state: ActionState, created: Instant, upload_id: Option<String> }`, where
    `ActionState::{Running, Done { path: String }, Failed { error: String }}`.
  - `Actions::start(..) -> String`, `get(id, requester) -> Option<ActionRow>` (only the requesting
    machine sees its rows), `finish(id, ActionState)`, and `sweep(now)` (1 h).
  - Routes, both authorised only for the action's target machine, as `source_move` does for
    moves:
    - `POST /fleet/v1/actions/{id}/upload` → `create_action(owner, id, requester, req)`;
    - `.../upload/{upload_id}/finish` → `check`.
  - `fleet_fetch { machine, path, to }`:
    1. Check, each with its own message: `caller_serves`; the target exists, is online
       (`registry.online`), serves the profile and has `actions.fetch`; the caller has
       `actions.receive`; the target is not the caller (`"that file is on this machine already"`).
    2. Create the row and spawn the driver: `call(target, ActionFetch)` then `call(requester,
       ActionReceive)`, each with `settings.command_wait`.
    3. On any error the row becomes `Failed` with `machine X: reason`, and any action upload is
       deleted.
    4. Wait up to 45 s on the row (a `watch` or `Notify` per row; no busy loop). Answer `Fetched
       <path> from <machine> to <dest>.`, the failure as a tool error, or `in progress (<id>):
       call fleet_action_status with this id`.
  - `fleet_action_status { id }` returns the same three shapes. An unknown or someone else's id
    answers `no action <id> (they are kept for an hour)`.
- **Test note:** fake-agent answer loops in tests must not hold the registry lock across
  `complete()`. Bind `let cmds = state.registry().take_commands(m);` before the loop, or it
  deadlocks.

- [ ] **Step 1: Write failing tests** in `fleet_mcp.rs`, using a spawned fake target and requester
  like `answer_ends`:
  - `tools_list_has_fleet_fetch_and_status` (6 tools).
  - `fleet_fetch_runs_target_then_requester_and_answers_the_path`: the fake target answers
    `ActionFetch` with an upload id; the fake requester answers `ActionReceive` with a path; check
    the order of the commands and the text.
  - `fleet_fetch_refusals`: a target that is offline, missing the capability, the caller itself,
    or a caller without `actions.receive`; plus the target's `not shared:` passed through.
  - `a_slow_fetch_answers_in_progress_then_status_has_it`: pause tokio time so the 45 s passes
    without sleeping.
  - `an_action_whose_requester_went_offline_fails_and_frees_its_upload`.
  - `action_status_is_only_for_the_requesting_machine`.
  - Route tests: a machine other than the action's target gets 403 on the upload routes.
- [ ] **Step 2:** Run `cargo test --lib fleet_mcp actions` and confirm the new tests fail.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the same tests and confirm they pass; then run the full `cargo test`.
- [ ] **Step 5:** Commit: `feat(fleet): fleet_fetch copies a file from another machine`.

### Task 5: Docs and a live check

**Files:**
- Modify: `docs/fleet.md`: a section "Fetching files from another machine: `fleet_fetch`" next to
  the fleet_start section. Cover what is served (repos, repo roots, `fetch_roots`), what never is,
  where files land, the 25 MiB limit, `[actions]` keys, and `fleet_action_status`. Add `[actions]`
  to the agent.toml reference if one exists.
- Modify: `fleet_mcp.rs` `initialize` instructions if not done in Task 4.

- [ ] **Step 1:** Write the docs; run `scripts/check-docs.sh` and confirm it says `ok`.
- [ ] **Step 2:** Live check on a scratch fleet (scratch HOME and `CLAUDE_CONFIG_DIR`, never a
  live profile or the live agent):
  - a server plus two agents named `a` and `b` on this machine, with separate homes;
  - `b` has a repo with a file;
  - call `fleet_fetch` over HTTP with `a`'s token: the file lands in `a`'s session place under
    `.pooltime-fetched/`;
  - a file outside the roots is refused `not shared:`.
  Record the commands in the PR body, then stop and delete the scratch fleet.
- [ ] **Step 3:** Commit: `docs(fleet): fleet_fetch`.
