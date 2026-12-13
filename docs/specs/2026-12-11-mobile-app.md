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
3. **Live session** (owner requirement, added after M1 started): open a session and read its whole
   conversation, rendered natively and streamed live; Claude Code's tools as native cards
   (questions, subagents, plans, edits as diffs); a composer with `/` commands, `@` mentions and
   images; tap a linked file to view it. See [Live session](#live-session-m2).
4. **Chat**: a chat-app-style conversation with Claude through the pool (streaming, markdown and
   code blocks, model picker, stop, image attachments, copy/share, regenerate, edit last message),
   conversations stored on the device.
5. **Pool status**: account health and 7-day usage / runway.
6. **Polish**: system dark/light theme, haptics, pull to refresh, clear offline states.

Priority is that order; each milestone ships working before the next starts. Milestones: M1
onboarding + sessions, M2 live session, M3 chat, M4 pool status + polish.

## Non-goals

- ~~**Remote push notifications**~~: built in M5b with each owner's own Firebase project (D56–D59).
  Before M5 the app only showed a local notification while it ran.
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
| D9 | Live updates are **pushed**, never polled: `GET /fleet/v1/events` (SSE `snapshot` events, server-coalesced to ~250 ms, `: keepalive` comment every 15 s). Reconnect with backoff 1 s → 15 s like the terminal view; every (re)connect starts with a full snapshot, so nothing is missed while down. `GET /fleet/v1/sessions` only on pull to refresh | The server already pushes whole snapshots; polling would add latency and battery. SSE, not WebSocket: the data flows one way (server → phone) and commands are ordinary POSTs that get a direct answer, so a bidirectional socket would add a protocol without removing a request |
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
| D20 | Timeouts are **per request**: the client only sets a connect timeout globally; the events stream has no request timeout and a 45 s socket (read) timeout, three missed keepalives | A client-wide request timeout (first 75 s) silently cut the live stream every few minutes on device; keepalives let a dead connection be detected without polling |
| D21 | **Lifecycle**: the stream runs only while the app is in the foreground (`LifecycleStartEffect` starts/stops `SessionsRepository`); on resume it reconnects and the first event is a fresh snapshot | No background sockets (the OS would kill them anyway); foregrounding shows current data within one round trip |
| D22 | **Cached snapshot**: the last snapshot is written to app-private storage and shown immediately on launch, marked "cached · updated …" until the live stream delivers | Instant navigation; the list is never empty while connecting |
| D23 | **Optimistic actions**: pin, rename, stop, remove and reply update the local state at once; the pending change is overlaid on every incoming snapshot until 4 s after the server accepted the command (by then the pushed snapshot reflects it), and is reverted (with the server's error shown) if the POST fails. New sessions appear when the server's snapshot includes them | Taps feel instant; the server stays the source of truth |
| D24 | **Smooth rendering**: lazy lists keyed by session id (stable keys), immutable UI models so unchanged rows skip recomposition; chat streaming appends to a text buffer and publishes at most every 32 ms (about two frames); only the streaming message's row reads that text, finished messages come from SQLite and are not recomposed; its markdown is re-parsed per publish (the parser is linear, and an answer is a few KB) | A token stream must not re-render the whole conversation per token |
| D25 | **Deep link** `pooltime://join/<code>` (and `?code=`) prefills the join screen; the user still confirms with Join | Lets a code be opened from a message or a camera app; never joins a server without a tap |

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

## Live session (M2)

Owner: "stream the session so I can read it, use commands, `/` `@` etc., also view files it links
to, have natural input, support as many of the harness tools Claude supports as possible".

### Server and agent (Rust, additive)

The agent already reads a session's transcript JSONL for `peek` (`src/fleet/claude/peek.rs`,
PR #20: transcript lookup, defensive parsing, `redact`, `AskUserQuestion` parsing). M2 extends that
module rather than adding a second parser.

| # | Decision | Reason |
|---|---|---|
| D26 | Transcript **entries**: the agent turns JSONL lines into a small, stable, documented shape (`proto.rs`): `{seq, uuid, at, role, blocks[]}` with blocks `text`, `thinking`, `tool_use {id, name, input}`, `tool_result {tool_use_id, text, is_error, images}`, `image {blob}`; `sidechain` and `agent_id` for subagent entries. Strings go through `peek::redact`; tool inputs and results are capped (16 KiB per block, 256 KiB per batch, marked `truncated`) | The phone never parses Claude Code's internal format (which changes); one Rust parser, tested; secrets masked the same way as peek |
| D27 | Cursor = byte offset in the JSONL (plus the file's identity), opaque to the app. `transcript {session_id, before?, after?, limit}` agent command pages history (newest page first) | Offsets survive appends; paging back is a seek |
| D28 | **Live push end to end**: `GET /fleet/v1/sessions/{id}/transcript?after=` (view role) is SSE: `history` (latest page), then `entries` events as they are written, `: keepalive` every 15 s. While at least one phone listens, the server keeps a **watch lease** on the agent (`transcript_watch {session_id, after, lease_s}` command, renewed every 20 s); the agent checks the file's size locally every 250 ms and posts new entries to `POST /fleet/v1/sessions/{id}/transcript` (machine role); the server fans them out. Lease expiry stops the tail | Phone → server → agent are all push; nothing polls across the network. The local tail on the agent's own disk is the only loop, and it runs only while someone watches |
| D29 | Subagents: a `Task`/`Agent` tool call links to the subagent transcript (`<session>/subagents/agent-*.jsonl`); its entries come through the same stream marked with `agent_id`, rendered as a collapsible nested block | Matches how Claude Code stores sidechains; the main thread stays readable |
| D30 | Composer completion: `/` lists the machine's own commands and skills (already in its report, `resources.commands`) first, then Claude Code's built-ins (`src/fleet/view/cc_commands.json`, embedded at build time); `@` lists files in the session's folder from `list_files {dir, query}` (`git ls-files`, else a capped walk; 200 results), then machines and repos from the snapshot. File lookups are debounced (150 ms) | Same sources the terminal uses; no new agent command for `/` |
| D31 | Input goes through the existing `reply` (text + images). An open `AskUserQuestion` becomes a card (options, recommended first, multi-select, "Other"); the answer is sent as reply text (the chosen labels, one line per question). A pending `ExitPlanMode` gets Approve / Keep planning, also as reply text. A card shows only while the session waits and hides once answered from the phone (an answer may not appear in the transcript). Permission prompts are not in the transcript, so they are answered as text like any waiting session. "Interrupt" is the existing stop until the agent can send Esc to a running session | No second input path; works with sessions not attached to any terminal |
| D32 | Linked files open through `GET /fleet/v1/files/{machine}?path=` (existing, ≤ 25 MiB) and render natively by type: images, PDF (platform viewer), text/code with highlighting, markdown with the chat renderer, HTML in a WebView with JavaScript off and no network | The route exists; no file leaves the fleet |
| D33 | Old agents (no `transcript` capability) keep working: the session screen falls back to the M1 peek | Additive and backward compatible |

### App

- Session screen becomes the transcript: messages oldest → newest in a `LazyColumn` keyed by entry
  `uuid`, paging back on scroll to top, sticking to the bottom while new entries arrive unless the
  user scrolled up ("N new" pill). Entries are immutable; a streaming batch appends, never rebuilds.
- Native tool cards: Bash (command, collapsible output), Read / Write / Edit / MultiEdit (path, a
  diff view for edits), Grep / Glob (pattern, match count, results), WebFetch / WebSearch (URL or
  query, result), TodoWrite (checklist), Task / Agent (subagent block with its own progress),
  AskUserQuestion (a question sheet: options as buttons, recommended first, multi-select, "Other"
  free text), ExitPlanMode (the plan rendered, Approve / Keep planning), images inline; thinking
  collapsed; anything else a generic card with the tool name and pretty-printed input.
- Composer: multi-line, `/` and `@` completion popups, image attach, send; disabled with a reason
  while the session is not reachable.
- Fixtures: a Rust test builds anonymised transcript JSONL covering every block and tool kind
  (generated in code, never copied from a real session), runs the agent parser over it and writes
  the entries fixture the Kotlin tests read (same mechanism as D17).

## Chat (M3)

| # | Decision | Reason |
|---|---|---|
| D34 | A conversation's messages are rows in SQLite; the answer being streamed lives only in memory (`ChatRepository.streaming`, per conversation) and is written once when it ends, is stopped, or fails. A row left `streaming` by a killed app is marked stopped at the next launch | One write per answer instead of one per token; the list of finished messages never changes while a token stream runs, so only the live row recomposes |
| D35 | Regenerate deletes the last answer and streams a new one from the same history; edit replaces the last user message and everything after it; both are only offered on the last turn | Same as the Claude apps; editing earlier turns would need branches, which a phone list does not show well |
| D36 | The model list comes from the pool (`GET v1/models`); the default is the last model used (kept in preferences), else the first Sonnet, else the first listed; each conversation keeps its own model | The pool decides which models exist; no hard-coded list to go stale |
| D37 | The conversation title is the first six words of the first message, renamed by long press | No extra request to the pool to name a chat |
| D38 | Chat is a tab beside Sessions; a view (non-admin) token sees why chat is not available and how to re-join, instead of an error after sending | The role is known at join, so the answer can come before the question |

## Pool and notifications (M4)

| # | Decision | Reason |
|---|---|---|
| D39 | The Pool tab reads `GET …/pool/api/v1/status` and `…/analytics/burn?weeks=8` when it is shown, when the app returns to the foreground on it, and on pull to refresh; never on a timer. The burn document is optional (the accounts still show without it) | The pool has no push stream for its status, and these numbers move over minutes and hours; a timer would cost battery for nothing |
| D40 | The tab leads with the runway in words ("Runs out in 31 h, 14 h before the reset", coloured by risk), then this week's use against the subscriptions, the accounts needing attention, eight weeks of use as bars, and one card per account (problems first) with its state, why, and its 5-hour, 7-day and per-model weekly bars | The question the phone answers is "will the pool last, and what needs me"; the dashboard has the detail |
| D41 | A session that starts waiting (blocked now, not blocked in the previous snapshot) raises a local notification while the app runs. The first snapshot only sets a baseline, so launching or reconnecting never re-announces old waits. A wait that ends removes its notification. There is no notification for the session on screen, and none when the settings toggle is off | It uses the stream the app already has, with no new server work; remote push needs FCM/APNs credentials and a relay (non-goal) |
| D42 | Tapping the notification opens `pooltime://session/<id>` (the id must look like a Claude Code session id), which navigates to that session. On a locked screen the notification reads only "A session needs you" (Android `VISIBILITY_PRIVATE` with a public version; iOS's hidden-preview placeholder), and the question is cut to 100 characters. Android asks for `POST_NOTIFICATIONS` once (API 33+) while the toggle is on. On iOS the shell's notification-centre delegate shows banners in the foreground | Standard platform behaviour; one link format for both |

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

4. `GET /fleet/v1/events` sends a `: keepalive` SSE comment every 15 s when idle (SSE clients ignore
   comments), so phones and proxies can tell a quiet stream from a dead one.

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
- The token never leaves secure storage except in the `Authorization` header and is never logged
  (no HTTP logger is installed in any build).
- `android:allowBackup="false"`; iOS Keychain item is this-device-only.
- iOS ATS stays at its defaults (no `NSAllowsArbitraryLoads`): every request is HTTPS to the
  server, whose self-signed certificate the app accepts through its own trust evaluation (the pin),
  so no exception is needed.
- Images and conversations stay on the device (SQLite in app-private storage).
- iOS Keychain items survive an uninstall; the app wipes its own items on the first launch after an
  install (a UserDefaults marker, which does not survive an uninstall), so a reinstall starts unjoined.
- A deep link only prefills the join screen (D25). Debug logging carries counts and timings only,
  never tokens or session text.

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

## Measured (M1, debug build, Android emulator and iPhone 17 Pro simulator)

- Server change → SSE event at a `curl` client: ~230 ms (the server's 250 ms coalescing window).
- SSE event → app receipt over the emulator's NAT: ~250 ms; receipt → composed frame of the list: 34 ms.
- The live stream stayed connected for 4+ minutes idle (keepalives) after the D20 fix; before it, the
  stream dropped every 75 s.

## Measured (M2, live transcript, Android emulator against a fake agent pushing every 2.5 s)

- Agent post → app receipt: 200–560 ms (host load average was 45–65 from other work; the emulator renders
  in software). Receipt → first composed frame: 41–237 ms.
- Frame statistics on that emulator are not meaningful: its sessions list at rest showed 96 % slow frames
  (GPU p50 4.9 s). One real cost was found and fixed: the subagent holder was recreated per batch,
  recomposing every visible row; it is now one stable object, so a batch recomposes only new rows.
- Measure on hardware before tuning further (`adb shell dumpsys gfxinfo dev.pooltime.app`).

## Measured (M3, chat, iPhone 17 Pro simulator against a fake pool streaming one word every 30 ms)

- The XCUITest (`POOLTIME_UITEST_CHAT`) sends a message; the fake pool received a plain Messages request
  (`anthropic-version: 2023-06-01`, one turn) and streamed 81 deltas in 2.9 s. The answer grew in place
  with the list following it, the send button turned into stop while streaming, and the finished
  conversation was in the list (titled from the first words) on the next launch.
- Publishing is capped at one update per 32 ms, so a fast pool cannot recompose more than about twice
  a frame, and only the streaming row recomposes. Conversations are written to SQLite when an answer
  ends (or is stopped or fails), not per token.
- On the Android emulator the Chat tab, the new conversation and the composer worked, but sending could
  not be driven: with the host's load average at 90–135 the emulator's system server kept timing out
  input (its "isn't responding" dialog came up while the app's main thread sat idle in its looper).

## Measured (M4, `pooltime serve` with `[fleet]` and `POOLTIME_FIXTURE_STATE`, plus a fake agent)

- The Pool tab went through the real passthrough (`/fleet/v1/pool/api/v1/status` and `analytics/burn`)
  on the iPhone 17 Pro simulator (XCUITest, `POOLTIME_UITEST_POOL`) and on the Android emulator.
- A fake agent switched a session to waiting every 40 s. On Android the notification was posted
  within 4 s of the agent's report, carrying the session's question. Tapping it opened that session.
  Against this server (no transcript route) the session screen fell back to the peek, because a 404
  or 405 now counts as "no transcripts" just as an old agent's 409 does.
- Relative times on the Pool tab are read against the pool's own `now`, so a phone with a wrong
  clock still shows correct reset times.

## M5: large screens, navigation, composer, push, and ideas from other apps

Owner requests after the M1–M4 emulator tour (2026-12-11), built without questions; each decision
can be overruled cheaply. Shipped as three PRs: **M5a** navigation, large screens, composer and drafts,
tool-call groups, fixes, palette; **M5b** remote push (server, app, `docs/push.md`); **M5c** a curated
set of ideas from other chat apps.

### Navigation and large screens (M5a)

| # | Decision | Reason |
|---|---|---|
| D43 | **Navigation 3** for Compose Multiplatform (`org.jetbrains.androidx.navigation3:navigation3-ui` 1.2.0) replaces navigation-compose 2. The app owns its back stacks as state: one stack per tab (Sessions, Chat, Pool), saved with `rememberSerializable` over a sealed `AppKey : NavKey` (no reflection, so it works on iOS too). The shown entries are the start tab's stack plus the current tab's stack, so back pops the current tab, then returns to Sessions, and only Sessions' root exits the app | Owner: "make sure we're using the most recent Nav3 implementation". A back stack we own makes deep links, per-tab history and adaptive panes plain list operations, and is unit-testable in `:core` (`NavState`) |
| D44 | Entries are decorated with `rememberSaveableStateHolderNavEntryDecorator` (scroll positions, text fields) and `rememberViewModelStoreNavEntryDecorator` (`org.jetbrains.androidx.lifecycle:lifecycle-viewmodel-navigation3` 2.11.0): a ViewModel lives exactly as long as its entry | State survives rotation, fold/unfold and process death; a popped session releases its live transcript |
| D45 | **List–detail** through Material 3 adaptive's `ListDetailSceneStrategy` (`org.jetbrains.compose.material3.adaptive:adaptive-navigation3` 1.3.0): the session list and chat list are list panes, a session and a conversation are detail panes, a linked file is an extra pane. On a compact window it is one pane, as before; on a medium/expanded window (unfolded foldable, tablet, landscape, iPad, iPad split view) the list and the open item sit side by side with a placeholder until one is picked | The library already computes the pane layout from the window size class and **avoids hinges**: its scaffold directive reads the fold (androidx.window `FoldingFeature` on Android) and keeps panes off a separating hinge, so content never straddles the fold in book posture |
| D46 | Navigation chrome: the Sessions / Chat / Pool switcher is a short bottom bar (Material 3 `ShortNavigationBar`) that belongs to each tab's top-level screen, so on a phone it is the list's bottom bar and with the list beside a detail it sits under the list pane only. Sessions carries a badge with the number of sessions waiting for input. Detail screens on a phone hide it (they cover the list); while the keyboard is open it is hidden too. Was `NavigationSuiteScaffold` with a rail on wide windows, until the owner found the rail took too much width on an unfolded foldable | The detail keeps the full height and neither pane loses width to a rail; one switcher in one place on a folded and an unfolded foldable |
| D47 | **Tabletop posture** (a half-folded foldable lying flat, hinge horizontal): the session and chat screens put the conversation above the fold and the composer below it (`windowPosture.isTabletop` + the hinge bounds from `currentWindowAdaptiveInfo()`) | Typing on the lower half while reading the upper half is the natural use of that posture |
| D48 | Deep links map onto the back stack: `pooltime://session/<id>` → Sessions tab with `[Sessions, Session(id)]` (back goes to the list, not out of the app); `pooltime://join/<code>` prefills onboarding as before (D25) | One rule: a link builds the stack a user would have built by tapping |
| D49 | Back works everywhere and in a fixed order: an open menu, sheet or dialog closes first, then the keyboard, then the current tab's stack pops, then the tab returns to Sessions, then the app exits. Android predictive back comes from Nav3's `NavDisplay` (navigationevent); iOS swipe-back from Compose's iOS back gesture. Covered by `NavStateTest` (logic) and a scripted walk over every screen on the emulator and simulator (listed in the PR) | Owner: "Back button doesn't seem to work?" |

### Session list fixes (M5a)

| # | Decision | Reason |
|---|---|---|
| D50 | **Rows never move under the finger**: while the user touches or scrolls the session list, and for 1.5 s after, the list's layout is frozen. Each row still shows its session's latest data, but no row changes position: sessions that changed group stay where they were, removed sessions stay (stale) until the list thaws, new ones are appended to the end of their section. When it thaws, rows animate to their real places (`Modifier.animateItem`, keys are session ids). Logic in `:core` (`FrozenOrder`), unit-tested | Owner: the list re-sorted between seeing and tapping, so a tap opened the wrong session. A tap now always opens the row that was on screen |
| D51 | The Pool tab's "not available" message states the reason once (the server's detail is no longer appended in parentheses after a sentence that already says it) | Owner's tour |

### Composer and drafts (M5a)

| # | Decision | Reason |
|---|---|---|
| D52 | The composer grows with its text up to 40 % of the window height (then scrolls), with an expand button that opens a full-screen editor sharing the same text and cursor. While the keyboard is open the top bar shrinks to one line, the connection banner hides, and the paddings tighten | Owner: "make much better use of space"; long replies need room |
| D53 | **Drafts are never lost**: every composer (each session's reply, each chat, the new-session prompt) is a draft row in SQLite (`draft` table: key, text, images as JSON, updated_at; schema v2 with a migration). Writes are debounced (300 ms) and flushed when the screen leaves or the app goes to the background; a draft is restored when the screen opens and deleted only when a send succeeds (a failed send keeps it). Attached images are part of the draft | Survives switching apps, process death, rotation, fold/unfold and navigation; SQLite is already there for chat and is app-private |

### Transcript (M5a)

| # | Decision | Reason |
|---|---|---|
| D54 | **Back-to-back tool calls collapse into one row**: a run of two or more consecutive tool calls with no text between them (thinking does not break a run) shows as "6 tool calls · Bash ×3, Read ×2, Edit" with one status dot per call; a running call shows its description and a spinner in the collapsed row. Tap expands to the individual cards, which keep their own expansion. Subagent (Agent/Task) calls, questions, plans and todo lists are never put in a group and split runs. A group is keyed by its first call, so calls streaming into an open group never collapse it. Logic in `:core` (`groupTools`), unit-tested | Owner: "uses less scrolling space" |

### Palette (M5a)

| # | Decision | Reason |
|---|---|---|
| D55 | The app uses pooltime's existing palette, one token file (`ui/theme/Palette.kt`): surfaces, text, lines and the accent from the dashboard's CSS variables (`web/style.css`: `--bg`, `--panel`, `--text`, `--muted`, `--line`, `--track`, `--accent`, light and dark), state colours from the dashboard's `--ok` / `--warn` / `--bad` / `--info` (the same roles as the terminal view's GREEN / AMBER / RED / PURPLE in `src/fleet/view/ui.rs`), and the terminal view's LAVENDER for the selected row and the dark scheme's containers. The earlier sand-and-teal palette is gone | Owner: "match our current pooltime colour scheme" so the app, dashboard and terminal view look like one product |

Mapping (light / dark):

| Role | Token | Light | Dark |
|---|---|---|---|
| background | `--bg` | `#f6f7f9` | `#111418` |
| surface / cards | `--panel` | `#ffffff` | `#1a1f25` |
| text | `--text` | `#1b1f24` | `#e6e9ed` |
| secondary text | `--muted` | `#5d6673` | `#98a2ae` |
| dividers, outlines | `--line` | `#dde1e6` | `#2c333c` |
| progress tracks, inputs | `--track` | `#e7eaee` | `#2a3038` |
| primary (buttons, links, working) | `--accent` | `#2f6fde` | `#6c9cf0` |
| needs input | `--warn` (TUI AMBER) | `#9a6200` | `#e5b04a` |
| done | `--ok` (TUI GREEN) | `#1f8a4c` | `#4cc283` |
| failed | `--bad` (TUI RED) | `#b42318` | `#f2766b` |
| merged PR | `--info` (TUI PURPLE) | `#5b3cc4` | `#a993f2` |
| selection, dark containers | TUI LAVENDER | `#b1b9f9` at 25 % | `#b1b9f9` |

### Linked files (M5a)

The agent also serves files under a Claude Code background session's own job folder
(`<config dir>/jobs/<job id>/`, where sessions keep scratch files and screenshots), only for job ids of
sessions it currently reports, resolved through symlinks; nothing else under the config dir. The file
viewer shows the agent's refusal in words.

### Push notifications (M5b)

Remote push replaces the "no push" non-goal. See `docs/push.md` for setup.

| # | Decision | Reason |
|---|---|---|
| D56 | **Each pool owner uses their own Firebase project**: no shared keys, no relay run by anyone else. The fleet server sends through FCM HTTP v1 with the owner's service-account JSON, referenced by path in `[fleet.push]` (never inline, never logged) | The fleet server already is the owner's relay; FCM v1 reaches Android and (through the APNs key uploaded to Firebase) iOS |
| D57 | Inert without configuration: the app builds without `google-services.json` / `GoogleService-Info.plist` (the Google services Gradle plugin is applied only when the file exists; on iOS the Firebase package is added by an opt-in XcodeGen include), and the server sends nothing unless `[fleet.push] enabled = true` | Owner: "keep it inert without config"; CI and contributors need no Firebase |
| D58 | Android can also initialise Firebase at run time from public client identifiers the fleet server serves (`[fleet.push.android]` → `GET /fleet/v1/push`), so one APK works with any owner's Firebase project | Building the app yourself stays optional on Android |
| D59 | Tokens are registered per view (`POST /fleet/v1/push/register`, view role), dropped on unregister, when FCM reports them unregistered, and when the view is revoked. Pushes are "session needs input" and "session finished" (configurable), deduped per transition, rate-limited, with lock-screen-safe wording and no transcript text; data `{session, event, url: pooltime://session/<id>}` opens the session on tap | Minimal payload; a lost phone leaks nothing on its lock screen |
| D60 | App shortcuts (Android `shortcuts.xml`, iOS quick actions) open `pooltime://new/session` and `pooltime://new/chat`. Something shared into the app (Android share sheet: text, links, up to 4 images, downscaled like picked photos) asks "New chat" or "New session" and lands in that composer's draft (D53), under anything already typed; nothing is sent until the user sends. Dictation is a mic button on Android (the system recogniser, shown while the field is empty) and the keyboard's own mic on iOS | One link format for every way in; drafts already survive everything, so a share is never lost; no new permissions (the recogniser asks for its own microphone access) |

### Ideas from other apps (M5c)

Studied: the Claude apps, ChatGPT, and similar chat clients. What makes them pleasant, and what fits
pooltime (original design only; no branding or assets copied):

Picked (M5c): voice dictation into the composer (Android speech recogniser; iOS keyboard dictation),
share-sheet target on Android (text, links and images into a new chat or a new session), app shortcuts
/ quick actions (new session, new chat; Android and iOS), swipe actions on session rows (pin, stop),
search across chats, pinned chats, a message menu with copy, select text, share and quote-reply, code
blocks that copy and scroll sideways, markdown tables, "jump to latest" while streaming, an offline
banner on chat, haptics on key actions, pull to refresh only on the lists that fetch.

Future ideas (not built): an iOS share extension and a WidgetKit widget (each needs a separate app
extension target and an App Group), an Android home-screen widget of sessions needing input (Glance),
conversation branches (edit any turn), artifacts-style side panel for long code on tablets, prompt
templates / saved prompts, per-session notification mute, Live Activities / ongoing notifications for
a working session, offline queue for replies typed without a connection, Wear OS / watchOS glance.

## Later

- Pinned-session reordering by drag; worktree/machine views (the terminal view's Machines mode).
