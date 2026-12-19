# Phone app: see and change a session's model and effort

Status: design, 2026-12-19. Nothing built yet. Task 0 (a spike) settles the facts marked
**verify** before any other task starts.

## Problem

The owner can't see or change which model, or which effort level, a fleet session runs on from the
phone. "Model" is Claude Code's model (`opus`, `sonnet`, `haiku`, `fable`, `opusplan`, the `[1m]`
variants, a full id, or a pool route such as `gpt-6-sol`). "Effort" is Claude Code's reasoning
effort (`low`, `medium`, `high`, `xhigh`, `max`).

## Goals

- Every session shows its model and effort: in the session screen always, in the list when it
  differs from the profile's default.
- Change either for **one session**, from the session screen, in two taps.
- Pick both when starting a new session.
- Clear states: what it runs on now, what it will switch to and when, and why a switch failed.
- Older agents and servers keep working: no control appears unless both ends support it.

## Non-goals

- Changing a profile's default (`model`, `effortLevel` in `settings.json`). That file is shared to
  every machine, so a phone tap must never touch it.
- Fast mode, `opusplan` tuning, thinking budgets, output styles.
- The terminal view (`pooltime view`) and the `fleet_start` MCP tool. Both can use the same
  protocol later.
- Chat tab models (it already has its own picker).

## Part 1: what is possible (facts)

### Seeing the current values

| Source | Model | Effort | Notes |
|---|---|---|---|
| Transcript, newest assistant entry `message.model` | yes: the model that answered (`claude-opus-5-5`) | no | Internal format (code.claude.com/docs/en/sessions.md). Synthetic error entries use `"model":"<synthetic>"` and must be skipped (`src/fleet/claude/api_stall.rs:147`). A pool-mapped request shows the route id: the Codex stream is built with `CodexToAnthropic::new(route_id, …)` (`src/providers/openai/stream.rs:167`, `translate_stream.rs:578`). The agent already reads transcripts but not this field (`src/fleet/claude/transcript.rs`). |
| Job `state.json` `respawnFlags` | the `--model` it was started with (`opus[1m]`, so the 1M choice too) | the `--effort` it was started with | Already parsed for moves: `launch_flags` / `flags_of` (`src/fleet/agent/moves/source.rs:640-682`). |
| Profile `settings.json` | `model` (default for new sessions) | `modelSettings.<model>.effortLevel`, then `effortLevel` (ignored for 5.5-generation models) | `/model` and `/effort` write these (code.claude.com/docs/en/model-config.md, settings-reference.md). |
| `env.CLAUDE_CODE_EFFORT_LEVEL` (settings or the agent's environment) | | overrides everything | Precedence: env > in-session pick > `--effort` > `modelSettings` > `effortLevel` > model default (model-config.md). |
| Status line stdin JSON | `model.id`, `model.display_name` | `effort.level` | Exact and live (statusline.md), and pooltime already wraps the status line and reads `session_id` from that JSON (`src/cli/statusline.rs:87-90`). But it is opt-in (`connect --statusline`) and probably only runs while a session is drawn. Not a primary source. |
| Hooks | `SessionStart` may carry `model`; `PostModelSwitch` has `to_model` | `effort.level` on tool and `Stop` events | Would need hooks installed in every profile. Not in v1. |
| The pool | `journal_requests.model` per request, with a session hash (`src/server/inference.rs:97-110`) | `output_config.effort` is read only for Codex translation (`src/providers/openai/translate_req.rs:46-51`) | Exact, but couples fleet to the pool's journal. A later option. |

So: **the model is observable** (what answered last). **Effort is not observable per turn** from
anything the agent reads today; it is *derived* from the launch flag, env and settings, with the
model's default (medium for the 5.5 generation) last. The app shows where it came from. Task 0
checks whether the transcript records `/model` and `/effort` commands
(`<command-name>/effort</command-name>` with its output) so an in-terminal change is caught too
(**verify**).

### Changing a running session

1. **Type `/model x` / `/effort x` through the reply path.** Replies go to Claude Code's
   background service socket as `{"op":"reply","text":…}`, "the way the agents view's peek box
   sends them" (`src/fleet/claude/reply.rs:1-3`, `send` at 231). Whether a background worker runs a
   slash command from that op is **unverified**. Even if it does, `/model` saves `model` in the
   profile's settings and `/effort` saves `modelSettings.<model>.effortLevel` (model-config.md),
   and the fleet shares `settings.json` to every machine (docs/fleet.md "Shared Claude files").
   One tap would change every new session on every machine. **Rejected for v1.**
2. **Restart the session with new flags (recommended).** pooltime already stops and restarts
   sessions safely: rewind stops, edits and runs `claude respawn <job>` (`src/fleet/claude/rewind.rs:1086-1120`);
   a reply to a stopped session queues `queuedPrompt` and respawns (`src/fleet/claude/actions.rs:404-478`,
   `jobfiles.rs:117-128`); a move resumes with `claude --bg --resume <id> --model --effort`
   (`resume_bg`, `actions.rs:111-167`). `--model` and `--effort` are session-only and never persist
   (cli-reference.md). The agent stops the idle session, rewrites `--model` / `--effort` in
   `respawnFlags` (guarded patch like `queue_prompt`) and respawns it, so later respawns keep the
   choice. **Verify** that `claude respawn` honours an edited `respawnFlags`; if not, use the
   `resume_bg` path, which is proven by moves.
3. **Settings change.** Profile-wide and shared. Rejected (non-goal).

What a restart costs: a few seconds (longer for a long conversation, `RESTART_WAIT`); MCP servers
reconnect; an in-session `/effort` pick is gone (correct: the new flag should win); anything in
flight (subagents, background shells, monitors) would die. Hence the rule:

**Safe point:** the change is applied only when the session is not mid-turn, not waiting on a
question or permission, has no background work (`activity` is not `active`/`background`, see
docs/fleet.md "What a session is doing"), and no move or rewind runs. Until then it stays
*pending* on the agent and is applied at the first safe point. A `scheduled` session (a cron
wake-up pending) is only restarted if Task 0 shows `respawn` keeps its crons (**verify**);
otherwise the control is off for it with a reason. Mid-turn behaviour therefore matches Claude
Code's own: a command typed mid-turn waits for the turn to end (commands.md).

A reply sent while a change is pending and the session is at a safe point goes in as the
restarted session's `queuedPrompt`, so the change "applies to this message". A reply sent mid-turn
is delivered as today; the change waits for the turn to end.

### New sessions

The fleet server already takes `model` on a start (`StartRequest.model`, checked with
`valid_model` and placed only on agents with the `model` capability:
`src/fleet/server/routes.rs:876-940`, `src/fleet/proto.rs:32-34, 1505-1507`), and the agent passes
`--model=` (`dispatch_with_model`, `actions.rs:66-104`). The app never sends it
(`FleetApi.dispatch`, `apps/mobile/core/.../net/FleetApi.kt:237-253`). Effort is missing
everywhere on the start path; add it like `model`.

### Which models to offer

- Claude Code aliases: `default`, `opus`, `opus[1m]`, `sonnet`, `sonnet[1m]`, `haiku`, `fable`,
  `opusplan` (model-config.md), restricted by the profile's `availableModels` setting.
- The pool's routes. The pool lists Claude aliases plus OpenAI routes (`gpt-6-sol`, …) at
  `/v1/models` (`src/server/models_route.rs:28`, `src/models/defaults.rs:78-101`); Claude Code
  can run on any id the pool routes. Family mappings (off by default) can send `opus` to
  `gpt-6-sol` (`defaults.rs:106-120`): the sheet says so.
- The agent can fetch the pool's list itself (it already calls `/v1/models` in
  `src/fleet/agent/doctor.rs:465`). The app's own pool list needs an admin code, so the list must
  come through the snapshot, not from the phone.
- Effort levels per model: 5.5/5 generation, Fable, Opus 4.7/4.8: low to max; Opus/Sonnet 4.6: low,
  medium, high, max; others: none (model-config.md). OpenAI routes: the route's
  `supported_efforts`. An unsupported level falls back to the nearest lower one in Claude Code.

## Part 2: UX

### Where it is seen

1. **Composer chip** (session screen). A chip in the composer's slim row, beside attach and the
   mic, as Chat puts its model there (`ChatScreens.kt:267-294`; `Composer(extra = …)`,
   `Composer.kt:536-560`). It is next to Send because a change applies to what you send next.
   Hidden while a question or plan card replaces the composer.
2. **Details sheet** (the ⓘ sheet, `SessionInfo`, `SessionDetailScreen.kt:544`): a "Model"
   section with the model that answered last, what it was started with, effort and where it comes
   from.
3. **Session list row**: a muted `Pill` (`Common.kt:165`) in the meta row
   (`SessionsScreen.kt:528-541`) only when the model or effort differs from the profile's default
   (`Sonnet`, `Opus · max`). Rows stay compact; the usual case shows nothing.
4. **New session**: a "Model" field among the form's pickers (`NewSessionScreen.kt`).

The top bar is left alone: its subtitle already holds state, machine, profile and folder.

### Chip labels

`<model> · <effort>`, the model as Claude Code names it (`Opus 5.5`, `Sonnet 5.5`, `Haiku 5.5`,
`Fable 5.2`), `1M` added for a `[1m]` start, a pool route by its id (`gpt-6-sol`). The effort is
lower-case as Claude Code writes it. Before the first answer the started-with alias is shown
(`Opus`). A derived effort with no flag behind it is shown plain (no "?"); the sheet explains.

```
Idle, editable                 Pending (working)               Failed
┌───────────────────────────┐  ┌───────────────────────────┐   ┌───────────────────────────┐
│ Reply to fix login…       │  │ Reply to fix login…       │   │ Reply to fix login…       │
│                           │  │                           │   │                           │
│ +  🎤  [Opus 5.5 · high ▾]│  │ +  🎤 [⏱ Sonnet 5.5 · low]│   │ +  🎤 [⚠ Opus 5.5 · high] │
│                     Send  │  │                     Send  │   │                     Send  │
└───────────────────────────┘  └───────────────────────────┘   └───────────────────────────┘
```

Read-only (agent lacks the capability): the chip has no `▾`; tapping opens the details sheet.
No `model` info at all (older agent): no chip.

### Changing: the sheet

Tap the chip: a `ModalBottomSheet` (as Move and Rewind use, `SessionDetailScreen.kt:453-480`),
laid out like `MoveSheetContent` (`Move.kt`): title, one-line explanation, rows.

```
┌─────────────────────────────────────────────┐
│ Model and effort                            │
│ For this session only. Your profile's       │
│ default stays as it is.                     │
│                                             │
│ MODEL                                       │
│ ◉ Opus 5.5                    now           │
│   claude-opus-5-5                           │
│ ○ Opus 5.5 · 1M context                     │
│ ○ Sonnet 5.5                                │
│ ○ Sonnet 5.5 · 1M context                   │
│ ○ Haiku 5.5                                 │
│ ○ Fable 5.2                                 │
│ ○ Profile default (Opus)                    │
│ ▸ More models (2)                           │
│                                             │
│ EFFORT                                      │
│ ┌────┬─────┬──────┬───────┬─────┐           │
│ │Low │ Med │▣High │ XHigh │ Max │           │
│ └────┴─────┴──────┴───────┴─────┘           │
│ Higher effort thinks longer and uses more   │
│ of your pool.                               │
│                                             │
│ Switches now: the session restarts in a     │
│ few seconds and keeps its conversation.      │
│                                             │
│            [ Cancel ]   [ Switch ]          │
└─────────────────────────────────────────────┘
```

- Rows are radio rows (`Modifier.selectable(role = Role.RadioButton)` in a `selectableGroup`),
  48 dp min height, label `bodyLarge`, detail `bodySmall` `onSurfaceVariant`, as Move's rows.
  "now" marks the current one in `labelMedium` `primary`.
- **More models** expands the pool's other routes (`gpt-6-sol`, …), each with detail
  `Through the pool (ChatGPT)`. With a family mapping on, the Claude row's detail says
  `Answered by gpt-6-sol (pool mapping)`.
- Effort is a `SingleChoiceSegmentedButtonRow` as in `NotificationSettingsScreen.kt:114`. When the
  segments don't fit (font scale above 1.3 or under 360 dp wide) it becomes radio rows. Levels the
  model lacks are left out; a model with none shows `Haiku 4.5 has no effort setting.` instead.
- **Switch** is enabled only when something changed. Its label never changes; the line above it
  says when it applies:
  - safe point: `Switches now: the session restarts in a few seconds and keeps its conversation.`
  - working: `Claude is working. It switches when this turn ends.`
  - background: `Waiting on 2 subagents. It switches when they finish.` (the activity's own words)
  - needs input: `Claude is waiting for you. It switches after you answer.`
  - attached in a terminal: append `Anyone watching it in a terminal sees it reconnect.`

### States

| State | Chip | Sheet / other |
|---|---|---|
| Applying (safe point) | `⏱ Sonnet 5.5 · low`, `working` colour | A thin `LinearProgressIndicator` under the top bar as `MoveBanner` does: `Switching to Sonnet 5.5 · low…` |
| Pending (not at a safe point) | `⏱ Sonnet 5.5 · low` | Sheet opens on the pending choice with `Switches when this turn ends.` and a text button `Keep Opus 5.5 · high` (cancels) |
| Applied | normal chip, new values | Snackbar `Now on Sonnet 5.5 · low` (as rewind's snackbars) |
| Applied, but answers come from elsewhere | normal chip | Details: `Answered by gpt-6-sol (pool mapping)` |
| Failed | `⚠ Opus 5.5 · high`, `failed` colour | Sheet top: `Couldn't switch to Sonnet 5.5: <agent's message>. Still on Opus 5.5 · high.` Buttons `Try again`, `Dismiss` |
| Session not running (stopped, failed) | normal | Switch says `It switches when the session next starts.` and the agent writes `respawnFlags` only |
| Effort locked | chip as usual | Effort section disabled: `Effort is fixed by CLAUDE_CODE_EFFORT_LEVEL on mini-1.` |
| Not allowed by `availableModels` | | The model isn't listed |
| Scheduled, crons not kept (if Task 0 says so) | read-only | `Can't switch while a wake-up is scheduled: restarting would drop it.` |
| Machine offline | chip disabled | `mini-1 is offline.` |
| Agent too old | no `▾` | Details: `Update pooltime on mini-1 to change the model from here.` |
| Server too old | no `▾` | Details: `Update the fleet server to change the model from here.` |

A pending change survives the app closing: it lives on the agent and comes back in the snapshot.
Only one change is pending per session; a new choice replaces it.

### New session

A read-only field like the other `Picker`s, label `Model`, value `Profile default` or
`Sonnet 5.5 · low`. Tapping opens the same sheet without the "Switches…" line, title
`Model and effort for the new session`, button `Done`. The choice is not remembered between
starts (open question 3). If the placed machine's agent lacks the capability the field is
disabled with `mini-1 can't pick a model; update pooltime there.`; with "Automatic" the server
only places on capable agents, as it does for `model` today.

### Accessibility, themes

- Chip: at least 48 dp touch target; `contentDescription` `Model Opus 5.5, effort high. Change`;
  pending `Switching to Sonnet 5.5, effort low, when this turn ends`; failed
  `Model change failed. Still Opus 5.5, effort high`. State changes are announced with
  `liveRegion = Polite`.
- Sheet rows: radio semantics, current row adds `current`. Segments announce `Effort, High, 3 of 5`.
- Every string ellipsizes or wraps at font scale 2.0 and in landscape (docs/mobile.md "Large text
  and landscape"); the chip caps at 180 dp like Chat's model button and ellipsizes the model first.
- Colours only from `MaterialTheme` and `LocalStatusColors` (`Theme.kt:95-114`): pending uses
  `working`, failed `failed`, locked notes `onSurfaceVariant`. Icons carry meaning alongside colour
  (⏱, ⚠). Light and dark need no extra tokens.

## Protocol

Agent capability `session_model`; server capability `session_model` (both listed, else read-only or
nothing).

`SessionInfo` gains (absent from older agents; older servers pass it through via `extra`,
`src/fleet/proto.rs:532-534`):

```json
"model_info": {
  "answered_by": "claude-opus-5-5",
  "started_with": "opus[1m]",
  "effort": "high",
  "effort_from": "flag",
  "effort_locked": null,
  "pending": { "model": "sonnet", "effort": "low", "since": 1766150000000,
               "waits_for": "turn", "error": null }
}
```

`effort_from` is `flag`, `env`, `settings`, `model_default` or `unknown`; `effort_locked` names
the variable when env fixes it; `waits_for` is `turn`, `background`, `input`, `move`, `rewind`,
`not_running` or null while applying.

`ProfileInfo` gains `model_choices`: `[{ "id": "sonnet[1m]", "label": "Sonnet 5.5 · 1M context",
"efforts": ["low",…,"max"], "default_effort": "medium", "group": "claude" | "pool",
"answered_by": "gpt-6-sol"? }]`, from a bundled alias table (regenerated per supported Claude Code
release, like `src/fleet/view/cc_commands.json`), the profile's `availableModels`, and the pool's
`/v1/models` when the profile points at a pool.

New command `SetModel { session_id, model: Option<String>, effort: Option<String> }` (`None`
keeps, `"default"` clears the flag), via `POST /fleet/v1/sessions/{id}/model`; answered at once
with `applied`, `pending` or an error. Noted in `commands/` like a reply so a re-delivery never
restarts twice (docs/fleet.md "Command delivery"). `StartRequest` and `Command::Dispatch` gain
`effort`; a start with an effort needs an agent with capability `effort`.

## Work

0. **Spike** (throwaway config dir on a dev machine, never a live profile): (a) does `claude
   respawn` take an edited `respawnFlags`; does `resume_bg` keep the job id, crons, worktree; (b)
   what the transcript records for `/model`, `/effort` and a restart; (c) does a reply of
   `/model x` run in a `--bg` worker (for the record). Write results into this doc.
1. **Agent, observe** (`src/fleet/claude/`): newest non-synthetic `message.model` from the
   transcript tail the agent already reads; `respawnFlags`; effort resolver over flag/env/
   settings/defaults; `model_info` on `SessionInfo`; `model_choices` per profile. Tests: fixture
   transcripts (synthetic entries skipped, mapped route id), the precedence table, `availableModels`
   filtering, 1M from `[1m]`.
2. **Agent, change**: `SetModel` handler with an on-disk pending record; apply at a safe point
   (stop, patch `respawnFlags`, respawn, under the session lock and `lock::restarting` like
   rewind); pending reply folds into `queuedPrompt`; refuse during move or rewind. Tests with the
   fake `claude` used by rewind tests: idle applies now, working waits, background waits, failure
   reported, duplicate command runs once, flags patched without losing other keys.
3. **Server**: route, capability gate (409 with a clear message for old agents), `effort` on
   starts with placement needing `effort`. Tests in `tests/it/` beside the dispatch and rewind ones.
4. **App core** (`apps/mobile/core`): proto fields, `FleetApi.setModel`, `dispatch(model, effort)`,
   label formatting, a small state machine (idle, pending, applying, applied, failed) in
   `SessionDetailViewModel`. Unit tests in `commonTest` with fixtures from an old and a new agent.
5. **App UI**: chip, sheet, details section, list pill, new-session field. Roborazzi screenshots of
   each state in light and dark, at font scale 2.0 and in landscape.
6. **Docs**: docs/mobile.md (screens), docs/fleet.md (how a switch restarts a session, safe points,
   capabilities). `scripts/check-docs.sh`.

## Open questions (with recommended defaults)

1. **Restart vs. typed `/model`.** Restarting is session-only but costs a few seconds; typed
   commands change the shared profile default. *Recommend restart.*
2. **Should the list show the model always?** *Recommend only when it differs from the profile
   default*, to keep rows short.
3. **Remember the last model picked for new sessions?** *Recommend no*: each start uses the
   profile default unless changed, so a one-off Opus-max start doesn't stick.
4. **Offer pool routes (`gpt-6-sol`) in the list?** *Recommend yes, under "More models"*,
   folded by default.
5. **Scheduled sessions** if a respawn drops crons. *Recommend read-only with the reason* rather
   than re-creating crons.
6. **A "Make default for this profile" switch?** *Recommend not in v1* (it would edit the shared
   `settings.json`).
7. **Show effort derived from settings as if it were certain?** *Recommend yes in the chip*, with
   the source in Details (`from the profile's settings`), and a later pool-journal source for
   exact per-turn effort.
