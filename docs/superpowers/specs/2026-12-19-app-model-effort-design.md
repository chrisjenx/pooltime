# Phone app: see and change a session's model and effort

Status: design, 2026-12-19, revised twice the same day: after a review, then with the owner's
placement decision and the Task 0 spike's results (below). The spike chose the **restart**
mechanism; the typed-command design is kept under "Rejected" for the record. Claude Code facts
were checked against the code.claude.com `.md` pages on 2026-12-19 and, where marked
**spike**, against Claude Code 2.1.353 on a throwaway config dir.

## Owner's decision (2026-12-19)

- Placement **A**: a `Opus 5.5 · high ▾` TextButton in the composer's existing action row, beside
  `+`. It costs 0 dp (the mockups measured it, branch `spike/model-effort-mockups`).
- **No note line** under the field, in any state. While a change is pending the button shows a
  spinner, and the sheet shows the pending change when opened. TalkBack still announces changes.
- Failed state (my call, recorded here): the button shows `Icons.Default.ErrorOutline` in the
  `failed` colour instead of the arrow (0 dp), a snackbar says `Couldn't switch to Sonnet 5.5`
  once, and the sheet shows the error at the top with **Switch** reading `Try again`.
- The other open questions take the recommended defaults (see the end).

## Problem

The owner can't see or change which model, or which effort level, a fleet session runs on from
the phone. "Model" is Claude Code's model (`opus`, `sonnet`, `haiku`, `fable`, `opusplan`, a
full id, or a pool route such as `gpt-6-sol`). "Effort" is Claude Code's reasoning effort (`low`,
`medium`, `high`, `xhigh`, `max`).

## Goals

- Every session shows its model, and its effort when that is known.
- Change either for **one session** from the session screen, in two taps, mid-turn included
  (a change asked for mid-turn applies when the turn ends).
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

### Task 0 spike (2026-12-19, Claude Code 2.1.353)

Run on a throwaway `CLAUDE_CONFIG_DIR` in a temp dir (no live profile touched), pointed at the
pool, `model: haiku`, sessions started with `claude --bg`, replies sent with the same control
socket request as `src/fleet/claude/reply.rs` (`{"proto":1,"op":"reply",...}`).

(a) **A peek `/model` on a warm cache blocks the session on a dialog.** `/model sonnet` to an idle
session that had just answered was queued and dequeued (`queue-operation` rows), then the
session's screen showed `Switch model? ... This conversation is cached for the current model.
Switching to Sonnet 5.5 means the full history gets re-read. 1. Yes, switch / 2. No, go back`.
The reply answered `{"ok":true}`, `state.json` still said `done`, nothing was written to
`settings.json`, and a second reply (`1`) was only queued as prompt text: the dialog stayed. A
session the owner just talked to always has a warm cache (one hour on a subscription), so this is
the normal case. Only a `PreModelSwitch` hook answering `permissionDecision: "allow"` skips the
dialog (hooks.md "PreModelSwitch decision control"); with one in the throwaway settings,
`/model sonnet` switched at once.

(b) **`/model` and `/effort` save the user default, and a restore keeps the session's pick.**
With the allow hook, `/model sonnet` wrote `model: "sonnet"` to user `settings.json` about 1.3 s
after the reply; `/effort high` (no dialog: Haiku 5.5 keeps its cache across effort changes)
wrote `modelSettings.claude-haiku-5-5.effortLevel: "high"` about 0.5 s after. Putting the old
values back left the session on Sonnet 5.5 at `high` (its next answers' `message.model` and
`effort`). Not tested: whether another running session follows the transient default, since the
restart design below never writes settings.

(c) **Where the pick is kept and what the transcript records.** Claude Code rewrites the job's
`state.json` `respawnFlags` with the session's pick: `["--name=spike2", "--model", "haiku"]`
became `["--name=spike2", "--effort", "high", "--model", "sonnet"]`. A session started without
`--model` still gets `--model <settings model>` there at launch. The transcript records each
command as a user row `<command-name>/model</command-name> ... <command-args>sonnet</command-args>`,
and **every assistant row carries a top-level `effort`** beside `message.model` (also
`api-request` rows' `params.output_config.effort`). So the model and effort of the last answer
are exact, read from the transcript, with no resolver.

(d) **A restart with patched `respawnFlags` wins over an earlier in-session pick.** After the
session above picked Sonnet/`high`, `claude stop`, then setting `respawnFlags` to `--effort low
--model haiku`, then `claude respawn`: the next answer was `claude-haiku-5-5` at `low`, and the
flags stayed as patched. Patching a running idle session's flags and respawning it also worked
(`max`/Sonnet). The respawn of this small session took 0.3 s. Nothing was written to
`settings.json`, and no dialog appeared (a restart is not a `PreModelSwitch`).

**Verdict: restart.** Typed + restore is unsafe as designed: the dialog in (a) blocks the session
with no way to answer it through the reply path, and the agent can't even tell (the reply says
ok, the state stays `done`). Avoiding it needs a `PreModelSwitch` hook in every profile's shared
`settings.json`, which is the very file the non-goals keep a phone tap away from. The restart
path has none of the first draft's feared problems: (c) and (d) show an earlier in-session pick
does not beat patched flags, because Claude Code keeps the pick in those same flags.

### Mechanism: restart with patched flags (chosen)

The agent changes the session's `respawnFlags` (`--model`, `--effort`) in its job's `state.json`
with a guarded patch (`src/fleet/claude/jobfiles.rs`, which keeps every other field), under the
session's lock (`src/fleet/claude/lock.rs`, as replies and rewinds take it):

- **Stopped** (no live worker): patch the flags. The change applies when the session next starts,
  which the next reply does (`claude respawn`, `actions.rs` `restart_to_deliver`). Answer
  `next_start`.
Whether a running session is busy comes from the agent's own activity reading
(`src/fleet/claude/activity.rs`), not Claude Code's `working`, which it also says while the session
only waits, and `done`, which it says while background work still runs:

- **Running, nothing going on** (activity idle or stalled, or `done` with nothing in flight):
  `claude stop`, patch, `claude respawn`. Answer `applied`. The session stays marked as
  restarting (`lock::restarting`) until the respawn ends, also when it carries on in the
  background, so a move's stop waits for it as it does for a reply's restart.
- **Running, busy**: a turn runs (activity active), it waits for an answer (`blocked`), a reply
  went in during the last 15 s or the transcript was written in the last 10 s (`claude agents`
  lags behind the service), or subagents, background shells, MCP tasks or monitors it started
  still run. A restart would cut that off, so the agent keeps the change pending and applies it
  as above once none of that holds (checked on each report pass). Answer `after_turn`. A failure
  is kept on the pending record so the app can show it; a change still waiting after a day fails
  with `the session stayed busy for a day` instead of lapsing silently.
- **Running, only a scheduled wake-up** (`/loop`, a session cron): refused with the reason. A
  session-scoped cron dies with the process and a restart does not bring it back, and the session
  is never free of it, so waiting would never end. Change it in a terminal, or stop the loop
  first.

`"default"` removes the flag (`--model` then comes from the profile's `model` setting again,
`--effort` from its settings or the model's default). A move of a session with a pending change
carries the session's flags as they are; the pending change stays on the old machine and fails
after a day (shown for 15 minutes, then dropped).

Cost: a respawn (MCP servers reconnect, monitors stop, seconds for a long session). Accepted: the
change is explicit, and the sheet says so.

### Rejected: typed command plus restore

Sending `/model <id>` / `/effort <level>` through the reply path and putting back the two
user-settings keys the command saved. Rejected after the spike (a) above. Kept as a possible
later path for **effort alone** on models that keep their cache across effort changes (no
dialog), if the respawn cost proves annoying.

### Seeing the current values

- **Model and effort of the last answer**: the newest non-sidechain assistant row's
  `message.model` (skipping `<synthetic>`, as `last_model` in `src/fleet/agent/moves/conversation.rs`
  does) and its top-level `effort` (spike (c)). For a pool-mapped request the model is the route
  id (`src/providers/openai/stream.rs:167`).
- **What it (re)starts with**: `respawnFlags` `--model` / `--effort` (spike (c): Claude Code
  writes terminal picks there too, so a pick made in a terminal shows up here and in the next
  answer).
- **Effort fixed by env**: `CLAUDE_CODE_EFFORT_LEVEL` in the job's `providerEnv`.
- Not in v1: the `maxEffortLevel` cap, `modelPicker`, `availableModels`/`deniedModels`, and pool
  routes. The app offers Claude Code's aliases and their effort levels (below).

### Which models to offer

- Claude Code aliases `default`, `opus`, `sonnet`, `haiku`, `fable`. **No `[1m]` rows**:
  `opus[1m]` and `sonnet[1m]` do nothing when the alias already resolves to Opus 4.7+ or
  Sonnet 5/5.5, which have 1M natively (model-config.md alias table).
- Effort levels: Fable and the 5.5/5 models low to max (Haiku 5.5 included); the app offers
  low…max for every alias, and leaves the effort section out for a model it knows has none.
- Pool routes (`gpt-6-sol`, …) for new sessions are a follow-up (they need `/v1/models` from the
  agent). Switching a running Claude conversation onto a Codex route is out of scope.

### New sessions

The server already takes `model` on a start (`src/fleet/server/routes.rs` `start_session`) and the
agent passes `--model=`; the app never sent it. Effort is added on the whole start path
(`StartRequest.effort`, `Command::Dispatch.effort`, `claude --bg --effort=`). Placement gating
was a single `needs` value where profile wins over model; it becomes a set, so a start with a
profile and an effort only lands on an agent that has both.

## Part 2: UX

### Where it is seen

1. **Composer model button** (session screen), in the composer's action row beside `+`, built like
   Chat's: a `TextButton` in `labelMedium`, `widthIn(max = 180.dp)` with an 18 dp
   `Icons.Default.ArrowDropDown`, passed in `Composer(extra = …)`. Two `Text`s: the model
   ellipsizes, the effort never does. Hidden while a question or plan card replaces the composer.
2. **Details sheet** (`SessionInfo`): `SectionLabel("Model")` with the model of the last answer,
   what it restarts with, and the effort.
3. **Session list**: a model `Pill` beside the profile and PR pills, only when the session's model
   family differs from the profile's default model. Never effort.
4. **New session**: two `Picker`s, `Model` and `Effort`.

The top bar is unchanged: its subtitle already holds state, machine, profile and folder.

### Button label

`Opus 5.5 · high`. The effort part only when it was set for the session (a `--effort` flag: a
start option, a phone pick or a terminal pick); otherwise the model alone (`Opus 5.5`) and the
sheet says `medium (profile default)`. Before the first answer: the flag's alias (`Opus`), or
`Default` when there is none. A pool route shows its id (`gpt-6-sol`).

```
Idle                               Pending                            Failed
┌──────────────────────────────┐   ┌──────────────────────────────┐   ┌──────────────────────────────┐
│ Reply to fix login…          │   │ Reply to fix login…          │   │ Reply to fix login…          │
│ [+] Opus 5.5 · high ▾   Send │   │ [+] (o) Sonnet 5.5 · low Send│   │ [+] Opus 5.5 · high (!) Send │
└──────────────────────────────┘   └──────────────────────────────┘   └──────────────────────────────┘
```

`(o)` is a 14 dp `CircularProgressIndicator` replacing the arrow, with the label of the pending
choice; `(!)` is `Icons.Default.ErrorOutline` in the `failed` colour replacing the arrow, with the
label of what the session still runs on. No line under the field in any state.

### The sheet

`ModalBottomSheet` with `skipPartiallyExpanded` (as rewind). Radio rows as the profile sheet
(`ListItem` + `RadioButton`, `selectable(role = Role.RadioButton)` in a `selectableGroup`).
Headers are `SectionLabel`. Effort comes first (the more common change), then Model. One
full-width `Button` pinned below the scrolling part; no Cancel (swipe or back closes).

```
┌─────────────────────────────────────────────┐
│ Model and effort                            │
│ For this session only.                      │
│ (o) Switching to Sonnet 5.5 · low…          │  ← only while a change is pending
│ Couldn't switch: <agent's message>          │  ← only after a failure, error colour
│                                             │
│ EFFORT                                      │
│ ┌─────┬──────┬───────┬───────┬──────┐       │
│ │ Low │ Med  │▣ High │ XHigh │ Max  │       │
│ └─────┴──────┴───────┴───────┴──────┘       │
│ Higher effort thinks longer and uses more   │
│ of your pool.                               │
│                                             │
│ MODEL                                       │
│ (•) Opus                      in use        │
│ ( ) Sonnet                                  │
│ ( ) Haiku                                   │
│ ( ) Fable                                   │
│ ( ) Default                                 │
│─────────────────────────────────────────────│
│ Restarts the session now. The next request  │
│ rereads the conversation without its cache. │
│ [               Switch                    ] │
└─────────────────────────────────────────────┘
```

- Effort is a `SingleChoiceSegmentedButtonRow`; radio rows instead at font scale above 1.3 or
  under 360 dp wide. With an unknown current effort no segment is selected and the line reads
  `Now: medium (profile default)` when the last answer's effort is known.
- Model rows: `in use` in `labelMedium` `primary` on the current one.
- The line above **Switch** says when it applies:
  - running and idle: `Restarts the session now. The next request rereads the conversation without its cache.`
  - working: `Applies when this turn ends.`
  - stopped: `Applies with your next message.`
- **Switch** is enabled only when something changed (or, after a failure, reads `Try again`).

### States

| State | Button | Elsewhere |
|---|---|---|
| Sending | spinner, label of the new choice | Sheet closes at once; sheet shows `Switching to …` if reopened |
| Applied | new label | Snackbar `Now on Sonnet 5.5 · low` |
| Waiting for the turn (`after_turn`) | spinner, label of the new choice | Snackbar `Switches when this turn ends`; sheet shows the pending change |
| Waiting for the next message (`next_start`) | label of the new choice | Snackbar `Applies with your next message` |
| Failed | error icon in `failed` colour, label of what it still runs on | Snackbar `Couldn't switch to Sonnet 5.5`; tap opens the sheet with the agent's message in `error` colour at the top and **Switch** says `Try again` |
| Changed in a terminal meanwhile | label follows the session | |
| Effort fixed by env | effort shown | Effort section disabled: `Effort is fixed by CLAUDE_CODE_EFFORT_LEVEL on mini-a.` |
| Machine offline | button disabled | |
| Agent or server too old | no button | |
| No model info (old agent) | no button | |

### New session

`Picker("Model")`: `Profile default`, then the aliases. `Picker("Effort")`: `Profile default` plus
low…max. Not remembered between starts. Shown only when the server lists `session_model` and the
chosen machine (or, with "Automatic", any machine) lists it; with "Automatic" the server places
only on capable agents.

### Accessibility, themes

- 48 dp minimum touch target on the button. `contentDescription`: `Model Opus 5.5, effort high.
  Change`; sending `Switching to Sonnet 5.5`; failed `Model change failed. Still Opus 5.5`.
  Changes announced with `liveRegion = Polite` (TalkBack hears the pending and failed states even
  though no line is shown).
- Radio and segment semantics as in the reused components; the current row adds `in use`.
- Wraps or ellipsizes at font scale 2.0 and in landscape (docs/mobile.md "Large text and
  landscape").
- Colours only from `MaterialTheme` and `LocalStatusColors`; icons carry the meaning beside
  colour. No new tokens for light or dark.

## Protocol

Capabilities: agent `session_model` (answers `set_model`, fills `model_info`, takes a dispatch's
`effort`), server `session_model` (serves `POST /fleet/v1/sessions/{id}/model`, forwards a
dispatch's `effort`).

`SessionInfo` gains `model_info` (absent from older agents; older servers pass it through in
`extra`):

```json
"model_info": {
  "model": "claude-opus-5-5",
  "effort": "high",
  "model_flag": "opus",
  "effort_flag": "high",
  "effort_fixed_by": null,
  "pending": { "model": "sonnet", "effort": "low", "since": 1766150000000, "error": null }
}
```

`model`/`effort`: the last answer's. `model_flag`/`effort_flag`: `respawnFlags`. `pending`: a
change waiting for the turn to end (or the last one that failed, with `error`), else absent.
`ProfileInfo` gains `default_model` (the profile's `model` setting, when set).

New command `SetModel { session_id, model: Option<String>, effort: Option<String> }` (`None`
keeps; `"default"` removes the flag), at `POST /fleet/v1/sessions/{id}/model` with body
`{"model": "sonnet", "effort": "low"}`. The result's `model_change` is `applied`, `next_start` or
`after_turn`; failures are an error. `StartRequest` and `Command::Dispatch` gain `effort`.

## Work

0. **Spike**: done, above.
1. **Agent, observe**: `model_info` from the transcript tail and `respawnFlags`, `effort_fixed_by`
   from `providerEnv`, `default_model` on profiles. Tests: fixture transcripts and job files.
2. **Agent, change**: `SetModel` (flag patch, stop/respawn, pending until the turn ends, error
   kept), `effort` on dispatch. Tests with a fake `claude` and job files: stopped, idle, working,
   default, invalid values, failure kept.
3. **Server**: route, capability check, `needs` as a set, `effort` on starts. `tests/it/`.
4. **App core**: proto fields, `FleetApi.setModel`, `dispatch(model, effort)`, label rules, a
   small state machine in `SessionDetailViewModel`. `commonTest` with old and new agent fixtures.
5. **App UI**: button, sheet, Details section, list pill, two pickers. Roborazzi screenshots of
   the button (idle, pending, failed) and the sheet, light and dark.
6. **Docs**: docs/mobile.md and docs/fleet.md; `scripts/check-docs.sh`.

## Built differently from the above (2026-12-19)

- The button shows the restart flag's model when its family differs from the last answer's, so a
  change shows at once instead of after the next answer; a new choice is labelled by its alias
  (`Now on Sonnet · low`), since the app can't know the alias's version before an answer.
- The sheet has a **Use the profile's default effort** text button (shown when an effort is set),
  which sends effort `default`; the sketch had no control for it.
- `Couldn't switch to …` names model and effort.
- Effort falls back to radio rows under 328 dp of content width (a 360 dp screen minus padding) or
  above font scale 1.3.
- New session refuses a start whose `@machine` lacks `session_model` while a model or effort is
  picked, rather than dropping the pick.

## Open questions (resolved)

1. **Typed + restore vs. restart.** *Restart* (spike (a)).
2. **Model pill in the list always?** *Only when it differs from the profile default.*
3. **Remember the last pick for new sessions?** *No.*
4. **Pool routes for running sessions?** *Not in v1; not for new sessions in v1 either (follow-up).*
5. **Show effort that comes only from settings or the model default?** *No on the button; yes in
   the sheet and Details, as `medium (profile default)`.*
6. **"Make this the profile default"?** *Not in v1.*
7. **Wake a stopped session as soon as the change is made?** *No: the flags are patched and the
   change applies with the next message.*
