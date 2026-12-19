# Phone app: see and change a session's model and effort

Status: design, 2026-12-19, revised after a review the same day. Nothing is built. Task 0 (a
spike) settles every fact marked **verify** before any other task starts. Claude Code facts were
checked against the code.claude.com `.md` pages on 2026-12-19; the citations below name the
page.

## Problem

The owner can't see or change which model, or which effort level, a fleet session runs on from
the phone. "Model" is Claude Code's model (`opus`, `sonnet`, `haiku`, `fable`, `opusplan`, a
full id, or a pool route such as `gpt-6-sol`). "Effort" is Claude Code's reasoning effort (`low`,
`medium`, `high`, `xhigh`, `max`).

## Goals

- Every session shows its model, and its effort when that is known.
- Change either for **one session** from the session screen, in two taps, mid-turn included.
- Pick both when starting a new session.
- Clear states: what it runs on, what is being changed, and why a change failed.
- Older agents and servers keep working: no control appears unless both ends support it.

## Non-goals

- Changing a profile's defaults (`model`, `modelSettings` in `settings.json`). The fleet shares
  that file to every machine (docs/fleet.md "Shared Claude files"), so a phone tap must not change
  it.
- Fast mode, ultracode, thinking budgets. The terminal view and the `fleet_start` MCP tool (they
  can use the same protocol later). The Chat tab (it has its own picker).

## Part 1: facts

### How Claude Code handles a change (agent-view.md, model-config.md, interactive-mode.md)

- A peek reply of `/model`, `/effort`, `/rename` or `/usage` to a **working** session runs right
  away; other commands wait for the turn to end (agent-view.md "Peek and reply", since v2.1.290).
  pooltime's reply op is the peek box's own (`src/fleet/claude/reply.rs:1-3`).
- `/model` uses the new model from the next request of the current turn; `/effort` applies from
  the next message (interactive-mode.md "When Claude Code sends what you queued").
- At the terminal, a model switch while the prompt cache is warm asks for confirmation
  (prompt-caching.md "Switching models"). Whether a peek `/model` asks: **verify**.
- A model or effort changed mid-session with `/model` or `/effort` is kept across the
  supervisor's stops and restarts (agent-view.md "What persists across restarts").
- Effort precedence: `CLAUDE_CODE_EFFORT_LEVEL` > in-session pick > `--effort` > settings
  (`modelSettings.<model>.effortLevel`, then `effortLevel`) > model default. Model: `/model` >
  `--model` > `ANTHROPIC_MODEL` > `model` setting (model-config.md). So an in-session pick beats
  launch flags, and `respawnFlags` does not tell what a session runs on once someone used
  `/model`.
- **There is no typed session-only form.** `/model <name>` saves `model` in user settings, like
  `Enter` in the picker; only `s` in the picker is session-only (model-config.md "Setting your
  model"). `/effort <level>` saves `modelSettings.<model>.effortLevel` for `low`…`xhigh`; `max`
  is always session-only (model-config.md "Adjust effort level"). (v2.1.208 alone made a typed
  `/model` in a background session session-only, agent-view.md changelog.)

### Mechanism: typed command plus restore (chosen)

The agent sends `/model <id>` and/or `/effort <level>` to the session through the existing reply
path, then puts back the two user-settings keys the command saved:

1. Pause this profile's settings sync (the agent runs it, `src/fleet/agent/sync.rs`).
2. Read the profile's user `settings.json`: `model` and `modelSettings.<canonical>.effortLevel`.
3. Send the command(s) (`reply_at`, `reply.rs:171`). Effort before model when both change.
4. Restore those keys with a guarded patch, only where they now hold what the command wrote (a
   value someone else wrote meanwhile is left), then resume sync.

Why this and not a restart with new flags (the first draft):

| | Typed + restore | Restart with patched `respawnFlags` |
|---|---|---|
| Mid-turn | runs at once (Claude Code's own rule) | must wait for a safe point |
| Earlier in-session `/model` or `/effort` | replaced, the new pick wins | **beats the patched flags** |
| Kept across restarts | yes, by Claude Code | yes, but see above |
| Cost | none | a respawn: MCP reconnects, monitors stop, seconds to minutes |
| Side effect | a window of milliseconds where the profile default is changed on this machine | none |

Risks Task 0 must clear: a confirmation dialog on a warm cache (if a peek `/model` raises one the
session would block on it); a running session that follows the `model` setting picking up the
transient value; where Claude Code keeps the session pick (job `state.json`?) so pooltime can read
it back. If the dialog appears and can't be avoided, fall back to sending the command only once
the cache is cold, or document the restart path as the alternative.

### Stopped sessions

An idle, unattached session is stopped after about an hour (agent-view.md "The supervisor
process"), so this is common. A reply starting with `/` that can't be delivered is never saved
(agent-view.md), and a prompt queued while a respawn starts can be lost (`rewind.rs:1097-1100`).
So for a stopped session the change waits on the agent until the next message: the agent runs
`claude respawn`, waits for the worker (`present_at`, `reply.rs:186`), sends the command(s), then
the message as a normal reply. Copy: `Applies with your next message.`

### Seeing the current values

- **Model that answered**: `last_model` already reads the newest non-sidechain assistant
  `message.model`, skipping `<synthetic>` (`src/fleet/agent/moves/conversation.rs:352-365`). For
  a pool-mapped request it is the route id (`src/providers/openai/stream.rs:167`).
- **Started with**: `respawnFlags` `--model` / `--effort` (`moves/source.rs:640-682`).
- **A pick pooltime made**: recorded by the agent when it sends one.
- **A pick made in a terminal**: the transcript's record of `/model` and `/effort` and their
  output (**verify** the shape), or Claude Code's stored session pick (**verify** where).
- **Effort otherwise**: resolved like Claude Code: `CLAUDE_CODE_EFFORT_LEVEL` (`auto` or `unset`
  means no level is sent: shown as `auto`); `--effort` (`ultracode` means `xhigh` with ultracode
  on); `modelSettings.<model>.effortLevel`; top-level `effortLevel`, which is ignored for Opus
  5.5, Sonnet 5.5, Haiku 5.5, Fable 5.2 and newer **only in user settings** (project, local and
  managed still apply); model default: `medium` for Fable 5.2 and the 5.5 models, `xhigh` for
  Opus 4.7, `high` for the other models with effort. Then capped by `maxEffortLevel` (top-level
  or per model in `modelSettings`, lowest of all scopes wins; settings-reference.md). Models
  without effort (model-config.md table) show none.
- Exact live values exist in the status-line JSON (`model.id`, `effort.level`) and in hooks
  (`PostModelSwitch`, `effort.level`), but both need installing into every profile. Not in v1.

### Which models to offer

- Claude Code aliases `default`, `opus`, `sonnet`, `haiku`, `fable`, `opusplan`. **No `[1m]`
  rows** where they do nothing: `opus[1m]` and `sonnet[1m]` have no effect when the alias already
  resolves to Opus 4.7+ or Sonnet 5/5.5, which have 1M natively (model-config.md alias table). A
  `[1m]` row appears only for a model that needs it (Opus 4.6, Sonnet 4.6), e.g. from
  `modelPicker`.
- `modelPicker` (user or managed settings) replaces or extends the lineup with its own labels; the
  agent honours it. `availableModels` (any settings file, enforced when managed) and
  `deniedModels` (managed) filter it.
- Pool routes (`gpt-6-sol`, …) from the pool's `/v1/models` (`src/server/models_route.rs:28`),
  fetched by the agent as `doctor.rs:465` does. **New sessions only in v1**: switching a running
  Claude conversation onto a Codex route mid-way is untested.
- Effort levels per model: Fable, the 5.5/5 models, Opus 4.8 and 4.7: low to max; Opus/Sonnet
  4.6: low, medium, high, max; others none; then the `maxEffortLevel` cap.

### New sessions

The server already takes `model` on a start (`src/fleet/server/routes.rs:876-940`) and the agent
passes `--model=` (`actions.rs:66-104`); the app never sends it (`FleetApi.kt:237-253`). Effort is
missing on the whole start path. Placement gating is a single `needs` value where profile wins
over model (`routes.rs:897-907`, `registry.rs:926`), so a start with a profile and a model could
land on an agent without `model`. Make `needs` a set (profile, model, effort, images).

## Part 2: UX

### Where it is seen

1. **Composer model button** (session screen), in the composer's slim row beside attach and the
   mic, built like Chat's: a `TextButton` in `labelMedium`, `widthIn(max = 180.dp)`
   (`ChatScreens.kt:270-272`) with an 18 dp `Icons.Default.ArrowDropDown` (`:290`), passed in
   `Composer(extra = …)`. Two `Text`s: the model ellipsizes, the effort never does. Hidden while a
   question or plan card replaces the composer.
2. **Details sheet** (`SessionInfo`, `SessionDetailScreen.kt:544`): `SectionLabel("Model")` with
   the model that answered last, what it started with, effort and where it came from.
3. **Session list**: a model `Pill` (`Common.kt:165`) beside the profile and PR pills
   (`SessionsScreen.kt:538-541`), only when the model differs from the profile default. Never
   effort.
4. **New session**: two `Picker`s, `Model` and `Effort` (`NewSessionScreen.kt:156-171`).

The top bar is unchanged: its subtitle already holds state, machine, profile and folder.

### Button label

`Opus 5.5 · high`. The effort part only when it comes from a flag, env, or a pick (pooltime's or a
terminal's); otherwise the model alone (`Opus 5.5`) and the sheet says `medium (profile default)`.
Before the first answer: the started-with alias (`Opus`), or `Default` when there is none.
A pool route shows its id (`gpt-6-sol`).

```
Idle                               Sending                            Failed
┌──────────────────────────────┐   ┌──────────────────────────────┐   ┌──────────────────────────────┐
│ Reply to fix login…          │   │ Reply to fix login…          │   │ Reply to fix login…          │
│ [+] [mic] Opus 5.5 · high ▾  │   │ [+] [mic] (o) Sonnet 5.5 ▾   │   │ [+] [mic] (!) Opus 5.5 · high▾│
│                        Send  │   │ Switching to Sonnet 5.5…     │   │ Couldn't switch to Sonnet 5.5│
└──────────────────────────────┘   └──────────────────────────────┘   └──────────────────────────────┘
```

`(o)` is a 14 dp `CircularProgressIndicator`, `(!)` `Icons.Default.ErrorOutline` in the `failed`
colour. The line under the field reuses the `sendBlocked` slot (`Composer.kt:605-612`),
generalised into a `note` shown even with an empty field.

### The sheet

`ModalBottomSheet` with `skipPartiallyExpanded` (as rewind, `SessionDetailScreen.kt:471`). Radio
rows as the profile sheet (`ListItem` + `RadioButton`, `selectable(role = Role.RadioButton)` in a
`selectableGroup`, `SessionsScreen.kt:334-361`). Headers are `SectionLabel`. Effort comes first
(the more common change), then Model. One full-width `Button` pinned below the scrolling part; no
Cancel (swipe or back closes).

```
┌─────────────────────────────────────────────┐
│ Model and effort                            │
│ For this session only.                      │
│                                             │
│ EFFORT                                      │
│ ┌─────┬──────┬───────┬───────┬──────┐       │
│ │ Low │ Med  │▣ High │ XHigh │ Max  │       │
│ └─────┴──────┴───────┴───────┴──────┘       │
│ Higher effort thinks longer and uses more   │
│ of your pool.                               │
│                                             │
│ MODEL                                       │
│ (•) Opus 5.5                  in use        │
│ ( ) Sonnet 5.5                              │
│ ( ) Haiku 5.5                               │
│ ( ) Fable 5.2                               │
│ ( ) Default (Opus 5.5)                      │
│─────────────────────────────────────────────│
│ Switches now. The next request rereads the  │
│ conversation without its cache.             │
│ [               Switch                    ] │
└─────────────────────────────────────────────┘
```

- Effort is a `SingleChoiceSegmentedButtonRow` (`NotificationSettingsScreen.kt:114`); radio rows
  instead at font scale above 1.3 or under 360 dp wide. Levels the model lacks or the cap forbids
  are left out. With an unknown current effort no segment is selected and the line reads
  `Now: medium (profile default)`.
- Model rows: `in use` in `labelMedium` `primary` on the current one. A Claude row whose family the
  pool maps elsewhere has supporting text `Answered by gpt-6-sol (pool mapping)`.
- The line above **Switch** says when it applies:
  - running, model changed: `Switches now. The next request rereads the conversation without its cache.`
  - running, effort only: `Applies from your next message.`
  - stopped: `Applies with your next message.`
- **Switch** is enabled only when something changed.

### States

| State | Button / composer note | Elsewhere |
|---|---|---|
| Sending | spinner, `Switching to Sonnet 5.5…` | Sheet closes at once |
| Applied | new label | Snackbar `Now on Sonnet 5.5 · low` |
| Failed | error icon, `Couldn't switch to Sonnet 5.5` | Tap: sheet opens with the agent's message in `error` colour at the top and **Switch** says `Try again` |
| Waiting (stopped session) | label of the new choice, note `Applies with your next message.` | Sheet: `Keep Opus 5.5` text button cancels |
| Waking takes long (past `RESTART_WAIT`) | note `Starting the session; the switch follows.` | |
| Changed in a terminal meanwhile | label follows the session | Snackbar `Changed to Haiku 5.5 in a terminal` |
| Move starts while waiting | waiting choice travels as the move's `--model`/`--effort` | Move banner unchanged |
| Effort fixed by env | effort shown | Effort section disabled: `Effort is fixed by CLAUDE_CODE_EFFORT_LEVEL on mini-1.` |
| Capped | | Levels above the cap left out; line `Capped at high by maxEffortLevel.` |
| Pool models unavailable (new session) | | `Model` picker last item, disabled: `Couldn't load the pool's models.` |
| Machine offline | button disabled | `mini-1 is offline.` |
| Agent or server too old | no arrow; tap opens Details | `Update pooltime on mini-1 to change the model from here.` / `Update the fleet server to change the model from here.` |
| No model info (old agent) | no button | |

### New session

`Picker("Model")`: `Profile default`, the lineup, then pool routes. `Picker("Effort")`: `Profile
default` plus the chosen model's levels (hidden when it has none). Not remembered between starts.
When the chosen machine's agent can't take them, the pickers are disabled with
`mini-1 can't pick a model; update pooltime there.`; with "Automatic" the server places only on
capable agents.

### Accessibility, themes

- 48 dp minimum touch target on the button. `contentDescription`: `Model Opus 5.5, effort high.
  Change`; sending `Switching to Sonnet 5.5`; failed `Model change failed. Still Opus 5.5`.
  Changes announced with `liveRegion = Polite`.
- Radio and segment semantics as in the reused components; the current row adds `in use`.
- Wraps or ellipsizes at font scale 2.0 and in landscape (docs/mobile.md "Large text and
  landscape").
- Colours only from `MaterialTheme` and `LocalStatusColors` (`Theme.kt:95-114`); icons carry the
  meaning beside colour. No new tokens for light or dark.

## Protocol

Capabilities: agent `session_model` (and `effort` for starts), server `session_model`.

`SessionInfo` gains `model_info` (absent from older agents; older servers pass it through,
`src/fleet/proto.rs:532-534`):

```json
"model_info": {
  "answered_by": "claude-opus-5-5",
  "started_with": "opus",
  "picked": "sonnet",
  "effort": "high",
  "effort_from": "pick",
  "effort_fixed_by": null,
  "effort_cap": null,
  "waiting": { "model": "sonnet", "effort": "low", "since": 1766150000000, "error": null }
}
```

`effort_from`: `env`, `pick`, `flag`, `settings`, `model_default` or `unknown`; `waiting` only
for a stopped session. `ProfileInfo` gains `model_choices`: `[{ "id", "label", "efforts",
"default_effort", "group": "claude" | "pool", "answered_by"? }]`.

New command `SetModel { session_id, model: Option<String>, effort: Option<String> }` (`None`
keeps; `"default"` sends `/model default` or `/effort auto`), at `POST
/fleet/v1/sessions/{id}/model`; the answer is `applied`, `waiting` or an error. Noted in
`commands/` like a reply, so a re-delivery runs once (docs/fleet.md "Command delivery").
`StartRequest` and `Command::Dispatch` gain `effort`.

## Work

0. **Spike** on a throwaway config dir (never a live profile), current Claude Code: (a) pooltime's
   reply op with `/model x` and `/effort y` on an idle and a working `--bg` session: runs at once?
   any confirmation dialog on a warm cache? what it answers; (b) what is written to user settings
   and whether a restore keeps the session's pick; whether another running session on the default
   follows the transient `model`; (c) where the kept pick is stored and what the transcript
   records; (d) after `claude respawn`, does the pick survive and beat `respawnFlags`. Write the
   results here; if (a) or (b) fails, return to the restart design with these facts.
1. **Agent, observe**: `last_model`, flags, picks, the effort resolver and cap; `model_info`;
   `model_choices` (lineup, `modelPicker`, `availableModels`/`deniedModels`, pool routes). Tests:
   fixture transcripts, the precedence and cap table, `ultracode`/`auto`, user-vs-project
   `effortLevel`, lineup filtering, no `[1m]` rows for 1M-native models.
2. **Agent, change**: `SetModel` (sync pause, send, restore, resume, under the session's reply
   lock); waiting record for stopped sessions, applied on the next reply after a respawn; carried
   by a move. Tests with the fake service socket and fake `claude`: idle, working, stopped, restore
   leaves a foreign edit alone, failure reported, duplicate runs once.
3. **Server**: route, capability check (409 naming the machine), `needs` as a set, `effort` on
   starts. `tests/it/` beside the dispatch and rewind tests.
4. **App core**: proto fields, `FleetApi.setModel`, `dispatch(model, effort)`, label rules, a
   small state machine in `SessionDetailViewModel`. `commonTest` with old and new agent fixtures.
5. **App UI**: button, sheet, note line, Details section, list pill, two pickers. Roborazzi
   screenshots of each state, light and dark, font scale 2.0, landscape.
6. **Docs**: docs/mobile.md and docs/fleet.md; `scripts/check-docs.sh`.

## Open questions (with recommended defaults)

1. **Typed + restore vs. restart.** *Typed + restore*, if Task 0 shows no dialog and a clean
   restore; otherwise restart.
2. **Model pill in the list always?** *Only when it differs from the profile default.*
3. **Remember the last pick for new sessions?** *No.*
4. **Pool routes for running sessions?** *Not in v1; new sessions only.*
5. **Show effort that comes only from settings or the model default?** *No on the button; yes in
   the sheet and Details, as `medium (profile default)`.*
6. **"Make this the profile default"?** *Not in v1.*
7. **Wake a stopped session as soon as the change is made, instead of with the next message?**
   *No: waking costs a process for nothing until you write.*
