# pooltime mobile: an Android and iOS client for the fleet and the pool

Status: draft for review (2026-12-11). Built end to end without questions to the owner; every
decision below records its reason so it can be overruled cheaply. Extends
`2026-11-30-fleet.md` (fleet mode); single mode is unchanged.

## Goal

The official Claude mobile app cannot talk to pooltime. The owner wants "basically a Claude app
replacement" on the phone:

1. **Onboarding**: join a fleet server as a *view* with a join code from `pooltime server add-view`
   (paste it or scan it as a QR code), with the same trust model as `pooltime view join`.
2. **Sessions**: the `claude agents` / `pooltime view` experience on a phone: every Claude Code
   session on every machine, grouped by state or by folder, live; peek (summary, the question a
   waiting session asks, PRs as links); reply; start a new session (repo/machine targeting); stop,
   remove, pin, rename.
3. **Chat**: a chat-app-style conversation with Claude through the pool (streaming, markdown and
   code blocks, model picker, stop, image attachments, copy/share, regenerate, edit last message),
   conversations stored on the device.
4. **Pool status**: account health and 7-day usage / runway.
5. **Polish**: system dark/light theme, haptics, pull to refresh, clear offline states.

Priority is that order; each milestone ships working before the next starts.

## Non-goals

- **Remote push notifications** (FCM/APNs): they need a Firebase project and an Apple push key the
  owner has not set up, and a relay that holds device tokens. The app shows a local notification
  only while it runs and a session starts waiting for input (Android; iOS while in the foreground).
  Gap documented in `docs/mobile.md`.
- **Attaching to the live Claude Code TUI** (the view's `Enter`): that is an SSH PTY stream from the
  terminal client to the machine; a phone has no SSH key to the fleet and a TUI does not fit a phone.
  Reply + peek cover the "answer the question" case.
- **Transcript view** (full message history of a fleet session): needs a new agent command that
  reads Claude Code's internal transcript JSONL, which other work is reshaping (acked commands).
  Deferred; see "Later".
- **Store distribution**: no Play/App Store listing, signing or TestFlight. The owner sideloads
  (`./gradlew :androidApp:installDebug`, Xcode run).
- **Account management** (sign-in links, weights): the dashboard does it; the app links nowhere.
- Copying Anthropic branding: the app is called **pooltime**, has its own icon (a wave in a pool
  ring) and an original warm palette; no Anthropic logo, font or colours.

## Users and setup

One owner with a few machines on a LAN/VPN. The fleet server is reachable from the phone at an
advertised host (`pooltime server run --bind 0.0.0.0 --advertise fleet.example.lan`). On the
server:

```sh
pooltime server add-view phone --admin --qr
```

prints the code and, with `--qr`, a terminal QR code of it. `--admin` is needed for chat and pool
status (see Auth); a plain view gets the Sessions tab only.

## Decisions (with reasons)

| # | Decision | Reason |
|---|---|---|
| D1 | Kotlin Multiplatform + Compose Multiplatform, one shared UI for Android and iOS; `apps/mobile/` in this repo | Owner's usual mobile stack; one codebase; the repo keeps protocol and client together so a proto change and the app change land in one PR |
| D2 | Modules: `:core` (models, API client, SSE, repositories, ViewModels, storage), `:ui` (Compose screens, theme; builds the iOS framework), `:androidApp` (Activity shell), `iosApp/` (SwiftUI shell hosting the Compose controller) | Logic testable without Compose; thin platform shells |
| D3 | No `build-logic` convention plugins (yet) | Three modules; a version catalog is enough. Convention plugins pay off later, cheap to add |
| D4 | Versions: Kotlin 2.5.0, AGP 9.5.3 (`com.android.kotlin.multiplatform.library` for KMP modules), Compose Multiplatform 1.13.0, Ktor 3.6.2, kotlinx.serialization 1.13.0, coroutines 1.11.0, Koin 4.2.1, SQLDelight 2.4.1, navigation-compose 2.10.0, lifecycle 2.11.0, Gradle 9.9.3 | Current stable (checked with Context7 and the owner's own builds) |
| D5 | Koin for DI, `koinViewModel()` in screens | Owner preference |
| D6 | Ktor client: OkHttp engine on Android, Darwin on iOS, `MockEngine` in tests | Standard; both engines let us replace certificate trust |
| D7 | **Pin the certificate's SHA-256** from the join code, not a CA: Android `X509TrustManager` that accepts exactly the leaf whose DER SHA-256 equals the pin (hostname check off), iOS `URLSession` server-trust challenge that does the same | Same trust model as `pooltime view join` (which pins the PEM it fetched after checking the same fingerprint). With an exact leaf pin, hostname verification adds nothing, and the phone can reach the server by an address not in the certificate (VPN IP, `10.0.2.2` in the emulator). Anything else (system CAs, user CAs) is never trusted |
| D8 | Token and server settings in **Android Keystore**-backed storage (AES-GCM key in `AndroidKeyStore`, ciphertext in private prefs) and **iOS Keychain** (`kSecClassGenericPassword`, `AfterFirstUnlockThisDeviceOnly`) | Bearer tokens are credentials; `security-crypto` is deprecated, so a small own wrapper |
| D9 | Live updates from `GET /fleet/v1/events` (SSE `snapshot` events), reconnecting with backoff 1 s → 15 s like the terminal view; `GET /fleet/v1/sessions` on pull to refresh and after every command | The server already pushes whole snapshots; polling would only add latency |
| D10 | Grouping and ordering ported from `src/fleet/view/model.rs` (state groups Pinned / Needs input / Working / Completed; folder view by project; same orders, summary, `@machine` / `@repo[/sub]` targeting, name from the first five words) | Identical behaviour to the terminal view; ported with its tests |
| D11 | Chat goes through the fleet server's pool passthrough `POST /fleet/v1/pool/v1/messages` (stream) and `GET /fleet/v1/pool/v1/models`; the server change below opens those two paths | The phone has one credential (its fleet token) and one pinned connection; no second secret or port |
| D12 | Chat requests are plain Anthropic Messages requests (`anthropic-version: 2023-06-01`, `stream: true`); no Claude Code identity is faked | The app is not Claude Code. If the pool's accounts refuse such requests, shaping belongs server-side (pooltime decides what its accounts accept), not in a client that pretends |
| D13 | Conversations in **SQLDelight** (`conversation`, `message` tables; content blocks as JSON) | KMP-native SQLite with flows; owner uses it |
| D14 | Own small markdown renderer (headings, emphasis, inline code, fenced code with copy, lists, quotes, links) | No extra dependency, unit-tested parser in `commonTest`, enough for chat answers |
| D15 | Join-code QR scan: Android CameraX + ML Kit barcode scanning; iOS AVFoundation metadata output. Paste always works | No QR library spans both; both are platform-standard and offline |
| D16 | Images in chat are downscaled on device to ≤ 1568 px long edge, JPEG, before base64 | Anthropic's recommended size; keeps requests small over the VPN |
| D17 | Protocol fixtures are written by a Rust test from the real `proto.rs` types into `apps/mobile/core/src/commonTest/fixtures/`, and a Gradle task embeds them into the Kotlin tests | The two sides cannot drift: change a Rust type and the fixture check fails until the fixture (and the Kotlin parsing test) is updated |
| D18 | App id `dev.pooltime.app`, display name **pooltime**, min Android 8.0 (API 26), iOS 17 | Modern baselines keep code simple; no personal names in ids |
| D19 | Navigation: navigation-compose with typed routes; bottom bar Sessions / Chat / Pool | Standard; iOS back swipe from the library |

## Auth and roles

Fleet tokens have roles `machine`, `view`, `admin` (admin includes view). Today:

| Route | View | Admin |
|---|---|---|
| `/fleet/v1/sessions`, `/events`, `/dispatch`, `/sessions/{id}/{action}`, `/files/*` | yes | yes |
| `/fleet/v1/pool/api/v1/status`, `analytics/burn` (pool management) | no | yes |

This change adds to `/fleet/v1/pool/*`:

| Route | View | Admin |
|---|---|---|
| `POST /fleet/v1/pool/v1/messages` | no | yes |
| `GET /fleet/v1/pool/v1/models` | no | yes |

Decision: inference through the passthrough is **admin only**, like the rest of the pool
passthrough. A view token today cannot spend pool quota except by starting Claude Code sessions on
machines the owner enrolled; a free-form inference endpoint is a wider grant, so it follows the
stronger role. The app explains this on the Chat and Pool tabs when the token is a plain view
("re-join with `pooltime server add-view NAME --admin`").

Inside the pool the passthrough marks the request as coming from the fleet (`FleetClient("view:NAME")`
request extension, set in-process only; a network client cannot set an extension), which the
pool's proxy-key check accepts. The journal attributes it like a fleet machine.

## Server changes (Rust, small and additive)

1. `pooltime server add-view NAME [--admin] --qr`: also print the code as a terminal QR code
   (`qrcode` crate, Unicode half blocks, to stderr so `$(pooltime server add-view …)` still captures
   only the code).
2. Pool passthrough (`src/fleet/server/routes.rs`): `pool_call_allowed` also allows
   `POST v1/messages` and `GET v1/models`; for those it marks the request with `FleetClient` instead
   of putting the management key on it; `require_proxy_key` (`src/server/auth.rs`) accepts a request
   that already carries `FleetClient`.
3. `tests/it/mobile_fixtures.rs`: builds a representative `Snapshot`, join response, command
   outcome and join code from the Rust types (plus the pool `status` and `analytics.burn` documents
   from `tests/support/fixtures/dashboard.json`) and compares them with the files in
   `apps/mobile/core/src/commonTest/fixtures/` (`UPDATE_MOBILE_FIXTURES=1 cargo test` rewrites them).

No protocol version bump: everything is new routes or wider allow-lists.

## Screens

- **Welcome / Join**: paste field (accepts `ptj1.…`), "Scan QR", decoded server shown before
  joining ("Join fleet.example.lan:3470 (cert 3f2a…)"), errors in words ("the server refused the
  code: invalid, used or expired join code", "not reachable: on the same network/VPN?", "the
  certificate does not match the code").
- **Sessions** (tab): top bar with connection state (live / reconnecting / unreachable), counts
  (needs input · working · done), group toggle (state / folder), search. Sections with sticky
  headers, collapsible. Row: coloured glyph by state, name (agent colour badge), summary, machine,
  age, PR chip. Long-press / swipe: pin, stop, remove. FAB "New session".
- **Session detail** (peek): name, state, machine, folder, branch, age; the question it asks (when
  waiting) prominently; summary; PRs as tappable links with state and checks; reply box (multi-line,
  image attach); actions: pin/unpin, rename, stop, remove (confirm).
- **New session**: prompt (multi-line), repo picker (from machines' repos, by project), optional
  subfolder, machine picker (Auto = server placement), name (defaults to first five words); `@machine`
  / `@repo` in the prompt work too.
- **Chat** (tab): conversation list (newest first, swipe to delete) → conversation: messages with
  markdown, code blocks with copy, streaming caret, stop button while streaming, model picker in
  the top bar, attach (camera / photos), long-press message: copy, share; last assistant message:
  regenerate; last user message: edit and resend.
- **Pool** (tab): pool summary (available accounts, 7-day used of N subscriptions, runway: "lasts
  until reset" / "runs out Tue 14:00"), per account: status chip, 5-hour and 7-day bars, login
  expiry; pull to refresh.
- **Settings** (from the top bar): server, name, role, certificate fingerprint, theme (system /
  light / dark), haptics on/off, local notifications on/off, "Leave fleet" (deletes the token).

## API usage

All requests: base `https://host:port`, header `x-pooltime-fleet: 1`, `Authorization: Bearer
ptf_…` (except join), JSON. Errors are `{ "error": "…" }`; the app shows that text.

| Use | Call |
|---|---|
| Join | `POST /fleet/v1/join {code}` → `{token, role, name}` |
| List | `GET /fleet/v1/sessions` → `Snapshot` |
| Live | `GET /fleet/v1/events` → SSE `event: snapshot` / `data: Snapshot` |
| New session | `POST /fleet/v1/dispatch {repo, subdir?, name, prompt, machine?, attach:false, images}` → `{machine, result}` |
| Actions | `POST /fleet/v1/sessions/{id}/stop|remove`, `/pin {pinned}`, `/rename {name}`, `/reply {text, images}` |
| Chat | `POST /fleet/v1/pool/v1/messages` (stream), `GET /fleet/v1/pool/v1/models` |
| Pool | `GET /fleet/v1/pool/api/v1/status`, `GET /fleet/v1/pool/api/v1/analytics/burn?weeks=1` |

A `401` means the token was revoked: the app says so and offers to join again. A `426` means the
server speaks another protocol version: "update pooltime or the app". `404 … does not run inside a
pool` on the pool routes: "this fleet server is standalone (`pooltime server run`); chat and pool
status need the server inside `pooltime serve` with `[fleet] enabled = true`".

## Offline and errors

Every screen has three states: content, loading, and a full error with a retry. Network failures
map to words: unreachable host / timeout → "Server not reachable: is the phone on the same
network or VPN?"; TLS pin mismatch → "The server's certificate changed: join again with a new
code"; 401 → "This device's access was revoked". The Sessions list keeps showing the last snapshot
(greyed, "reconnecting…") while the stream is down.

## Security

- Only the pinned certificate is trusted for fleet traffic (D7); the join code's fingerprint is the
  root of trust, as in the terminal view.
- The token never leaves secure storage except in the `Authorization` header; never logged (the
  Ktor logger is not installed in release builds and redacts `Authorization` in debug).
- `android:allowBackup="false"`; iOS Keychain item is this-device-only.
- iOS ATS: `NSAllowsArbitraryLoads` is set because the server uses a self-signed certificate and an
  IP or `.lan` host; the per-connection pin is stricter than ATS for the only traffic the app makes.
- Images and conversations stay on the device (SQLite in app-private storage).

## Testing

- `commonTest` (runs on JVM for Android and on the iOS simulator): protocol parsing against the
  Rust-generated fixtures; join-code decoding; SSE parser (chunk boundaries, comments, multi-line
  data, CRLF); grouping/ordering/targeting ported from `model.rs` tests; repositories and API client
  over Ktor `MockEngine` (headers, error mapping, dispatch body); chat stream assembly (text deltas,
  stop, error events); markdown parser. No network.
- Rust: QR rendering, passthrough allow-list and the `FleetClient` path (unit + `tests/it`), fixture
  drift test.
- Manual on emulator/simulator against a throwaway `pooltime server run` in `$TMPDIR` seeded with fake
  agent reports, and `pooltime serve` with `[fleet]` and `POOLTIME_FIXTURE_STATE` for pool status.
  Screenshots in `docs/img/mobile/`.
- CI `.github/workflows/mobile.yml` (paths `apps/mobile/**`): Android build + tests on Ubuntu, iOS
  framework + simulator tests + app build on macOS.

## Later

- Transcript view: a `transcript` agent command returning the last N user/assistant turns of the
  session's JSONL (condensed text), served as `GET /fleet/v1/sessions/{id}/transcript`.
- Remote push through a small relay once FCM/APNs credentials exist.
- Pinned-session reordering by drag; worktree/machine views (the terminal view's Machines mode).
