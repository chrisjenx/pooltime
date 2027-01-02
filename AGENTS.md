# AGENTS.md

Guidance for coding agents working **on** this repository. (To install and set up pooltime as a
user, read [`llms.txt`](llms.txt) instead; to make a pool, fleet or phone reachable away from home,
follow [docs/remote-access.md](docs/remote-access.md#for-coding-agents).)

pooltime is a Rust daemon + CLI that pools Claude Max and ChatGPT/Codex subscription accounts behind
one local Anthropic-compatible endpoint for Claude Code. It replaces the pool in bro-cli.

## Set up a checkout

Once in every new clone (its worktrees share it), before the first commit; never `--global`:

```sh
git config --local user.name "<name>"
git config --local user.email "<address>"
git config --local user.useConfigOnly true    # git refuses to commit rather than make up an address
```

Without them git makes up an address from the login and the machine's name, and each commit publishes it. The
maintainer's sessions take name and address from the maintainer's newest squash merge on `main`
(`git log origin/main --committer=noreply@github.com -9 --format='%an <%ae> %s'`; not a bot's or a contributor's).
Contributors use their own address, or GitHub's `noreply` one (GitHub, Settings → Emails).

## Build and test

```sh
cargo build                                   # debug binary at target/debug/pooltime
cargo test                                    # unit + integration tests (also the harness crate's unit tests)
cargo nextest run                             # the same as CI runs them: a process per test, so none disturbs another; heavier than `cargo test`
cargo test --test it proxy_anthropic::        # one integration-test module (tests/it/proxy_anthropic.rs)
claude plugin test plugins/pooltime           # the plugin's hooks module (needs Claude Code)
cargo build --profile debugging               # full debug info for a debugger (dev builds keep line tables only)
cargo run -q -p pooltime --bin pooltime -- --help
```

On a Mac that others work on too, run only the tests your change touches (`cargo test <module>::`) and
leave the whole suite to CI. `scripts/test-runner.sh`, which `cargo test` starts test programs
through, gives local runs low priority. A test that starts a script makes it with
`script()` (`tests/support/scripts.rs`; `crate::test_scripts` in unit tests): macOS checks each newly
written executable for about 0.6 s, one at a time for the whole machine.

Rust stable, edition 2021. Workspace members: the `pooltime` crate (`src/`, lib + bin),
`harness/` and, under `crates/`, `pooltime-plugin` (the plugin protocol), `pooltime-plugin-slack` and
`pooltime-release-sign`.

## Gates (all green before every commit)

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test <module>::                         # what the change touches; CI runs the whole suite
scripts/check-docs.sh                         # doc blocks tagged `sh run`, subcommands, links and anchors, config keys
scripts/check-private-info.sh --staged        # no private IPs, home paths, emails, keys or private terms in added lines, no made-up author
```

When you change proxy, streaming, routing or account-state behaviour and have a copy of the bro-cli
branch that `harness/README.md` names (it is no longer public), also run the differential harness
against bro (needs `bun`; not part of CI). Without that copy, say in the PR that it was not run:

```sh
cargo run -p harness -- --bro <bro-cli checkout> --scenarios all
```

CI (`.github/workflows/ci.yml`) runs fmt and clippy on one Linux machine, and the tests and the docs check on Linux
arm64 and x86_64, compiled once for each and run in two parts (`.github/workflows/tests.yml`). macOS runs the docs check and the tests, for a pull request only when it touches Mac code and only some of them
(next section). `all checks` is the last job of a pull request and green only when every other job of that
workflow did its part.

### macOS in CI

GitHub runs at most five macOS jobs at a time for the whole account, so they run only where they
can find something:

- **Open a pull request as a draft, mark it ready when the work is done, and merge once its checks
  are green.** The Claude Code compat test (`claude-compat.yml`, only for changes to the parts it
  tests) runs on Linux for a draft, and on macOS too once the pull request is ready. Going from
  draft to ready starts it, so don't merge in the same step: a skipped macOS run looks like a
  missing check, not a red one.
- **A pull request's tests run on Macs only when it touches Mac code** (`scripts/ci-needs-macos.sh --pull-request`):
  a Rust file with code for macOS in it, before or after the change (the script searches for it: `target_os`,
  `launchctl`, the Keychain, process lists, `libc::` and the like), or anything it can't judge, such as dependencies,
  scripts or a file that isn't Rust. Docs, the phone app and a release's version bump never do. A portable call that
  behaves differently on macOS (a path behind a link, a socket) is not found: `main` shows that.
- `main` runs everything on Macs after each merge, unless the change can't matter there (docs, the phone app, a
  release's version bump), and a release waits for that. The same rule decides clippy for macOS on a pull request
  too, which runs on Linux.
- **When `main` turns red on a Mac** after a pull request that skipped them, whoever merged it fixes or reverts it at
  once: no release until `main` is green. The fix's own Mac tests run only if it touches Mac code, so the proof is
  `main`'s next run (or run the failed test on a Mac first).
- The iPhone job (`mobile.yml`) runs on a pull request only for iPhone code (`iosApp/`, `iosMain`, `iosTest`, Kotlin
  with `expect`) and the build, and always on `main`. It starts after the Android job, which says whether it is
  needed. Shared code can still break the iPhone build: `main` shows that, fixed the same way.
- **Linux compiles the macOS tests and Macs only run them** (`macos` in `ci.yml`, `.github/workflows/tests.yml`):
  compiling takes 10 GB and GitHub's Macs have 7. The Rust compiler is the same; the C code of dependencies and the
  linking go through `scripts/cross-macos/cc`. Clippy for macOS runs on Linux too. On `main`, `check (macos-latest)`
  compiles and links on a Mac as well, as the release does, and runs the integration and doc tests with that. So look at
  it after an update of a dependency with C code, or a call to a system function or framework that is new here.
- For a pull request, macOS leaves out the doc tests and the tests of parts that are the same on every system (the
  view's screens, push and the API translation, among others); Linux runs them. The
  list is `profile.ci-macos` in `.config/nextest.toml`. On `main`, macOS runs every test, so what only macOS shows in
  those parts comes up there, before the release.
- On `main`, macOS jobs that still wait give way to a newer merge's, and show as cancelled;
  the newer ones test both. Before merging the release pull request, see that `macos` (`macos / build` and both
  `macos / run`) and `check (macos-latest)` are green on the newest commit on `main` that needed them, and `ios` of `mobile.yml` on the
  newest one that ran it, and that the last daily compat run passed. Look further back only past a commit where `macos` itself is skipped (a release or docs
  commit): where `macos / build` failed, its runs show as skipped too, and that is red. If that newest one's show as
  cancelled, re-run them: an older commit's re-run can take their place in the queue.

### Review and merge

Every pull request gets a fresh reviewer (a new agent given the diff, not your conclusions), and a security review too
where it touches sign-ins, permissions or starting sessions. (A release pull request: "macOS in CI" and "Releasing".)

- **Start all reviews at once, beside CI, as soon as the finished work is pushed**: the code, security where needed,
  and the pictures ("UI changes", step 4), each by an agent of its own.
- **Wait for all of them, then push all fixes together** and mark the pull request ready (at once if there is nothing
  to fix). Each push starts CI anew.
- **Every push of fixes gets a second look, at only what changed since the last one**, beside the new CI run; for
  security too where the fixes touch that. Now push again only for what must not be merged as it is: a bug, a
  security or privacy problem, something untrue. The rest goes into an issue and holds nothing up.
- **Merge as soon as checks and reviews are good** and the owner has looked where they must ("UI changes", step 5).
  If only checks are left, a background command may wait and merge: only the reviewed commit
  (`gh pr merge N --squash --match-head-commit <sha> --subject "<title> (#N)" --body "<what it does>"`), and only when every expected check passed, none missing or
  cancelled: `all checks` of CI, and the other workflows' checks. Not GitHub's auto-merge: no check is required on `main`, so it wouldn't wait.
  Always write `--subject` and `--body` yourself: GitHub's default text lists the authors of the branch's commits, with
  their addresses, as co-authors.
- Take `main` in only for a conflict or a change yours depends on.

### Leak check (this repository is public)

`.github/workflows/leak-check.yml` runs on every PR and push to main:

- `gitleaks`: [gitleaks](https://github.com/gitleaks/gitleaks) over the new commits, with the
  default rules plus `.gitleaks.toml` (pooltime's `ptk_`/`ptf_` keys; known fake test credentials
  are allowlisted there). Locally: `gitleaks git --redact .` or `gitleaks dir --redact .`.
- `leak check`: `scripts/check-private-info.sh` over the lines the PR adds (and its tests,
  `scripts/tests/check-private-info-test.sh`). It rejects private and tailnet IPv4 addresses
  (use 192.0.2.0/24, 198.51.100.0/24 or 203.0.113.0/24 in examples), home paths other than
  placeholders (`/Users/me`, `/home/user`; prefer `~`), emails other than `user@example.com`-style
  ones, MAC addresses, JWTs, random-looking strings outside tests, and the owner's private terms
  (machine, host, project and account names), which come from the `PRIVATE_TERMS` Actions secret
  (one term per line, case-insensitive) and are only ever reported as `file:line: matches private
  term #N`. Without the secret the job fails on main and same-repository PRs, and warns on forks.
  Locally the terms come from `~/.config/pooltime/private-terms` (or `$PRIVATE_TERMS`); run
  `scripts/check-private-info.sh --staged` before committing, `--base origin/main` for a branch,
  `--all` for the whole tree.
  It also checks who commits are by (`author`), and never prints an address. `--staged` refuses when git has no
  configured address; any configured one passes. In CI, a pull request from this repository may only have commits with
  GitHub's addresses or the project's (the authors of the squash merges on `main`, bots aside); forks are not checked.
  If it refuses a commit there, set up the checkout (above) and, on a new branch from a freshly fetched `origin/main`, run
  `git merge --squash <old branch>` and `git commit -m "<message>"`: one commit for all, also where the old ones came
  from a branch that is merged already. Without `-m`, git's text for it lists the old addresses.

A placeholder that is fine everywhere goes in `.private-info-allow` (`allow <check> <glob>`, or
`skip <check> <path-glob>` for files a check does not apply to). For a single line, end it with
`pooltime-allow-private: <reason>`; the reason is required, and neither way exempts a private term.

## Architecture map

See [docs/architecture.md](docs/architecture.md) for the module map and request flow. In short:

- `src/cli/`: one file per command; thin clients of the management API (`cli/client.rs`).
- `src/server/`: axum daemon: `/v1/messages` (`inference`, `fallback`, `classifier`),
  `/v1/messages/count_tokens` (`count_tokens`), `/v1/models`,
  `/health`, `/api/v1/*` (`mgmt`, `journal_api`, `analytics_api`), dashboard, drain.
- `src/providers/`: the `Provider` trait; `anthropic/` passthrough, `openai/` Codex translation.
- `src/signin/`: OAuth PKCE flows (callback and paste-code).
- `src/accounts/`, `src/health/`, `src/routing/`, `src/models/`: account state, display states and
  alerts, account choice, model table.
- `src/claude_code/`: Claude Code profile connect/disconnect, pins, status line, MCP registration.
- `src/store/`: SQLite journal, timeline, usage history, retention.
- `src/client_keys.rs`: named, inference-only keys for programs outside the fleet (`pooltime keys`,
  the dashboard's Keys view), taken by `/v1/*` and by the fleet server's inference relay.
- `src/fleet/launcher/`: what the agent's service starts; two versions side by side, a trial, and
  going back. `state.rs` decides (pure), its lines (`proto.rs`) must stay compatible: a launcher
  outlives many releases.
- `src/supervisor/`: `serve --supervise`, worker generations and seamless restarts (the
  service's main process); `src/server/handoff.rs` is a worker's side.
- `src/mcp/`, `src/service/`, `src/import/`, `src/analytics/`.
- `src/config.rs`, `src/fsutil.rs`, `src/upstream.rs`, `src/dnswatch.rs`, `src/sse.rs`,
  `src/logging.rs`, `src/errors.rs`; `src/release.rs` installs a release tarball checked against
  `SHA256SUMS` (fleet agents' and `server self-update`'s updates).
- `web/` dashboard (vanilla JS, embedded); `tests/it/` integration tests, one module per file,
  linked into a single test binary (`tests/it/main.rs`), with fake upstreams in `tests/support/`;
  `harness/` differential harness.

Design docs: `docs/specs/2026-11-07-pooltime-design.md` (§16 overrides earlier sections) and
`docs/specs/2026-11-07-pooltime-parity-inventory.md`; parity map in `docs/parity.md`.

## Invariants (do not break)

- Platforms: macOS arm64 (no Intel Mac build), Linux x86_64/arm64 (musl release builds). No Windows code paths.
- Binary/command `pooltime`. Data dir `~/.pooltime` (override `POOLTIME_HOME`), mode 0700;
  credentials, DB and config 0600.
- Env overrides use the `POOLTIME_` prefix only; generic `PORT`/`HOST` are ignored.
- Default bind `127.0.0.1:3460` (bro uses 3456; both must run side by side).
- Utilization is a **0–1 fraction** internally; every parser normalizes.
- Never log or persist prompt/response bodies, tokens, or upstream error messages: only error type,
  classified reason and upstream `request-id`. The exception is time-boxed debug mode, which logs
  redacted headers only, never bodies; and an assistant's list (`src/fleet/server/lists.rs`), which keeps
  in `fleet.db` what its owner wrote to it and in its project's sessions (`src/fleet/agent/words.rs`), and what a session
  asked whose question the assistant closed (`lists/closings.rs`), and never in a log or an error. No credential ever reaches a log, the journal, a
  notification or CLI output.
- Anthropic SSE bytes are forwarded **unchanged** after commit; request bytes are forwarded
  unchanged unless Codex-thinking stripping removed something.
- Pre-commit buffering is capped at 64 KiB and by the idle watchdog. `message_start` commits an
  Anthropic stream (`ping` never does); a Codex stream commits on its first content frame, so a
  created-then-failed upstream can still fail over.
- Upstream HTTP client: no total request timeout (header-wait + per-read idle + per-attempt
  deadline instead), automatic decompression off, and upstream `content-length` /
  `content-encoding` / `transfer-encoding` are never forwarded on streamed responses.
- Unknown inbound paths get an Anthropic-shaped 404 JSON and are journaled/logged.
- The session `metadata.user_id` is stored only as a hash, never raw.
- A client disconnect never records an account error and never panics or crashes the daemon.
  No state mutation may live after an `.await` in a cancellable handler future: use `Drop` guards
  or the spawned pump task.
- Every persisted file is written atomically (temp + fsync + rename, parent dir fsync).
- Claude Code profile file rule: `~/.claude` ↔ `~/.claude.json`; any other dir `D` ↔
  `D/.claude.json`. Profile writes: only when bytes differ, key order and unknown fields kept,
  re-check before rename and retry if Claude Code changed the file. `.claude.json`, `settings.json` and
  `pins.json` are renamed under Claude Code's own lock (`src/fsutil/claude_lock.rs`): held for the re-check and the
  rename (and a last try), taken over only by Claude Code's rule, never waited for without a limit, and never waited for on an async
  thread (but right before the agent restarts onto an older version). Each caller says with `Busy` what happens when it can't be had.
- One token refresh in flight per account, plus a cross-process `flock`; re-read credentials after
  a refresh timeout before retrying.
- Stored refresh-token expiry = `min(old, new)`; with no server value and no old one it is
  **unknown** (a guess may be displayed, never used to sideline).
- Never sideline an account on a clock alone: an unknown or passed expiry is not `needs_login`
  until a probe refresh is refused (`invalid_grant` and similar). Network/5xx never means
  `needs_login`.
- Sign-in flows run inside the daemon via the management API (the CLI is a thin client; it runs
  them in-process only when no daemon answers). Callback listener: 127.0.0.1, `state` checked,
  one-shot, 5-minute expiry.
- `connect` requires a healthy pool whose `/health` passes the identity check (`--remote`: the
  remote pool's, and it must accept the key, unless `--no-check`; `--direct` needs none);
  `service uninstall` disconnects every profile connected to this machine's pool first. A
  remote-pointed profile is never in `config.toml`'s `[[profiles]]` (a local daemon must not pull
  it back).
- Never two live pools with the same accounts (refresh tokens rotate): moving accounts out of a
  pool happens under each account's refresh lock (`accounts export --transfer`: write
  `FILE.partial`, move the accounts out, rename; any failure moves them all back). Refresh takes
  the lock with `lock_existing` so a moved account is never recreated. Import never deletes a kept
  transfer copy; it moves it to `superseded/`. The daemon's profile sync re-reads `config.toml`
  before applying, so it cannot undo `connect --remote`.
- Header-less 429 from Anthropic is passed through (`x-pool-upstream-rejected: 1`): no bench,
  no failover, no cross-provider hop.
- Management API and MCP are local-key protected; `Host`/`Origin` must be `127.0.0.1:<port>` or
  `localhost:<port>`, except for an `/api/*` call with no `Origin` that carries the remote admin key from an
  allowed source; no CORS. The MCP token is never the management key. `/v1/*` refuses any
  `Origin` and (on a loopback bind) a non-loopback `Host`; the proxy key `connect` generates is
  enforced at once.
- Import is read-only on bro's files and Keychain items.
- Tests: `cargo test`; **no network** (fake upstreams on `127.0.0.1:0`, wiremock); tempdirs only,
  never the real `$HOME`, `~/.claude*`, `~/.bro` or `~/.claude-max-pool`.
- Integration tests share one process under `cargo test`: add a file as a `mod` in
  `tests/it/main.rs`; never mutate the process environment (`std::env::set_var`), pass env to child
  `Command`s instead.
- Tests that don't fail now and then on a busy machine:
  - A port nothing listens on comes from `procs::free_port()` (`crate::test_ports::reserve()` in
    unit tests), never from a `bind("127.0.0.1:0")` that is closed: another test gets that one.
  - Wait for what happens, not for a time: a child that waits for a file the test writes, a poll
    until the state is there. Never assert that something took less than so many seconds.
  - A test that needs a pipe to be seen closing, or a port it closed to be free at once, runs in a
    process of its own (`crate::test_support::alone`): another test's child can hold a copy of it.
  - No short marker (`xyz`, `r1`) in "does not contain" checks on text with random names or ids.
  - Many cases that mostly wait run at once.
- Never modify the developer's real Claude Code profiles (`~/.claude`, `~/.claude.json`,
  `~/.claude-*`) or bro's state while developing or testing; set `HOME`/`POOLTIME_HOME` to a temp
  dir for any manual run of `connect`, `setup` or `import`.
- Tests that capture tracing output with `with_default` must first call
  `crate::test_support::ensure_callsites_stay_enabled()`.
- MIT license. Conventional commits and PR titles (`feat(scope): ...`, `fix(...)`, `docs: ...`; the
  squash-merged PR title becomes the changelog line, see Releasing), one commit per change; never
  commit tokens, credentials or real account emails (the leak check above enforces this).

## UI changes

For anything the user sees: the terminal view, the phone app.

1. **Before designing**, read [docs/ux-rules.md](docs/ux-rules.md) and look at the current screen.
2. **Design first.** Role-play the user, draw every state (empty, long text, many items, failure, small and large
   screen), and show the owner pictures
   (in the session or the app; pictures with real data never go in this public repo). A new or clearly changed screen is not built before they approve it.
3. **Render the built screens** from the real code, in the same states and sizes as the design.
4. **A fresh reviewer, beside the one for the code, judges the pictures before reading any code**: what is said
   twice, what is cut or misaligned, what looks tappable but isn't, what is missing to decide, what is untrue, what the old screen did that is gone, and
   where it differs from the approved design. For anything that moves, a recording of the main action.
5. **The owner looks before a product or feature change merges.** Fixes that change no design don't need it. Label the
   pull request with the outcome: `ux:no-feedback` when they had nothing to say, `ux:feedback` when they did, and
   `ux:check-missed` as well when the reviewer in step 4 had not found it. A look
   that brings no feedback is the signal: the owner keeps checking until the record is close to perfect, and only
   they decide when that stops.
   One exception, which the owner decided: when the built screens match the pictures they approved but for small
   differences, the project's assistant decides that it merges without another look. The session shows the
   assistant the built pictures beside the approved ones and names every difference; the owner hears of them on
   the assistant's list. Label it `ux:assistant`, not `ux:no-feedback`: the owner has not looked. Anything larger,
   anything they never saw a picture of, or a project without an assistant: they look.
6. **Feedback given twice becomes a test**, written as a table over every case, not only the one reported.

## Finished sessions

A session that has finished its work keeps what should last (pushed, merged, noted in the issue),
then removes itself with its worktree and branch. This holds for pooltime only, so it
stays out of the rules pooltime shares with every project (`src/fleet/agent/share.rs`).

## What sessions are told (keep it current)

pooltime puts text into every Claude Code session it serves. When a change alters what sessions
can do or should do, update the text that describes it in the same PR, and keep each piece short:
it is read by every session, in every project.

| Text | Where |
|---|---|
| Fleet rule (`rules/pooltime-fleet.md`) | `FLEET_RULE_TEXT`, `src/fleet/agent/share.rs` |
| Paths rule (`rules/portable-paths.md`, written once) | `PATHS_RULE_TEXT`, same file |
| Auto mode guard rules | `auto()`, `src/secrets/guard.rs` |
| Fleet MCP instructions and tool descriptions | `src/fleet/server/routes/fleet_mcp.rs` |
| What an assistant is told: its instructions and the `list_*` tools | `src/fleet/server/routes/list_tools.rs`; the refusals in `src/fleet/list/work.rs` and `levels.rs` |
| What an assistant is told while it is set up, and once it was: its first message, tools and what it is there for | `src/fleet/server/routes/setup.rs`; the refusals in `src/fleet/list/setup.rs` |
| What a session reads when its assistant closes its question | `closed`, `src/fleet/dialog.rs`; the tool in `src/fleet/server/routes/close_dialog.rs` |
| Pool MCP instructions | `src/mcp/mod.rs` |
| Plugin skills (`/pooltime:*`; `audit` checks projects against the fleet rule) | `plugins/pooltime/skills/` |
| Notices of the fleet server (abandoned worktrees, idle sessions) | `about_worktrees`, `about_idle`, `src/fleet/server/notices.rs` |
| A session whose user wrote to it while its flag is up | `about_flag`, `src/fleet/server/notices/flags.rs` |
| An assistant's news | `text`, `src/fleet/server/lists/news.rs`; its lines there, in `src/fleet/list/news.rs` and `src/fleet/list/steps.rs` |
| Move messages | `WIND_DOWN` (`src/fleet/agent/moves/source.rs`), `resume_note` (`moves/target.rs`) |
| After a restart of the machine | `text`, `src/fleet/agent/resume/note.rs` |

Installed copies of the fleet rule and the guard rules are upgraded only from texts pooltime
knows: a test pins each current text and fails when it changes, saying where the old one goes
(`FLEET_RULE_PAST`, or the rule's `old` list).

## Releasing

A merged change to pooltime is released and installed without asking the owner again, unless it is
a breaking change. "Again" means after their look at a visible change, or the assistant's decision in its
place ("UI changes", step 5), which still comes before the merge. An update that could take the pool down
while the owner is away still waits for them.

Releases are cut by [release-please](https://github.com/googleapis/release-please)
(`release-please-config.json`, `.release-please-manifest.json`); nobody edits versions or
`CHANGELOG.md` by hand, and there is no `## Unreleased` section.

1. Every PR is squash-merged with a conventional title (checked by `.github/workflows/pr-title.yml`):
   `feat: ...`, `fix: ...`, `docs: ...`, `ci: ...`, `test: ...`, `refactor: ...`, `chore: ...`
   (also `perf`, `revert`, `build`), with an optional scope such as `feat(app): ...` or
   `fix(fleet): ...`; `feat!:` marks a breaking change. The title is the changelog line, so write it
   for users. `feat` bumps the minor version and `fix`/`perf` the patch; `feat`, `fix`, `perf` and
   `revert` are listed in the changelog, the other types are hidden. To give one PR several
   changelog lines, or to fix a merged title, put the replacement messages in its description
   between `BEGIN_COMMIT_OVERRIDE` and `END_COMMIT_OVERRIDE` (one conventional message per paragraph).
2. On every push to `main`, `.github/workflows/release.yml` (job `release-please`) opens or updates the
   release PR, `chore(main): release X.Y.Z`: the version in every workspace `Cargo.toml` and `Cargo.lock`
   and a new `CHANGELOG.md` section at the top.
3. Merging the release PR is the release: the next run creates the tag `vX.Y.Z` and a draft GitHub
   release with that section as its notes, builds the three targets from the tag (macOS on Apple
   silicon, Linux musl on x86_64 and arm64; no Intel Mac build), uploads them with
   `SHA256SUMS`, publishes the release and updates `Formula/pooltime.rb` in
   `chrisjenx/homebrew-tap`. Pushes that create no release stop after the release-please job.

- One-time setup: the repository secret `HOMEBREW_TAP_DEPLOY_KEY`, the private half of an SSH deploy
  key with write access to `chrisjenx/homebrew-tap`. Without it the tap job warns and skips; update
  the tap by hand with `packaging/homebrew/update-formula.sh <version> <tap checkout>/Formula/pooltime.rb`.
  The key is kept only on GitHub (the secret plus the matching deploy key on the tap); no
  machine holds a copy, so a new or lost machine changes nothing. To create or replace it (e.g. if the
  tap job fails with a permission error), run this from any machine with `gh` signed in, then delete
  the older of the two release-CI keys under the tap's Settings → Deploy keys:

  ```sh
  K=$(mktemp -d)/tapkey && ssh-keygen -q -t ed25519 -N "" -C "pooltime-release-ci" -f "$K" \
    && gh repo deploy-key add "$K.pub" --repo chrisjenx/homebrew-tap --allow-write --title "pooltime-release-ci" \
    && gh secret set HOMEBREW_TAP_DEPLOY_KEY --repo chrisjenx/pooltime < "$K"; rm -f "$K" "$K.pub"
  ```
- Releases are signed: the release job signs `SHA256SUMS` with Ed25519 and ML-DSA-65
  (`crates/pooltime-release-sign`) using the repository secret `POOLTIME_RELEASE_SIGNING_KEYS`
  (the PEM `pooltime-release-sign keygen` writes, holding both private keys) and fails without it,
  because pooltime refuses unsigned releases. The public halves are in `packaging/release-keys/`,
  built into the binary and copied into `install.sh` (a test keeps them identical). The owner
  keeps the private PEM outside GitHub. Rotating the keys takes two releases: machines only trust
  the keys their installed binary carries, so first ship a release that has the new public keys
  but is still signed with the old secret, let the fleet update to it, and only then switch the
  secret to the new keys. The tap job checks the published signatures before it updates the
  formula. `FIRST_SIGNED_RELEASE` (`src/release.rs`) names the first signed release (1.28.0):
  pooltime refuses fleet pins and installs below it, since those releases carry no signatures.
- **The phone app** (`pooltime-X.Y.Z-android.apk`) is built by the release job `app` without any secret and signed
  in `app-sign` (`packaging/android/sign-apk.sh`) with the app's own key, the secret `POOLTIME_APP_SIGNING_KEY` of the
  Actions environment `app-signing`, which only `main` can use. Its public half is
  `packaging/android/app-signing.crt`; a key that isn't that one's fails the job, and the release with it.
  - Android updates an app only with one signed by the same key: **a lost key means every phone removes the app and
    joins anew**, and a key can't be taken back. It was made once by `packaging/android/save-app-key.sh`, which
    keeps it out of files and logs, and is in the owner's Bitwarden in a collection no fleet machine can read. If
    GitHub's copy is lost, the owner restores it on their laptop:
    `bw get password POOLTIME_APP_SIGNING_KEY | gh secret set POOLTIME_APP_SIGNING_KEY --env app-signing`.
  - An app built on a machine (`assembleDebug`) has that machine's debug key and gets no updates from releases. To
    move a phone from it to the release key without joining anew: on that machine run
    `packaging/android/rotate-app-key.sh ~/.android/debug.keystore packaging/android/app-signing.crt lineage` (the
    old key vouches for the new one; needs nothing secret but the old key), run the Release workflow on `main` without a tag and with
    `app_lineage` set to `base64 < lineage`, and install that run's `dist-android` once over the app (Android 9 or
    later). An app from before 1.89.0 refuses it from a chat; put a newer debug build of the same machine on first.
    Such a build is never published.
- `packaging/homebrew/pooltime.rb` is only the template; the tap is the source of truth. The macOS
  build also makes a Homebrew bottle (`packaging/homebrew/make-bottle.sh`), so `brew upgrade`
  unpacks it instead of running the formula's install step; `update-formula.sh` names it in the
  formula.
- The "Release" workflow can be run manually: without a tag it only builds the three targets as a
  check; with the tag of a release release-please created (`v1.15.0`) it builds, uploads and
  publishes that release, to recover one whose build failed (re-running the failed jobs works too).
  This works only for tags from 1.28.0 on (the first signed release): an older tag has no
  `crates/pooltime-release-sign`, so its release job can't sign and fails. Don't push version
  tags by hand.
- Repository settings it relies on: Actions may create pull requests (Settings → Actions → General).
  Merge with the PR title as the squash subject and a body of your own (`gh pr merge N --squash --subject "<title> (#N)" --body "..."`);
  GitHub's own default may take a one-commit PR's commit message instead.

## Docs

User docs live in `README.md`, `llms.txt` and `docs/*.md`. They must describe what the code does:
every command must exist in `pooltime <cmd> --help` (checked by `scripts/check-docs.sh`; flags
are checked by hand against `--help`), every config key must match `src/config.rs` (the script checks that each is named
in `docs/configuration.md`, and that relative links and anchors resolve).
Tag a ```sh block `run` only if it is offline-safe (no network, browser, service install or real
home); `scripts/check-docs.sh` executes those blocks against a temp home.
