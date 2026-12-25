# Safe upgrades, part 1: Homebrew and restart — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A Homebrew upgrade that fails, hangs or is killed leaves a working `pooltime` command, and restarting an agent can't leave it refused by launchd.

**Architecture:** A new module `src/brew.rs` runs brew with a time limit, ends its whole process tree, and links the newest working keg back. The agent's updater and `pooltime update` use it. `fleet::service::restart` boots the service out and in again, and `pooltime agent restart` runs it from a helper outside the service.

**Tech Stack:** Rust, tokio, libc; launchd, systemd; a Homebrew bottle built in the release workflow.

**Spec:** `docs/superpowers/specs/2026-12-25-safe-upgrades-design.md` (parts "Homebrew" and "Restarting an agent by hand").

## Global Constraints

- `brew upgrade` is limited to 5 minutes; at the limit the whole process tree is ended: `TERM`, then `KILL`.
- `brew fetch` runs before `brew upgrade`; the upgrade runs with `HOMEBREW_NO_INSTALL_CLEANUP=1`.
- Links are written directly, never through `brew`.
- Tests: no network, temporary folders, made-up kegs; never the real Homebrew or a live service.
- No `sudo` is run by a restart; a headless daemon gets the commands printed.

## Review Focus

- A `brew` the user runs at the same time: its unlink is not "repaired" under it.
- The newest keg is there but doesn't run: the one before is linked.
- `bin/pooltime` is a file of the user's own, not a link into the Cellar: it is left alone.
- The restart is asked over `pooltime ssh`, whose connection the restart ends: it still finishes.
- The upgrade's child ignores `TERM` and has its own process group: it is ended.

---

### Task 1: `src/brew.rs`

**Produces:**
- `async fn run(brew: &Path, args: &[&str], envs: &[(&str, &str)], limit: Duration) -> anyhow::Result<()>`
- `fn prefix_of(bin: &Path) -> Option<PathBuf>` (`<prefix>/bin/pooltime` to `<prefix>`)
- `fn relink(prefix: &Path, probe: release::Probe, busy: &dyn Fn() -> bool) -> anyhow::Result<Option<Version>>`: `None` when nothing was wrong or a brew is running
- `fn prune(prefix: &Path, keep_from: &Version)`: removes older kegs
- `fn stuck(ps: &str, over: Duration) -> Vec<u32>`: pooltime's `build.rb` processes older than `over`, from `ps -axo pid=,etime=,command=`

- [x] Tests: `a_stuck_child_in_its_own_group_is_ended`, `a_missing_command_is_linked_to_the_newest_keg_that_runs`, `a_file_of_the_users_own_is_left_alone`, `nothing_is_linked_while_a_brew_runs`, `kegs_older_than_the_running_one_go`
- [x] Implement; run `cargo test --lib brew::`; commit

### Task 2: the updaters use it

**Files:** `src/fleet/agent/update.rs`, `src/cli/update.rs`

**Produces:** `UpdateSys::brew_fetch(&self, brew)`, `UpdateSys::relink(&self, bin) -> Option<Version>`

- [x] Tests: `homebrew_fetches_before_it_upgrades`, `a_failed_upgrade_links_the_old_version_back` (the reported detail ends with `; pooltime 1.19.0 was linked back`)
- [x] A check that finds the command missing links it first (an agent that was killed mid-upgrade)
- [x] Implement; run `cargo test --lib update::`; commit

### Task 3: restart

**Files:** `src/fleet/service.rs`, `src/cli/agent.rs`

**Produces:** `service::restart` (same signature), `pooltime agent restart [--name NAME]`, `service::refused(print: &str) -> bool`, field `refused: bool` on `Status::Installed`

- [x] Tests: the launchctl steps against a fake runner (still loaded for a while, bootstrap refused at first, never comes back), `refused` on real `launchctl print` text
- [x] The command starts itself again in a new session (`setsid`) with its output in a file and waits for it
- [x] Implement; try it on a made-up launchd job; commit

### Task 4: doctor

**Files:** `src/fleet/agent/doctor.rs`

- [x] Tests: the refused, stopped, command-missing and stuck-upgrade lines each name their fix
- [x] Implement; commit

### Task 5: the bottle

**Files:** `packaging/homebrew/make-bottle.sh` (new), `packaging/homebrew/update-formula.sh`, `packaging/homebrew/pooltime.rb`, `.github/workflows/release.yml`, `scripts/tests/homebrew-formula-test.sh` (new, run by CI)

Asset: `pooltime-<version>.arm64_sonoma.bottle.tar.gz` (macOS only); listed in the signed `SHA256SUMS`.

- [x] Test: the script fills a formula with and without a bottle block, and fails on a missing sum
- [x] Pour the made-up bottle in the separate Homebrew
- [x] Commit

### Task 6: docs, gates, review

- [ ] `docs/fleet.md`, `AGENTS.md` (Releasing); all gates; push; draft PR; fresh reviewer; ask the owner before merging
