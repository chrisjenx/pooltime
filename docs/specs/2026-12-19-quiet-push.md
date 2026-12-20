# Quiet push: hold phone pushes while the owner is at pooltime view

Status: design, 2026-12-19.

## Why

Phone pushes (`src/fleet/server/push/`) are annoying. They go out while the owner is sitting at pooltime
view looking at the very session they announce, and they stack up in the shade: one entry per
event (needs input, reminder, finished) per session, titled "pooltime", never removed until the
app is opened. The owner wants the phone to be the place they hear from *when they are away*,
and the shade to show only what still matters.

## Goals

1. **No push while the owner is active in pooltime view.** Active = a view reported a key press (or
   mouse input) in the last `idle_after` (5 minutes, the owner's choice), while its terminal had
   focus or focus is unknown.
2. **Cool off, then catch up.** When the owner goes idle, the server sends what is still relevant:
   each session that still needs input, and each finish the owner has not seen (see Rules).
3. **One notification per session.** Every push for a session replaces the previous one for it,
   whatever its kind (needs input → reminder → finished all overwrite one entry).
4. **Remove what is done.** When a session stops needing input (answered anywhere), its
   notification is removed from the phone.
5. **Group, and show session name and profile.** Title = session name; profile label shown on
   each notification; notifications grouped so a few sessions read as one stack with a summary.

## Non-goals

- Detecting activity outside pooltime view (other terminals, the browser, OS idle time, screen
  lock). A laptop that sleeps stops heartbeating, which ends activity (Rules).
- The phone app reporting presence: it already shows nothing while in the foreground (D41).
- Changing what the Slack plugin does. It defers to push while push "reaches" an event; holding a
  push doesn't change that answer, so Slack also stays quiet while the owner is active. Fine.
- Persisting presence across server restarts.

## Anti-goals (a failure even if it "works")

- A push that is lost: a session waiting when the owner leaves must reach the phone after the
  cool-off. Holding may delay, never drop, needs-input.
- A stuck "active" state that silences the phone forever (a focused view on an unattended laptop,
  a view that crashed mid-heartbeat).
- Sending keystroke content, window titles or anything but timestamps and a focus flag.
- Breaking older apps (legacy devices) or older views (no presence reports = today's behaviour).

## Approaches considered

- **A. The view reports activity to the server (chosen by the owner).** A heartbeat from each view
  says whether its terminal is focused and when it last saw input. Covers local and remote
  sessions and plain list browsing. Costs one route and a little view code.
- **B. Server infers activity from attach streams it relays.** No view change, but misses local
  sessions and list browsing, the very moments the owner meant.
- **C. Phone decides.** Every push is data-only and the phone asks the server whether the owner is
  active. Wakes the phone for everything, adds a round trip, still needs A's data.

## Design

### Presence (view → server)

- `POST /fleet/v1/presence`, view token auth (any view, joined or not; Slack's internal view never
  sends it). Body: `{ "focused": true|false|null, "idle_ms": <ms since last input>, "view":
  "<random hex per view process>" }` (`view` optional: older views send none).
  The server stores, per (view token, `view`), `last_input = now - idle_ms`, `focused`,
  `heard = now`, forgetting views not heard for `idle_after` + 90 s. In memory only.
- The view sends it every 30 s while running, and immediately on: the first input after ≥ 20 s
  without input, and every focus change. Older servers answer 404: the view stops sending
  (checked once per connection; no error shown).
- **Input** = any key or mouse event the view reads, in its own UI *and* while attached (the relay,
  `src/fleet/view/relay.rs`, sees every typed byte; it stamps a shared `AtomicU64` last-input).
- **Focus**: the view enables terminal focus reporting (`CSI ?1004h`, crossterm
  `EnableFocusChange`) in its own UI. During an attach the relay leaves focus mode to the child
  (it may want it itself) and reports `focused: null`; relayed `CSI I`/`CSI O` are observed but
  passed through only if the child asked for them. Terminals that never send focus events give
  `null`.
- **Active** (server side): `now - activity_at < idle_after` for some view, where per view
  `activity_at = last_input`, except when `focused == false`: `activity_at = min(last_input, focus
  lost at)`. A view not heard from for 90 s is *stale*: its `activity_at` is capped at its last
  `heard` and never refreshed, so it ages out on the same cool-off (closing the lid mid-typing
  pushes ~5 min later). *(My call: one cool-off rule rather than ending activity at once.)* So: typing keeps you active; leaving the window starts the cool-off from that moment;
  a focused window with no input goes idle after `idle_after` too (walked away).
- Owner active = any view active. `owner_idle_since` = the latest `activity_at` across views.

### Rules for pushes while active (server, `push/mod.rs` loop)

A presence gate sits after the assistant intake/stash release and before `deliver`, and also gates
reminders.

- **Needs input** while active: held (not sent). At idle: one push for each held session *still*
  needing input (detector's current `waits`). Catch-up pushes skip the per-session
  `min_interval` but count toward the global cap; one the cap refuses **stays held** and is retried
  next tick, so a held needs-input is only ever delayed, never dropped. It leaves the held store
  only when sent or when the session stops waiting.
- **Finished** while active: held with its time `F`. At idle: sent only if no view reported input
  after `F` (the owner did not see it); otherwise dropped. A finished session that started a new
  turn before idle is dropped.
- **Held (assistant)**, **move stuck** and **move failed**: same as needs input (held; sent at
  idle if the item is still open / the move still stuck or failed). **Moved to X**: same as
  finished (dropped if seen). `push::moved` and `push::held`, which send outside the loop, go
  through the same gate and held store.
- **Reminders**: none while active. A wait's reminder clock restarts at the catch-up push.
- **Tests** (`push-test`) are never held.
- No presence reports at all (old views, server just restarted): nobody is active, pushes behave
  exactly as today.
- `[fleet.push] idle_after = "5m"` (humantime; `"0s"` turns the gate off). Default 5 m.

### One notification per session, removal, grouping (server → phone)

- **Tag / collapse id** = session id for every category, so each push replaces the last one for that
  session (already true per tag on Android; make the APNs `thread-id`/collapse consistent and drop
  per-category Android groups for session pushes).
- **Clear message**: when a session that was notified stops needing input (detector: waiting →
  not waiting) or is removed, send a data-only message `{event: "clear", session: <id>}`
  (Android `priority: normal`; APNs background push `content-available: 1`, no alert,
  `apns-priority: 5`, `apns-push-type: background`). Also on the owner becoming active: one
  `{event: "clear", scope: "finished"}` per device, since the view shows them. Clear messages go
  only to devices whose app advertises `PushPrefs.clears: true` (serde default false; Android and
  iOS apps from this change set it), and skip both the per-session limiter and the global cap (they
  are silent and must not crowd out real pushes).
- **Data-only for new Android apps.** Today Android pushes are notification messages, which the
  system draws itself, so the app cannot group, summarise or remove them in the background. New
  apps register with a capability (`PushPrefs.draws: true`, serde default false). For those
  devices the server sends data-only messages (`data`: event, session, url, title, body,
  profile, category) and `PooltimeMessagingService.onMessageReceived` draws them with the existing
  `Notifier.android.kt` machinery (tag = session id, channel per category, group + summary,
  `clear`). Devices without `draws` (legacy and current apps) keep today's notification messages.
- **iOS** keeps alert pushes (APNs needs them to show while the app is suspended):
  `apns-collapse-id` = session id; title = session name, subtitle = profile label; `thread-id` =
  profile (one stack per profile). Clear is a background push handled by the app delegate calling
  `Notifier.clear` (iOS throttles background pushes: best effort, said so in docs).
- **Text**: with `include_names`, title = session name (≤ 60 chars), body = what happened
  ("Needs your input", "Still needs your input", "Finished", "Needs you"), profile label as
  Android sub-text / iOS subtitle when the fleet spans ≥ 2 profiles. Without `include_names`:
  today's generic wording, title "pooltime". `include_names` default unchanged (false): owners
  opt in; the owner's own server should have it on (check at rollout, don't change it unasked).
- **Grouping**: Android group key = profile label (or `pooltime` with one profile), summary
  "N sessions need you" / "N updates"; `GROUP_ALERT_CHILDREN` so only the new child sounds.
  Catch-up pushes after idle: sent one per session as normal, but only the first plays a sound
  (later ones in the same catch-up batch go `notification_silent` / iOS `passive`), so coming back
  to five waiting sessions is one buzz, five entries.
- **Privacy rule kept**: without `include_names` the profile label never leaves the server (no
  `profile` data field, iOS `thread-id` = `pooltime`, Android group `pooltime`), as today's
  `generic_text_never_names_the_profile` test guards.

### The phone app's own local notifications

- The Android app's local notifications (`WaitingNotifications` / `AndroidNotifier.waiting`, from
  its live stream while backgrounded) move to the same scheme: tag = session id, same group
  keys and summary, so local and remote entries share one stack.
- The fleet snapshot gains `owner_active: bool` (serde default false) from the presence store; the
  app posts no local notification while it is true, so the phone stays quiet while the owner is
  at a view whichever path would have pinged.

## Constraints

- Gates: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`; no network
  in tests (use `push/fake.rs`). Mobile: existing Gradle host tests.
- Logs carry counts only (no tokens, no session names); presence logs nothing per heartbeat.
- Backwards compatible both ways: old views, old apps, old servers.
- Update `docs/push.md` (behaviour, `idle_after`, iOS best effort) and `docs/mobile.md`.

## Left to the builder

- Exact module layout (a `push/presence.rs` for the store and gate seems natural).
- Heartbeat transport details in the view client and how the relay shares its last-input stamp.
- Whether held finishes live in the existing stash or a separate map; caps on it (reuse
  `STASH_MAX`-style bound, overflow sends rather than drops).
- Android summary wording and the iOS delegate wiring.
- Splitting into PRs (suggested: 1. presence + gate server/view; 2. data-only Android + clear +
  grouping; 3. iOS text/thread/clear).
