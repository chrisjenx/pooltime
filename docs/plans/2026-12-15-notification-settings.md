# Notification categories, reminders and settings — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Push notifications get categories (own channels/priorities), grouping, server-side reminders, and an in-app settings screen whose choices the server honours.

**Architecture:** The server maps each notice to a category (channel, priority, group, APNs level/thread), stores per-device prefs with the push registration, and schedules reminders from its needs-input detector. The app creates one channel per category, groups notifications, and edits prefs.

**Tech Stack:** Rust (fleet server push), Kotlin Multiplatform (Android notifications, settings UI).

**Spec:** `docs/superpowers/specs/2026-12-15-notification-settings-design.md`

## Global Constraints

- Categories and Android channel ids: Needs you `waiting` (existing, high), Reminders `reminders` (high), Finished `finished` (low, silent), System `system` (default).
- APNs: `thread-id` = category; `interruption-level`: Needs you/Reminders `active` (or `time-sensitive` only if the entitlement exists), Finished `passive`.
- Prefs defaults: needs_input true, finished true, reminders true, reminder_minutes 15; intervals allowed 5, 10, 15, 30, 60; at most 3 reminders.
- A device registered without prefs (old app) keeps today's behaviour: only the `waiting` channel, no reminders.
- Base on `main` after the profiles PRs merge (push text already carries the profile prefix rule).
- Gates: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`; app `./gradlew :core:testAndroidHostTest :ui:testAndroidHostTest`. No network in tests.
- Public repo hygiene; trailer `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. A session answered between reminder ticks → no reminder after it stops needing input (Task 3).
2. A session that flips needs-input → working → needs-input → reminder count restarts from the new wait (Task 3).
3. Prefs updated while reminders are pending → the new interval/off applies on the next tick (Task 3).
4. Two devices with different prefs → each gets only what it asked for (Tasks 2, 3).
5. Server restart mid-wait → at most one extra reminder, never a burst (Task 3).

---

### Task 1: Categories on notices

**Files:** `src/fleet/server/push/mod.rs` (+ `watch.rs` for `PushEvent::Reminder`). Tests there.
**Produces:** `pub enum Category { NeedsInput, Reminder, Finished, System }` with `fn channel(&self) -> &'static str`, `fn android_priority(&self) -> &'static str`, `fn apns_level(&self) -> &'static str`; `Notice.category`; the FCM message builder sets `android.notification.channel_id`, `android.priority`, a group tag via `data.group = category`, APNs `thread-id` = category and `interruption-level`; legacy devices (no prefs) get `waiting` for everything as today.
- [ ] Tests: `each_category_maps_channel_priority_and_apns`; `finished_is_low_and_passive`; `legacy_device_keeps_the_waiting_channel`; `session_still_collapses_by_id`. FAIL → implement → PASS; gates. Commit `feat(push): notification categories`.

### Task 2: Device prefs

**Files:** push registration store + `push_register` / new `push_prefs` in `src/fleet/server/routes.rs`; `docs/push.md`.
**Produces:** `PushPrefs { needs_input: bool, finished: bool, reminders: bool, reminder_minutes: u32 }` (serde defaults per constraints; `reminder_minutes` clamped to the allowed set), optional on register; `POST /fleet/v1/push/prefs { token, prefs }` (view token; 404 for an unknown token); `Option<PushPrefs>` stored per device (None = legacy).
- [ ] Tests: `register_without_prefs_is_legacy`; `register_with_prefs_stores_them`; `prefs_endpoint_updates_and_validates_minutes`; `finished_off_skips_finished_pushes_for_that_device_only` (Review Focus 4). FAIL → implement → PASS; gates. Commit `feat(push): per-device notification prefs`.

### Task 3: Reminders

**Files:** `src/fleet/server/push/` (new `remind.rs`), wired into the detector tick.
**Produces:** `pub struct Reminders` tracking `(device, session) → (entered_at, sent)`; `fn due(&mut self, now: Instant, waiting: &[(session_id, entered_at)], devices: &[(token, &PushPrefs)]) -> Vec<(token, session_id)>` firing at `entered + k × interval`, k ≤ 3, cleared when a session leaves needs-input; after a restart, a session already past several thresholds sends at most one reminder, then continues the schedule.
- [ ] Tests (fake clock): `fires_at_each_interval_up_to_three`; `stops_when_answered` (RF1); `restarts_count_on_a_new_wait` (RF2); `pref_change_applies_next_tick` (RF3); `restart_sends_at_most_one_catch_up` (RF5); `reminders_off_sends_none`. FAIL → implement → PASS; gates. Commit `feat(push): reminders while a session still waits`.

### Task 4: App channels and grouping

**Files:** `apps/mobile/core/src/androidMain/.../notify/Notifier.android.kt` (create 4 channels; local notifications use the category's channel and `setGroup`; group summary per category), the FCM service if it builds notifications, iOS notifier mapping (thread/interruption level), register sends prefs.
- [ ] Tests: `creates_four_channels_keeping_waiting`; `category_maps_to_channel_and_group`; `register_sends_current_prefs`. FAIL → implement → PASS. Commit `feat(app): notification channels and grouping`.

### Task 5: Settings → Notifications

**Files:** `SettingsScreen.kt` (+ a Notifications sub-screen), view model + store for prefs, `push/prefs` call, "Sound & priority…" opening `Settings.ACTION_CHANNEL_NOTIFICATION_SETTINGS` (Android) / app settings (iOS); `docs/mobile.md`, `CHANGELOG.md`.
- [ ] Tests (ui/core): `toggles_and_interval_round_trip_to_the_server`; `interval_options_are_off_5_10_15_30_60`; `sound_and_priority_opens_system_channel_settings`. FAIL → implement → PASS.
- [ ] Emulator check (own emulator only) against a scratch server with a fake push sender: categories land in their channels, Finished is silent, reminders arrive at the set interval (short interval via test hook). Screenshots `$CLAUDE_JOB_DIR/tmp/screens/notif-*`.
- [ ] Commit `feat(app): notification settings`.

## Suggested PRs

1. Tasks 1–3 (server).
2. Tasks 4–5 (app + docs).
