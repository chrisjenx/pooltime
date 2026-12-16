# Notification categories, reminders and settings in the app

Status: approved 2026-12-15 (owner: "approved, go ahead").

## Intent

The phone app is now the owner's only alert channel (the old Slack job-pinger is off; the Slack
plugin's escalation defaults to off). Today every push is one high-priority kind on a single
Android channel: a finished session is as loud as a question, nothing repeats if a question is
missed, and nothing groups. The owner wants control in the app: reminders while something still
waits, priorities per kind (finished lower), and grouping by category.

## Goals

- Categories, each an Android notification channel (so priority and sound are changeable in
  system settings) and an iOS interruption level and thread:
  - **Needs you** (`waiting`, existing id kept): high, sound.
  - **Reminders** (`reminders`): high.
  - **Finished** (`finished`): low and silent (no heads-up; shade only).
  - **System** (`system`): default (tests, errors).
- Grouping: notifications stack per category (Android group + summary "3 sessions need you";
  iOS `thread-id` per category). A session still replaces its own notification (tag /
  `collapse_key` / `apns-collapse-id` = session id, as today).
- Server-side reminders: while a session stays needing input, the server re-sends a Reminders push
  every N minutes, at most 3 times, and stops when it stops needing input. Works with the app
  closed.
- App settings → Notifications:
  - per category on/off (Needs you, Reminders, Finished);
  - reminder interval: Off, 5, 10, 15 (default), 30, 60 minutes; at most 3 reminders;
  - "Sound & priority…" opens the system channel settings (Android) / app notification settings
    (iOS).
- Preferences are stored on the server with the device's push registration, so the server only
  sends what the device wants.
- Slack plugin: `escalate_after` defaults to "off" (done in the profiles view PR).

## Non-goals

- Quiet hours / do-not-disturb schedules (the OS already does this).
- Per-session or per-project mute (later).
- Answer-from-notification actions (the app UX round).

## Design

### Server

- `PushEvent` gains `Reminder`. `Notice` gains `category: Category` (`NeedsInput`, `Reminder`,
  `Finished`, `System`) mapped to Android `channel_id`, `notification.priority`, group key, and
  APNs `interruption-level` (`time-sensitive` only if the entitlement exists, else `active`;
  Finished → `passive`) and `thread-id` = category. Android priority: high for Needs you and
  Reminders; normal for Finished and System.
- Device registration (`POST /fleet/v1/push/register`) accepts optional `prefs: { needs_input:
  bool, finished: bool, reminders: bool, reminder_minutes: u32 }` (defaults: true, true, true, 15),
  stored with the token. New `POST /fleet/v1/push/prefs` (view token, same device token) updates
  them. Old apps send no prefs → defaults; old apps also don't create the new channels, so for a
  device that registered without prefs the server keeps today's single `waiting` channel.
- Reminder scheduling: per (device, session) the time it entered needs-input and reminders sent.
  On each detector tick, a session still needing input past `entered + k × interval` (k = 1..3)
  gets a Reminder push to devices with reminders on. State is in memory; a server restart resets
  it (acceptable: at most one extra reminder).
- Profile prefix rule from the profiles work applies to all categories.

### App

- Android: create the four channels at start (Needs you keeps `waiting`); post local and FCM
  notifications into their category's channel with `setGroup(category)` and a group summary.
  A data-only push is not needed: FCM `notification` messages already carry `channel_id`.
- iOS: map categories to interruption levels and `threadIdentifier`.
- Settings → Notifications screen as listed in Goals; changes call `push/prefs`.
- The app's own foreground suppression (no notification while the app shows) stays.

## Testing

- Server: notice mapping per category (channel, priority, group, APNs fields); prefs parse and
  defaults; old-device fallback; reminder schedule (fires at 15/30/45 min, stops at 3, stops when
  answered, respects off and the interval) with a fake clock.
- App: channel creation; category → channel mapping; settings round trip to a fake server.
