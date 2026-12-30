# Quiet push Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Hold phone pushes while the owner is active in pooltime view, catch up after a 5-minute
cool-off, and keep one notification per session that is replaced, grouped and removed.

**Architecture:** Views heartbeat `POST /fleet/v1/presence`; an in-memory `Presence` store on the
fleet server answers "is the owner active" and gates the push loop through a `Held` store.
Messages gain one-tag-per-session, a `clear` data message, and data-only delivery for apps that
draw their own notifications (`PushPrefs.draws`/`clears`).

**Tech Stack:** Rust (axum, tokio, crossterm), Kotlin Multiplatform (Android FCM), Swift (iOS).

**Spec:** `docs/specs/2026-12-19-quiet-push.md`

## Global Constraints

- Gates before every commit: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`; no network in tests (use `push/fake.rs`).
- Mobile: `cd apps/mobile && ./gradlew :core:allTests :ui:testAndroidHostTest :androidApp:assembleDebug` (or the narrowest existing tasks that cover the touched code).
- `idle_after` default 5 minutes; stale view after 90 s; heartbeat every 30 s; immediate send after ≥ 20 s without input and on focus change.
- Never log tokens, session names or per-heartbeat lines; counts only.
- Without `include_names`, no profile label leaves the server (no `profile` data, group/thread `pooltime`).
- Backwards compatible: old views (no presence = today's behaviour), old apps (no `draws`/`clears` = today's messages), old servers (presence 404 → view stops sending).
- Commit identity: `git -c user.name=Claude -c user.email=noreply@anthropic.com commit` (a machine's gitconfig may have no `[user]`).

## Review Focus

1. Lid closed mid-typing (heartbeats stop): owner goes idle `idle_after` after the last report, never stuck active — test in Task 1 `a_stale_view_ages_out`.
2. More held sessions than `GLOBAL_CAP` at catch-up: the extra stay held and go next ticks — test in Task 2 `catch_up_over_the_cap_retries`.
3. Session answered while owner active: nothing sent at idle, and its phone notification cleared — test in Task 2 `answered_while_active_sends_nothing` + Task 3 `stop_waiting_sends_clear`.
4. Server restart with no presence reports: pushes go out immediately as today — test in Task 2 `no_presence_pushes_as_before`.
5. Legacy device + `draws` device on one server: each gets its own format — test in Task 3 `formats_per_device`.

---

### Task 1: Presence store and route (server)

**Files:**
- Create: `src/fleet/server/push/presence.rs`
- Modify: `src/fleet/server/push/mod.rs` (`pub mod presence;`), `src/fleet/server/mod.rs` (`FleetState.presence: presence::Presence`), `src/fleet/server/routes.rs` (route), `src/config.rs` (`PushCfg.idle_after: Duration`, humantime, default 5 m)

**Interfaces:**
- Produces:
  - `pub struct Report { pub focused: Option<bool>, pub idle_ms: u64 }` (serde, `focused` default None)
  - `pub struct Presence` (Mutex inside, `Default`), `fn report(&self, view: &str, r: Report, now: Instant)`, `fn activity_at(&self, now: Instant) -> Option<Instant>` (latest per-view activity per spec rule; None = no reports), `fn active(&self, now: Instant, idle_after: Duration) -> bool` (false when `idle_after` is zero or no reports), `fn input_after(&self, t: Instant) -> bool` (some view reported input after `t`).
  - `POST /fleet/v1/presence` (Role::View, body `Report`) → `{"ok": true}`; bumps `state.changed` when `active` flips (so the snapshot's `owner_active` and the push loop react).
  - `Snapshot.owner_active: bool` (`#[serde(default, skip_serializing_if = "std::ops::Not::not")]`), set in `FleetState::snapshot` and the cached `snapshot_json` path (follow how the assistant brief is merged).
  - Constants `STALE_AFTER = 90 s`.

- [ ] **Step 1: Write failing tests** in `presence.rs`: `typing_keeps_active` (report idle_ms 0 at t0 → active at t0+4m59s, idle at t0+5m), `leaving_focus_starts_cool_off` (focused=false at t0 after input at t0−1m → idle at t0−1m+5m), `a_stale_view_ages_out` (last heard t0 with idle 0, no more reports → idle at t0+5m, `activity_at` ≤ t0), `any_view_keeps_active`, `zero_idle_after_is_never_active`, `input_after_tracks_latest`. Route test in `tests/it/fleet_push.rs`: `presence_route_needs_a_view_token_and_flips_owner_active`.
- [ ] **Step 2: Run** `cargo test presence` → FAIL (module missing).
- [ ] **Step 3: Implement** the store, config field, route, snapshot flag.
- [ ] **Step 4: Run** `cargo test presence && cargo test --test it fleet_push` → PASS.
- [ ] **Step 5: Commit** `feat(fleet): views report presence to the fleet server`

### Task 2: The presence gate in the push loop (server)

**Files:**
- Create: `src/fleet/server/push/gate.rs`
- Modify: `src/fleet/server/push/mod.rs` (`spawn` loop, `held`, `moved`, `remind`, `deliver`), `src/fleet/server/push/watch.rs` (`Limiter::allow_catch_up(&mut self, device, now) -> bool`: checks/charges only the global cap)

**Interfaces:**
- Consumes: `Presence::{active, input_after}` (Task 1), `Transition`, `Detector::waits()`.
- Produces: `pub struct Held` with `fn hold(&mut self, t: Transition, now: Instant)`, `fn release(&mut self, now: Instant, still_waiting: impl Fn(&str) -> bool, seen_after: impl Fn(Instant) -> bool) -> Vec<Transition>` (needs-input/held/move-stuck/failed: kept only while still waiting; finished/moved: dropped if `seen_after(at)`), `fn sent(&mut self, session: &str, event: PushEvent)`, cap 256 (overflow sends rather than drops). Caught-up transitions are delivered with a `catch_up: bool` flag so `deliver` uses `allow_catch_up` and leaves unsent ones in `Held`. Only the first sent in one catch-up batch is audible (`Notice.silent = true` for the rest; see Task 3's field). Reminders: none while active; `Reminders` restarts a wait's clock when its catch-up push is sent (`Reminders::restart(&mut self, session_id: &str, now: Instant)`).

- [ ] **Step 1: Write failing tests** (gate.rs + mod.rs tests with `fake.rs`): `active_holds_needs_input`, `answered_while_active_sends_nothing`, `idle_sends_what_still_waits`, `finished_seen_is_dropped`, `finished_unseen_is_sent`, `catch_up_over_the_cap_retries`, `only_the_first_catch_up_sounds`, `no_reminders_while_active`, `no_presence_pushes_as_before`, `test_push_is_never_held`.
- [ ] **Step 2: Run** `cargo test push::` → FAIL.
- [ ] **Step 3: Implement** the gate between intake/stash release and `deliver`; route `held()` and `moved()` through it.
- [ ] **Step 4: Run** `cargo test push::` and the full gates → PASS.
- [ ] **Step 5: Commit** `feat(fleet): hold pushes while the owner is at a view`

### Task 3: One notification per session, clear, data-only, names (server)

**Files:**
- Modify: `src/fleet/server/push/mod.rs` (`PushPrefs`, `Notice`, `Notice::message`, loop), `src/fleet/server/routes.rs` (nothing new: prefs already JSON), `docs/push.md`

**Interfaces:**
- Produces:
  - `PushPrefs.draws: bool`, `PushPrefs.clears: bool` (serde default false).
  - `Notice` gains `profile: Option<String>` (only with include_names and ≥ 2 profiles), `silent: bool`, `name: Option<String>` (only with include_names).
  - Text with names: `title` = session name (≤ 60 chars, `…`), `body` = "Needs your input" / "Still needs your input" / "Finished" / "Needs you"; without names: unchanged ("pooltime", generic bodies).
  - Group/thread key = profile label when `profile` set, else `"pooltime"` (replaces `Category::key` for session pushes; system/test keep `system`).
  - `Notice::message(token, legacy)` → `Notice::message(&self, device: &PushToken) -> Value`: legacy unchanged; `draws` (Android) → data-only `{token, data:{event, session, url, title, body, profile?, category, channel, group, silent}, android:{priority, collapse_key}}`; otherwise notification message as today with `tag`=session for all categories, iOS `aps.alert.subtitle` = profile, `thread-id` = group, `silent` → no sound + `interruption-level: passive`.
  - `Notice::clear(session: &str)` and `Notice::clear_finished()`: `data:{event:"clear", session?/scope:"finished"}`; Android `priority: normal`; APNs `headers: {apns-push-type: background, apns-priority: 5}`, `payload.aps.content-available: 1`. Sent only to `prefs.clears` devices, bypassing the limiter.
  - Loop sends `clear` when a session that was pushed (track ids in a `HashSet`) stops needing input or disappears, and `clear_finished` per device when `active` flips false→true.

- [ ] **Step 1: Write failing tests**: `one_tag_per_session_across_categories`, `named_title_and_profile_subtitle`, `generic_text_never_names_the_profile` (keep, extend to `data`/thread), `draws_device_gets_data_only`, `formats_per_device`, `clear_is_background_and_silent`, `stop_waiting_sends_clear`, `clear_only_to_clears_devices`, `becoming_active_clears_finished`. Update `the_message_matches_the_contract` only where the per-session tag changes for finished.
- [ ] **Step 2: Run** `cargo test push::` → FAIL.
- [ ] **Step 3: Implement.** Update `docs/push.md` (behaviour, `idle_after`, iOS best effort, `include_names` for titles).
- [ ] **Step 4: Run** full gates → PASS.
- [ ] **Step 5: Commit** `feat(fleet): one notification per session, cleared when done`

### Task 4: The view reports presence

**Files:**
- Create: `src/fleet/view/presence.rs`
- Modify: `src/fleet/view/mod.rs` (event loop `touch()` on every key/mouse/paste event, `EnableFocusChange`/`DisableFocusChange` beside `EnableMouseCapture`, `FocusGained/FocusLost` → `set_focus`, spawn heartbeat in `run`), `src/fleet/view/relay.rs` and `src/fleet/view/attach_pty.rs` (`touch()` on each chunk of typed input; `set_focus(None)` while attached), `src/fleet/view/client.rs` (`Client::presence(&self, r: &Report) -> anyhow::Result<bool>`: false on 404)

**Interfaces:**
- Consumes: `Report` shape from Task 1 (re-declare a client-side struct; don't import server code into the view).
- Produces: `pub fn touch()`, `pub fn set_focus(f: Option<bool>)`, `pub fn report() -> (Option<bool>, u64 /*idle_ms*/)`, `pub fn due(last_sent: Instant, now: Instant) -> bool` (30 s elapsed, or focus changed, or input after ≥ 20 s quiet), statics in `AtomicU64`/`AtomicU8`; `pub fn spawn_heartbeat(client: Client)` (tokio task, 1 s tick, stops for good after a 404).

- [ ] **Step 1: Write failing tests** in `presence.rs`: `idle_ms_counts_from_last_touch`, `focus_change_is_due_at_once`, `input_after_quiet_is_due_at_once`, `heartbeat_every_30s`; client test against the fake server: `presence_404_stops_sending`.
- [ ] **Step 2: Run** `cargo test view::presence` → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** full gates → PASS.
- [ ] **Step 5: Commit** `feat(view): report activity so the phone stays quiet while you work`

### Task 5: Android app draws, groups and clears

**Files:**
- Modify: `apps/mobile/androidApp/src/main/kotlin/dev/pooltime/app/Push.kt` (`onMessageReceived`), `apps/mobile/core/src/androidMain/kotlin/dev/pooltime/core/notify/Notifier.android.kt`, `apps/mobile/core/src/commonMain/kotlin/dev/pooltime/core/notify/Waiting.kt`, the prefs the app registers (`core/.../push/Push.kt`, `repo/SettingsRepository.kt`), `core/.../proto/Proto.kt` (`Snapshot.ownerActive` `@SerialName("owner_active")` default false)

**Interfaces:**
- Consumes: data message fields from Task 3; `clear` messages; `owner_active`.
- Produces: registration prefs `draws = true` (Android), `clears = true`; `Notifier.remote(data: Map<String,String>)` drawing tag = session, channel from `data.channel`, group from `data.group`, sub-text = profile, `silent` → `setSilent(true)`, summary per group ("N sessions need you"); `event == "clear"` → `clear(session)` or clear all finished-channel notifications; `WaitingNotifications` posts nothing while `ownerActive`, and local notifications use the same group key (profile label or `pooltime`).

- [ ] **Step 1: Write failing tests**: `PushTest` registers `draws`/`clears`; `WaitingTest` `noLocalNotificationWhileOwnerActive`; host test `remoteDataDrawsOnePerSessionAndClears` (NotificationChannelsTest style).
- [ ] **Step 2: Run** the mobile test tasks → FAIL.
- [ ] **Step 3: Implement.** Data-only messages reach `onMessageReceived` in background; foreground still shows nothing (D41).
- [ ] **Step 4: Run** mobile tests + `:androidApp:assembleDebug` → PASS.
- [ ] **Step 5: Commit** `feat(app): draw, group and clear session notifications`

### Task 6: iOS app clears

**Files:**
- Modify: `apps/mobile/iosApp/iosApp/iOSApp.swift` (`application(_:didReceiveRemoteNotification:fetchCompletionHandler:)`), iOS registration prefs (`clears = true`, `draws = false`)

**Interfaces:**
- Consumes: `clear` background push (Task 3), `Notifier.clear` / clear-finished via the shared iOS notifier.
- Produces: background handler calling the shared notifier, then `completionHandler(.noData)`.

- [ ] **Step 1:** Add the handler and prefs; no iOS test target covers it — verify by compiling the shared framework (`./gradlew :ui:linkDebugFrameworkIosSimulatorArm64` if the toolchain is present; else note it untested).
- [ ] **Step 2: Commit** `feat(app): clear iOS notifications when a session is done`
