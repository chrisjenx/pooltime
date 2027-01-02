# pooltime mobile: plan

**Spec:** `docs/specs/2026-12-11-mobile-app.md`. Global constraints: the gates and invariants in `AGENTS.md`
apply to Rust changes (gates: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
`cargo test`, `scripts/check-docs.sh`). Mobile gates: `./gradlew check` in `apps/mobile` (Android
host tests + iOS simulator tests on macOS) and the app builds.

Public repo: no tokens, real hostnames, IPs, account names or `/Users/<name>` paths in code,
fixtures or screenshots. Placeholders: `mini-1`, `fleet.example.lan`, `user@example.com`, `/Users/me`.

Milestones ship as separate PRs (`feat/mobile-m1` … `feat/mobile-m4`), each branched from the
previous one. M2 (live session) was added after M1 started; chat moved to M3, pool status to M4.

## M1: onboarding + sessions (PR 1)

### Task 1: spec and plan
Commit this plan and the spec.

### Task 2: Rust: `add-view --qr`, pool inference passthrough, mobile fixtures
- `src/cli/server.rs`: `--qr` on `add-view` prints the code as a Unicode QR to stderr (`qrcode`
  crate, no default features). Test: rendering a known code gives a non-empty block of half-block
  characters with a quiet zone.
- `src/fleet/server/routes.rs`: allow `POST v1/messages`, `GET v1/models`; for those, attach
  `FleetClient(format!("view:{name}"))` and do not put the management key on the request.
  `src/server/auth.rs::require_proxy_key` passes a request already carrying `FleetClient`.
  Tests: allow-list unit test; `tests/it` test that a view token gets 403 and an admin token
  reaches a fake `/v1/messages` through the passthrough.
- `tests/it/mobile_fixtures.rs`: writes/compares `apps/mobile/core/src/commonTest/fixtures/*.json`.
- Docs: `docs/fleet.md` (phone section, `--qr`), CHANGELOG.

### Task 3: Gradle skeleton
`apps/mobile/{settings,build}.gradle.kts`, `gradle/libs.versions.toml`, wrapper (Gradle 9.9.3),
modules `:core`, `:ui`, `:androidApp`; `iosApp/` via XcodeGen `project.yml` (generated project
committed). `./gradlew :androidApp:assembleDebug` and the iOS framework link.

### Task 4: core protocol models + fixture tests (TDD)
`Snapshot`, `MachineInfo`, `FleetSession` (flattened `SessionInfo`), `PrInfo`, `Repo`, `Load`,
`Resources`, `CommandInfo`, `CommandResult`, `CommandOutcome`, `JoinResponse`, `PastedImage`.
Unknown enum values → `UNKNOWN`; unknown fields ignored. Gradle task embeds the fixtures in a generated
`Fixtures` object for `commonTest`.

### Task 5: join code + SSE parser (TDD)
`JoinCode.decode("ptj1.<base64url json>")` with the same errors as Rust; `SseParser` (incremental,
CRLF/LF, comments, multi-line `data`, `event`, max line).

### Task 6: platform: pinned HTTP engine + secure storage
`expect fun pinnedEngine(pinSha256Hex): HttpClientEngine` (OkHttp TrustManager / Darwin challenge
handler); `SecureStore` (Android Keystore AES-GCM / iOS Keychain).

### Task 7: FleetApi + repositories (TDD with MockEngine)
`FleetApi` (join, snapshot, events flow, dispatch, stop/remove/pin/rename/reply), `ApiError`
mapping (unreachable, tls, 401, 426, server message). `ConnectionRepository` (stored credentials),
`SessionsRepository` (live snapshot StateFlow with reconnect/backoff, connection state).

### Task 8: sessions logic ported from `model.rs` (TDD)
Groups, ordering, folder view, summary, age, PR tone, `@machine`/`@repo` parsing and name, repo picker.

### Task 9: ViewModels
`OnboardingViewModel`, `SessionsViewModel`, `SessionDetailViewModel`, `NewSessionViewModel`,
`SettingsViewModel`; Koin modules.

### Task 10: UI: theme, onboarding, sessions, detail, new session, settings
Theme (light/dark, original palette), screens per spec, QR scanner (CameraX+ML Kit / AVFoundation),
haptics, pull to refresh, error states.

### Task 11: verify + screenshots + CI
Throwaway server in `$TMPDIR` with fake agent reports; emulator + simulator runs; screenshots in
`docs/img/mobile/`; `.github/workflows/mobile.yml`; `docs/mobile.md`; PR.

## M2: live session (PR 2)

Rust work builds on PR #20's `src/fleet/claude/peek.rs` (branch from `origin/main` once #20 has
merged, otherwise rebase onto it before the PR).

Status: done. Rust in #28 (`feat/fleet-transcript`, on #24), app in `feat/mobile-m2`. The Kotlin
transcript fixtures are written by `tests/it/mobile_fixtures.rs` from the Rust sample
(`claude::transcript::sample`), so they cannot drift.

### Task M2.1: transcript entries on the agent (TDD)
- `proto.rs`: `TranscriptEntry`, `Block`, `TranscriptPage {entries, before, after}`; commands
  `transcript`, `transcript_watch`, `list_files` with capabilities (`/` commands come from the
  machine report's `resources.commands`, so no `list_commands`).
- `src/fleet/claude/transcript.rs` (next to `peek.rs`, sharing its lookup and `redact`): JSONL →
  entries, caps, cursors, subagent files. Tests over generated anonymised JSONL (every block and
  tool kind, sidechains, truncated lines, unknown shapes).

### Task M2.2: server relay
- `GET /fleet/v1/sessions/{id}/transcript` (SSE: history, entries, keepalive), watch leases in the
  registry (renew while subscribed, expire otherwise), `POST /fleet/v1/sessions/{id}/transcript`
  (machine role) fan-out. Agent runner: tail while leased, post batches.
- Tests: `tests/it` with a fake agent: history page, live entries arrive, lease expiry, old agent
  → 501 fallback. Mobile fixture `transcript.json` written by the fixture test.

### Task M2.3: app transcript (TDD on models and repository)
- Entry models, `TranscriptRepository` (SSE follow with resume `after=`, paging back, dedupe by
  `uuid`), `SessionViewModel`.
- Transcript UI: message list, tool cards, subagent blocks, question sheet, plan approval, "N new".

### Task M2.4: composer and files
- `/` and `@` completion (built-ins embedded from `cc_commands.json`; machine commands from the
  report; `list_files`), images, send via reply. File viewer for linked paths.

### Task M2.5: verify (fake agent streaming a scripted transcript), measure event → frame time and
dropped frames, screenshots, PR

## M3: chat (PR 3)

### Task 12: Anthropic stream client (TDD)
`MessagesApi.stream(request): Flow<StreamEvent>` over the passthrough; event assembly (message_start,
content_block_delta text, message_delta stop_reason, error events, ping); cancellation; `models()`.

### Task 13: conversation storage
SQLDelight schema `conversation`, `message`; `ChatRepository` (list, create, append, update streaming
message, delete, truncate after a message for edit/regenerate).

### Task 14: markdown parser + renderer (TDD on the parser)

### Task 15: ChatViewModel + screens
List, conversation, composer with attachments (image picker + camera, downscale), model picker,
stop, copy/share, regenerate, edit last. Role check (admin) with an explanation for view tokens.

### Task 16: verify (fake SSE server) + screenshots + PR

Status: done in `feat/mobile-m3` (on `feat/mobile-m2`). The markdown parser came with M2 and is
reused. Chat core tests run on the JVM and the iOS simulator (SQLite in memory on both).

## M4: pool status + polish (PR 4)

### Task 17: pool status models + repository (TDD against the dashboard fixtures)
### Task 18: Pool screen (summary, runway, per-account bars)
### Task 19: polish: local notification when a session starts waiting (while running), haptics,
theme setting, app icon, empty states, accessibility labels
### Task 20: verify on emulator/simulator (pool status via `pooltime serve` + fixture state), screenshots, PR

Status: done in `feat/mobile-m4` (on `feat/mobile-m3`): Pool tab, waiting notifications with the
settings toggle, `pooltime://session/<id>`. Theme and haptics settings and the icon came with M1.

## M5: large screens, navigation, composer, push, ideas (PRs 5a, 5b, 5c)

Spec: "M5" in the spec (D43–D59). Branches `feat/mobile-m5a`, `feat/mobile-m5b`, `feat/mobile-m5c`,
each rebased on main before its PR.

### M5a: navigation, large screens, composer, drafts, tool groups, fixes, palette
- Task M5.1: version catalog (navigation3 1.2.0, adaptive 1.3.0, lifecycle-viewmodel-navigation3 2.11.0,
  navigation suite), drop navigation-compose.
- Task M5.2 (TDD): `NavState` in `:core` (per-tab stacks, back order, deep links); `App.kt` on
  `NavDisplay` with list–detail scenes, decorators, `NavigationSuiteScaffold`.
- Task M5.3 (TDD): `FrozenOrder` (rows never move under the finger) + list wiring and animations.
- Task M5.4 (TDD): `DraftStore` (SQLite `draft` table, migration to v2) and ViewModel wiring for
  session replies, chats and the new-session prompt; composer growth, full-screen editor, compact chrome.
- Task M5.5 (TDD): `groupTools` and the collapsed group row.
- Task M5.6: tabletop posture; palette from the dashboard/TUI; Pool message fix; file viewer refusals.
- Task M5.7: agent serves files from current sessions' job folders (Rust, tested).
- Task M5.8: verify on a foldable AVD (folded, unfolded, tabletop, book), a tablet AVD, an iPhone and an
  iPad simulator against a throwaway server with a fake agent; back walk on every screen; screenshots.

### M5b: push
- Task M5.9 (Rust, TDD with a fake FCM and token endpoint): `[fleet.push]`, register/unregister routes,
  token storage per view, sender (transitions, dedupe, rate limit, unregistered tokens dropped),
  revoke drops tokens, `pooltime server push-test VIEW`, fixture `push_config.json`.
- Task M5.10 (TDD): app `PushRegistrar` (token → server, re-register on change and on join, unregister
  on leave), Android FCM service (optional google-services), iOS Firebase opt-in include, tap → deep link,
  Settings section.
- Task M5.11: `docs/push.md` (owner setup + agent-oriented section).

### M5c: ideas from other apps
- Task M5.12: the picked list in the spec, each with tests where there is logic (markdown tables, chat
  search, quote-reply text).
