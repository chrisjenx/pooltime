# Automated sessions Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Tagged sessions list in one folded Automated group, stay quiet, and are removed 30 minutes after they finish.

**Architecture:** The fleet server keeps the tag in `fleet.db`, keyed by session id, and the registry puts it on every `SessionInfo` it lists, so views, push and the Assistant all read one field. A server loop asks the session's agent to remove finished ones; the agent re-checks before it does.

**Tech Stack:** Rust (axum, rusqlite, ratatui), Kotlin Multiplatform (Compose).

**Spec:** `docs/superpowers/specs/2026-12-21-automated-sessions-design.md`

## Global Constraints

- Gates before every commit: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`. No network in tests.
- Public repo: placeholder names only in code, tests and docs.
- An untagged session is never removed, hidden or silenced. Nothing is guessed from names.
- Removal waits 30 minutes after `finished_at`. Failed sessions stay.
- Pinned and Offline win over Automated. Automated is the last group before Offline, folded at first.
- Older agents and views keep working: new wire fields are optional and omitted when unset.

## Review Focus

- A finished worker gets a message just as the sweep runs: it must survive (Task 3, agent re-check).
- The server restarts: tags and holds are still there (Task 1).
- The same session is listed by an agent that sends its own `automated` value: the server's tag wins (Task 1).
- `claude rm` refuses (unpushed commits): the session stays, says why, and is not retried every minute (Task 3).
- `fleet_tag` right after `claude --bg`, before the machine has reported the job: it waits, then tags (Task 2).

---

### Task 1: The tag, stored and on every listed session

**Files:**
- Create: `src/fleet/server/automated.rs`
- Modify: `src/fleet/proto.rs` (`SessionInfo`), `src/fleet/server/registry.rs`, `src/fleet/server/mod.rs`
- Test: in the modules above

**Interfaces:**
- Produces: `proto::Automated { waiting_on: Option<String>, kept: Option<String>, repeats: bool }` (serde default, `None`s and false omitted); `SessionInfo.automated: Option<Automated>` (omitted when `None`).
- Produces: `AutomatedStore::open(db: &Path) -> Result<Self>`, `.all() -> Result<HashMap<String, Automated>>`, `.put(&self, id: &str, a: &Automated) -> Result<()>`, `.delete(&self, id: &str) -> Result<()>`.
- Produces: `Registry::set_automated(&mut self, id: &str, a: Option<Automated>)`, `Registry::automated(&self, id: &str) -> Option<&Automated>`; `FleetState::tag(&self, id: &str, a: Option<Automated>) -> Result<()>` (store, then registry, then `bump`).

- [ ] **Step 1: Failing tests.** `store_keeps_tags_across_a_reopen` (put with `waiting_on: Some("chat")`, reopen, `all()` equals it; delete, reopen, empty). `the_servers_tag_is_the_one_listed`: a report with its own `automated` and no server tag lists `None`; after `set_automated` the tag is on the row in `snapshot().sessions`, and in `offline_sessions` once the machine is offline. `tagging_changes_the_snapshot_json`: the `snapshot_json` text differs after `set_automated`. `an_untagged_session_serializes_without_the_field`.
- [ ] **Step 2:** `cargo test automated` fails to compile.
- [ ] **Step 3: Implement.** Table `automated_sessions (session_id TEXT PRIMARY KEY, waiting_on TEXT, kept TEXT, repeats INTEGER NOT NULL, at INTEGER NOT NULL)`, opened as `WeightStore::open` does. `Registry::sessions` and `offline_sessions` overwrite `info.automated`. Load `all()` at start-up. `open` deletes rows not listed for 90 days (`set_seen`, called by Task 3's sweep, refreshes `at`).
- [ ] **Step 4:** `cargo test automated` passes; run the gates.
- [ ] **Step 5:** Commit `feat(fleet): the server keeps an automated tag on sessions`.

### Task 2: Setting the tag

**Files:**
- Modify: `src/fleet/server/routes/fleet_mcp.rs`, `src/fleet/server/routes.rs` (`session_action`), `src/fleet/agent/share.rs`, `docs/fleet.md`
- Test: `fleet_mcp.rs` and `routes.rs` tests, `share.rs` tests

**Interfaces:**
- Consumes: `FleetState::tag`, `Registry::automated`, `find_session`.
- Produces: `fleet_start` arguments `automated: bool`, `started_by: string`; tool `fleet_tag { session: string (required), automated: bool = true, waiting_on: string }`; `POST /fleet/v1/sessions/{id}/automated` with `{"automated": bool}`; server capability `capability` string `"automated"`.

- [ ] **Step 1: Failing tests.** `fleet_start_automated_tags_the_new_session`; `a_session_started_by_a_tagged_one_is_tagged` and `..._by_an_untagged_one_is_not`; `fleet_tag_sets_holds_and_clears` (`waiting_on: "chat"` sets it, `waiting_on: ""` clears the hold and keeps the tag, `automated: false` untags); `fleet_tag_waits_for_a_session_not_listed_yet` (the report arrives after 1 s: tagged); `fleet_tag_refuses_a_session_in_another_profile`; `the_view_route_tags_and_untags`; `an_agent_token_cant_use_the_view_route`.
- [ ] **Step 2:** `cargo test fleet_tag` fails.
- [ ] **Step 3: Implement.** `fleet_tag` retries `find_session` every 500 ms for at most 15 s. `waiting_on` is trimmed and cut to 80 characters. An omitted `waiting_on` leaves the hold as it is. The route answers a `CommandOutcome` and sends nothing to the agent.
- [ ] **Step 4: Tell sessions.** Add to `FLEET_RULE_TEXT` after **Sessions.**, and put the old text's sha256 in `FLEET_RULE_PAST`:

```
**Automated sessions.** If you run on a schedule or a loop and start sessions nobody asked for by
hand, tag yourself (`fleet_tag`) and each one you start (`fleet_start` with `automated: true`, or
`fleet_tag` after `claude --bg`). Tagged sessions list apart from the user's and are removed 30
minutes after they finish. Ending your turn to wait for an answer from elsewhere (a chat, an
inbox)? Set `waiting_on` first, and clear it (`""`) once answered. Never tag a session the user
started or talks to.
```

- [ ] **Step 5:** Document the tools and the rule in `docs/fleet.md`. Run the gates.
- [ ] **Step 6:** Commit `feat(fleet): sessions can be tagged automated`.

### Task 3: Removing finished ones

**Files:**
- Modify: `src/fleet/server/automated.rs`, `src/fleet/proto.rs` (`Command::Remove`, `capability`), the agent's `Command::Remove` handler, `src/fleet/server/mod.rs` (start the loop)

**Interfaces:**
- Produces: `automated::due(s: &FleetSession, now_ms: u64) -> bool`; `automated::sweep(state: &FleetState, now_ms: u64)`; `Command::Remove { session_id: String, only_finished: bool }` (serde default false, omitted when false); agent capability `REMOVE_FINISHED = "remove_finished"`.

- [ ] **Step 1: Failing tests for `due`.** True for tagged + `Done` + `finished_at` 30 min ago, and for `Stopped`. False, one test each: untagged; 29 min; `finished_at` `None`; `Failed`; `Blocked`; `Working`; activity `Background`; activity `Scheduled`; pinned; `moving` set; offline; `waiting_on` set; `kept` set; `repeats` set; a PR in state `open`, `draft` or `""` (unknown). A `merged` or `closed` PR does not block.
- [ ] **Step 2: Failing tests for the sweep and agent.** `sweep_removes_a_due_session_and_its_tag`; `a_refused_removal_keeps_the_session_and_says_why` (`kept` holds the first line of the error; a second sweep sends nothing); `kept_clears_when_the_session_works_again`; `no_answer_is_tried_again_next_sweep`; `a_session_seen_on_a_repeating_schedule_is_never_removed`, even once the schedule is gone and across a restart (`7-59/10 * * * *` and `0 9 * * 1-5` repeat; `30 14 21 12 *` does not); `an_agent_without_remove_finished_is_never_asked`; agent side: `remove_only_finished_refuses_a_session_working_again`.
- [ ] **Step 3:** `cargo test automated` fails.
- [ ] **Step 4: Implement.** The loop runs every 60 s, one removal at a time. It first sets `repeats` on tagged sessions whose `activity.wake` is a cron with a day-of-month or month that is not a plain number, and calls `set_seen` for listed tagged sessions once a day. The agent re-reads the session's row under its session lock and answers the error `not finished any more` unless it is done or stopped with nothing in flight; the sweep does not store that one as `kept`. Log each removal with the session id and machine, never the name.
- [ ] **Step 5:** Tests pass; run the gates. In `docs/superpowers/specs/2026-12-19-fleet-cleanup-design.md`, decision 3, add: "Automated sessions are the exception: see `2026-12-21-automated-sessions-design.md`."
- [ ] **Step 6:** Commit `feat(fleet): finished automated sessions are removed after 30 minutes`.

### Task 4: Quiet

**Files:**
- Modify: `src/fleet/server/push/watch.rs`, `src/fleet/server/assistant/run.rs`

- [ ] **Step 1: Failing tests.** `an_automated_session_pushes_nothing`: blocked, then finished, gives no transitions and `waits()` is empty. `untagging_a_waiting_session_is_not_news`: no `NeedsInput` push for a wait that began while tagged. `the_assistant_never_peeks_an_automated_session`: a tick over a blocked tagged session sends no command; an item it already held is closed.
- [ ] **Step 2:** `cargo test automated` fails.
- [ ] **Step 3: Implement.** The detector still updates `known` for tagged sessions but emits nothing. The Assistant's survey leaves them out, and items held for them are swept as they are for a session that is gone.
- [ ] **Step 4:** Tests pass; run the gates.
- [ ] **Step 5:** Commit `feat(fleet): automated sessions send no pushes and stay out of the assistant`.

### Task 5: The terminal view

**Files:**
- Modify: `src/fleet/view/model.rs`, `src/fleet/view/ui.rs`, `src/fleet/view/app.rs`, the view's API client, `docs/fleet.md`
- Test: `src/fleet/view/tests.rs`, `model.rs`, `app.rs`

**Interfaces:**
- Consumes: `SessionInfo.automated`, the `/automated` route and server capability.
- Produces: `Group::Automated` (title `Automated`) between `Scheduled` and `Offline` in `GROUP_ORDER`; `Counts.automated: usize`; `Action::Automated(FleetSession, bool)` on alt+a.

- [ ] **Step 1: Failing tests.** `a_tagged_session_waiting_for_input_lists_under_automated`; `pinned_and_offline_win_over_automated`; `automated_is_one_group_in_the_folder_view_too`, listed last; `counts_leave_automated_out` (header reads `… · 9 automated`, omitted at 0); `automated_starts_folded`; `its_header_says_what_is_inside`: `Automated 9 · 2 waiting · 5 working · 2 completed`, zero parts omitted, idle and scheduled included when present; `a_search_match_shows_inside_the_folded_group`, and clearing the search folds it again; `alt_a_tags_and_untags`; `alt_a_on_an_older_server_says_it_needs_a_newer_one`; a held row's summary starts `waiting on chat`, a kept row's `not removed: <why>`.
- [ ] **Step 2:** `cargo test fleet::view` fails.
- [ ] **Step 3: Implement.** `state_group` keeps meaning the session's state; only `group_of` and `counts_for` look at the tag. `App::new` starts `collapsed` with `GroupKey::State(Group::Automated)`. Add alt+a to the `?` help and `docs/fleet.md`.
- [ ] **Step 4:** Tests pass; run the gates. Render the view with a fixture snapshot and compare it with the sketch in the spec.
- [ ] **Step 5:** Commit `feat(view): a folded Automated group`.

### Task 6: The phone app

**Files:**
- Modify: `apps/mobile/core/.../proto/Proto.kt`, `sessions/SessionList.kt`, `sessions/Profiles.kt`, `notify/Waiting.kt`, `net/FleetApi.kt`, `repo/SessionsRepository.kt`, `vm/SessionsViewModel.kt`, `apps/mobile/ui/.../screens/SessionsScreen.kt`, `tests/it/mobile_fixtures.rs`, `docs/mobile.md`
- Test: `SessionListTest.kt`, `ProfilesTest.kt`, `WaitingTest.kt`, `FleetApiTest.kt`, `ProtocolFixturesTest.kt`

**Interfaces:**
- Consumes: the wire names of Tasks 1 and 2.
- Produces: `data class Automated(val waitingOn: String? = null, val kept: String? = null)`; `FleetSession.automated: Automated?`; `Group.Automated`; `Counts.automated: Int`; `FleetApi.setAutomated(sessionId: String, automated: Boolean): CommandOutcome`.

- [ ] **Step 1: Failing tests.** The grouping, count, header and search cases of Task 5, under the same names in Kotlin; `profile_counts_leave_automated_out`; `the_badge_and_local_notifications_ignore_automated`; `setAutomated_posts_to_the_session`. Add one tagged session to the snapshot fixture (`UPDATE_MOBILE_FIXTURES=1 cargo test --test it mobile_fixtures::`).
- [ ] **Step 2:** In `apps/mobile`, `./gradlew :core:testAndroidHostTest` fails.
- [ ] **Step 3: Implement.** `collapsed` starts with `groupKey(Group.Automated)`. The row menu gets `Mark automated` / `Not automated` under Pin, shown when the server lists the capability.
- [ ] **Step 4:** `./gradlew :core:testAndroidHostTest :ui:testAndroidHostTest :androidApp:assembleDebug` passes; run the Rust gates.
- [ ] **Step 5:** Commit `feat(app): a folded Automated group`.

### Task 7: Ship, then the watcher

- [ ] **Step 1:** Open the PR, titled `feat(fleet): automated sessions list in one folded group and are removed when done`. Get a review from a fresh agent given only the diff and spec; fix what it finds.
- [ ] **Step 2:** Once CI is green, merge, release, and check the server, all three machines and the laptop's view run the new version.
- [ ] **Step 3:** Ask the "uneven workload" session whether it has changed the watcher's playbook, and build on its version.
- [ ] **Step 4:** Back up the playbook files on the watcher's machine. Then add: the watcher tags itself, tags each worker it starts, and workers set and clear `waiting_on`. Leave its own cleanup as it is.
- [ ] **Step 5:** Tag the watcher and its running workers, with `waiting_on` for those waiting on a reply. Check that they list under Automated, and that a finished one goes after 30 minutes.
- [ ] **Step 6:** Remove the worktree, branch and build output.
