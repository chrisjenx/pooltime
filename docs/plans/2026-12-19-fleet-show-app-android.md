# fleet_show_app (Android emulator): plan

Phase 4a of `docs/specs/2026-12-19-cross-machine-actions.md`: a session installs and launches an
`.apk` in another machine's Android emulator. No iOS, and no approvals: Android installs never ask.
It reuses `fleet_fetch`'s action table, upload store, driver and routes, but runs the other way
round: the **requester** uploads, and the **target** downloads and installs.

## Wire

- **Capabilities:**
  - `actions.send` on the requester: always advertised, like `actions.receive`.
  - `actions.show_app` on the target: advertised when `[actions] show_apps` is on. That is the
    default on macOS.
- **`Command::ActionSend { action_id, path }`** (requester): checks `path` with
  `actions::sent_file`. It must be an absolute `.apk` under the session places, not under a
  `.claude*` folder, and not a credentials file. The requester opens it without following a link,
  uploads it to `/fleet/v1/actions/{id}/upload`, and answers `action_file`.
- **`Command::ShowApp { action_id, upload_id, size, sha256 }`** (target):
  1. Fetches the upload into `<state dir>/show-app/` under a fixed name `<action_id>.apk`. The
     sender's name is never used.
  2. Checks the size and sha256, then installs and launches the app.
  3. Answers `show_app { package, device, started_emulator }`.
  4. Deletes the file in every case.
- **`UploadKind::App`:** like `Action`, but its own cap `app_max_file` (`APP_FILE_MAX`, 500 MiB).
  Only the destination (target) may download it, and it is deleted once fetched.
- **Server:**
  - `ActionKind::ShowApp` rows. `ActionRow::uploader()` is the target for a fetch and the
    requester for a show-app. `downloader()` is the other machine.
  - The upload routes authorise `uploader()`.
  - The driver's Drop guard deletes a failed action's upload as `machine:<uploader>`.
  - One show-app runs per target at a time; a second answers at once. The server checks this in
    `Actions::start`, and the agent checks it too with a try-lock.
  - Both calls of a show-app wait up to `Settings::show_app_wait` (15 min). The tool answers
    `in progress (<id>)` after 45 s, as `fleet_fetch` does.

## Target: install and launch (`agent/android.rs`)

1. **Find the SDK.** It is `$ANDROID_HOME`, then `$ANDROID_SDK_ROOT`, then
   `~/Library/Android/sdk`. The tools are `platform-tools/adb`, `emulator/emulator`, and the
   newest `build-tools/*/aapt2`. `cmdline-tools/latest/bin/apkanalyzer` is the fallback for the
   package name.
2. **Find the package and launch activity** with `aapt2 dump badging`. Without aapt2, only the
   package comes from `apkanalyzer manifest application-id`.
   - The package and activity are validated as Java names, because `adb shell` hands its words to
     the device's shell. Anything else is refused before install.
3. **Find a device.** It is the first `emulator-*` in state `device` from `adb devices`.
   - If there is none, start one: `[actions] android_avd`, or the first of `emulator -list-avds`.
     The AVD name must be `[A-Za-z0-9._-]` and must not start with `-`.
   - The emulator is spawned detached, in its own process group, with its window shown, and is
     reaped by a thread.
   - Then poll `adb devices` and `getprop sys.boot_completed` until it is ready, for at most
     3 min. An emulator that exits early fails at once.
4. **Install:** `adb -s <serial> install -r <apk>`, with a 5-minute limit.
5. **Launch:** `am start -n pkg/activity`, or `monkey -p pkg -c android.intent.category.LAUNCHER 1`
   without an activity.
6. **No shell, argv only.** Every external call has a time limit (kill on timeout), and its output
   is capped and trimmed into errors.

## Tests (no network, no real SDK)

- A fake SDK folder whose `adb`, `emulator` and `aapt2` are shell stubs. They log their argv and
  answer from files the test writes.
- Covered:
  - a running emulator;
  - no emulator, so one starts and boots;
  - a boot timeout (short in tests);
  - a refused AVD name;
  - a package name that would inject;
  - no aapt2, so the monkey fallback runs;
  - an install failure.
- Policy: `sent_file` refuses a non-`.apk`, a link out of places, `.claude`, credentials, a relative
  path and an oversized file.
- Server: the routes authorise the uploader; one show-app per target; the MCP flow runs send then
  show; the old-agent and `show_apps` refusals; a failed show-app deletes its upload.
