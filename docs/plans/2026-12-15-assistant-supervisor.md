# Assistant Phase 1 (Supervisor, Rust core) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A supervisor inside the fleet server. It notices stuck background sessions and, at the autopilot level
the owner set for each project or session, either just lists them (`watch`), shows what it would have answered
(`shadow`), or answers for the owner (`safe` / `autopilot`), within each project's care setting. Everything is
logged with matched/kept figures that tell the owner when a level can be raised. All of it can be reached from
the API, `pooltime view` and the status line. It is off by default, and every project starts at `watch`. Each
Claude profile is a separate tenant: its own rules, budget and spend (judge runs use that profile's own account),
data and figures, with nothing crossing between profiles.

**Architecture:** A new `assistant` module in the fleet server reacts to registry changes, the same feed the push
watcher uses. It resolves each session's level and care (session override, then project, then default, capped by
profile and by the global pause). For each stall that persists, it peeks the session through the existing `peek`
command. At `shadow` and above it sends a new `judge` command to the agent holding the session; the agent runs
`claude -p` with read-only tools and returns a JSON verdict. A pure decision function, keyed on level and care,
turns that verdict into a reply (sent with the existing `reply` command), a held item, or a "would have" record.
When the owner answers an item the assistant would have answered, a `compare` command records whether they
matched. State goes in new `fleet.db` tables tagged by profile, with one rules file per profile in
`fleet/assistant/rules/`. Clients read it all
through new `/fleet/v1/assistant/*` routes plus a small additive brief in the snapshot. Agents get a counts-only
summary in the answer to their report and write it to a local file for the status line.

**Tech Stack:** Rust (tokio, axum, rusqlite, serde, ratatui), all in the existing crate. Claude Code CLI `-p`
runs on agent machines only.

**Spec:** `docs/superpowers/specs/2026-12-15-assistant-design.md` (§Autopilot levels, §Phasing 1 "Supervisor",
§Surfaces: `pooltime view`, Status line). The owner-facing behaviour is in the spec's prototype,
`docs/superpowers/specs/assets/2026-12-15-assistant-prototype.html`, and the spec's TUI sketches.

**Scope of this plan:** the Rust side of Phase 1: server, agent, protocol, routes, pushes, `pooltime view` and
the status line. The app screens (`apps/mobile`, KMP shared code) are a separate plan written after this one
lands, against the routes defined here. Drift checks, threads and spotted ideas come later; they reuse this
plan's per-session peek and buried-ask scan. Care's drift thresholds and rule-adoption behaviour are stored here
and used by those later phases.

**Prerequisites:** the fleet profiles PRs (#84 agent/protocol, #89 view/push labels) are merged to `main`, and
this branch starts from that `main`. This plan uses the following from them:
- from #84: `SessionInfo::profile`, `MachineInfo::profiles` / `ProfileInfo::pooled`, `Snapshot::server_capabilities`
  and `proto::server_capability`;
- from #89: `Transition::profile_label`, `Notice::of(t, include_names, profiles)` and the view's `ProfileFilter`
  (`p` cycles it).

**Interacts with (not required):** the notification-settings plan (`docs/plans/2026-12-15-notification-settings.md`,
PR #90) adds push categories, device prefs and server-side reminders. Task 12 says what to do if it has landed
first; if it lands after, it must follow the same rules (held items are needs-you notices with reminders, deferred
sessions get no generic reminders).

**Rebase check before starting:** run `git log` on `main` against the base of this plan (the profiles merges), and
re-read any changed file in this plan's File Structure. Line numbers quoted below are from `main` at `eb5eefe`.

**Rebase notes (checked 2026-12-16 against `main` at `b250088`, after #84, #89, #90, #91, #92, #93, #94):**
- #90 merged docs only: push categories, device prefs and reminders are **not** on `main`. Task 12 takes the path
  without them.
- #94 added `src/fleet/retry.rs` (agents retry posting results) and `src/fleet/view/coalesce.rs` (the view
  coalesces sends). Agent-side changes to `post_report` (Task 15) keep its retry behaviour, and new view client
  calls (Task 13) go through the client's existing request path.
- #93 changed the view's quick reply (`/commands`, `@files` completion). The Assistant mode's reply line (Tasks
  13–14) reuses that input, so completion comes with it.
- Line numbers quoted below are from `eb5eefe` and have moved; find the code by name.

## Global Constraints

- Build alongside, don't regress: existing screens, protocol messages and behaviour don't change unless purely additive (a new optional field, a new command, a new route, a response body where there was none). Existing tests pass unchanged.
- `[fleet.assistant] enabled` is off by default. With it off, the server, agents, pushes, view and status line behave byte-for-byte as before.
- **Profiles are separate tenants.**
  - Judge and compare run in the session's own profile, with only that profile's memory folders and rules.
  - Rules, budget, settings, items, activity and figures are all per profile; a decision never reads another
    profile's data.
  - `store_text` is per profile: on for the pooled profile, off for every other profile. With it off, `fleet.db`
    holds no session-derived text for that profile.
  - The personal starting rules seed only the pooled profile's rules file.
- Every project and session starts at level `watch`, care `normal`. Nothing is sent unless the owner raises a project or session to `safe` or `autopilot`. Profiles that don't use the pool are capped at `off` until the config raises their `max_level`. The global Pause caps everything at `shadow`.
- Level order: `off < watch < shadow < safe < autopilot`. Resolution: session override, else project setting (keyed by profile + project), else the profile's default; then `min(…, profile max_level)`; then `min(…, shadow)` while paused. Care comes from the session override, else the project, else the profile's default.
- Protocol additions are optional fields with `#[serde(default, skip_serializing_if = …)]`, or new `Command` variants gated by a new capability (`judge`). An older agent decodes `judge`/`compare` as `Unsupported` and ignores a report answer's body; an older view ignores new snapshot fields.
- Never print, log or commit tokens, credentials, account names, emails or token fingerprints. Logs carry counts, ids, levels and outcomes, never session text. The status line file holds counts, levels and care only. Test data uses placeholders (`acct-a`, `user@example.com`, `shop-app`, `homelab`).
- The judge and compare runs are read-only: `--tools Read,Grep,Glob` (compare: no tools), `--permission-mode default`, `--disallowedTools Bash,Edit,Write,NotebookEdit,WebFetch,WebSearch`, `--no-session-persistence`, `--output-format json`, `--json-schema <schema>`. No bare `--allowedTools Read` (it would pre-approve reads anywhere), and `--restricted`, since a blanket `Read` in the profile's own settings would do the same: reads are limited to the work dir and the `--add-dir` folders (session cwd, the profile's memory folder and transcript folder for that project). Ruling R8.
- The assistant never approves a tool permission. Permission stalls are always held in Phase 1.
- Hard limits are code, not rules, and apply at every level and care: money, going public, contacting people, secrets, destructive actions, physical/console steps and risky deploys are always held.
- `off` sessions get no peek, no stored text, no judge runs and no replies; they appear only from fleet state. `watch` peeks (no model runs) and stores only the session's own question.
- Defaults: grace 90 s, owner quiet 10 min, allowance 15 % of the pool's 7-day usage (pooled profile), daily cap 100 judge/compare runs per profile, retention 30 days, routine model `sonnet` (care `strict` uses the profile's default model).
- No network in tests. Gates before every commit: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.

## Review Focus

- **The owner types into the session while the judge is running.** Expected: the reply is dropped, because the fingerprint recheck just before sending sees `said`/`last_user_at` changed. The stall is re-judged only if it is still stuck. Pinned in Task 10 (`owner_moves_on_between_judge_and_send_drops_reply`).
- **The server restarts mid-stall.** Expected: no second judge run and no second push for the same fingerprint, because judged fingerprints are persisted. Pinned in Task 4 (`fingerprints_survive_reopen`) and Task 10 (`restart_does_not_rejudge_same_fingerprint`).
- **The level is lowered while a judge is in flight.** For example, the owner sets a project back to `shadow`, or presses Pause, mid-run. Expected: the level is resolved again just before sending, so nothing goes out and the item is recorded as a would-reply. Pinned in Task 10 (`level_lowered_mid_judge_sends_nothing`).
- **The holding machine is offline, its agent predates `judge`, or the judge returns garbage or times out.** Expected: the stall becomes a plain held item quoting the session's own question, with no retry loop and nothing sent. Pinned in Task 3 (`parse_rejects_garbage`) and Task 10 (`agent_without_judge_holds_plainly`, `judge_error_holds`).
- **A work session and a personal session for the same repo name are stuck at once.** Expected:
  - each is judged in its own profile, with its own rules, memory folders, model and budget;
  - the work item stores no text in `fleet.db`;
  - neither profile's figures, settings or status line counts include the other.

  Pinned in Task 10 (`profiles_never_cross`) and Task 4 (`no_store_items_leave_no_text_in_the_db`).

---

## File Structure

| File | Responsibility |
|---|---|
| `src/config.rs` (modify) | `Level`, `Care`, `AssistantCfg`, `FleetCfg::assistant` |
| `src/fleet/proto.rs` (modify) | `Command::{Judge, Compare}`, verdict types, `capability::JUDGE`, `CommandResult::{judge, compare}`, `server_capability::ASSISTANT`, `Snapshot::assistant`, `ReportAnswer` |
| `src/fleet/agent/judge.rs` (create) | Agent side of `judge` and `compare`: prompt, argv, run, parse |
| `src/fleet/agent/runner.rs` (modify) | Route `Judge`/`Compare`; list the capability; read the report answer |
| `src/fleet/agent/status_cache.rs` (create) | Write the status line file from the report answer |
| `src/fleet/server/assistant/mod.rs` (create) | `Assistant` handle (shared state, brief, hooks for routes/push), `spawn` |
| `src/fleet/server/assistant/store.rs` (create) | `fleet.db` tables: items, activity, settings, driving, fingerprints, pause; figures; `decisions.md`; prune |
| `src/fleet/server/assistant/levels.rs` (create) | Pure: resolve a session's level and care; suggest level changes from figures |
| `src/fleet/server/assistant/stall.rs` (create) | Pure: stall classification, fingerprint, buried-ask scan, grace/quiet gate |
| `src/fleet/server/assistant/act.rs` (create) | Pure: verdict + level + care → action, under hard limits |
| `src/fleet/server/assistant/rules.rs` (create) | Per-profile rules files: seed, load, reload on change |
| `src/fleet/server/assistant/budget.rs` (create) | Per-profile budgets: pool share for the pooled profile, daily caps for all |
| `src/fleet/server/assistant/run.rs` (create) | The event loop: snapshot → resolve → gate → peek → judge → act → record |
| `src/fleet/server/mod.rs` (modify) | `FleetState::assistant`, `FleetState::call`, `Settings::assistant*`, start the loop |
| `src/fleet/server/routes.rs` + `routes/assistant.rs` (create) | `/fleet/v1/assistant/*`; record owner replies; report answer |
| `src/fleet/server/push/{mod,watch}.rs` (modify) | `PushEvent::Held`; defer generic needs-input for sessions at `safe`+ |
| `src/fleet/view/{client,model,app,ui}.rs`, `src/fleet/view/assistant.rs` (create), `src/cli/view.rs` (modify) | List additions, `ViewMode::Assistant`, item card, `pooltime view assistant …` |
| `src/claude_code/statusline.rs`, `src/cli/statusline.rs` (modify) | The assistant clause |
| `docs/fleet.md`, `docs/profiles.md` (modify) | `[fleet.assistant]`, levels and care, the storage promise, the status line clause |

---

### Task 1: Config: levels, care and `[fleet.assistant]`

**Files:**
- Modify: `src/config.rs` (next to `FleetCfg` / `PushCfg`, ~line 405)
- Modify: `docs/fleet.md` (config reference section)
- Test: `src/config.rs` tests module

**Interfaces:**
- Produces:
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)] #[serde(rename_all = "snake_case")] pub enum Level { Off, Watch, Shadow, Safe, Autopilot }` with `pub fn peeks(self) -> bool` (≥ Watch), `pub fn judges(self) -> bool` (≥ Shadow), `pub fn sends(self) -> bool` (≥ Safe), and `pub fn as_str(self) -> &'static str`.
  - `pub enum Care { Strict, Normal, Relaxed }` (same derives minus `Ord`), `as_str`.
  - `pub struct AssistantCfg { enabled: bool, default_level: Level, default_care: Care, grace: Duration, owner_quiet: Duration, allowance: f64, daily_judge_cap: u32, routine_model: Option<String>, judge_timeout: Duration, buried_scan_every: Duration, retention: Duration, profiles: BTreeMap<String, ProfileCfg> }` with `#[serde(default)]` and `humantime_serde` durations, as `PushCfg` does.
  - `pub struct ProfileCfg { max_level: Option<Level>, default_level: Option<Level>, default_care: Option<Care>, store_text: Option<bool>, daily_judge_cap: Option<u32>, routine_model: Option<String> }` (all optional, `#[serde(default)]`).
  - `pub struct ProfilePolicy { profile: String, pooled: bool, max_level: Level, default_level: Level, default_care: Care, store_text: bool, daily_judge_cap: u32, routine_model: Option<String> }` with `pub fn model_for(&self, care: Care) -> Option<&str>`.
  - `impl AssistantCfg { pub fn policy(&self, profile: Option<&str>, pooled: bool) -> ProfilePolicy; pub fn is_default(&self) -> bool }`. A `None` profile (older agent) is `"default"`.
  - `FleetCfg::assistant: AssistantCfg` (`skip_serializing_if = "AssistantCfg::is_default"`).

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn assistant_defaults_off_and_watching() {
    let c = AssistantCfg::default();
    assert!(!c.enabled);
    assert_eq!((c.default_level, c.default_care), (Level::Watch, Care::Normal));
    assert_eq!(c.grace, Duration::from_secs(90));
    assert_eq!(c.owner_quiet, Duration::from_secs(600));
    assert_eq!(c.allowance, 0.15);
    assert_eq!(c.daily_judge_cap, 100);
    assert_eq!(c.routine_model.as_deref(), Some("sonnet"));
    assert_eq!(c.judge_timeout, Duration::from_secs(600));
    assert_eq!(c.buried_scan_every, Duration::from_secs(300));
    assert_eq!(c.retention, Duration::from_secs(30 * 86400));
}

#[test]
fn levels_are_ordered_and_say_what_they_allow() {
    assert!(Level::Off < Level::Watch && Level::Watch < Level::Shadow
        && Level::Shadow < Level::Safe && Level::Safe < Level::Autopilot);
    assert!(!Level::Off.peeks() && Level::Watch.peeks());
    assert!(!Level::Watch.judges() && Level::Shadow.judges());
    assert!(!Level::Shadow.sends() && Level::Safe.sends() && Level::Autopilot.sends());
}

#[test]
fn assistant_parses_from_toml() {
    let f: FleetCfg = toml::from_str(r#"
        [assistant]
        enabled = true
        default_level = "shadow"
        default_care = "strict"
        grace = "2m"
        [assistant.profiles.claude-work]
        max_level = "autopilot"
        default_care = "strict"
        daily_judge_cap = 300
    "#).unwrap();
    assert!(f.assistant.enabled);
    assert_eq!((f.assistant.default_level, f.assistant.default_care), (Level::Shadow, Care::Strict));
    assert_eq!(f.assistant.grace, Duration::from_secs(120));
    let w = f.assistant.policy(Some("claude-work"), false);
    assert_eq!((w.max_level, w.default_care, w.daily_judge_cap), (Level::Autopilot, Care::Strict, 300));
    assert!(!w.store_text); // not set → off for a profile outside the pool
}

#[test]
fn profile_policy_defaults_pooled_open_others_off_and_private() {
    let c = AssistantCfg::default();
    let p = c.policy(Some("default"), true);
    assert_eq!((p.max_level, p.default_level, p.store_text, p.daily_judge_cap), (Level::Autopilot, Level::Watch, true, 100));
    let w = c.policy(Some("claude-work"), false);
    assert_eq!((w.max_level, w.store_text), (Level::Off, false));
    assert_eq!(c.policy(None, true).profile, "default"); // older agent
}

#[test]
fn strict_care_uses_the_profile_default_model() {
    let p = AssistantCfg::default().policy(Some("default"), true);
    assert_eq!(p.model_for(Care::Strict), None);
    assert_eq!(p.model_for(Care::Normal), Some("sonnet"));
    assert_eq!(p.model_for(Care::Relaxed), Some("sonnet"));
}

#[test]
fn default_assistant_is_not_written() {
    assert!(!toml::to_string(&FleetCfg::default()).unwrap().contains("assistant"));
}
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test --lib config::tests`
Expected: compile errors, since `Level`, `Care` and `AssistantCfg` are not defined.

- [ ] **Step 3: Implement `Level`, `Care`, `AssistantCfg` and `FleetCfg::assistant`**

`policy`: each field comes from the profile's entry in `profiles` when set, else from the defaults. The defaults
for a pooled profile, or an unknown one (an older agent): `max_level` = `Autopilot`, `store_text` = true. For any
other profile: `max_level` = `Off`, `store_text` = false. `default_level`, `default_care`, `daily_judge_cap` and
`routine_model` fall back to the top-level values. In `docs/fleet.md`, document `[fleet.assistant]` with every key and
its default, the level table and the care table from the spec, the per-profile section (separate tenants; a work
profile runs on its own account; `store_text` off by default outside the pool), and the fact that the config only
sets defaults and profile policy while per-project/session settings are made from the view, app or CLI.

- [ ] **Step 4: Run the tests again; they pass**

Run: `cargo test --lib config::tests`
Expected: PASS (old tests included).

- [ ] **Step 5: Commit**

```bash
git add src/config.rs docs/fleet.md
git commit -m "feat(assistant): levels, care and [fleet.assistant] config, off by default"
```

---

### Task 2: Protocol: `judge`/`compare` commands, verdicts, brief and report answer

**Files:**
- Modify: `src/fleet/proto.rs` (`capability` ~line 15, `enum Command` ~line 392, `Command::capability`, `CommandResult` ~line 571, `Snapshot`, `server_capability`)
- Modify: every `match` on `Command` the compiler flags in `src/fleet/agent/runner.rs`
- Test: `src/fleet/proto.rs` tests module

**Interfaces:**
- Consumes: `Level`, `Care` (Task 1).
- Produces (all `Serialize, Deserialize, Clone, Debug, PartialEq`, snake_case):
  - `capability::JUDGE = "judge"` (covers both commands); `server_capability::ASSISTANT = "assistant"`.
  - `enum StallKind { Question, Permission, Offer, LooseEnds, SilentEnd, Waiting, BuriedAsk }`
  - `enum Verdict { Reply, Hold, Leave }`
  - `enum AskType { None, Money, Public, Contact, Direction, Secrets, Destructive, Physical, RiskyDeploy }` with `pub fn always_ask(self) -> bool` (true for all but `None`).
  - `enum Confidence { High, Medium, Low }`
  - `struct JudgeVerdict { stall: StallKind, verdict: Verdict, ask_type: AskType, reply: Option<String>, owner_question: Option<String>, steps: Vec<String>, suggested_answers: Vec<String>, reason: String, precedent: Option<String>, rule_cited: bool, confidence: Confidence, decision_key: String, reversible: bool, private: bool }` (`#[serde(default)]` on optional/bool/vec fields). `rule_cited` means a standing rule answers this word for word; `private` means it stays on the machine and in the session's own branch (no shared-branch merge, release, deploy, publish or message).
  - `struct CompareVerdict { matched: bool, reason: String }`.
  - `Command::Judge { session_id: String, stall: StallKind, rules: String, care: Care, #[serde(default, skip_serializing_if = "Option::is_none")] model: Option<String> }`.
  - `Command::Compare { session_id: String, question: String, owner_text: String, would_text: String, #[serde(default, skip_serializing_if = "Option::is_none")] model: Option<String> }`.
  - `CommandResult::judge: Option<JudgeVerdict>`, `CommandResult::compare: Option<CompareVerdict>` (`skip_serializing_if = "Option::is_none"`).
  - `struct AssistantBrief { version: u64, needs_you: u32, judging: Vec<String>, paused: bool, levels: BTreeMap<String /*session_id*/, Level> /* only sessions at shadow or above */ }`; `Snapshot::assistant: Option<AssistantBrief>` (`default, skip_serializing_if = "Option::is_none"`).
  - `struct SessionSetting { level: Level, care: Care }`; `struct ReportAnswer { assistant: Option<MachineAssistant> }`; `struct MachineAssistant { needs_you: BTreeMap<String /*profile*/, u32>, paused: bool, sessions: BTreeMap<String /*session_id*/, SessionSetting> /* this machine's sessions */ }`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn judge_and_compare_round_trip_and_need_judge() {
    let j = Command::Judge { session_id: "s1".into(), stall: StallKind::Offer, rules: "r".into(), care: Care::Strict, model: None };
    let c = Command::Compare { session_id: "s1".into(), question: "q".into(), owner_text: "a".into(), would_text: "b".into(), model: None };
    for cmd in [j, c] {
        let v = serde_json::to_value(&cmd).unwrap();
        assert_eq!(serde_json::from_value::<Command>(v).unwrap(), cmd);
        assert_eq!(cmd.capability(), Some(capability::JUDGE));
    }
}

#[test]
fn unknown_kinds_stay_unsupported() {
    assert_eq!(serde_json::from_value::<Command>(serde_json::json!({"kind": "something_newer"})).unwrap(), Command::Unsupported);
}

#[test]
fn snapshot_without_assistant_serializes_as_before() {
    assert!(serde_json::to_value(Snapshot::default()).unwrap().get("assistant").is_none());
}

#[test]
fn only_none_ask_type_may_be_answered() {
    assert!(!AskType::None.always_ask());
    for t in [AskType::Money, AskType::Public, AskType::Contact, AskType::Direction,
              AskType::Secrets, AskType::Destructive, AskType::Physical, AskType::RiskyDeploy] {
        assert!(t.always_ask(), "{t:?}");
    }
}

#[test]
fn report_answer_without_assistant_is_empty_object() {
    assert_eq!(serde_json::to_string(&ReportAnswer::default()).unwrap(), "{}");
}
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test --lib fleet::proto::tests`
Expected: compile errors, since `Command::Judge` doesn't exist.

- [ ] **Step 3: Add the types, the variants, the capability mapping and the new fields**

Fix every exhaustive `match` on `Command` that the compiler flags (`runner.rs`'s `kind_of`/`target_of` and the
`handle` match). In this task, `handle` answers both new commands with
`CommandResult::err("judge is not available on this agent")`; Task 3 replaces that. Every `Snapshot { .. }` and
`CommandResult { .. }` literal gets `assistant: None` / `judge: None, compare: None`.

- [ ] **Step 4: Run all tests; they pass**

Run: `cargo test`
Expected: PASS, with `tests/it/mobile_fixtures.rs` unchanged.

- [ ] **Step 5: Commit**

```bash
git add -A src/fleet
git commit -m "feat(assistant): judge/compare commands, verdicts, snapshot brief, report answer (additive)"
```

---

### Task 3: Agent runs `judge` and `compare`

**Files:**
- Create: `src/fleet/agent/judge.rs`
- Modify: `src/fleet/agent/runner.rs` (the `handle` match ~line 734, the capabilities the agent reports, and the `HEAVY_READS` group in `run_command`), `src/fleet/agent/mod.rs` (`mod judge;`)
- Test: `src/fleet/agent/judge.rs` tests, using a fake `claude` script as `src/fleet/claude/actions.rs` tests do

**Interfaces:**
- Consumes: `Command::{Judge, Compare}`, `JudgeVerdict`, `CompareVerdict`, `StallKind`, `Care` (Tasks 1–2); `ClaudeCli::run_for(args, cwd, timeout)`; the agent's own peek (`fleet::claude::peek`) and session list for the session's `cwd`, profile and transcript path; the profile's `ClaudeCli` from #84.
- Produces:
  - `pub fn verdict_schema() -> serde_json::Value`, `pub fn compare_schema() -> serde_json::Value`.
  - `pub struct JudgeInput { name, project, state, needs: Option<String>, stall: StallKind, care: Care, rules: String, said: Vec<String>, question: Option<String>, transcript_path: Option<PathBuf>, memory_dirs: Vec<PathBuf> }` (`Default`).
  - `pub fn judge_prompt(input: &JudgeInput) -> String`; `pub fn compare_prompt(question: &str, owner_text: &str, would_text: &str) -> String`.
  - `pub fn judge_args(schema: &str, model: Option<&str>, add_dirs: &[PathBuf], prompt: &str) -> Vec<String>`.
  - `pub fn parse_output<T: DeserializeOwned>(stdout: &str) -> anyhow::Result<T>`.
  - `pub fn memory_dirs_for(cli: &ClaudeCli, session_cwd: &Path) -> Vec<PathBuf>`: only under `cli.resolved_config_dir()`.
  - `pub async fn judge(cli: &ClaudeCli, work_dir: &Path, input: JudgeInput, model: Option<&str>, timeout: Duration) -> anyhow::Result<JudgeVerdict>` and `pub async fn compare(cli: &ClaudeCli, work_dir: &Path, question: &str, owner_text: &str, would_text: &str, model: Option<&str>, timeout: Duration) -> anyhow::Result<CompareVerdict>`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn args_are_read_only_and_stateless() {
    let a = judge_args("{}", Some("sonnet"), &[PathBuf::from("/r")], "P");
    let s = a.join(" ");
    assert_eq!(a[0], "-p");
    for want in ["--tools Read,Grep,Glob", "--allowedTools Read,Grep,Glob",
                 "--no-session-persistence", "--output-format json", "--json-schema {}",
                 "--model sonnet", "--add-dir /r"] {
        assert!(s.contains(want), "missing {want}: {s}");
    }
    assert!(!s.contains("Bash") && !s.contains("Edit") && !s.contains("Write"));
    assert_eq!(&a[a.len() - 2..], ["--", "P"]);
    assert!(!judge_args("{}", None, &[], "P").join(" ").contains("--model"));
}

#[test]
fn parse_prefers_structured_output_then_result() {
    let v = r#"{"stall":"offer","verdict":"reply","ask_type":"none","reply":"Yes, go ahead.",
               "reason":"own recommendation","confidence":"high","decision_key":"offer/next-step",
               "reversible":true,"private":true}"#;
    let a: JudgeVerdict = parse_output(&format!(r#"{{"structured_output":{v}}}"#)).unwrap();
    assert_eq!(a.verdict, Verdict::Reply);
    let b: JudgeVerdict = parse_output(&format!(r#"{{"result":{}}}"#, serde_json::to_string(v).unwrap())).unwrap();
    assert_eq!(a, b);
}

#[test]
fn parse_rejects_garbage() {
    assert!(parse_output::<JudgeVerdict>("").is_err());
    assert!(parse_output::<JudgeVerdict>("not json").is_err());
    assert!(parse_output::<JudgeVerdict>(r#"{"result":"I think you should merge"}"#).is_err());
}

#[test]
fn prompt_carries_rules_stall_care_and_where_to_look() {
    let p = judge_prompt(&JudgeInput { stall: StallKind::Question, care: Care::Strict,
        rules: "NEVER ASK: merge own PRs".into(), needs: Some("Merge PR #12?".into()),
        transcript_path: Some("/t.jsonl".into()), ..Default::default() });
    for want in ["NEVER ASK: merge own PRs", "Merge PR #12?", "/t.jsonl", "cite", "precedent", "strict"] {
        assert!(p.contains(want), "{want}");
    }
}

#[test]
fn compare_prompt_asks_for_same_intent_not_same_words() {
    let p = compare_prompt("Which region?", "use B", "Region B, as last time.");
    for want in ["Which region?", "use B", "Region B, as last time.", "same intent"] { assert!(p.contains(want)); }
}

#[test]
fn memory_dirs_come_only_from_the_sessions_profile() {
    // two profiles' config dirs each with projects/<slug>/memory → memory_dirs_for(work_cli, cwd)
    // lists only the work profile's folder, and judge_args' --add-dir never names the other
}

#[tokio::test]
async fn judge_uses_fake_claude_in_the_work_dir() {
    // Fake `claude` prints a canned structured_output and writes its cwd to a file; assert the
    // verdict parses and the cwd is `work_dir` (whose last component is `pooltime-assistant`).
}
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test --lib fleet::agent::judge`
Expected: compile errors.

- [ ] **Step 3: Implement `judge.rs` and route both commands to it**

- The work dir is `<agent state dir>/pooltime-assistant`, created on first use. The pool names usage by the last
  component of a request's working directory, so these runs show up as project `pooltime-assistant` in
  `usage_by_project` (spec §Budget). The session's `cwd` and the profile's memory folders
  (`<config_dir>/projects/*/memory` for the session's project slug) are passed with `--add-dir`.
- The judge prompt (Step 1's test fixes its required content):
  - look at memory, repo and transcript before deciding, and cite precedent;
  - never offer options back to the session, and pick `hold` for any always-ask type;
  - set `rule_cited` only when a rule in the given text answers this word for word. For care `strict`, the rule must
    be scoped to this project or be a never-ask rule for all personal repos;
  - fill `suggested_answers` (2–3 short options) whenever the verdict is `hold`;
  - answer offers with "yes, and don't stop to ask this kind of thing again", and tell sessions with loose ends to
    finish them.

  `said` is capped at 8 KB, keeping the newest text.
- The compare prompt asks whether the two answers have the same intent (same choice, same direction), not the same
  words. It gets no tools beyond the read-only set, and no `--add-dir`.
- Both run in the session's profile `ClaudeCli`; `CLAUDE_CONFIG_DIR` follows from it, so a work session's run is
  billed to the work profile's own account and a pooled session's to the pool. If the session's profile can't be
  found on this agent, the command fails; it never falls back to another profile.
- In `run_command`, both run under the `HEAVY_READS` semaphore.
- Add `capability::JUDGE` to the capabilities the agent reports.

- [ ] **Step 4: Run the tests again; they pass**

Run: `cargo test --lib fleet::agent`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/fleet/agent
git commit -m "feat(assistant): agents answer judge and compare with read-only claude -p runs"
```

---

### Task 4: Assistant store in `fleet.db`

**Files:**
- Create: `src/fleet/server/assistant/store.rs`, `src/fleet/server/assistant/mod.rs` (module skeleton)
- Modify: `src/fleet/server/mod.rs` (`pub mod assistant;`), `docs/fleet.md` (security section: with the assistant on, the server stores derived text from sessions at `watch` and above, namely questions, replies, reasons and the decision log, and deletes it after `retention` once turned off; `off` sessions store none)
- Test: `store.rs` tests (tempdir)

**Interfaces:**
- Consumes: `Level`, `Care`, `StallKind`, `Confidence` (Tasks 1–2).
- Produces:
  - `pub enum ItemKind { Held, Handled, Guessed, WouldReply, WouldHold }`, `pub enum Resolution { Answered, ResolvedWithoutYou, Undone, Dismissed }`, `pub enum Outcome { Matched, Differed, Kept, Undone, Wrong }`.
  - `pub struct Item { id: i64, profile: String, text_stored: bool, session_id, machine, project, name, level: Level, care: Care, kind: ItemKind, stall: StallKind, question: Option<String>, steps: Vec<String>, suggested_answers: Vec<String>, reply: Option<String> /* sent or would-have */, reason: String, precedent: Option<String>, confidence: Option<Confidence>, always_ask: bool, decision_key: Option<String>, fingerprint: String, created_at: u64, resolved_at: Option<u64>, resolution: Option<Resolution>, owner_text: Option<String>, outcome: Option<Outcome> }` (Serialize).
  - `pub struct ActivityEntry { at: u64, profile: String, session_id: Option<String>, project: Option<String>, kind: String, text: String, item_id: Option<i64>, by_owner: bool }`.
  - `pub enum Scope { Project { profile: String, project: String }, Session(String) }`; `pub struct Setting { level: Option<Level>, care: Option<Care>, set_at: u64 }`.
  - `pub struct Figures { shadow_matched: u32, shadow_differed: u32, differed_always_ask: u32, sent: u32, kept: u32, undone: u32, wrong: u32 }`.
  - `impl AssistantStore`:
    - `pub fn open(db: &Path, dir: &Path) -> Result<Self>`
    - items: `insert_item`, `open_items`, `handled_since(since_ms)`, `item(id)`, `resolve(id, r, at)`, `set_owner_text(id, text)`, `set_outcome(id, o)`
    - activity: `log(&ActivityEntry)`, `activity(limit, session: Option<&str>)`
    - settings: `set(scope: &Scope, s: &Setting)`, `setting(scope) -> Option<Setting>`, `settings() -> Vec<(Scope, Setting)>`
    - driving: `set_driving(sid, on)`, `driving(sid) -> bool`
    - fingerprints: `seen(fp)`, `mark_seen(fp, at)`, `forget_seen(fp)`
    - pause: `set_paused(on)`, `paused() -> bool`
    - `figures(profile: &str, project: &str, since_ms: u64) -> Figures`, `prune(before_ms) -> usize`
    - `insert_item` writes `question`, `steps`, `suggested_answers`, `reply`, `reason`, `precedent` and `owner_text`
      as NULL when `text_stored` is false (`set_owner_text` is then a no-op), and the activity `text` of such an
      item is a fixed, text-free summary (`"held: question"`, `"sent reply"`).
  - `dir` is `fleet/assistant`. Every `insert_item`, `resolve` and `set` appends one line to `dir/decisions.md`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn held_items_are_open_until_resolved() {
    let (s, _d) = store();
    let id = s.insert_item(&held("s1", "fp1")).unwrap();
    assert_eq!(s.open_items().unwrap().len(), 1);
    s.resolve(id, Resolution::Answered, 2).unwrap();
    assert!(s.open_items().unwrap().is_empty());
    assert_eq!(s.item(id).unwrap().unwrap().resolution, Some(Resolution::Answered));
}

#[test]
fn handled_items_list_by_time() {
    let (s, _d) = store();
    s.insert_item(&Item { kind: ItemKind::Handled, created_at: 10, ..held("s1", "a") }).unwrap();
    s.insert_item(&Item { kind: ItemKind::Handled, created_at: 30, ..held("s2", "b") }).unwrap();
    assert_eq!(s.handled_since(20).unwrap().len(), 1);
}

#[test]
fn settings_round_trip_per_scope() {
    let (s, _d) = store();
    let shop = Scope::Project { profile: "default".into(), project: "o/shop-app".into() };
    s.set(&shop, &Setting { level: Some(Level::Shadow), care: Some(Care::Strict), set_at: 1 }).unwrap();
    s.set(&Scope::Session("s1".into()), &Setting { level: Some(Level::Watch), care: None, set_at: 2 }).unwrap();
    assert_eq!(s.setting(&shop).unwrap().unwrap().care, Some(Care::Strict));
    assert_eq!(s.setting(&Scope::Session("s1".into())).unwrap().unwrap().level, Some(Level::Watch));
    assert!(s.setting(&Scope::Project { profile: "claude-work".into(), project: "o/shop-app".into() }).unwrap().is_none());
    assert_eq!(s.settings().unwrap().len(), 2);
}

#[test]
fn figures_count_outcomes_per_project() {
    let (s, _d) = store();
    // shop-app: 2 Matched, 1 Differed with always_ask; homelab: 3 sent (Handled), 1 Undone, 1 Wrong
    // → figures("o/shop-app") == {shadow_matched:2, shadow_differed:1, differed_always_ask:1, ..0}
    // → figures("o/homelab") == {sent:3, kept:1, undone:1, wrong:1, ..0}
    // items resolved ResolvedWithoutYou count nowhere
}

#[test]
fn no_store_items_leave_no_text_in_the_db() {
    let (s, d) = store();
    let id = s.insert_item(&Item { profile: "claude-work".into(), text_stored: false,
        question: Some("UNIQUE-WORK-TEXT?".into()), reply: Some("UNIQUE-WORK-REPLY".into()), ..held("w1", "fpw") }).unwrap();
    s.set_owner_text(id, "UNIQUE-OWNER-TEXT").unwrap();
    drop(s); // checkpoint WAL
    let bytes = std::fs::read(d.path().join("fleet.db")).unwrap();
    for t in ["UNIQUE-WORK-TEXT", "UNIQUE-WORK-REPLY", "UNIQUE-OWNER-TEXT"] {
        assert!(!bytes.windows(t.len()).any(|w| w == t.as_bytes()), "{t} stored");
    }
    assert!(!std::fs::read_to_string(d.path().join("assistant/decisions.md")).unwrap().contains("UNIQUE"));
}

#[test]
fn settings_and_figures_are_per_profile() {
    // same project "o/app" under "default" and "claude-work": different settings and figures, no bleed
}

#[test]
fn fingerprints_survive_reopen() {
    let d = tempfile::tempdir().unwrap();
    let open = || AssistantStore::open(&d.path().join("fleet.db"), &d.path().join("assistant")).unwrap();
    open().mark_seen("fp", 1).unwrap();
    let s = open();
    assert!(s.seen("fp").unwrap() && !s.seen("other").unwrap());
    s.forget_seen("fp").unwrap();
    assert!(!s.seen("fp").unwrap());
}

#[test]
fn pause_and_driving_toggle_and_persist() {}

#[test]
fn decisions_md_gets_a_line_per_decision_and_setting() {
    // insert + resolve + set → 3 lines naming session id / project, kind or level; no rules text
}

#[test]
fn prune_drops_old_text_keeps_new_and_settings() {
    // items/activity at 10 and 1000; prune(500) → 1 of each left; settings untouched
}

#[test]
fn shares_fleet_db_with_auth() {
    // FleetAuth::open and AssistantStore::open on the same file both work and see their own tables
}
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test --lib fleet::server::assistant::store`
Expected: compile errors.

- [ ] **Step 3: Implement the store**

Every table has a `profile` column (settings key on it, figures filter by it). Use separate `assistant_*` tables (`items`, `activity`, `settings`, `driving`, `seen`, `kv` for the pause flag),
created with `CREATE TABLE IF NOT EXISTS` on the same `fleet.db`, through the store's own `rusqlite::Connection`
behind a `Mutex`, matching `FleetAuth`'s settings (WAL, busy timeout). Vectors are stored as JSON text.
`Figures` rules:
- `shadow_matched` / `shadow_differed` count `Matched` / `Differed` outcomes of would-replies only;
  `differed_always_ask` counts the differed ones `safe` would have sent too whose owner answer was of an
  always-ask type, and `safe_always_ask` those of any outcome (either blocks the raise to `safe`).
- `sent` counts `Handled` + `Guessed` items.
- `kept` counts sent items whose outcome is `Kept` (confirmed by the owner with `k`); a sent item with no
  outcome is `unreviewed`, however old, and counts toward nothing.
- `undone` and `wrong` count those outcomes.

- [ ] **Step 4: Run the tests again; they pass**

Run: `cargo test --lib fleet::server`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/fleet/server docs/fleet.md
git commit -m "feat(assistant): store items, activity, settings, figures and fingerprints in fleet.db"
```

---

### Task 5: Levels and care resolution, level suggestions (pure)

**Files:**
- Create: `src/fleet/server/assistant/levels.rs`
- Test: same file

**Interfaces:**
- Consumes: `Level`, `Care`, `ProfilePolicy` (Task 1); `Setting`, `Figures` (Task 4).
- Produces:
  - `pub fn resolve(session: Option<&Setting>, project: Option<&Setting>, policy: &ProfilePolicy, paused: bool) -> (Level, Care)`.
  - `pub enum Suggestion { Raise(Level), Lower(Level) }` and `pub fn suggest(level: Level, f: &Figures) -> Option<Suggestion>`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn defaults_apply_with_no_settings() {
    assert_eq!(resolve(None, None, &pooled(), false), (Level::Watch, Care::Normal));
}
#[test] fn project_setting_applies_and_session_overrides_it() {
    let p = set(Some(Level::Autopilot), Some(Care::Strict));
    assert_eq!(resolve(None, Some(&p), &pooled(), false), (Level::Autopilot, Care::Strict));
    let s = set(Some(Level::Watch), None); // lower for one session; care still from the project
    assert_eq!(resolve(Some(&s), Some(&p), &pooled(), false), (Level::Watch, Care::Strict));
    let s = set(Some(Level::Safe), None); // or higher, for one low-risk session
    assert_eq!(resolve(Some(&s), None, &pooled(), false).0, Level::Safe);
}
#[test] fn profile_max_level_wins() {
    let p = set(Some(Level::Autopilot), None);
    assert_eq!(resolve(None, Some(&p), &work_default(), false).0, Level::Off);       // not raised in config
    assert_eq!(resolve(None, Some(&p), &work_raised(Level::Safe), false).0, Level::Safe);
}
#[test] fn profile_defaults_apply_without_settings() {
    // work profile raised to autopilot with default_care strict → (Watch, Strict) with no settings
}
#[test] fn pause_caps_at_shadow_but_never_raises() {
    let p = set(Some(Level::Autopilot), None);
    assert_eq!(resolve(None, Some(&p), &pooled(), true).0, Level::Shadow);
    assert_eq!(resolve(None, None, &pooled(), true).0, Level::Watch);
}
#[test] fn shadow_suggests_safe_after_15_at_90_percent() {
    assert_eq!(suggest(Level::Shadow, &figs(14, 0, 0)), None);
    assert_eq!(suggest(Level::Shadow, &figs(14, 1, 0)), Some(Suggestion::Raise(Level::Safe))); // 15, 93%
    assert_eq!(suggest(Level::Shadow, &figs(13, 2, 0)), None); // 87%
    assert_eq!(suggest(Level::Shadow, &figs(18, 1, 1)), None); // differed on an always-ask type
}
#[test] fn safe_suggests_autopilot_after_15_kept_none_undone_or_wrong() {}
#[test] fn an_undo_or_wrong_at_safe_or_above_suggests_one_step_down() {
    assert_eq!(suggest(Level::Autopilot, &Figures { sent: 10, kept: 9, wrong: 1, ..Default::default() }),
               Some(Suggestion::Lower(Level::Safe)));
}
#[test] fn watch_and_off_suggest_nothing() {}
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test --lib fleet::server::assistant::levels`
Expected: compile errors.

- [ ] **Step 3: Implement `resolve` and `suggest`**

`suggest` looks at the last 14 days of figures (the caller passes them). Lowering takes priority over raising.

- [ ] **Step 4: Run the tests again; they pass**

Run: `cargo test --lib fleet::server::assistant::levels`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/fleet/server/assistant/levels.rs src/fleet/server/assistant/mod.rs
git commit -m "feat(assistant): resolve level and care per session; suggest level changes"
```

---

### Task 6: Stall detection (pure)

**Files:**
- Create: `src/fleet/server/assistant/stall.rs`
- Test: same file

**Interfaces:**
- Consumes: `FleetSession`, `SessionState`, `SessionStatus`, `ActivityKind`, `pooltime_plugin::Peek`, `StallKind`; `push::watch::needs_input`.
- Produces:
  - `pub fn suspect(s: &FleetSession) -> Option<StallKind>`: from fleet state alone.
  - `pub fn confirm(s: &FleetSession, peek: &Peek) -> Option<StallKind>`: refined with the transcript.
  - `pub fn owner_questions(said: &[String]) -> Vec<String>`: the buried-ask scan.
  - `pub fn fingerprint(s: &FleetSession, peek: &Peek) -> String`: a hex hash of session id, `needs`, the joined `said`, and `last_user_at`.
  - `pub struct Gate` with `pub fn new(grace: Duration, quiet: Duration) -> Gate`, `pub fn ripe(&mut self, session_id: &str, key: &str, now: Instant) -> bool`, `pub fn owner_quiet(&self, last_user_at_ms: Option<u64>, owner_replied_at_ms: Option<u64>, now_ms: u64) -> bool`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn blocked_with_needs_is_a_question() {
    assert_eq!(suspect(&sess(Blocked, Some("Which region?"))), Some(StallKind::Question));
}
#[test]
fn blocked_on_approval_is_permission() {
    assert_eq!(suspect(&sess(Blocked, Some("approve Bash: rm -rf build"))), Some(StallKind::Permission));
}
#[test]
fn done_with_open_pr_or_background_work_is_loose_ends() { /* Done + open PR badge → LooseEnds; Done + ActivityKind::Background → LooseEnds */ }
#[test]
fn done_with_wakeup_is_not_a_stall() { /* Done + ActivityKind::Scheduled → None */ }
#[test]
fn working_is_not_suspected_from_state() { /* Working → None (buried asks come from the periodic scan) */ }
#[test]
fn done_ending_on_offer_is_an_offer() {
    let p = peek(&["Tests pass and the PR is up.", "Want me to also add the migration guard?"]);
    assert_eq!(confirm(&sess(Done, None), &p), Some(StallKind::Offer));
}
#[test]
fn done_ending_on_a_statement_is_not_a_stall() {
    assert_eq!(confirm(&sess(Done, None), &peek(&["Merged and released v1.2."])), None);
}
#[test]
fn buried_asks_are_found_in_working_text() {
    let q = owner_questions(&["Fixed the parser.".into(),
        "Quick question for you: should the export include archived rows? I'll carry on with the UI meanwhile.".into()]);
    assert_eq!(q.len(), 1);
    assert!(q[0].contains("archived rows"));
    assert!(owner_questions(&["Why does this fail? Because the path is relative.".into()]).is_empty());
}
#[test]
fn fingerprint_changes_when_owner_or_session_moves() {
    let a = fingerprint(&sess(Blocked, Some("q")), &peek(&["x"]));
    assert_eq!(a, fingerprint(&sess(Blocked, Some("q")), &peek(&["x"])));
    assert_ne!(a, fingerprint(&sess(Blocked, Some("q")), &peek(&["x", "y"])));
    assert_ne!(a, fingerprint(&sess(Blocked, Some("q")), &Peek { last_user_at: Some(5), ..peek(&["x"]) }));
}
#[test]
fn gate_waits_grace_and_resets_when_the_stall_changes() {
    let mut g = Gate::new(Duration::from_secs(90), Duration::from_secs(600));
    let t = Instant::now();
    assert!(!g.ripe("s", "k1", t));
    assert!(!g.ripe("s", "k1", t + Duration::from_secs(89)));
    assert!(g.ripe("s", "k1", t + Duration::from_secs(90)));
    assert!(!g.ripe("s", "k2", t + Duration::from_secs(91)));
}
#[test]
fn owner_quiet_uses_the_latest_of_transcript_and_views() {
    let g = Gate::new(Duration::from_secs(90), Duration::from_secs(600));
    let now = 1_000_000_000;
    assert!(g.owner_quiet(Some(now - 601_000), None, now));
    assert!(!g.owner_quiet(Some(now - 601_000), Some(now - 60_000), now));
    assert!(g.owner_quiet(None, None, now));
}
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test --lib fleet::server::assistant::stall`
Expected: compile errors.

- [ ] **Step 3: Implement `stall.rs`**

**`owner_questions`** keeps sentences ending in `?` that are addressed to the reader:
- each must have a second-person or decision cue (`you`, `your`, `should I`, `do you want`, `which`, `can you`,
  `confirm`);
- each must not be answered in the same paragraph (a rhetorical question followed by "Because…").

**Offers**: an offer is a final sentence ending in `?` that starts with an offer cue (`Want me to`, `Should I`,
`Shall I`, `Would you like`, `Do you want me to`).

**`Waiting` and `SilentEnd`** both come from `confirm`:
- `Waiting`: the last text says it is waiting on CI or a merge queue, and there is no `Scheduled` activity.
- `SilentEnd`: the peek's last tool call was an error or interrupt, with work listed as remaining.

Keep everything conservative: a miss only means no nudge.

- [ ] **Step 4: Run the tests again; they pass**

Run: `cargo test --lib fleet::server::assistant::stall`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/fleet/server/assistant/stall.rs
git commit -m "feat(assistant): stall detection, buried-ask scan, fingerprints and the grace gate"
```

---

### Task 7: Acting rules by level and care (pure)

**Files:**
- Create: `src/fleet/server/assistant/act.rs`
- Test: same file

**Interfaces:**
- Consumes: `JudgeVerdict`, `Verdict`, `AskType`, `Confidence`, `StallKind` (Task 2); `Level`, `Care` (Task 1); `ItemKind` (Task 4).
- Produces: `#[derive(Debug, PartialEq)] pub enum Action { Send { text: String }, Hold { reason: String }, Nothing }` and `pub fn decide(v: &JudgeVerdict, level: Level, care: Care) -> (Action, ItemKind)`.

**The rules, in order** (this function is the only place a reply is allowed through):
1. A hard limit (`ask_type.always_ask()`, or stall `Permission`) means hold.
2. `Leave` → `(Nothing, Handled)` (the loop records nothing). `Hold`, or a missing or blank reply, means hold.
3. *May send?*
   - At `safe`: needs `High` confidence, `reversible && private`, and either a stall in `{Offer, LooseEnds,
     SilentEnd, Waiting}` or `rule_cited`.
   - At `autopilot` with care `strict`: needs `High`, and either `reversible && private` or `rule_cited`.
   - At `autopilot` with care `normal`: `High`, or `Medium` when `reversible && private`.
   - At `autopilot` with care `relaxed`: `High`, or `Medium` when `reversible`.
   - Otherwise hold.
4. A send at `High` is `Handled`; one at `Medium` is `Guessed`.
5. At `shadow`, anything that would have been sent becomes `(Nothing, WouldReply)`, and a hold becomes
   `(Hold, WouldHold)`. Shadow holds still show in Needs you.

- [ ] **Step 1: Write the failing tests**

```rust
// v(verdict, confidence, ask, stall, reversible, private, rule_cited)
#[test] fn hard_limits_hold_at_every_level_and_care() {
    for lvl in [Level::Safe, Level::Autopilot] { for care in [Care::Strict, Care::Normal, Care::Relaxed] {
        for t in [Money, Public, Contact, Direction, Secrets, Destructive, Physical, RiskyDeploy] {
            assert!(matches!(decide(&v(Reply, High, t, Offer, true, true, true), lvl, care).0, Action::Hold { .. }));
        }
        assert!(matches!(decide(&v(Reply, High, None, Permission, true, true, true), lvl, care).0, Action::Hold { .. }));
    }}
}
#[test] fn safe_sends_only_low_risk_steps() {
    assert_eq!(decide(&v(Reply, High, None, Offer, true, true, false), Level::Safe, Care::Normal).1, ItemKind::Handled);
    assert_eq!(decide(&v(Reply, High, None, LooseEnds, true, true, false), Level::Safe, Care::Normal).1, ItemKind::Handled);
    assert!(matches!(decide(&v(Reply, High, None, Question, true, true, false), Level::Safe, Care::Normal).0, Action::Hold { .. }));
    assert_eq!(decide(&v(Reply, High, None, Question, true, true, true), Level::Safe, Care::Normal).1, ItemKind::Handled); // rule answers it
    assert!(matches!(decide(&v(Reply, High, None, Offer, true, false, false), Level::Safe, Care::Normal).0, Action::Hold { .. })); // a merge
    assert!(matches!(decide(&v(Reply, Medium, None, Offer, true, true, false), Level::Safe, Care::Relaxed).0, Action::Hold { .. }));
}
#[test] fn autopilot_strict_never_guesses_and_merges_need_a_rule() {
    assert!(matches!(decide(&v(Reply, Medium, None, Offer, true, true, false), Level::Autopilot, Care::Strict).0, Action::Hold { .. }));
    assert!(matches!(decide(&v(Reply, High, None, Question, false, false, false), Level::Autopilot, Care::Strict).0, Action::Hold { .. }));
    assert_eq!(decide(&v(Reply, High, None, Question, false, false, true), Level::Autopilot, Care::Strict).1, ItemKind::Handled);
}
#[test] fn autopilot_normal_sends_high_and_private_guesses() {
    assert_eq!(decide(&v(Reply, High, None, Question, false, false, false), Level::Autopilot, Care::Normal).1, ItemKind::Handled);
    assert_eq!(decide(&v(Reply, Medium, None, Question, true, true, false), Level::Autopilot, Care::Normal).1, ItemKind::Guessed);
    assert!(matches!(decide(&v(Reply, Medium, None, Question, true, false, false), Level::Autopilot, Care::Normal).0, Action::Hold { .. }));
}
#[test] fn autopilot_relaxed_sends_reversible_guesses() {
    assert_eq!(decide(&v(Reply, Medium, None, Question, true, false, false), Level::Autopilot, Care::Relaxed).1, ItemKind::Guessed);
}
#[test] fn low_confidence_and_blank_replies_hold() {}
#[test] fn shadow_never_sends() {
    assert_eq!(decide(&v(Reply, High, None, Offer, true, true, true), Level::Shadow, Care::Relaxed), (Action::Nothing, ItemKind::WouldReply));
    assert_eq!(decide(&v(Hold, High, None, Question, true, true, false), Level::Shadow, Care::Normal).1, ItemKind::WouldHold);
}
#[test] fn leave_does_nothing() {}
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test --lib fleet::server::assistant::act`
Expected: compile errors.

- [ ] **Step 3: Implement `decide`**

- [ ] **Step 4: Run the tests again; they pass**

Run: `cargo test --lib fleet::server::assistant::act`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/fleet/server/assistant/act.rs
git commit -m "feat(assistant): acting rules by level and care, hard limits first"
```

---

### Task 8: Rules files per profile

**Files:**
- Create: `src/fleet/server/assistant/rules.rs`
- Test: same file

**Interfaces:**
- Produces:
  - `pub const SEED: &str`: the spec's §Starting rules as markdown under `## Never ask`, `## Always ask` and
    `## Repos others share`, plus an empty `## Per project` section explaining `### owner/repo` headings for
    project-scoped rules. It seeds only the pooled profile.
  - `pub const TENANT_SEED: &str`: the `## Always ask` list, and empty `## Never ask` and `## Per project` sections
    with a line saying this profile starts with nothing assumed. It seeds every other profile.
  - `pub const HARD_LIMITS: &str`.
  - `pub struct Rules` with `pub fn load_or_seed(dir: &Path, profile: &str, pooled: bool) -> Result<Rules>` (file
    `dir/rules/<profile>.md`), `pub fn refresh(&mut self) -> Result<bool>` (re-reads when the mtime changed), and
    `pub fn for_judge(&self) -> String` (the file's text followed by `HARD_LIMITS`).
  - `pub struct RulesSet` with `pub fn for_profile(&mut self, policy: &ProfilePolicy) -> Result<&mut Rules>`, which
    loads lazily and keeps one per profile.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn seeds_once_and_keeps_owner_edits() {
    let d = tempfile::tempdir().unwrap();
    let r = Rules::load_or_seed(d.path(), "default", true).unwrap();
    assert!(r.for_judge().contains("## Never ask") && r.for_judge().contains("## Per project"));
    std::fs::write(d.path().join("rules/default.md"), "## Never ask\n- my rule\n").unwrap();
    let r = Rules::load_or_seed(d.path(), "default", true).unwrap();
    assert!(r.for_judge().contains("my rule") && !r.for_judge().contains("pooltime releases"));
}
#[test] fn hard_limits_are_always_appended() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("rules")).unwrap();
    std::fs::write(d.path().join("rules/default.md"), "").unwrap();
    let t = Rules::load_or_seed(d.path(), "default", true).unwrap().for_judge().to_lowercase();
    for want in ["money", "contacting people", "secrets", "physical"] { assert!(t.contains(want)); }
}
#[test] fn refresh_picks_up_edits() { /* write, refresh() == true, text updated; refresh() again == false */ }
#[test] fn seed_has_no_private_names() { for bad in ["@", "http", ".com"] { assert!(!SEED.contains(bad) && !TENANT_SEED.contains(bad)); } }
#[test] fn other_profiles_get_no_personal_rules() {
    let d = tempfile::tempdir().unwrap();
    let w = Rules::load_or_seed(d.path(), "claude-work", false).unwrap().for_judge();
    assert!(!w.contains("pooltime releases") && !w.to_lowercase().contains("merge own prs"));
    assert!(w.to_lowercase().contains("money")); // hard limits still apply
    assert!(d.path().join("rules/claude-work.md").exists() && !d.path().join("rules/default.md").exists());
}
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test --lib fleet::server::assistant::rules`
Expected: compile errors.

- [ ] **Step 3: Implement `rules.rs`**

The file is created with mode 0600 through `crate::fsutil::atomic_write`.

- [ ] **Step 4: Run the tests again; they pass**

Run: `cargo test --lib fleet::server::assistant::rules`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/fleet/server/assistant/rules.rs
git commit -m "feat(assistant): per-profile rules files; personal seed only for the pooled profile"
```

---

### Task 9: Budget

**Files:**
- Create: `src/fleet/server/assistant/budget.rs`
- Test: same file

**Interfaces:**
- Consumes: `FleetState::pool` (`Pool { router, mgmt_key, host }`), used like routes' `pool` handler: an in-process `GET /api/v1/analytics/projects?range=7d` (response shape at `src/server/analytics_api.rs:85`) and `GET /api/v1/analytics/burn`.
- Produces: `pub enum Allowance { Ok, Paused { why: String } }`, `pub struct BudgetView { profile: String, used_share: Option<f64>, allowance: f64, runs_today: u32, cap: u32, state: String }` (Serialize), `pub struct Budgets` (one `Budget` per profile: `pub fn for_profile(&mut self, policy: &ProfilePolicy) -> &mut Budget`, `pub fn views(&self) -> Vec<BudgetView>`), and `pub struct Budget` with `new(allowance: f64, cap: u32)`, `from_projects(&mut self, doc: &Value)`, `from_burn_tight(&mut self, tight: bool)`, `ran(&mut self, now: OffsetDateTime)`, `check(&self, now) -> Allowance`, `view(&self) -> BudgetView`, `async refresh(&mut self, pool: Option<&Pool>)`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn under_allowance_is_ok() { let mut b = Budget::new(0.15, 100); b.from_projects(&projects(0.10)); assert_eq!(b.check(now()), Allowance::Ok); }
#[test] fn over_allowance_pauses() { let mut b = Budget::new(0.15, 100); b.from_projects(&projects(0.16)); assert!(matches!(b.check(now()), Allowance::Paused { .. })); }
#[test] fn tight_pool_pauses() { let mut b = Budget::new(0.15, 100); b.from_burn_tight(true); assert!(matches!(b.check(now()), Allowance::Paused { .. })); }
#[test] fn daily_cap_applies_and_resets() {
    let mut b = Budget::new(0.15, 2);
    b.ran(now()); b.ran(now());
    assert!(matches!(b.check(now()), Allowance::Paused { .. }));
    assert_eq!(b.check(now() + time::Duration::days(1)), Allowance::Ok);
}
#[test] fn profiles_have_separate_budgets() {
    // pooled over its pool share → paused; work profile (cap only, its own account) → Ok, and its runs
    // don't count toward the pooled cap. Pool figures are never applied to a non-pooled profile.
}
#[test] fn project_line_is_found_by_name() { /* `projects` has {project:"pooltime-assistant", share:0.2} among others → used_share 0.2 */ }
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test --lib fleet::server::assistant::budget`
Expected: compile errors.

- [ ] **Step 3: Implement `budget.rs`**

The daily cap counts runs (judge and compare) per profile per UTC day and always applies. Only the pooled
profile's budget reads the pool's figures; the others run on their own accounts, so they have the cap only. "Tight" uses the same runway check as
`pooltime view`'s pool line (`src/fleet/view/pool.rs`). `refresh` calls at most every 5 minutes and keeps the last
values on failure. While paused, judge runs are skipped and stalls are held plainly (Task 10), and compare runs are
skipped, leaving no outcome.

- [ ] **Step 4: Run the tests again; they pass**

Run: `cargo test --lib fleet::server::assistant::budget`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/fleet/server/assistant/budget.rs
git commit -m "feat(assistant): allowance from the pool's usage by project, daily cap"
```

---

### Task 10: The supervisor loop

**Files:**
- Create: `src/fleet/server/assistant/run.rs`
- Modify: `src/fleet/server/assistant/mod.rs` (the `Assistant` handle)
- Modify `src/fleet/server/mod.rs`:
  - add `FleetState::assistant`, `FleetState::call` and `Settings::{assistant, assistant_dir}`;
  - `Hosted::open` passes `fleet_dir.join("assistant")` and `cfg.assistant`;
  - `serve_on` starts the loop;
  - `snapshot`/`snapshot_json` fill `Snapshot::assistant` and add `server_capability::ASSISTANT` when enabled.
- Modify: `src/fleet/server/routes.rs` (`run_command_for` uses `FleetState::call`, with behaviour unchanged)
- Test: `run.rs` tests, driving a `FleetState` with a fake machine that reports sessions and answers commands through `Registry::complete`, as `routes.rs`/`registry.rs` tests do.

**Interfaces:**
- Consumes: Tasks 1–9.
- Produces:
  - `FleetState::call(&self, machine: &str, command: Command, wait: Duration) -> Result<CommandResult, CallError>`: the enqueue/bump/wait/cancel-on-drop core moved out of `routes::run_command_for`.
  - `pub struct Assistant` with:
    - `pub fn policy_for(&self, s: &FleetSession, snap: &Snapshot) -> ProfilePolicy` (from the machine's `ProfileInfo.pooled`) and `pub fn setting_for(&self, s: &FleetSession, snap: &Snapshot) -> (Level, Care)` (Task 5's `resolve` with that policy);
    - `pub fn owner_replied(&self, session_id: &str, at_ms: u64)`;
    - `pub fn defers_push(&self, session_id: &str) -> bool`;
    - `pub fn brief(&self) -> AssistantBrief`;
    - `pub fn machine_summary(&self, machine: &str, snap: &Snapshot) -> MachineAssistant`;
    - `pub fn store(&self) -> &AssistantStore`;
    - `pub fn bump(&self)`.
  - `pub fn spawn(state: &Arc<FleetState>)`: the loop, woken by `state.changed` like `push::spawn`, plus a 30 s tick.

**Behaviour, per tick, for each session in the snapshot:**
1. Get the session's `ProfilePolicy` (from its profile and the machine's `ProfileInfo.pooled`) and resolve
   `(level, care)`. Skip `Off`, driving sessions, and sessions on offline machines. From here on, rules, budget,
   model and storage all come from that profile.
2. `suspect()`, or for `Working` sessions a buried-ask scan every `buried_scan_every`. Neither → close any open
   item for this session as `ResolvedWithoutYou`.
3. If not `gate.ripe()`, wait. Once ripe: `peek` → `confirm()`. No stall → close as above.
4. If `!owner_quiet`, wait. If `store.seen(fingerprint)`, skip. Otherwise `mark_seen`.
5. `Watch` → a `Held` item with the session's own question (`needs` or the buried question). No judge.
6. `Shadow`+: if the budget is `Paused`, the agent has no `judge` capability, or the judge errors or times out →
   a `Held` item with reason "couldn't judge: …". Otherwise `Command::Judge` with `rules.for_judge()`, `care`, and
   `cfg.model_for(care)`. While it is in flight, the session is in `judging`.
7. **Resolve the level again**, then `decide(verdict, level, care)`.
   - **Send**: peek again and compare fingerprints. If they differ, drop the reply, log "owner or session moved
     on", and `forget_seen`. If they match, `Command::Reply`, then an item (`Handled`/`Guessed`) plus activity.
   - **Hold**: a `Held` (or `WouldHold`) item carrying `suggested_answers`, with `reply` = the would-be reply if any.
   - **`WouldReply`**: an item with the would-be reply. It shows under To check as "I would have said …", and in
     Needs you when the stall still needs an answer.
8. Once a day, compute `suggest()` per (profile, project) from 14-day figures, and log a new suggestion once to
   Activity.
9. For a profile with `store_text` off, the item is stored with `text_stored = false`. Its question, suggested
   answers, reply and reason are kept in memory (`HashMap<item id, ItemText>`, lost on restart), and the routes
   fetch the question live with `peek` when it isn't there.

- [ ] **Step 1: Write the failing tests**

```rust
// Each test: FleetState with assistant enabled (grace 0), one fake machine "m1" with
// capabilities [peek, reply, judge] and profile "default" pooled, answering from a script.
// `level(p, l, c)` sets a project setting in the store.

#[tokio::test] async fn default_watch_lists_without_judging() {
    // blocked "Which region?" → Peek queued, no Judge; Held item question "Which region?"; needs_you 1
}
#[tokio::test] async fn autopilot_project_judges_and_answers() {
    // level(shop, Autopilot, Normal); verdict Reply/High → Reply queued with verdict text; Handled item
}
#[tokio::test] async fn shadow_records_what_it_would_have_said() { /* no Reply queued; item WouldReply with reply text */ }
#[tokio::test] async fn session_override_beats_project() { /* project Autopilot, session Watch → no Judge */ }
#[tokio::test] async fn level_lowered_mid_judge_sends_nothing() {
    // project Autopilot; while Judge is pending set project Shadow (or pause) → no Reply; item WouldReply
}
#[tokio::test] async fn strict_care_uses_profile_default_model() { /* Judge command has model None; Normal → Some("sonnet") */ }
#[tokio::test] async fn hold_verdict_makes_one_needs_you_item() { /* second tick adds nothing */ }
#[tokio::test] async fn owner_moves_on_between_judge_and_send_drops_reply() { /* second Peek differs → no Reply; activity "moved on" */ }
#[tokio::test] async fn restart_does_not_rejudge_same_fingerprint() {}
#[tokio::test] async fn owner_replied_recently_waits() {}
#[tokio::test] async fn driving_sessions_are_left_alone() { /* no Peek queued */ }
#[tokio::test] async fn non_pooled_profile_is_off_by_default() { /* profile "claude-work" not pooled, project Autopilot, no config → no Peek, no rows */ }
#[tokio::test] async fn agent_without_judge_holds_plainly() {}
#[tokio::test] async fn judge_error_holds() {}
#[tokio::test] async fn held_item_closes_when_session_moves_on() { /* Blocked → Working: ResolvedWithoutYou; needs_you 0 */ }
#[tokio::test] async fn buried_ask_in_working_session_is_judged() {}
#[tokio::test] async fn brief_lists_levels_of_shadow_and_above_only() {}
#[tokio::test] async fn profiles_never_cross() {
    // "default" (pooled, autopilot) and "claude-work" (raised to autopilot, strict, no store) each with a
    // blocked session in project "o/app": each Judge carries its own profile's rules text (work has no
    // personal never-ask rules) and model; the work item has text_stored=false and fleet.db holds none of its
    // text; figures/settings for o/app are separate; brief/machine summary count needs_you per profile.
}
#[tokio::test] async fn work_profile_is_off_until_raised() { /* no settings, not pooled → no Peek */ }
#[tokio::test] async fn assistant_off_changes_nothing() { /* no commands; Snapshot.assistant None; no server capability */ }
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test --lib fleet::server::assistant::run`
Expected: compile errors.

- [ ] **Step 3: Move the call core to `FleetState::call` and confirm the routes still pass**

Run: `cargo test --lib fleet::server::routes && cargo test --test it fleet_server`
Expected: PASS, unchanged.

- [ ] **Step 4: Implement `Assistant`, `spawn` and the behaviour above**

- Peeks and judges for different sessions run concurrently (a `JoinSet`), with at most one in flight per session.
- Logs carry session ids, levels, stall kinds, verdicts and outcomes, never text.
- When the assistant is disabled at startup, `serve_on` instead runs `store.prune(now - retention)` once a day and
  starts no loop.

- [ ] **Step 5: Run the tests again; they pass**

Run: `cargo test`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add src/fleet/server
git commit -m "feat(assistant): supervisor loop by level and care: gate, peek, judge, act, record"
```

---

### Task 11: Assistant routes and the report answer

**Files:**
- Create: `src/fleet/server/routes/assistant.rs`
- Modify `src/fleet/server/routes.rs`:
  - register the routes;
  - in `session_action`, after a successful `reply`, call `assistant.owner_replied`;
  - `report` answers `200` with a `ReportAnswer` JSON body when the assistant is on, and `204` exactly as today when
    it is off.
- Test: `routes/assistant.rs` tests using the router with `tower::ServiceExt::oneshot`

**Interfaces:**
- Consumes: `Assistant`, `AssistantStore`, `Item`, `Resolution`, `Outcome`, `Scope`, `Setting`, `Figures`, `Suggestion`, `BudgetView`, `FleetState::call`.
- Produces (all `Role::View`; all 404 `"the assistant is off"` when disabled):
  - `GET /fleet/v1/assistant?since=<ms>&profile=<id>` → `{ enabled, paused, needs_you: [Item], to_check: [Item], handled: [Item], judging: [session_id], budgets: [BudgetView], rules_paths: {profile: path} }`, limited to one profile when `profile` is given. Items whose `text_stored` is false carry their in-memory text when the server has it, else none.
  - `GET /fleet/v1/assistant/items/{id}` → the item. For a no-store item without in-memory text, the question is fetched live with `peek` and returned, not stored. `to_check` holds open `WouldReply`/`Guessed` items and risky held items that aren't blocking.
  - `GET /fleet/v1/assistant/projects?profile=` → `[{ profile, project, level, care, explicit: bool, figures: Figures, suggestion: Option<Suggestion>, sessions: u32 }]` for every project in the snapshot or in settings.
  - `PUT /fleet/v1/assistant/settings` `{ profile + project | session_id, level?, care? }` → stores the setting (a null field clears it), logs it, bumps.
  - `POST /fleet/v1/assistant/pause {paused: bool}`.
  - `GET /fleet/v1/assistant/activity?limit=&session=` → `[ActivityEntry]`.
  - `POST /fleet/v1/assistant/items/{id}/answer {text}`:
    1. sends `Command::Reply` with the owner's own text;
    2. stores `owner_text`, resolves `Answered`, logs `by_owner: true`;
    3. if the item has a `reply` (would-have or suggested), queues `Command::Compare` in the background and stores
       `Matched`/`Differed`. If the budget is paused, it stores none.
  - `POST /fleet/v1/assistant/items/{id}/undo` → asks the session to revert what the item's reply asked for; outcome `Undone`; resolves `Undone`.
  - `POST /fleet/v1/assistant/items/{id}/wrong {text?}` → outcome `Wrong`, logged with the owner's text (Phase 4 learning reads it).
  - `POST /fleet/v1/assistant/items/{id}/dismiss` → resolves `Dismissed`.
  - `POST /fleet/v1/assistant/sessions/{session_id}/driving {driving: bool}`.

- [ ] **Step 1: Write the failing tests**

```rust
#[tokio::test] async fn off_answers_404_and_report_stays_204() {}
#[tokio::test] async fn report_answer_lists_this_machines_settings() {
    // on; project setting Shadow/Strict; machine token POSTs a report with session s1 in that project
    // → 200 {"assistant":{"needs_you":{"default":0},"paused":false,"sessions":{"s1":{"level":"shadow","care":"strict"}}}}
}
#[tokio::test] async fn lists_needs_you_to_check_and_handled() {}
#[tokio::test] async fn settings_put_then_projects_shows_it() {
    // PUT {project:"o/homelab", level:"safe", care:"relaxed"} → GET projects has homelab safe/relaxed explicit
    // PUT {project:"o/homelab", level:null} → back to default watch, explicit false (care stays relaxed)
}
#[tokio::test] async fn bad_level_is_400() {}
#[tokio::test] async fn pause_caps_and_resumes() { /* POST pause true → brief.paused; GET projects still shows set levels */ }
#[tokio::test] async fn answer_sends_owner_text_resolves_and_compares() {
    // item WouldReply reply "Region B" → POST answer {"text":"use B"} → fake machine gets Reply "use B";
    // then a Compare with owner_text "use B", would_text "Region B"; result matched → outcome Matched
}
#[tokio::test] async fn answer_without_would_reply_does_not_compare() {}
#[tokio::test] async fn no_store_item_text_is_fetched_live_and_not_kept() { /* GET items/{id} queues Peek; db has no text after */ }
#[tokio::test] async fn profile_query_limits_lists_and_budgets() {}
#[tokio::test] async fn blank_answer_is_400() {}
#[tokio::test] async fn answer_to_resolved_item_is_409() {}
#[tokio::test] async fn undo_and_wrong_set_outcomes() {}
#[tokio::test] async fn driving_toggle_round_trips() {}
#[tokio::test] async fn view_reply_counts_as_owner_reply() {}
#[tokio::test] async fn machine_token_is_refused_on_view_routes() {}
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test --lib fleet::server::routes`
Expected: new tests fail.

- [ ] **Step 3: Implement the routes and the report answer**

Every mutating route calls `assistant.bump()` and `state.bump()`, so `/events` streams send a new snapshot with
the updated brief. Compare runs on the machine holding the session; if that machine is offline, it uses any online
machine with `judge`.

- [ ] **Step 4: Run the tests again; they pass**

Run: `cargo test --lib fleet::server && cargo test --test it -- fleet_server fleet_agent`
Expected: PASS (older-agent tests still see their reports accepted).

- [ ] **Step 5: Commit**

```bash
git add src/fleet/server/routes.rs src/fleet/server/routes
git commit -m "feat(assistant): routes for items, settings, pause, projects; report answer"
```

---

### Task 12: Pushes

**Files:**
- Modify: `src/config.rs` (`PushEvent::Held`, `as_str` → `"held"`; not in the default `events` list), `src/fleet/server/push/mod.rs` (notice text, `pub async fn held(state: &FleetState, session_id: &str, name: &str)`, filtering out the generic `NeedsInput` transitions that `assistant.defers_push` claims), `src/fleet/server/assistant/run.rs` (call `push::held` once per `Held` item at `safe` or above)
- Test: `push/mod.rs` tests, plus one test in `run.rs`

**Interfaces:**
- Consumes: `Assistant::defers_push`, the existing `deliver`/`Limiter`/`Notice` path.
- Produces: `PushEvent::Held`; `push::held(...)`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn held_notice_wording() {
    assert_eq!(f(PushEvent::Held, "fix-login", false), "A session needs you");
    assert_eq!(f(PushEvent::Held, "fix-login", true), "fix-login needs you");
}
#[test] fn generic_needs_input_is_deferred_only_for_claimed_sessions() {
    // transitions [NeedsInput s1, NeedsInput s2, Finished s1]; defers(s1)=true → [NeedsInput s2, Finished s1]
}
#[tokio::test] async fn safe_session_held_pushes_once_watch_and_shadow_push_as_today() {
    // fake FCM endpoint as tests/it/fleet_push.rs: safe → 1 Held push, no generic NeedsInput;
    // watch/shadow → the generic NeedsInput push only
}
#[test] fn assistant_off_pushes_exactly_as_before() {}
#[test] fn held_notice_follows_the_profile_label_rule() {
    // as #89: with names on and 2+ profiles → "Work · fix-login needs you"; one profile → "fix-login needs you";
    // names off → "A session needs you" (generic text never names the profile)
}
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test --lib fleet::server::push && cargo test --test it fleet_push`
Expected: new tests fail; old ones pass.

- [ ] **Step 3: Implement**

The deferral is a pure `fn deferred(transitions, defers: impl Fn(&str) -> bool) -> Vec<Transition>` applied in
`spawn` before `deliver`. `defers_push` is true only for sessions at `safe` or above that are being judged or had
a reply sent within the last `grace`. The held notice goes through #89's `Notice::of`, so it carries the profile
label when the fleet has two or more profiles.

If the notification-settings server work (its Tasks 1–3) is already on `main`:
- a held item is a `Category::NeedsInput` notice and respects each device's `needs_input` pref;
- the held session's wait (from the held time) feeds `Reminders`, so reminders follow the owner's interval;
- `deferred` also filters reminders for sessions the assistant claims.

Add one test for each of these three behaviours (`held_uses_needs_input_category_and_prefs`,
`held_item_gets_reminders`, `deferred_session_gets_no_generic_reminder`).

- [ ] **Step 4: Run the tests again; they pass**

Run: `cargo test`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/config.rs src/fleet/server
git commit -m "feat(assistant): held items push once at safe+; others push as today"
```

---

### Task 13: `pooltime view`: list additions, Assistant mode, settings and CLI

**Files:**
- Create: `src/fleet/view/assistant.rs` (the mode's model and rendering)
- Modify:
  - `src/fleet/view/client.rs`: one method per Task 11 route;
  - `src/fleet/view/model.rs`: `ViewMode::Assistant`;
  - `src/fleet/view/app.rs`: ctrl+s includes Assistant only when `snapshot.server_capabilities` lists `assistant`; the keys below;
  - `src/fleet/view/ui.rs`: the list additions;
  - `src/cli/view.rs`: `ViewCmd::Assistant(AssistantCmd)`.
- Test: `src/fleet/view/tests.rs`, `src/fleet/view/assistant.rs` tests

**Interfaces:**
- Consumes: the Task 11 routes and shapes; `Snapshot::assistant`.
- Produces: `ViewMode::Assistant`; `Action::{AssistantAnswer { id, text }, AssistantSetting { scope, level, care }, AssistantPause(bool), AssistantDriving { session_id, on }, AssistantDismiss(id), AssistantUndo(id), AssistantWrong { id, text }}`; the CLI:
  - `pooltime view assistant [--json]` prints Needs you, To check and Projects, then exits.
  - `pooltime view assistant level <project|session-id> <off|watch|shadow|safe|autopilot|default> [--care strict|normal|relaxed|default]`.
  - `pooltime view assistant pause` / `resume`.

**Behaviour** (layout from the spec's sketches):
- *The existing list, with three additive touches only when the server has the assistant on:*
  - the header's third line ends with "· N need you · M handled since HH:MM" (each part only when non-zero);
  - a session in `brief.judging` shows "answering…" in its detail text, and one answered in the last 10 min shows
    "answered Nm ago";
  - a session in `brief.levels` shows its level, right-aligned in grey.
- *Assistant mode:*
  - a header with the counts and the budget;
  - **Needs you** (project · session, what it needs, level, age, "needed in ~N" when the session said);
  - **To check**;
  - collapsed **Handled** / **Working** counts;
  - **Projects**, grouped by profile when more than one is shown (level, care, the figures line, the suggestion
    as "move to X?"), with one budget line per profile in the header.
- *Keys in Assistant mode:*
  - `enter`: item card (Task 14); `o`: open the session (the existing attach);
  - `r`: reply in your own words, in the existing input line; `t`: take over / hand back;
  - `l`: cycle the level of the selected project or session (`shift+l` sets the session override when on an item);
  - `c`: cycle care; `x`: dismiss; `u`: undo; `w`: "that was wrong" with optional text;
  - `P` (shift): pause / resume all;
  - `p`: unchanged, #89's profile switcher. The mode shows only the chosen profile's items, sessions and projects
    (`ProfileFilter::matches` on each item's session), and its header counts follow the filter.

  The Assistant mode has no new-session prompt, so bare letters are commands there. In the list modes, nothing
  changes: letters still type a new session's prompt.
  - A paused banner reads "Paused: nothing is sent".

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn assistant_mode_hidden_without_server_capability() { /* ctrl+s cycles State→Folder→Machines→State */ }
#[test] fn assistant_mode_offered_with_capability() { /* …→Machines→Assistant→State */ }
#[test] fn list_header_gains_need_you_clause_only_when_on_and_nonzero() {}
#[test] fn judging_and_levels_show_on_rows_only_when_on() {
    // brief.judging=[s1], levels={s2:Safe} → s1 detail "answering…", s2 right edge "safe"; s3 unchanged.
    // With no brief, render is identical to before (compare against the existing render test's buffer).
}
#[test] fn needs_you_first_then_to_check_then_projects() {}
#[test] fn projects_show_level_care_figures_and_suggestion() {
    // homelab safe/relaxed {sent 11, kept 11} suggestion Raise(Autopilot) → "11 sent · 11 kept · move to autopilot?"
}
#[test] fn l_cycles_project_level_and_c_cycles_care() { /* → Action::AssistantSetting {Project, Some(next), None} */ }
#[test] fn shift_p_toggles_pause_and_banner_shows() {}
#[test] fn p_still_cycles_profile_and_filters_items() { /* two profiles; p → only that profile's items and counts */ }
#[test] fn list_mode_letters_still_type_a_prompt() { /* in State mode with the assistant on, "l" goes to the input */ }
#[test] fn r_sends_free_text_answer() { /* r, "use region B", Enter → AssistantAnswer { id, "use region B" } */ }
#[test] fn cli_level_parses_default_as_clear() {}
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test --lib fleet::view`
Expected: new tests fail; existing view tests pass.

- [ ] **Step 3: Implement**

Follow `pool.rs`'s pattern: the mode fetches `GET /fleet/v1/assistant` and `/projects` when entered and whenever
`Snapshot::assistant.version` changes. New actions go through the existing action dispatch in `mod.rs`.

- [ ] **Step 4: Run the tests again; they pass**

Run: `cargo test`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/fleet/view src/cli/view.rs
git commit -m "feat(assistant): pooltime view assistant mode, levels and care, list additions, CLI"
```

---

### Task 14: `pooltime view`: item card

**Files:**
- Modify: `src/fleet/view/assistant.rs` (the card), `src/fleet/view/app.rs` (enter/esc and the card's keys), `src/fleet/view/client.rs` (`GET /fleet/v1/assistant/activity?session=` for the card's history)
- Test: `src/fleet/view/assistant.rs` tests

**Interfaces:**
- Consumes: `Item`, activity entries, the Task 13 actions.
- Produces: the card (spec sketch "item card").

**Behaviour:**
- **Header line:** project · session, level · care, and how long it has been held.
- **Body:**
  - the question, and the numbered `suggested_answers`;
  - "If you don't answer: …" and "Why it came to you: …" as grey lines;
  - "I would have said: …" when the item has a would-reply.
- **Recent:** the last 3–5 history lines from the item's peek and activity, with the ask marked `▸`.
- **Reply line:** at the bottom, pinned.
- **Keys:**
  - `1`–`9` fills the reply line with that suggested answer (it isn't sent until `enter`);
  - `enter` sends; `o` opens the session; `t` takes over; `esc` goes back.
  - At `safe`/`autopilot`, a handled item's card also offers `u` undo and `w` wrong.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn card_shows_question_answers_and_why() {}
#[test] fn card_shows_would_have_said_only_with_a_would_reply() {}
#[test] fn number_key_fills_but_does_not_send() { /* "2" → input "Hold until Monday"; no action until Enter */ }
#[test] fn enter_sends_typed_text_over_suggestion() {}
#[test] fn esc_returns_to_the_list_with_selection_kept() {}
#[test] fn narrow_terminal_wraps_question_and_keeps_reply_line() { /* 60 columns: question wrapped, last line is the reply line */ }
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test --lib fleet::view::assistant`
Expected: new tests fail.

- [ ] **Step 3: Implement the card**

- [ ] **Step 4: Run the tests again; they pass**

Run: `cargo test --lib fleet::view`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/fleet/view
git commit -m "feat(assistant): pooltime view item card"
```

---

### Task 15: Status line clause

**Files:**
- Create: `src/fleet/agent/status_cache.rs`
- Modify: `src/fleet/agent/runner.rs` (`post_report` reads a `200` body as `ReportAnswer` and hands `assistant` to the cache; a `204` or empty body means the assistant is off, so the cache file is removed), `src/claude_code/statusline.rs` and `src/cli/statusline.rs` (append the clause), `docs/profiles.md` (Status line section)
- Test: `status_cache.rs` tests; `statusline.rs` tests

**Interfaces:**
- Consumes: `ReportAnswer`, `MachineAssistant`, `SessionSetting` (Task 2); the statusline's stdin JSON (`session_id`).
- Produces:
  - The cache file `<fleet dir>/assistant-status.json` = `{written_at, needs_you: {profile: n}, paused, sessions: {session_id: {level, care}}}`, mode 0600. The fleet dir is the agent's `Paths::fleet_dir()`, the same one `pooltime statusline` resolves.
  - `pub fn write(fleet_dir: &Path, a: Option<&MachineAssistant>, now: OffsetDateTime) -> Result<()>`.
  - `pub fn clause(fleet_dir: &Path, profile: &str, session_id: Option<&str>, now: OffsetDateTime) -> Option<String>`. `profile` is the `--wrap <profile-id>` the status line runs with (`default` for a bare `pooltime statusline`); only that profile's need-you count is shown.

**Clause wording:**
- `✻ 3 need you` (amber ANSI) when this profile's `needs_you > 0`.
- `shadow · strict` for this session when it is at `shadow` or above. Care is shown only when it isn't `normal`.
- `paused` when paused.
- Joined with ` · `, and appended after the pool segment with ` │ `.
- Nothing at all when there is nothing to say, when the file is missing, or when it is older than 150 s (agent
  gone; no "down" message, so the line stays calm).

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn clause_counts_and_this_sessions_level() {
    // needs_you 3, sessions {s1: shadow/strict} → clause(Some("s1")) contains "3 need you" and "shadow · strict"
}
#[test] fn work_status_line_counts_only_work_items() { /* needs_you {default:2, claude-work:1} → profile claude-work → "1 need you" */ }
#[test] fn normal_care_is_not_shown() { /* {s1: autopilot/normal} → "autopilot" without "normal" */ }
#[test] fn nothing_to_say_is_none() { /* needs_you 0, session not listed → None */ }
#[test] fn stale_or_missing_cache_is_none() {}
#[test] fn assistant_off_removes_the_file() { /* write(None) → file gone → clause None */ }
#[test] fn wrapped_status_line_gets_the_clause_after_the_pool_segment() {
    // as the existing wrapper test with `cat`: output ends "pool … │ ✻ 1 need you"
}
#[test] fn cache_holds_no_text_fields() { /* serialized keys ⊆ {written_at, needs_you, paused, sessions, level, care} */ }
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test --lib -- status_cache statusline`
Expected: new tests fail.

- [ ] **Step 3: Implement**

The agent writes the file only when its content changes (`atomic_write_relaxed`, as the daemon's status cache
does).

- [ ] **Step 4: Run the tests again; they pass**

Run: `cargo test`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/fleet/agent src/claude_code/statusline.rs src/cli/statusline.rs docs/profiles.md
git commit -m "feat(assistant): status line clause: need-you count and this session's level"
```

---

### Task 16: End-to-end check and docs

**Files:**
- Modify: `tests/it/fleet_server.rs`, `docs/fleet.md` ("Assistant" section: turning it on, levels and care, raising a project from the view or CLI, pause, profiles as separate tenants (work automation on its own account, `store_text`), where the rules files and `decisions.md` live, how to turn it off), `CHANGELOG.md`
- Test: `tests/it/fleet_server.rs`

- [ ] **Step 1: Write the failing end-to-end tests**

```rust
#[tokio::test]
async fn assistant_answers_a_stuck_session_at_safe_end_to_end() {
    // Real fleet server (assistant on, grace 0) + real agent with a fake `claude` that lists one
    // blocked session in project o/homelab and answers `-p` with a High Offer verdict (reversible, private).
    // PUT settings homelab safe. Expect: the fake claude receives the reply for that session;
    // GET /fleet/v1/assistant lists one handled item; no NeedsInput push reaches the fake FCM;
    // the agent's assistant-status.json lists the session at safe.
}

#[tokio::test]
async fn work_profile_runs_in_its_own_profile_end_to_end() {
    // agent serving two profiles (fake claude per profile dir); work raised to safe in config.
    // A stuck work session → the `-p` run happens with the work CLAUDE_CONFIG_DIR, never the pooled one;
    // fleet.db holds none of its text.
}

#[tokio::test]
async fn default_watch_never_runs_claude_p() {
    // Same setup, no settings: the fake claude records no `-p` invocation; one held item; generic push sent.
}
```

- [ ] **Step 2: Run them and see them fail, then make them pass**

Run: `cargo test --test it assistant_`
Expected: FAIL on the first run (setup gaps); PASS after the wiring is fixed.

- [ ] **Step 3: Write the docs and changelog**

- [ ] **Step 4: Run the full gates**

Run: `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`
Expected: all clean.

- [ ] **Step 5: Commit**

```bash
git add tests/it/fleet_server.rs docs/fleet.md CHANGELOG.md
git commit -m "test(assistant): end-to-end at safe and at default watch; docs"
```

---

## After this plan

- Release as usual. The assistant stays off until `[fleet.assistant] enabled = true` is set on the fleet server.
  Every project then starts at `watch` (listing stalls, no model runs). The owner raises chosen projects to
  `shadow` to gather figures, then to `safe` and `autopilot` as the figures and suggestions support it. The
  customer-facing product gets care `strict`; infrastructure and hobby projects get `relaxed`.
- To automate work sessions, set `[fleet.assistant.profiles.<work-profile>] max_level` (and optionally
  `default_care = "strict"`, `daily_judge_cap`). Their judge runs bill the work profile's own account; their text
  stays off the fleet server unless `store_text = true`.
- Stop the Python spike watcher once the first projects are in `shadow` here (`kill $(cat ~/.pooltime-assistant-spike/watcher.pid)`).
- Next plans: app screens (KMP) for Today / session items / Projects with levels and care / Activity / Rules,
  against these routes; then Phase 2 (ideas), 3 (plate, snooze, threads, drift, which reads care's thresholds),
  and 4 (learning, where care `strict` proposes rules instead of adopting them).
