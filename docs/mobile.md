# Phone app (Android and iOS)

`apps/mobile/` is a Kotlin Multiplatform app (Compose Multiplatform UI shared by Android and iOS)
that joins your fleet server as a view: the `pooltime view` session list on a phone. Design and
decisions: [the spec](specs/2026-12-11-mobile-app.md).

| Tab | What | Needs |
|---|---|---|
| Sessions | every Claude Code session on every machine, live; start, stop, remove, pin, rename | a view token |
| Session | its whole conversation, streamed live: tool calls as cards (commands and output, edit diffs, todos, subagents), questions and plans answered with taps, a composer with `/` commands, `@` files and photos, linked files opened in place | a view token; the session's machine on pooltime with transcripts (older ones show the peek) |
| Chat | Claude-app style chat through your pool: answers stream in as markdown with code blocks, a model picker, stop, photos, copy and share, regenerate, edit and resend; conversations stay on the phone | an admin token (`add-view --admin`); the fleet server running inside `pooltime serve` |
| Pool | the pool at a glance: will it last the week, what needs you, each account's 5-hour and 7-day use | an admin token; the fleet server running inside `pooltime serve` |

## Join

The phone must reach the fleet server, so run it on an address the phone can use (LAN or VPN; away
from home, see [Remote access](remote-access.md)):

```sh
pooltime server run --bind 0.0.0.0 --advertise fleet.example.lan
```

Then create a code for the phone and scan it (or paste it) in the app:

```sh
pooltime server add-view phone --admin --qr
```

A `pooltime://join/<code>` link opens the app with the code filled in (you still tap **Join**), so
a code can also be sent to the phone as a link.

The code carries the server URL, the SHA-256 fingerprint of the server's self-signed certificate
and a one-time secret (10 minutes). The app trusts exactly that certificate for this server, as
`pooltime view join` does, and keeps the token in the Android Keystore / iOS Keychain. For a server behind a reverse proxy with a public
certificate, make the code with `--trust system --url https://fleet.example.com` (see
[Fleet mode](fleet.md#1-the-server)): the app then checks the proxy's certificate and host name
with the phone's system trust store instead of a pin. To remove a
phone: **Leave this fleet** in its settings (which also deletes its chat history and cached session
list), and `pooltime server revoke phone` on the server.

## Build and run

Requirements: JDK 21, the Android SDK (platform 37.1), Xcode 26+ for iOS.

```sh
cd apps/mobile
./gradlew :androidApp:installDebug          # to a running emulator or a USB device
./gradlew :core:testAndroidHostTest         # unit tests on the JVM
./gradlew :core:iosSimulatorArm64Test       # the same tests on the iOS simulator
open iosApp/iosApp.xcodeproj                # run the iOS app from Xcode
```

The Xcode project is generated from `iosApp/project.yml` with XcodeGen (`xcodegen generate`); the
generated project is committed so XcodeGen is only needed to change it.

The protocol fixtures in `apps/mobile/core/src/commonTest/fixtures/` are written by the Rust test
`tests/it/mobile_fixtures.rs` from the server's own types; after a protocol change run
`UPDATE_MOBILE_FIXTURES=1 cargo test mobile_fixtures` and fix what the Kotlin tests then report.

## Trying it without a fleet

The Android emulator reaches the host's `127.0.0.1` as `10.0.2.2`; the iOS simulator shares the
host's network. A throwaway server for the emulator:

```sh
export POOLTIME_HOME=$(mktemp -d)
pooltime server run --port 3470 --advertise 10.0.2.2 &
pooltime server add-view phone --admin --url https://10.0.2.2:3470
```

The list is pushed by the server (`/fleet/v1/events`, no polling) and shown from a cached copy at
launch; the stream pauses while the app is in the background and resumes with a fresh snapshot.

For an end-to-end check on the iOS simulator, `iosApp/iosAppUITests` joins a throwaway server
through the join link and saves screenshots (see the comment at the top of `JoinFlowUITests.swift`).

| | Android | iOS |
|---|---|---|
| Sessions | ![](img/mobile/android-sessions.png) | ![](img/mobile/ios-sessions.png) |
| Detail | ![](img/mobile/android-session-detail.png) | ![](img/mobile/ios-session-detail.png) |
| Dark | ![](img/mobile/android-sessions-dark.png) | ![](img/mobile/ios-sessions-dark.png) |

## Chat

Chat sends ordinary Anthropic Messages requests to the fleet server's pool passthrough
(`/fleet/v1/pool/v1/messages`, streamed; `/fleet/v1/pool/v1/models` for the model list), so the
pool picks the account exactly as it does for Claude Code. Two things must hold:

- the phone joined with an admin code (`pooltime server add-view phone --admin`); a view code
  cannot spend pool quota on free-form requests, and the Chat tab says so;
- the fleet server runs inside the pool (`pooltime serve` with `[fleet] enabled = true`). A
  standalone `pooltime server run` has no pool, and the app shows "this fleet server is standalone".

Conversations are kept in SQLite on the phone only; long press one to rename or delete it. Long
press a message to copy or share it; the last answer can be regenerated and the last question edited
and resent.

| List | Streaming | Answer |
|---|---|---|
| ![](img/mobile/ios-chat-list.png) | ![](img/mobile/ios-chat-streaming.png) | ![](img/mobile/ios-chat.png) |

## Pool and notifications

The Pool tab is fetched when you open it and on pull to refresh (the pool does not push its
status). With **Notify when a session waits for you** on (Settings), a session that starts asking a
question raises a notification while the app is open; tapping it opens the session. The app does not
run in the background, and remote push is not built.

| Pool (iOS) | Accounts (iOS) | A session starts waiting (Android) | The notification |
|---|---|---|---|
| ![](img/mobile/ios-pool.png) | ![](img/mobile/ios-pool-accounts.png) | ![](img/mobile/android-pool-notification.png) | ![](img/mobile/android-notification.png) |

A session (Android, dark): a waiting question, tool cards, `/` and `@` completion, a linked file;
and on iOS, streaming in:

![](img/mobile/ios-session-transcript.png)


| | | | | |
|---|---|---|---|---|
| ![](img/mobile/android-session-question.png) | ![](img/mobile/android-session-tools.png) | ![](img/mobile/android-composer-slash.png) | ![](img/mobile/android-composer-mention.png) | ![](img/mobile/android-file-markdown.png) |

## Known gaps

- **No push notifications.** Remote push needs Firebase (Android) and an APNs key (iOS) plus a
  relay holding device tokens; none is set up. The app notices sessions that start waiting only
  while it is open.
- No live terminal attach (the terminal view's `Enter`): reply covers answering a waiting session.
