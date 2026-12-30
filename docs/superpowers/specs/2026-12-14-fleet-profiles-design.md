# Claude profiles in the fleet

Status: approved 2026-12-14 (profiles as a fleet concept), with the isolation section below. First of five follow-ups:
profiles → Herdr-hosted sessions → app UX round → state explain/resync → SSH machine onboarding.

## Intent

Many people run more than one Claude Code profile on the same machine: a personal one and a work
one, each a settings directory (`~/.claude-personal`, `~/.claude-work`) chosen by
`CLAUDE_CONFIG_DIR`, often set per folder by direnv. Today a fleet agent serves exactly one profile
(`AgentConfig.claude_config_dir`), so the sessions of every other profile are invisible to
`pooltime view` and the phone app.

The owner wants one place to see and drive every session on their machines, with the profile as a
first-class choice:

- `pooltime view` follows its environment like `claude` does: started where direnv sets
  `CLAUDE_CONFIG_DIR=~/.claude-work`, it shows the work profile and starts new sessions there;
  started under the personal profile, it shows that one (and the pool line, since that profile
  uses the pool).
- The phone has no direnv, so it gets a profile switcher.
- Sessions of every profile are managed the same way (start, reply, stop, rewind), through the same
  fleet server and phone. This is a deliberate decision: the content of every served profile passes
  through the owner's fleet server and phone.

## Goals

- One agent serves several profiles on its machine; each session carries its profile.
- Every session command (reply, stop, remove, pin, rename, order, rewind, peek, transcript, files)
  acts in the session's own profile, with no profile argument needed from views.
- Starting a session takes a profile (optional; the agent's default when absent).
- `pooltime view` shows the profile named by `CLAUDE_CONFIG_DIR` in its environment, can switch,
  and can show all.
- The phone app: a profile switcher with counts; a "needs you" badge that counts every profile;
  rows tagged by profile when more than one is shown; new sessions in the chosen profile;
  notifications name the profile.
- Additive protocol: old agents, servers, views and apps keep working with new ones.

## Non-goals

- Sessions inside Herdr panes, or any interactive session (next project; the agent keeps skipping
  `kind == "interactive"` rows for now).
- Claude cloud / remote-environment sessions (no documented way to list or read them).
- Per-profile access control (a view token sees every profile of every machine, as today).
- Changing which profiles use the pool (`pooltime connect` stays the way to do that).

## Anti-goals

- A profile's session hidden from the needs-you badge or notifications because another profile is
  selected.
- A command acting in the wrong profile (a reply typed for a work session landing in a personal
  one). Routing must fail closed: an unknown session id is an error, never "try the default".
- Writing to a non-default profile. The agent already writes into the profile it serves today
  (the `[share]` loop's symlinks and settings sync, `missing_plugins` installs, and the gateway env
  `join` writes into `settings.json`); with several profiles those writes stay with the **default**
  profile only. Every other profile is only read and driven through its own Claude daemon.

## Approaches considered

1. **Profiles as a fleet concept (chosen).** The profile is a property of each session; one agent
   lists every configured profile and routes commands by session. Views filter by profile. Scales to
   remote and Herdr sessions later (they belong to a profile too).
2. **One agent per profile, each its own machine** (`laptop`, `laptop-work`). Nearly no code, works
   today with a second `POOLTIME_HOME`, but profiles look like machines, a view can't follow
   `CLAUDE_CONFIG_DIR` without a machine-name convention, and machine-level things (load, repos,
   updates) are duplicated.
3. **Leave the other profiles to another tool.** Nothing to build; the owner manages two apps.

The owner picked 1 after a proof of concept (branch `poc/profiles-herdr`, not for merge) showed:
one Claude daemon per config dir (control socket under `/tmp/cc-daemon-<uid>/<first 8 hex of
sha256(abs dir)>/`, which `reply::control_socket` already computes); transcripts per profile under
`<dir>/projects/`; session ids are UUIDs and did not overlap across profiles; and an old server
already passes an unknown `SessionInfo` field through to views (`#[serde(flatten)] extra`).

## Design

### Profile identity

Reuse the ids `pooltime connect` already uses (`docs/profiles.md`, `claude_code::profile`): the
settings directory's basename without leading dots, `default` for `~/.claude`. So
`~/.claude-personal` is `claude-personal`, `~/.claude-work` is `claude-work`.

A display label is derived from the id: `default` → "Default", otherwise strip a leading `claude-`
and capitalise ("Personal", "Work"). The agent config can override a label.

Profiles with the same id on different machines are the same profile for filtering (a switcher
entry "Work" covers the work profile on every machine).

### Agent

Config (`agent.toml`), additive:

```toml
# Profiles this agent serves; the first is the default for new sessions.
claude_profiles = ["~/.claude-personal", "~/.claude-work"]
[profile_labels]          # optional
claude-work = "Work"
```

- Absent `claude_profiles`: the agent serves the one profile it serves today
  (`claude_config_dir`, else the environment's, else `~/.claude`). Existing installs don't change.
- `pooltime agent setup` lists the profiles found (`~/.claude*` with a `settings.json`, as
  `connect` does) and lets the user pick; `--profile DIR` (repeatable) for scripts.
- A profile directory that doesn't exist is reported as missing, not fatal.
- Writers stay on the default profile: the `[share]` loop (`share.rs`), `missing_plugins`, and
  `join`'s `setup_claude_env` act on the default profile exactly as today and never on the others.
- The configured `claude` command: a leading `env CLAUDE_CONFIG_DIR=…` prefix is replaced per
  profile (each profile's commands run with its own dir). A command that pins the dir in a way the
  agent can't rewrite (an opaque wrapper script) is allowed only with a single profile; with more,
  the agent refuses to start and `agent setup` says why. The agent checks this by running the
  command's resolved config dir per profile (`claude agents --json` must list from the expected
  daemon), not by trusting the config.

Runtime:

- One `ClaudeCli` per profile (the POC's `profile_clis()`); listing merges every profile's
  `claude agents --json`, tagging each row with its profile id.
- The agent keeps a session-id → profile map from the latest listing (and from dispatch results).
  Every command carrying a `session_id` resolves its `ClaudeCli` through that map. A session id not
  in the map triggers one fresh listing; still unknown → the command fails ("unknown session").
- Per-profile state: the jobs watcher (one per `jobs/` dir), the transcript and session caches
  (keyed by session id, which is unique), the PR scanner state, the commands/skills scan, Claude
  version, resources and cleanup.
- Attach: the command to attach is built per session (its profile's `CLAUDE_CONFIG_DIR`), not once
  per machine.
- Pool use per profile: `pooled` is true when a profile's `settings.json` `env.ANTHROPIC_BASE_URL`
  is a pooltime endpoint: this machine's pool daemon, or the fleet server's inference gateway the
  agent set at join. The agent records that gateway URL in `agent.toml` at join (new field
  `gateway_url`; older installs fill it on the next join, until then only the local daemon counts).
  Read-only; only that key is read; nothing is logged.

### Protocol (all additive)

- `SessionInfo.profile: Option<String>` (the id), `SessionInfo.profile_label: Option<String>`, and
  `SessionInfo.attach_cmd: Option<String>` (built with the session's profile). Old servers pass
  unknown `SessionInfo` fields through (`#[serde(flatten)] extra`), so these reach views even
  behind an old server; absent from old agents.
- `MachineReport.profiles: Vec<ProfileInfo>`, `ProfileInfo { id, label, default: bool,
  pooled: bool, missing: bool, commands, claude_version }`. The machine-level `commands`,
  `claude_cmd` and `attach_cmd` stay (filled from the default profile) for old views.
- `Command::Dispatch.profile: Option<String>`: absent means the agent's default profile; an id the
  agent doesn't serve is an error.
- Capability string `profiles`: views only offer a profile choice for machines that advertise it.
- No change to session-id commands on the wire.

The server stores and forwards these fields like the others. Its only profile logic is in push
text (below). Note: an old server drops `MachineReport.profiles` (the view-facing `MachineInfo`
has fixed fields), so views must work from the per-session fields alone; `profiles` only adds
labels for profiles with no sessions yet, `pooled` and `missing`.

### `pooltime view`

- Profile filter from the environment: `CLAUDE_CONFIG_DIR` set → that directory's profile id;
  unset → all profiles. (Decision, see below.) Flags: `--profile ID`, `--all-profiles`.
- `p` cycles All → each profile seen in the fleet; the header shows the current one
  ("Work ▾" / "All profiles").
- Sessions from old agents (no profile) show in every filter, marked "?" in All.
- New session: defaults to the filter's profile (All → the machine's default); the new-session
  form shows and can change it for machines with the `profiles` capability.
- The pool line shows only when the current profile is pooled on at least one machine (All:
  always, as today).
- `pooltime view --json` honours the same filter (the POC behaviour).

### Phone app

- Session list top bar: a profile chip ("Personal ▾") opening a sheet: All, then each profile with
  "N need you · M working". The choice is remembered per fleet. Hidden when the fleet has only one
  profile.
- In All, each row gets a small profile tag, only when more than one profile exists.
- The Sessions tab's needs-you badge counts every profile regardless of the filter.
- New session: profile picker defaulting to the current filter (All → machine default).
- Session detail header shows the profile beside the machine.
- Notifications are built on the server (`Notice::of` in `src/fleet/server/push/mod.rs`). When the
  fleet's sessions span more than one profile, the body is prefixed with the session's
  `profile_label` ("Work · repo: asks …"). With `include_names = false` (generic text) no label is
  added.
- Pool tab unchanged (the pool is the server's; it isn't per profile).

### Slack plugin

Cards name the profile when the fleet has more than one (same rule as notifications). No other
change.

## Isolation (owner requirement: nothing bleeds between profiles)

Approved with one emphasis: profiles must not bleed into each other's configs or sessions. Concretely:

- **Every `claude` invocation sets `CLAUDE_CONFIG_DIR` explicitly** to its profile's directory and
  never inherits it from the agent's environment. A per-profile `ClaudeCli` owns that value; no
  code path builds a `claude` command without going through one.
- **Commands route by session, fail closed.** A session id resolves to exactly one profile from
  the latest listing (one re-list on a miss); otherwise the command errors. No command falls back
  to the default profile, and a session id appearing in two profiles' listings is an error that
  is logged and refused (it should never happen with UUIDs).
- **No shared caches or watchers.** Transcript, session, PR, command and file caches are keyed by
  (profile, session id) or held per profile; each profile has its own jobs watcher, daemon socket
  and Claude version.
- **File access follows the session's profile.** `read_file` / `list_files` for a session only use
  that session's folders and its profile's transcript; one profile's transcript is never searched
  for another's session.
- **Writes stay in the default profile** (share loop, plugin installs, join), as above.
- **Dispatch names its profile** (or the default); the agent rejects ids it doesn't serve.
- **Tests prove it:** with two fake profiles in temp dirs (overlapping repo names, same cwd),
  every session command is exercised against each profile and asserted to touch only that
  profile's fake daemon/socket/files; a reply to profile A's session never reaches B's daemon;
  an unknown or duplicated session id is refused; a fake `claude` that records its
  `CLAUDE_CONFIG_DIR` proves the env is always set explicitly.

## Decisions made without the owner (approved with the design)

- **Unset `CLAUDE_CONFIG_DIR` → All, not `default`.** Claude itself would use `~/.claude`, but a
  view started outside any direnv folder showing only that profile would look empty and broken.
  `--profile default` gives the strict behaviour.
- **Same id across machines = same profile** for filtering.
- **Labels derived from ids** ("claude-work" → "Work"), overridable in agent config.
- **Explicit profile list in agent config**, picked at setup, rather than serving every
  `~/.claude*` automatically (some are stale or test profiles).
- **Badge and notifications ignore the filter**, so nothing waiting is hidden.
- **Only the default profile is written to** (sharing, plugin installs, join's gateway env). Your
  skills and settings are not synced into the work profile.
- **Opaque wrapper commands allow one profile**; an `env CLAUDE_CONFIG_DIR=` prefix is rewritten.
- **"Pooled" means any pooltime endpoint** (local daemon or the fleet gateway).
- **No profile label in generic (`include_names = false`) notifications.**

## Constraints

- Tests use temp-dir fake profiles and fake `claude` binaries; no test reads or writes a real
  profile. Development and test runs never write to a real work profile; the shipped agent serves
  whatever profiles its owner configures.
- The repo's CLAUDE.md rule "Never modify the `~/.claude-work` profile" is reworded in the
  implementation PR to say it applies to development and testing, since the product now manages
  that profile at runtime by the owner's choice.
- Gates: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`; mobile:
  `./gradlew :core:testAndroidHostTest :ui:testAndroidHostTest`.
- Never log settings contents; the pooled check reads one key.

## Compatibility (checked by the builder review)

| Agent | Server | View/app | Result |
|---|---|---|---|
| old | any | new | sessions have no profile; shown in every filter; no profile choice for that machine |
| new | old | new | per-session `profile`, `profile_label`, `attach_cmd` pass through; `MachineReport.profiles` is dropped, so the profile list comes from sessions and `pooled`/`missing` are unknown (pool line as today) |
| new | new | old | old views ignore the new fields; dispatch without a profile uses the default |

Attach always uses the session's own `attach_cmd` when present; the machine-level one is the
fallback for old agents.

## Left to the builder

- Exact Rust shape for the profile registry and routing (`SessionHost`-style trait now or later).
- How often to refresh the sid → profile map beyond each listing.
- Sheet and chip styling in the app (follow the current Material 3 components).
- Splitting the work into PRs (suggested: agent + protocol; view; app; docs/setup), each
  shippable on its own.

## Later projects this leaves room for

- Herdr-hosted (interactive) sessions: a second session driver next to the Claude daemon one,
  still keyed by profile; the POC's `poc/herdr_driver.py` shows the socket calls.
- Remote environment sessions: they belong to a profile (the account that started them).
