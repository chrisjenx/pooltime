# Claude profiles in the fleet — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** One fleet agent serves several Claude Code profiles (settings dirs), every session carries its profile, commands route to the session's own profile, and `pooltime view` and the phone app filter and start sessions by profile — with nothing bleeding between profiles.

**Architecture:** A new per-agent `ProfileSet` owns one `ClaudeCli` per profile (each with an explicit `CLAUDE_CONFIG_DIR`) and a session-id → profile route table filled from listings. The runner resolves every session command through it (fail closed). The wire gains additive per-session fields (`profile`, `profile_label`, `attach_cmd`), `MachineReport.profiles`, `Dispatch.profile` and a `profiles` capability; views filter on them.

**Tech Stack:** Rust (tokio, serde, ratatui) for agent/server/view; Kotlin Multiplatform + Compose for the app.

**Spec:** `docs/superpowers/specs/2026-12-14-fleet-profiles-design.md` (read it first; its Isolation section is a hard requirement).

## Global Constraints

- Profile id = settings dir basename without leading dots; `default` for `~/.claude` (reuse `claude_code::profile::Profile::from_dir`).
- Label: `default` → "Default"; else strip a leading `claude-` and capitalise the first letter ("Personal", "Work"); `[profile_labels]` overrides.
- Every `claude` child process gets `CLAUDE_CONFIG_DIR` set explicitly to its profile dir; never inherited.
- Session commands fail closed: unknown → one re-list → still unknown = error `unknown session <id>`; a session id listed by two profiles = error, logged, refused.
- Writes (share loop, `missing_plugins`, join's `setup_claude_env`) only touch the default profile (first in `claude_profiles`).
- Protocol changes are additive; old agents/servers/views/apps keep working (spec's Compatibility table).
- Tests never read or write a real profile; fake profiles live in temp dirs with fake `claude` binaries. No network in tests.
- Gates before every commit: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`; app: `./gradlew :core:testAndroidHostTest :ui:testAndroidHostTest` (from `apps/mobile`).
- Public repo: no personal paths, hostnames, account names or tokens in code, tests, docs or commits.
- Commit trailer: `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. A session started via Dispatch and commanded before the next listing → the dispatch result records its route, so the command succeeds in the right profile (test in Task 5).
2. Two profiles with the same repo and cwd → transcript/file lookups for a session never read the other profile's `projects/` dir (test in Task 6).
3. A configured profile dir deleted or missing at runtime → reported `missing`, its sessions vanish, other profiles keep working, no panic (test in Task 4).
4. `CLAUDE_CONFIG_DIR` given as `~/.claude-x/`, a relative path or a symlink → the view resolves the same profile id as the agent (test in Task 10).
5. Sessions from an old agent (no `profile`) → shown under every filter, never break counts or the switcher (tests in Tasks 10 and 11).

---

### Task 1: Protocol fields

**Files:**
- Modify: `src/fleet/proto.rs` (`SessionInfo` ~251, `MachineReport` ~334, `Command::Dispatch` ~393, `capability` consts, `required_capability`)
- Test: `src/fleet/proto.rs` tests module

**Interfaces:**
- Produces:
  - `SessionInfo { profile: Option<String>, profile_label: Option<String>, attach_cmd: Option<String>, .. }` (all `#[serde(default, skip_serializing_if = "Option::is_none")]`)
  - `pub struct ProfileInfo { pub id: String, pub label: String, pub default: bool, pub pooled: bool, pub missing: bool, pub claude_version: Option<String>, pub commands: Vec<SlashCommand> }` (use the existing type behind `MachineReport.commands`)
  - `MachineReport.profiles: Vec<ProfileInfo>` (`#[serde(default, skip_serializing_if = "Vec::is_empty")]`)
  - `Command::Dispatch { profile: Option<String>, .. }`
  - `capability::PROFILES = "profiles"`; `Dispatch { profile: Some(_) }` requires it.

- [ ] **Step 1: Write failing tests**: `session_profile_fields_round_trip_and_are_omitted_when_none`; `old_dispatch_json_without_profile_parses_as_none`; `dispatch_with_profile_requires_profiles_capability`; `machine_report_without_profiles_parses`.
- [ ] **Step 2: Run** `cargo test -q fleet::proto` → FAIL (fields missing).
- [ ] **Step 3: Add the fields/consts above.** Fix every struct literal the compiler flags (use `..Default::default()` where the type has it).
- [ ] **Step 4: Run** `cargo test -q fleet::proto` → PASS; then full gates.
- [ ] **Step 5: Commit** `feat(fleet): profile fields on sessions, reports and dispatch`.

### Task 2: Agent config for profiles

**Files:**
- Modify: `src/fleet/agent/config.rs`
- Test: same file's tests

**Interfaces:**
- Produces on `AgentConfig`: `claude_profiles: Vec<String>` (`#[serde(default)]`, `~` allowed), `profile_labels: BTreeMap<String,String>`, `gateway_url: Option<String>`; `pub fn profile_dirs(&self, env_dir: Option<PathBuf>) -> Vec<PathBuf>` = expanded `claude_profiles` if non-empty, else `[claude_config_dir.or(env_dir).unwrap_or(~/.claude)]`; first is the default.

- [ ] **Step 1: Failing tests**: `profile_dirs_falls_back_to_the_single_config_dir`; `profile_dirs_expands_tilde_and_keeps_order`; `old_agent_toml_without_profiles_loads`.
- [ ] **Step 2: Run** `cargo test -q fleet::agent::config` → FAIL.
- [ ] **Step 3: Implement** fields + `profile_dirs` (reuse `expand_home`).
- [ ] **Step 4: Run** → PASS; gates.
- [ ] **Step 5: Commit** `feat(agent): claude_profiles config`.

### Task 3: `ProfileSet` — per-profile Claude CLIs

**Files:**
- Create: `src/fleet/agent/profiles.rs` (register in `src/fleet/agent/mod.rs`)
- Test: `src/fleet/agent/profiles.rs` tests; fake `claude` script helper in the test module that appends `$CLAUDE_CONFIG_DIR` to a log file and prints canned `agents --json` per dir.

**Interfaces:**
- Consumes: `AgentConfig::profile_dirs`, `ClaudeCli` (`src/fleet/claude/mod.rs:39`), `Profile::from_dir`.
- Produces:
  ```rust
  pub struct ProfileCli { pub id: String, pub label: String, pub dir: PathBuf, pub default: bool, pub cli: ClaudeCli }
  pub struct ProfileSet { /* profiles: Vec<ProfileCli>, routes: Mutex<HashMap<String /*sid*/, String /*id*/>> */ }
  impl ProfileSet {
      pub fn new(cfg: &AgentConfig, base: &ClaudeCli, home: &Path) -> anyhow::Result<ProfileSet>;
      pub fn default(&self) -> &ProfileCli;
      pub fn get(&self, id: &str) -> Option<&ProfileCli>;
      pub fn all(&self) -> &[ProfileCli];
      pub fn label_for(id: &str, overrides: &BTreeMap<String,String>) -> String;
  }
  ```
- Rules: each `ProfileCli.cli` is `base` cloned with `config_dir = Some(dir)`, `env["CLAUDE_CONFIG_DIR"] = dir`, its own `prs: Arc::default()`. An argv starting `env` with `CLAUDE_CONFIG_DIR=…` among its assignments has that assignment removed (the explicit one wins). An argv whose program basename isn't `claude` (after any `env K=V` prefix) is a wrapper: allowed only when there is one profile, else `new` errors `a wrapper claude command can serve one profile; list the claude binary itself to serve several`. Duplicate ids (two dirs, same basename) → error.

- [ ] **Step 1: Failing tests**: `each_profile_cli_sets_its_own_config_dir` (run `claude --version` through each, log shows each dir once); `env_prefix_config_dir_is_replaced`; `wrapper_with_two_profiles_is_refused`; `wrapper_with_one_profile_is_allowed`; `duplicate_profile_ids_are_refused`; `labels_derive_and_override` (`claude-work`→"Work", `default`→"Default", override wins).
- [ ] **Step 2: Run** `cargo test -q fleet::agent::profiles` → FAIL.
- [ ] **Step 3: Implement** per the rules.
- [ ] **Step 4: Run** → PASS; gates.
- [ ] **Step 5: Commit** `feat(agent): ProfileSet with one isolated ClaudeCli per profile`.

### Task 4: Listing every profile and the route table

**Files:**
- Modify: `src/fleet/agent/profiles.rs`, `src/fleet/agent/runner.rs` (`report_loop` ~165 uses it), `src/fleet/agent/report.rs`
- Test: `profiles.rs` tests

**Interfaces:**
- Produces:
  ```rust
  impl ProfileSet {
      pub async fn list(&self) -> Listing; // Listing { sessions: Vec<SessionInfo>, missing: Vec<String> }
      pub async fn route(&self, session_id: &str) -> anyhow::Result<&ProfileCli>;
      pub fn record(&self, session_id: &str, profile_id: &str);
  }
  ```
- `list` runs each profile's existing listing (`ClaudeCli` list path in `src/fleet/claude/list.rs`), sets `profile`, `profile_label`, `attach_cmd` (built like `AgentConfig::attach_cmd_in` but with that profile's dir) on each row, replaces the route table, and refuses (drops + `tracing::error!`) a session id seen in two profiles. A profile whose dir doesn't exist goes in `missing` and is skipped. `route` = table hit, else one `list()`, else `Err(anyhow!("unknown session {id}"))`.

- [ ] **Step 1: Failing tests**: `list_tags_each_session_with_its_profile`; `route_relists_once_then_fails_closed`; `duplicate_session_id_across_profiles_is_dropped_and_unroutable`; `missing_profile_dir_is_reported_and_others_still_list` (Review Focus 3).
- [ ] **Step 2: Run** → FAIL.
- [ ] **Step 3: Implement**; switch `report_loop` to `ProfileSet::list`.
- [ ] **Step 4: Run** → PASS; gates.
- [ ] **Step 5: Commit** `feat(agent): list every profile and route sessions by profile`.

### Task 5: Route every session command; dispatch by profile

**Files:**
- Modify: `src/fleet/agent/runner.rs` (`command_loop` ~435, `execute` ~558, `run_command` ~621, `handle` ~729), `src/fleet/agent/mod.rs` (construct `ProfileSet` where `ClaudeCli` is built today)
- Test: `src/fleet/agent/runner.rs` tests (or `tests/it/` if the fake-daemon helpers live there — follow existing reply/stop tests)

**Interfaces:**
- Consumes: `ProfileSet::{route, record, get, default}`.
- `handle` takes `&ProfileSet` instead of `&ClaudeCli`; for every command with a `session_id` (Stop, Remove, Pin, MovePin, Rename, SetOrder, Reply, Rewind, RewindPoints, Peek, Transcript, TranscriptWatch, ReadFile) it does `let p = profiles.route(sid).await?;` and uses `p.cli`. Dispatch uses `profile.as_deref().map(get).unwrap_or(default)` (unknown id → error `profile <id> isn't served on <machine>`) and calls `record(new_sid, p.id)` on success.

- [ ] **Step 1: Failing tests** (two fake profiles A/B with fake daemon sockets via `control_socket`): `reply_reaches_only_the_sessions_profile_daemon`; `stop_pin_rename_order_route_by_profile`; `unknown_session_command_fails_and_touches_no_daemon`; `dispatch_with_profile_starts_in_that_profile`; `dispatch_unknown_profile_errors`; `command_right_after_dispatch_routes_without_relisting` (Review Focus 1).
- [ ] **Step 2: Run** → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** → PASS; gates.
- [ ] **Step 5: Commit** `feat(agent): every session command acts in the session's profile`.

### Task 6: Per-profile files, transcripts, watchers and caches

**Files:**
- Modify: `src/fleet/agent/runner.rs` (`sessions_for_files` ~513, `transcript_for_files` ~535, `watch_transcript` ~680, ListFiles branch, jobs watcher, transcript/session caches), `src/fleet/agent/files.rs` if roots are computed there
- Test: runner/files tests

**Interfaces:**
- `sessions_for_files` / `transcript_for_files` / `watch_transcript` take the routed `&ProfileCli` (not a machine-wide cli). Caches keyed by `(profile_id, session_id)` or held inside `ProfileCli`. One jobs watcher per profile dir.

- [ ] **Step 1: Failing tests**: `same_cwd_in_two_profiles_reads_only_own_transcript` (Review Focus 2); `read_file_for_a_session_uses_only_its_profiles_folders`; `jobs_change_in_profile_b_triggers_a_report`.
- [ ] **Step 2: Run** → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** → PASS; gates.
- [ ] **Step 5: Commit** `feat(agent): files, transcripts and watchers per profile`.

### Task 7: Machine report profiles, pooled check, writers stay on the default

**Files:**
- Modify: `src/fleet/agent/report.rs` (~45-70), `src/fleet/agent/runner.rs` (`share_loop` ~251, `install_missing_plugins` ~325, `resource_loop` ~354, `claude_version` ~1050), `src/fleet/claude/commands.rs` scan call site
- Test: report/runner tests

**Interfaces:**
- `MachineReport.profiles` filled per profile: `pooled = settings.json env.ANTHROPIC_BASE_URL` equals the local pool URL or `cfg.gateway_url` (read only that key; never log the file); `commands` and `claude_version` per profile; machine-level `commands`/`claude_cmd`/`attach_cmd` from the default profile. `share_loop` and `install_missing_plugins` receive `profiles.default().cli` only. `resource_loop`/cleanup iterate all profiles.

- [ ] **Step 1: Failing tests**: `pooled_true_for_local_pool_or_gateway_url_only`; `pooled_check_ignores_other_settings_keys`; `share_and_plugin_installs_never_touch_a_non_default_profile` (fake share dir; assert profile B dir unchanged byte-for-byte); `report_lists_every_profile_with_default_first`.
- [ ] **Step 2: Run** → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** → PASS; gates.
- [ ] **Step 5: Commit** `feat(agent): report profiles; writes stay on the default profile`.

### Task 8: Setup, join and docs

**Files:**
- Modify: `src/cli/agent.rs` (setup args ~56; add `--profile DIR` repeatable), setup flow (discover with `claude_code::profile::discover`, prompt to pick when interactive), join (`src/fleet/agent/mod.rs` `setup_claude_env` caller: record `gateway_url`), `CLAUDE.md`, `docs/fleet.md`, `CHANGELOG.md`
- Test: `src/cli/agent.rs` / config tests

- [ ] **Step 1: Failing tests**: `setup_profile_flags_replace_the_list`; `join_records_gateway_url`.
- [ ] **Step 2: Run** → FAIL.
- [ ] **Step 3: Implement.** Reword CLAUDE.md's rule to: "Never modify the `~/.claude-work` profile while developing or testing (the fleet agent may serve it at runtime when its owner configures it)." Add a "Profiles" section to `docs/fleet.md` (config, view env behaviour, isolation guarantees) and an Unreleased CHANGELOG entry.
- [ ] **Step 4: Run** → PASS; gates.
- [ ] **Step 5: Commit** `feat(agent): pick profiles at setup; docs`.

### Task 9: Push text names the profile

**Files:**
- Modify: `src/fleet/server/push/mod.rs` (`Notice::of`); Slack cards in `crates/pooltime-plugin-slack` (card title/text builder) use the same rule
- Test: same module; the Slack crate's card tests

**Interfaces:**
- `Notice::of` gets the set of distinct `profile`s across the snapshot's sessions; when ≥ 2 and `include_names` is true, the body is prefixed `"{profile_label} · "`. Otherwise unchanged.

- [ ] **Step 1: Failing tests**: `single_profile_fleet_has_no_prefix`; `two_profiles_prefix_the_label`; `generic_text_never_names_the_profile`; Slack: `card_names_the_profile_only_with_several`.
- [ ] **Step 2: Run** → FAIL. **Step 3: Implement.** **Step 4: Run** → PASS; gates.
- [ ] **Step 5: Commit** `feat(server): notifications name the profile when there are several`.

### Task 10: `pooltime view` follows the profile

**Files:**
- Modify: `src/cli/view.rs` (args: `--profile ID`, `--all-profiles`; filter from `CLAUDE_CONFIG_DIR`), `src/fleet/view/app.rs` (filter state, `p` key cycles All → each profile id seen, new-session profile, attach uses `session.attach_cmd` first), `src/fleet/view/ui.rs` (header "Work ▾"/"All profiles", pool line rule), `src/fleet/view/model.rs`
- Test: `src/fleet/view/tests.rs`

**Interfaces:**
- `pub fn profile_filter(env_dir: Option<&OsStr>, flag: Option<&str>, all: bool, home: &Path) -> ProfileFilter` with `enum ProfileFilter { All, Only(String) }`; env path is canonicalised (expand `~`, absolutise, resolve symlinks, strip trailing `/`) then `Profile::from_dir(..).id`. Unset → `All`.
- Sessions with `profile == None` match every filter. Pool line shows when the filter is `All` or any machine reports that profile `pooled` (unknown → show, as today).
- Dispatch sets `profile` = filter's id (All → none) only for machines advertising `profiles`.

- [ ] **Step 1: Failing tests**: `env_dir_variants_resolve_to_the_same_id` (Review Focus 4: `~/.claude-x/`, relative, symlink); `unset_env_shows_all`; `p_cycles_all_then_each_profile`; `profileless_sessions_show_in_every_filter` (Review Focus 5); `dispatch_carries_the_filters_profile`; `attach_prefers_the_sessions_command`; `json_output_honours_the_filter`.
- [ ] **Step 2: Run** `cargo test -q fleet::view` → FAIL. **Step 3: Implement.** **Step 4: Run** → PASS; gates.
- [ ] **Step 5: Commit** `feat(view): follow CLAUDE_CONFIG_DIR, cycle profiles with p`.

### Task 11: App core — profiles in the model and filter

**Files:**
- Modify: `apps/mobile/core/src/commonMain/kotlin/dev/pooltime/core/` (fleet session DTO/`FleetSession`, machine DTO, `vm/SessionsViewModel.kt`, settings store for the remembered choice, new-session dispatch payload)
- Test: `apps/mobile/core/src/commonTest/kotlin/dev/pooltime/core/ProfilesTest.kt`

**Interfaces:**
- `FleetSession.profile: String?`, `profileLabel: String?`; `sealed interface ProfileFilter { object All; data class Only(val id: String) }`; `SessionsViewModel.profiles: StateFlow<List<ProfileCount>>` (`ProfileCount(id, label, needYou, working)`), `filter: StateFlow<ProfileFilter>`, `fun setFilter(f)`; `needYouBadge` counts all profiles regardless of filter; dispatch includes `profile` when filter is `Only` and the machine has `profiles` capability.

- [ ] **Step 1: Failing tests**: `filter_shows_only_that_profile_plus_profileless`; `badge_counts_every_profile`; `counts_per_profile`; `choice_is_remembered_per_fleet`; `switcher_hidden_with_one_profile`; `dispatch_sends_profile_only_when_supported`.
- [ ] **Step 2: Run** `./gradlew :core:testAndroidHostTest` → FAIL. **Step 3: Implement.** **Step 4: Run** → PASS.
- [ ] **Step 5: Commit** `feat(app): profiles in the session model and filter`.

### Task 12: App UI — switcher, tags, picker

**Files:**
- Modify: `apps/mobile/ui/src/commonMain/kotlin/dev/pooltime/ui/screens/SessionsScreen.kt` (top bar chip + bottom sheet), new-session screen (profile picker), `SessionDetailScreen.kt` header, `docs/mobile.md`
- Test: `apps/mobile/ui/src/androidHostTest/kotlin/dev/pooltime/ui/ProfileSwitcherTest.kt`

- Chip "Personal ▾" in the title; sheet rows "All", then each profile "N need you · M working"; in All, rows show a small profile tag only when > 1 profile; picker defaults to the filter (All → machine default); detail header "laptop · Work".

- [ ] **Step 1: Failing tests**: `chip_opens_sheet_and_switching_filters_the_list`; `rows_tagged_only_in_all_with_several_profiles`; `new_session_picker_defaults_to_filter`.
- [ ] **Step 2: Run** `./gradlew :ui:testAndroidHostTest` → FAIL. **Step 3: Implement.** **Step 4: Run** → PASS.
- [ ] **Step 5:** Verify in a throwaway emulator against a scratch fleet server with `fake_agent.py` sessions in two profiles (never an emulator another session uses, or a real device); screenshots light/dark.
- [ ] **Step 6: Commit** `feat(app): profile switcher, row tags and new-session picker`.

## Suggested PRs

1. Tasks 1–8 (agent + protocol + setup + docs) — shippable alone; old views unaffected.
2. Task 9 (server push).
3. Task 10 (view).
4. Tasks 11–12 (app).
