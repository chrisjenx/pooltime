# The fleet agent cleans its machine

Status: design, not built. Builds on [fleet.md, Safe worktree auto-clean](../../fleet.md#safe-worktree-auto-clean)
(`src/fleet/agent/cleanup.rs`, `worktrees.rs`, `resources.rs`).

## Problem

Agent sessions fill disks and memory faster than anyone tidies them: worktrees per task, build output
per worktree, per-worktree tool homes, JVM daemons per build home, temp leaks from test runs, orphaned
session trees. Today the agent removes merged idle worktrees, their `target/`/`build/`, and trims four
caches every 30 minutes. Everything else is done on the owner's laptop by two launchd scripts that
grew from incidents: a disk sweep (about 2,900 lines) and a process reaper (about 1,100 lines). The
minis have neither.

The owner's decisions:

1. **Sessions clean up after themselves.** A session's worktree goes as soon as its PR is merged and
   nothing runs in it (event-driven, not only the sweep). A session with no project gets its own
   folder made by pooltime (no shared scratch), deleted when the session is removed or has been
   finished for a while; the view and app show its size; pinning keeps it. This also answers the
   view's `add @repo: …` refusal when a named machine gets a prompt with no repo: an explicit
   `@home` token starts the session in such a folder.
2. **Disk watching.** Below thresholds the agent cleans harder (more targets, shorter idle limits).
   The view and app show low-disk alerts with what was freed and what is still big.
3. **Port the generic parts of both laptop scripts** into the agent, keeping their fail-closed
   liveness rules and lessons. Owner-specific parts become per-machine config or stay in a small
   residual script on the laptop (the laptop also cleans for work that has nothing to do with
   pooltime). The owner-specific classification lives in a private file, not in this repo.

## Goals, non-goals, anti-goals

Goals: every fleet machine cleans itself with one code path; the laptop scripts shrink to a residual;
every deletion is explained, logged, visible from the view/app/server, and previewable (`--dry-run`).

Non-goals: Windows; cleaning other users' files; system-wide caches needing root; APFS clone
dedupe in the first version (stays residual, see Migration); replacing a tool's own GC
(`gradle`, `cargo`, `nix`) where it works.

Anti-goals (each one is a test):

- **Never delete an active session's files.** Any one liveness signal saying "in use" keeps a tree.
- **Fail closed.** A probe that fails, returns nothing, or cannot be shown to work (`lsof`, `ps`,
  `git`, the session list, `gh`) is "in use / unknown", never "idle". Silence is not permission.
- **Never delete work that exists nowhere else.** Uncommitted changes, untracked non-ignored files,
  commits no ref or remote holds, machine-local setup files. A no-project folder's files are the one
  owner-approved exception, and even they go through a trash with a grace period.
- **Re-check right before the irreversible step.** Sizing or `gh` calls take seconds to minutes;
  the 2026-08-01 incident (a sweep stripped build output from a session working mid-task) came
  through exactly that window, with a liveness sample taken once per run.
- No `SIGKILL` except for a GC-thrashing JVM after a grace (see Process reaping).

## Architecture

### Cleaners

```rust
trait Cleaner {
    fn id(&self) -> &'static str;                  // "worktrees", "xcode-derived-data", …
    fn platforms(&self) -> Platforms;              // macOS, Linux, both
    fn min_tier(&self) -> Tier;                    // Normal, Low or Critical: runs from this tier on
    fn plan(&self, cx: &Pass) -> Vec<Candidate>;   // read-only; every candidate carries why + bytes
    fn apply(&self, cx: &Pass, c: &Candidate) -> Outcome; // re-checks liveness, then deletes
}
```

A `Pass` holds the tier, the effective limits for that tier, `dry_run`, the home and roots, a
`Live` (sessions of every served profile, process table, open files: each re-sampled on demand with
a short TTL, each `Option` so "unknown" is a value), a `PrLookup` (`gh`, behind a trait), and a
clock. The registry is a static list; config can turn each cleaner off (`[cleanup.off] = [ids]`) or
run it in `report` mode (plan only). `run_pass` (today's function) becomes: probe, then for each
enabled cleaner `plan` → `apply`, collecting a `PassReport`. The existing worktree, build-output and
cache code becomes the first three cleaners unchanged.

Shared helpers lifted from the scripts: `Live::probe_ok()` (lsof answering for the agent's own cwd
proves it works), `remove_tree` (never through a symlink, never `/`, home or a parent of it, counts
bytes), `newest_inside` (mtime and ctime, files only where the agent's own deletes bump dir times),
oldest-first trimming, `git` wrapper that treats a non-zero exit as unknown (a dead Xcode shim once
made every `git status` read as clean).

### Schedule and tiers

| Tier | Entered when free disk is under | Pass interval | Effect |
|------|---------------------------------|---------------|--------|
| Normal | (above Low) | `interval_minutes` (30) | default limits |
| Low | max(40 GiB, 10% of volume) | 10 min | more cleaners, idle limits ÷ 4, cache caps ÷ 2 |
| Critical | max(10 GiB, 5% of volume) (today's low-disk floor) | 5 min | all cleaners, idle limits to their floors, caps ÷ 4 |

A tier is left only above its threshold plus 5% of the volume (hysteresis). Thresholds are per machine
(`[cleanup.tiers] low_gb, low_percent, critical_gb, critical_percent`). Every limit has a **floor no
tier crosses** (worktree idle ≥ 30 min, build output untouched ≥ 1 h, session-activity window
unchanged). **Liveness rules never change with the tier.**

Passes are also triggered by events (Session lifecycle below). One pass runs at a time; an event pass
for one path waits for, or folds into, a running pass. Heavy scans (transcript cwd scan, full `lsof`,
directory sizes) run on blocking threads with `nice`/`taskpolicy -c utility` where available.

### Per-machine config (`agent.toml`, never synced)

```toml
[cleanup]
enabled = true
mode = "on"                      # on | report (plan and log only) | off
roots = ["~/git"]                # where repos/worktrees are looked for; default: --repo and --repo-root
off = ["simulators"]             # cleaner ids turned off on this machine
report_only = ["process-reaper"] # cleaner ids that only plan
[cleanup.tiers]                  # see the table
[cleanup.limits]                 # every idle limit and cap, by name, overridable
[[cleanup.caches]]               # today's capped caches, plus: mode = "trim" | "age" | "clear-if-over",
                                 # age_days, and while = ["process pattern"] (skipped while it runs)
[[cleanup.keep]]                 # extra names kept inside build/ (deny-by-default strip, below)
[[cleanup.paths]]                # path, mode = "age" | "cap" | "empty" | "clear-if-over", limits, while
presets = []                     # opt-in built-in recipes, e.g. "jetbrains", "chromium-apps", "xcode-archives"
```

Owner-specific targets (an IDE's caches, a project's scratch folder, a test suite's temp leaks)
are `[[cleanup.caches]]` / `[[cleanup.paths]]` entries or opt-in **presets** (`presets = ["jetbrains",
"chromium-apps"]`): code in pooltime, off unless named.

### Log and visibility

- Every candidate, kept or removed, gets a `Decision {at, cleaner, path, bytes, action, why}`;
  removals and failures go to `<POOLTIME_HOME>/fleet/cleanup-log.json` (bounded: 1,000 entries of a cleaner or
  30 days, rewritten atomically after each pass), kept decisions only to the dry-run output.
- `pooltime agent cleanup [--dry-run] [--json] [--log]`: run now, preview, or print the log.
- `Resources` gains `cleanup: CleanupStatus {mode, tier, last_pass_at, freed_24h, freed_7d,
  recent: Vec<Cleanup>, biggest: Vec<Big>, alert: Option<DiskAlert>, errors}`. `Big` lists the
  largest remaining items (worktrees, caches, session folders, main-checkout build output) with
  why each stays (`in use`, `unpushed commits`, `under its cap`). Older servers ignore the field.
- The server keeps each machine's latest status and 30 days of per-pass totals in `fleet.db`;
  `fleet_machines` (MCP) includes tier and free space. A new `CleanupNow {dry_run}` command
  (capability `cleanup`) lets an admin view or the app run or preview a pass remotely; the answer is
  the report lines.

### Alerts

Entering Low or Critical sets `alert` (tier, free bytes, freed this hour, top 5 `Big` with reasons).
The view's Machines screen and header show it in amber (Low) or red (Critical); the app shows it on
the machine and as a banner. Entering Critical sends a push in the `System` category, at most once
per machine per 6 hours. The alert clears when the tier does.

## Cleaners and their guards

"Live" below means: a process of this user has its cwd in the path; or a listed session's cwd is in
it and the session is working, blocked or needs input; or a transcript under any served profile's
`projects/` was written in the activity window (default 180 min) with the path as its project dir
**or as a `"cwd"` field** (a session that started in the main checkout and moved into a worktree files
its transcript under the main checkout; the field match, not a text match, keeps a session that
merely discusses a path from pinning it); or a `git worktree lock` names a live pid; or a build
daemon runs with a `GRADLE_USER_HOME` named after it; or a process names the path in its argv.
Unknown is live.

### Worktrees (generic; extends today's)

Scope: linked worktrees of repos under `roots` (today only `--repo` repos), visited deepest first
(a worktree made from inside a worktree). Removal tiers, each also needing clean `git status`
(exit code checked, `--untracked-files=normal`), not live, idle past its limit, no registered
worktree inside, and a `.git` of its own (a husk without one makes `git` answer for the main repo:
judge nothing):

| Tier | Test | Idle limit (Normal) |
|------|------|---------------------|
| merged | HEAD in the default branch, or a merged PR whose `headRefOid` equals HEAD (squash merges have no ancestry; match the SHA, not the branch name, which may be reused) | 24 h; event: at once |
| upstream gone | upstream deleted, nothing unpushed (today's rule) | 24 h |
| on a remote | HEAD in some remote branch (an open PR may still be worked here) | 30 d, backup ref first |
| subagent | named `agent-<17 hex>`, never pushed; reflog idle | 2 d, backup ref first |
| local with a branch | branch ref exists, no session touched it in 31 d | 30 d, backup ref first |
| detached, no ref | never | — |

Backup refs are `refs/pooltime/kept/<branch>` (invisible to `git branch`, so `[gone]`-branch
cleaners don't drop them), written for every tier except merged and upstream gone: "on a remote"
may rest on a stale remote-tracking ref (the remote branch deleted, never pruned) that the next
`fetch --prune` drops with its commits. Failing to write one keeps the worktree. Ignored folders
are searched (symlinks not followed) for a `.git` or a machine-local file such as `.env*`, since
`git worktree remove` deletes ignored content; one found, or a folder that can't be searched,
keeps the worktree. Default branch: `gh repo view`,
then `origin/HEAD`, then `main`/`master`. A stale lock (no live pid, nothing live) is unlocked only
by a pass that then removes the worktree. A stub (unregistered, no `.git`, no regular files) is
removed; a leftover dir after `git worktree remove` is removed only if it is such a stub.
`git worktree prune` only after our own removals.

### Build output (generic; extends today's)

In worktrees that stay: wholly ignored `build/` (beside a Gradle/npm/CMake file), `target/` beside
`Cargo.toml`, `.build/` beside `Package.swift`, project `.gradle/`/`.kotlin/`. Inside `build/` the
strip is **deny by default per top-level entry**: loose files and names on the keep list (plans,
mocks, screenshots, QA evidence, scripts; extended by `[[cleanup.keep]]`) stay; a module's other dirs
go; a root `build/`'s unknown dirs go only above 50 MB; a `build/` with no Gradle file beside it
loses only known compiler output; nothing under `node_modules/`. A `build/` that is ignored but also
holds tracked files is cleaned through `git clean -ndX` (git names the ignored paths; the agent
deletes them). A **parked** session (listed, quiet past the activity window, whose only live
processes are its own CLI, MCP servers and an idle shell) loses known compiler output only.

Main checkouts (Low tier and up, or idle ≥ 24 h at Normal): the same dirs when no process, argv or
transcript names the repo (outside its own worktrees) and nothing in the candidate dirs was written
in the window; a full open-files probe right before deleting. Stale strip in a busy main checkout
(Low+): a build dir unwritten for 7 days, only when no build tool names the repo. Rust sweep (Low+):
in an in-use `target/`, `deps/` hash groups beyond each crate's newest 6 and idle 24 h, plus their
`.fingerprint/` and `incremental/` dirs, skipped while cargo/rustc/rust-analyzer names the tree.

### Tool caches and leaks

Each runs only when its folder exists, skips while its tool runs (process pattern), and re-checks
before each entry. (G = generic built-in, M = macOS only, L = Low tier and up.)

- Gradle: `build-cache-1` age 7 d + cap 20 GB; version caches `caches/<x.y>` idle 7 d unless a
  `gradle-<x.y>` process runs; transforms cap; `.tmp` 3 d; daemon logs of dead pids (a live
  daemon's log is never truncated: it is not opened append-only); per-worktree Gradle homes under a
  configured `gradle_homes` folder whose worktree is gone and no daemon names them; their
  transforms idle 3 d when daemon-less. G
- Xcode DerivedData per project: at once when `info.plist`'s `WorkspacePath` is absolute and gone and
  nothing has the dir open, else idle 14 d; cap stays. Archives older than 30 d: preset only
  (may be the only copy of a signed build). Simulators: delete unavailable, superseded runtimes per
  major (L), erase shut-down devices idle 60 d over 200 MB (L). Doc cache 30 d. M
- Kotlin/Native toolchains in `~/.konan` not pinned by any `libs.versions.toml` under `roots`,
  older than 7 d. cargo registry cache cap (today). npm `cache verify`, `uv cache prune`, pip,
  CocoaPods, `gh`, Yarn cap, Playwright/Puppeteer superseded builds idle 60 d (newest kept),
  Gradle-managed Node versions not executed in 60 d (with their `.hash`). G
- Homebrew: `brew cleanup` (Normal), `-s --prune=all` (L); service logs idle 30 d deleted unless
  open, a live one over 500 MB truncated in place to its last 20 MB. G
- Android: emulator `default_boot` snapshots idle 14 d and `~/.android/cache` while no emulator
  runs; system images no AVD (hand-made or Gradle-managed) uses, last used 180 d ago. G
- Temp: JVM heap dumps `java_pid<N>.hprof` whose pid is gone, not open, idle 60 min, in `/tmp`,
  the user temp dir, repo roots and worktrees, and daemon dirs (`~` itself at depth 1 only). An
  **allowlisted** temp-leak reaper (`[cleanup.temp_leaks]` name globs, empty by default) removes
  entries whose whole tree (mtime and ctime) is idle 6 h, not open, not named in any argv or
  environment, not a mount point. G
- macOS user dirs: `DARWIN_USER_CACHE_DIR` loose files idle 1 d and per-app dirs idle 90 d (never
  `com.apple.*`, dotless system names, or configured skips such as device-management agents);
  code-sign clones not within 10 min of a live instance's start; `~/Library/Logs` 30 d; updater
  staging (`*.ShipIt`, `*-updater`, Sparkle, a stalled Docker Desktop download) idle 7 d while
  the app is not running; Claude desktop VM image over 4 GB when not open. M
- Claude Code: `jobs/<id>/` of every served profile whose id no profile lists (`claude agents`
  fails → keep all), done and idle 14 d, else idle 30 d. `git gc --auto` with
  `gc.worktreePruneExpire=never` in main checkouts without an `index.lock`. G

### Session lifecycle and no-project folders

**Event-driven worktree removal.** The agent already tracks each session's PRs (`PrInfo.state`) and
state. A pass for one worktree is queued when (a) a PR of the session whose cwd is in it becomes
`merged`, (b) the session is stopped or removed (`Ctrl+X`, `fleet_stop`, `fleet_remove`, app), or
(c) a Completed session with a merged PR has been quiet for `merged_settle_minutes` (30). The pass
uses the merged tier with no idle wait but every liveness rule, except that the owning session counts
as live only while working, blocked or needing input, or while its own transcript is in the window.
A pinned session keeps its worktree until unpinned. The session row then says
`worktree removed (PR #N merged)`.

**No-project folders.** `Dispatch` gains `folder: Option<FolderSpec>` (capability `home_folder`);
`repo` is ignored when it is set. The agent creates `<sessions_root>/<yyyy-mm-dd>-<slug>-<id8>`
(default `sessions_root = "~/pooltime-sessions"`), 0700, with a `.pooltime-session.json` marker
(session id, profile, created), trusts it in Claude Code (as clones are), and starts the session
there. Never shared between sessions. `SessionInfo` gains `folder_bytes` (sized with worktrees);
the view's row and details and the app's session details show it.

The folder cleaner touches only direct children of `sessions_root` that carry a marker it can parse,
never through a symlink. A folder goes when its session is removed, or when the session has been
finished (Completed or idle) for 7 days (Low: 2 d, Critical: 12 h), unless pinned or live. It is
first moved to `<sessions_root>/.trash/` and deleted after 2 days (Critical: at once). A folder that
became a git repo with commits no remote holds is kept and listed in `biggest` with that reason.
A folder whose session vanished without a removal (another machine moved it, a crash) waits the
finished limit from the marker's last activity.

**Dispatch.** In the view and app prompt, `@home` (alias `@~`) starts in a new folder on the chosen
machine (or the one placement picks; no repo filter applies). A repo or machine literally named
`home` wins over the word, as `remote`/`local` work today. When a prompt names a machine and no repo
and the view's folder is not on that machine, the view no longer refuses with `add @repo: …`: the
hint line says `mini → new folder (@home)` and `Enter` starts it there; with no machine named and
several repos, the refusal stays but offers `@home`. `fleet_start` takes `folder: true`. An older
agent lacks `home_folder`: the hint line names it and `Enter` keeps the prompt.

## Process reaping

A process table abstraction (`pid, ppid, start, cputime, rss, argv, cwd`, open files on demand)
with a persisted quiet-streak store (`fleet/reap-state.json`: per pid, first-quiet time, tree shape,
cputime, start time; a changed start time or falling cputime restarts the clock). Every kill: never
the agent's own ancestry, re-read argv and start time just before, `SIGTERM` to the whole tree
deepest first, stragglers logged, never escalated. Defaults are `report` until migration parity.

- **Idle Gradle daemons:** no established TCP connection (`lsof -a`, without which lsof ORs its
  selectors), no `GradleWorkerMain` child, cputime within 60 s across a 90-minute streak. Log
  mtime is not a signal (Gradle writes it every second). G
- **Orphaned Kotlin daemons:** reparented to init, no connection, same streak, cputime frozen. G
- **GC-thrashing JVMs:** `jstat` beside the JVM's own `java` under an 8 s timeout; old gen ≥ 98%,
  full GC ≥ 50% of wall time in two consecutive 10 s windows, lifetime full GC ≥ 600 s. `TERM` the
  JVM alone (its Kotlin daemon child is shared), `KILL` after 30 s. A failed sample skips. G
- **Orphaned Claude session hosts** (`bg-pty-host` reparented to init) that no served profile lists,
  older than 2 h, exactly one fd on their pty socket (two means a restarted daemon re-adopted it),
  and a fingerprint (descendant count, newest descendant start, tree cputime ±120 s) quiet for
  180 min, seeded on first sight from the newest evidence (socket mtime, newest child). G
- **Orphaned MCP servers** by package pattern (`[cleanup.reap] mcp_patterns`), older than 10 min. G
- **Agent orphans:** reparented to init, anchored to a served profile's `jobs/`,
  `shell-snapshots/` or Claude temp dir in argv, or cwd in a worktree; excluding build daemons,
  Claude's own processes and machine-wide singletons (adb server, emulators); reaped when burning
  ≥ 50% of a core over ≥ 2 h, or older than 24 h. G
- **Filters blocked on harness stdin:** `rg`/`grep`/`cat`/`jq`/… under a Claude Bash wrapper whose
  fd 0 is the wrapper's own socket (not a pipeline pipe), older than 30 min, cputime frozen. G

## Platform differences

| | macOS | Linux |
|-|-------|-------|
| cwd / open files | `lsof -w -a -u <uid> -d cwd -Fn`, full `lsof -Fn` on demand; probe on own pid first | `/proc/<pid>/cwd`, `/proc/<pid>/fd`; no lsof needed |
| process table | `ps -axww -o pid,ppid,lstart,time,rss,command` (C locale), env via `ps -E` | `/proc/<pid>/stat`, `cmdline`, `environ` (own uid only) |
| "orphaned" | ppid 1 | ppid 1 **or** the parent is the user's `systemd --user` (orphans go to the nearest subreaper) |
| temp dirs | `confstr(_CS_DARWIN_USER_TEMP_DIR/_CACHE_DIR)`, `/private/tmp`; match resolved paths | `$TMPDIR`, `/tmp`, `$XDG_CACHE_HOME` |
| free disk | `statfs` (64-bit counts; APFS container free) | `statvfs` |
| tool sets | Xcode, simulators, code-sign clones, Library caches, Homebrew `/opt/homebrew` | Linuxbrew prefix if present, XDG caches |
| low priority | `taskpolicy -c utility` | `nice -n 10`, `ionice -c3` |

Paths are compared after resolving (`/var` vs `/private/var`, `/System/Volumes/Data`).

## Migration from the laptop scripts

1. **Report mode on the laptop.** Ship each phase with `mode = "report"` there and `on` on the minis
   (which have no scripts). Both scripts keep running.
2. **Parity check, two weeks per phase.** `pooltime agent cleanup --dry-run --json` produces
   candidate sets; a private helper diffs them against the scripts' own dry-run logs
   (`WT_DRYRUN=1`, `PROC_DRYRUN=1`). Every item only the script would delete is either ported, made
   config, or written down as residual; every item only pooltime would delete is reviewed.
3. **Switch over per section.** Set the agent's cleaner `on`, turn the matching script section off
   with its existing switches (`WORKTREES=0`, `MAIN_BUILD=0`, `MAIN_STALE=0`, `REAP_GRADLE=0`,
   `REAP_KOTLIN=0`, `REAP_CLAUDE=0`, `REAP_MCP=0`, `REAP_AGENT=0`, `REAP_STDIN=0`,
   `REAP_GC_THRASH=0`), watch a week of the cleanup log and free-space trend.
4. **Retire.** Replace both scripts with a residual one (owner-specific targets, APFS dedupe) on a
   daily launchd job; delete the old state dirs once their contents are no longer read.

Running both at once is safe by construction (each re-checks liveness and git state before deleting;
each sees the other's `git` processes as activity and backs off), but they are staggered by
schedule to keep logs readable. Profiles the agent does not serve, and repos outside `roots`,
stay with the residual script.

## Rollout order

1. Part 1: cleaner registry and log (no behaviour change), liveness v2, merge detection v2 with
   removal tiers, event-driven worktree removal, no-project folders and `@home`.
2. Tiers, alerts, server visibility, `CleanupNow`.
3. Build output v2 and main checkouts, then tool caches and leaks.
4. Process reaping (report, then on).
5. Spotlight markers (macOS, opt-in: `.metadata_never_index` in worktree parents, `sessions_root`
   and caches the agent manages, excluded locally via `.git/info/exclude` at a repo root), parity
   tooling, retirement.

## Tasks

Tests: `cargo test`, no network; temp dirs for home, repos and remotes (`file://` bare remotes);
`gh`, the session list, the process table and the clock are traits with fakes; no test touches the
real `$HOME`, `~/.claude*` or a real process other than its own children.

1. **Registry.** `Cleaner`, `Pass`, `Candidate`, modes; port worktrees/build/caches as-is. Tests:
   existing suite unchanged; a cleaner in `report` mode deletes nothing; an `off` id is skipped.
2. **Log and status.** Bounded atomic log, `CleanupStatus` in `Resources`, `--json`/`--log`.
   Tests: rotation by count and age; round-trip; an old report without the field decodes.
3. **Liveness v2.** Transcript dir mtime and `"cwd"` field scan (cached 2 min), lock pids, Gradle
   homes, argv mention, parked discount, probe self-check. Tests: each signal alone keeps a tree;
   an lsof fake returning nothing keeps everything; a transcript quoting a path in text does not.
4. **Merge detection and removal tiers.** `PrLookup` (`gh pr list --head B --state merged --json
   headRefOid,mergedAt`), default branch, tiers, backup refs, nested order, stubs, no-`.git` husks,
   `git status` failure = dirty. Tests: squash-merged branch with matching/unmatched SHA; reused
   branch name; backup-ref failure keeps; nested worktree pins its parent; husk with files kept.
5. **Event-driven removal.** Queue from PR state, stop/remove, settle; fold into running pass.
   Tests: fake session transitions; pinned keeps; a session going back to working cancels.
6. **No-project folders.** `FolderSpec`, capability, folder creation with marker and trust,
   `folder_bytes`, folder cleaner with trash; view `@home`/`@~` parsing, hint and `pick_repo`;
   `fleet_start folder`; app picker entry. Tests: marker-less dir never touched; symlink root
   refused; pinned/live kept; trash purge timing per tier; git-with-unpushed kept; view parser.
7. **Tiers and schedule.** Thresholds, hysteresis, limit scaling with floors. Tests: tier
   transitions on a fake disk; floors hold at Critical.
8. **Alerts.** `DiskAlert`, `biggest`, push on Critical with rate limit, view/app display,
   `CleanupNow`. Tests: server stores and rate-limits; view renders amber/red rows.
9. **Build output v2.** Deny-by-default strip, keep list, Gradle modes, `clean -ndX`, parked strip.
10. **Main checkouts and Rust sweep.** Tests: nested clone skipped; tracked `build/` untouched;
    crate grouping (`lib` prefix, `-`/`_` normalisation) keeps newest 6.
11. **Tool caches** (Gradle, Xcode, simulators behind a `Simctl` trait, konan, package managers,
    Homebrew, Android). Tests per cleaner with fixture trees; tool-running skip.
12. **Temp and leaks** (heap dumps, allowlisted leaks, macOS user dirs, code-sign clones, Claude
    jobs, `git gc --auto`). Tests: live pid keeps a dump; ctime-recent tree kept; listed job kept.
13. **Process table and reapers** (macOS and Linux backends, streak store). Tests on fake tables:
    own ancestry never chosen; pid reuse detected; re-adopted pty host kept; streak resets.
14. **Spotlight markers and parity JSON.**

## Risks

- **A new liveness gap.** Mitigation: report mode first on the laptop, parity diffs, every
  deletion logged with its reasons, guards tier-invariant, one shared `Live`.
- **Event removal under an open session.** A Completed session whose worktree went fails if the
  user replies later. Mitigation: settle time, pin to keep, the row says what happened; see open
  questions.
- **Wider scope (`roots`) reaches repos the owner did not hand to pooltime.** Default stays the
  agent's own repos; widening is per machine.
- **`gh` rate limits or sign-out.** Merge via `gh` is only ever an extra "merged" signal; failure
  falls back to git ancestry (keeps more).
- **Cost of scans** on large homes: cached transcript scans, low-priority threads, sizes reused.
- **Killing a process that holds unrecoverable output** (session hosts): strictest guards, report
  mode first, listed sessions never candidates.

## Decisions (owner, 2026-12-19)

1. **Token for a no-project session:** `@home`, alias `@~`; a repo or machine named `home` wins.
   It replaces the view's `add @repo: …` refusal when a named machine gets a prompt with no repo;
   `fleet_start` takes `folder: true`; the app's new-session picker gets a "No project" entry.
2. **Where folders live:** `~/pooltime-sessions/<yyyy-mm-dd>-<slug>-<id8>` (the id suffix keeps two
   sessions started the same day with the same name apart), visible to a person at the machine,
   not in `~/.pooltime`.
3. **A Completed (not removed) session whose PR merged loses its worktree** after 30 min quiet,
   unless pinned. The session stays listed (never an automatic `claude rm`). Automated sessions are the exception:
   see `2026-12-21-automated-sessions-design.md`.
4. **Folder limits:** deleted 7 days after the session finishes (shorter by tier later), then 2 days
   in `<sessions_root>/.trash/` before the final delete.
5. **Unmerged removal tiers:** yes. Pushed branch (on a remote) 30 d, local-only branch 30 d,
   subagent worktrees 2 d; a backup ref `refs/pooltime/kept/*` is ALWAYS written first, and failing
   to write it keeps the worktree.
6. **Process reaping:** on straight away (not report-only), but every pass reports what it reaped
   and what it spared and why, so over- and under-killing show (Part 4). Part 1 fixes the log
   format it writes into (see "Log format" below).
7. **Critical push notifications:** as recommended (on, at most every 6 h per machine; Low only in
   view/app). Part 2.
8. **`roots` default:** as recommended (the agent's repos and repo roots). Later part.

## Log format (fixed in Part 1, used by every later part)

`<POOLTIME_HOME>/fleet/cleanup-log.json`, rewritten atomically after each pass, bounded to 1,000
decisions of each cleaner and 30 days (oldest dropped first):

```json
{
  "version": 1,
  "decisions": [
    {"at": 1796073776760, "cleaner": "worktrees", "target": "/path/wt", "bytes": 1048576,
     "action": "removed", "why": ["merged (PR #12)", "clean", "idle 31m"]}
  ],
  "passes": [
    {"at": 1796073776760, "tier": "normal", "dry_run": false, "event": "pr-merged",
     "cleaners": {"worktrees": {"removed": 1, "kept": 4, "failed": 0, "skipped": 0,
                                "bytes": 1048576, "kept_why": {"in use": 3, "unpushed commits": 1}}}}
  ]
}
```

`action` is one of `removed`, `trashed`, `backed-up`, `unlocked`, `failed`, and for the process
reaper `reaped` and `spared`; `target` is a path, or `pid <n> <argv0>` for a process. Kept items are
counted per reason in the pass summary (`kept_why`, which the reaper fills with its spared reasons),
not listed one by one, so over- and under-killing show without filling the log.

## Status

Part 1 is built: the cleaner modes (`[cleanup] mode`, `off`, `report_only`) and the `Cleaner`
trait with plan/apply (`src/fleet/agent/cleanup/registry.rs`; the no-project folder cleaner uses
it, while the worktree, build-output and cache code keeps its own loop in `run_pass` and honours the
same modes, to be moved onto the trait with Part 3); the shared fail-closed liveness check
(`cleanup/live.rs`: process cwds with the agent's own cwd as the probe's self-check, argv mentions,
listed sessions with the owner discounted on events, transcripts by project folder or `"cwd"` field,
stale worktree locks by pid); merge detection through `gh pr list` `headRefOid` (`cleanup/prs.rs`);
the removal tiers with backup refs, nested worktrees deepest first, no-`.git` husks kept
(`worktrees.rs`); event-driven removal on PR merge (after `merged_settle_minutes`), stop and
removal (`cleanup/events.rs`, `run_event_pass`); no-project folders with marker, trash and grace
(`cleanup/folders.rs`) and `@home` / `@~` in the view, `pooltime view start @home`, the server
(`folder`, capability `home_folder`), `fleet_start` (`folder: true`) and the app ("No project");
the cleanup log in the format above (`cleanup/log.rs`, `pooltime agent cleanup --log`/`--json`);
folder sizes and cleanup notes on session rows (`SessionInfo::folder_bytes`, `cleaned`).

Not yet: `roots` and repo-root worktrees, stubs, `gh repo view` for the default branch, Gradle-home
liveness, the parked discount, `CleanupStatus` in `Resources` (Part 2), tiers, alerts, build output
v2, caches, process reaping (Parts 2 to 5). Trust entries the agent added for a deleted folder stay
in the profile's `.claude.json`.
