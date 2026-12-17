# Assistant: keeps every session moving, takes ideas to shipped

Status: draft for the owner's approval, 2026-12-15. First of two projects. The second, an email/text/chat triage
layer in the spirit of a morning-brief assistant, gets its own design after this one ships.

## Intent

The owner runs many Claude Code sessions across the fleet and spends most of their time on product decisions. Two
things waste that time today:

1. **Builds stall after the owner asks for something.** A history mine of ~870 owner messages over five weeks
   found the main causes: sessions ending on an optional "Want me to…?" (~130 times; the answer is nearly always
   yes), section-by-section sign-off (~90), permission dead ends handed back as "run this yourself" (~96),
   "should I merge/ship?" (~20), "done" with loose ends (~15), and re-asking rules already given. The owner wants
   an idea to go from "mentioned once" to merged, released and deployed, with questions only up front.
2. **They get lost** in fast-moving session terminals and can't tell what is being tracked or handled for them.

The assistant is an always-on part of pooltime that watches every session on the fleet, answers what the owner
would answer, holds only what truly needs them, takes new ideas through research → one batch of questions → build
→ ship, and always shows its plate: what it tracks, what it handled (with why and undo), and what needs the owner.

It learns how the owner answers. Once a pattern is clear and unambiguous, it stops asking about it without being
told to, says so once, and can be corrected.

### Owner decisions (2026-12-14/15)

- Ideas → shipped software comes first; triage of email/texts/Linear/Slack is the next project.
- It also stays on top of **existing** work, not only sessions it starts.
- Up-front questions: a quick one on the spot only if an idea is truly ambiguous, then one batch after a research
  pass; ideas history fully covers go straight to building.
- It learns from observed answers; after a clear pattern it stops asking.
- Approach: an always-on core inside pooltime with short Claude runs for judgement (below).
- The clickable prototype's concept is right. "Do it later" must snooze and remind, not vanish. Keep borrowing
  from similar products where it helps.
- From the owner's prototype notes: **manual control always** (drop into any session and drive it by hand; take
  over from the assistant and hand back; this may relax as trust grows); **own words everywhere** (reply, correct
  or give rule feedback in free text, with suggested answers only as shortcuts); **organised by project the same
  way on every screen**, because many projects run at once; rules are **found, edited, removed and auto-maintained
  like memory**; **no brief**: Today is action items plus the live state of everything else.
- **Opt in gradually** (2026-12-15): the owner turns autopilot on per project and per session, starting with
  low-risk work, and widens it as confidence and data grow. Projects are handled with different rigour (a
  customer-facing product much more strictly than infrastructure or hobby projects).
- `pooltime view` and the Claude Code status line get the assistant too, not only the app.
- **Profiles are separate tenants** (2026-12-15): the owner wants automation on the work profile too, run on the
  employer's spend, with nothing crossing between work and personal: rules, memory, spend, stored data, and later
  the Slack/email/MCP connectors of the triage project are all per profile.

## Goals

- Every stuck session is noticed within a minute and either moved on or held for the owner with one standalone
  question that carries its context and exact steps.
- Nothing the owner mentions gets lost: ideas captured from the app, the view, the CLI or any session.
- An idea with no ask-first decisions reaches shipped with zero owner messages after capture.
- The owner can always see: what needs them, what was handled (why, precedent, undo), what is being tracked and
  when it is next checked, and the rules in force.
- The owner can always take over: open any session, message it in their own words, stop or rewind it, and mark it
  "I'm driving" so the assistant stays out until handed back.
- Standing rules are readable and editable, and grow from the owner's answers.
- The assistant spends from its own allowance of the pool and shows it.

## Constraint: build alongside, don't regress

*Owner decision:* the owner keeps using today's `pooltime view` and phone app until the new assistant experience has
been tried and works. So everything is built **adjacent** to the existing code: new server module and routes, new
agent command, new screens or a separate entry point in the app and the web client, all behind
`[fleet.assistant] enabled` (off by default), and every project starts at the `watch` level (nothing sent; see
Autopilot levels). Existing screens, protocol messages and behaviour
don't change unless they are purely additive (e.g. a new optional field). The generic push behaviour only changes
for sessions at a level that can send (`safe` or `autopilot`). Existing tests must keep passing
unchanged, and every phase is releasable with the assistant off.

## Non-goals

- Email, texts, calendar, Linear, Slack triage and life admin (next project).
- Interactive terminal sessions and Herdr panes (the agent only reports background sessions today; the Herdr
  driver project adds them later, and this design must not assume they are absent forever).
- Claude cloud sessions (no documented way to read them).
- Acting in repos other people share beyond what the owner already does there (see Rules).
- Multiple owners.

## Anti-goals

These would make it a failure even if it technically works:

- **Stalling**: any assistant-driven step ending on an optional offer, or waiting on the owner for something that
  isn't an ask-first type.
- Asking what history already answers, or re-asking a standing rule.
- Acting on an ask-first type (money, going public, contacting people, a new direction or visual taste, secrets
  or destructive actions, physical/console steps) without the owner.
- Repeated pings for the same held item; progress pushes. (Complaint seen with Claude Code's needs-input
  notifications and with Dots' approval prompts.)
- Silently resolving a held item: no auto-approve on timeout (the Jules plan-timer complaint).
- Wrong or silent "needs you" signals: a ready-for-review PR shown as a question, or a held item with no push.
- Summaries that pass off unreviewed work as reviewed; anything shipped links to its PR/diff.
- Eating the pool: the owner's own sessions must not run out because of the assistant.

## Approaches considered

1. **Core inside pooltime + short Claude runs for judgement (chosen).** A deterministic loop in the fleet server
   holds the plate, ideas, held questions, decision log and rules, reacts to fleet snapshots and timers, and acts
   through existing fleet commands. Anything needing thought runs as a short read-only `claude -p` on a fleet
   machine. The loop never "ends a turn", which removes the top stall causes by construction, and it sees inside
   sessions, which no comparable product does. Cost: more code; needs an always-on host (the fleet server already
   is one).
2. **One long-running "chief of staff" Claude session** using pooltime's MCP tools and scheduled jobs. Fastest to
   start, but it has exactly the failure modes being fixed: ends turns, compacts, hits API errors, gets blocked on
   permissions. Rejected.
3. **Adopt Hermes Agent and wire it to pooltime.** Free memory files, cron and messaging, but it can't supervise
   Claude Code, its memory bloats, and it's a separate stack. Rejected; its good ideas are borrowed instead.

A throwaway spike (`poc/assistant-spike`, a Python watcher over `pooltime view --json` with a `claude -p` judge)
confirmed the judgement shape on real sessions: of four stuck sessions it held two correctly (console/hardware
steps only the owner could do) and resolved two (one applying a decision the owner had just made; one a guess it
correctly marked medium confidence).

## Design

### Architecture at a glance

```
 phone app (KMP: Android + iOS)    web client (same KMP code)    pooltime view (Rust TUI)
            \                               |                     /   list + Assistant mode + item card
             └──── HTTPS /fleet/v1/assistant/* + snapshot brief (via /events) ────┘
                                            │
 fleet server (Rust, always on; the LXC today)
 └─ assistant module
    ├─ loop: snapshot changes + 30 s tick → resolve level/care → grace → peek → judge → decide → act
    ├─ levels: session override > project > default, capped by profile and Pause
    ├─ decide: hard limits, then level × care (pure, the only gate for sending)
    ├─ store (fleet.db, every row tagged with its profile): items, activity, settings, figures,
    │  fingerprints · rules/<profile>.md · decisions.md; text kept only where the profile allows
    ├─ budget per profile: pooled = share of the pool's usage (project `pooltime-assistant`) + cap;
    │  other profiles = their own daily cap (their own account's spend)
    └─ pushes: held items through the existing FCM path (profile label, notification categories)
                                            │  existing acked command delivery (peek, judge, compare, reply)
                                            │  report answer: counts + this machine's session levels
 agents on the laptop / Mac minis (Rust)
 ├─ judge / compare: read-only `claude -p` (Read/Grep/Glob, JSON schema, no session saved), in the
 │  session's profile, from a `pooltime-assistant` work dir so the pool counts it as the assistant's
 ├─ reply / dispatch / stop on Claude Code sessions (unchanged)
 └─ assistant-status.json ──► `pooltime statusline` clause in every connected profile ("✻ 3 need you · safe")
```

- **Rust** for everything server-side and on machines: the assistant module in the fleet server, the new `judge`
  and `compare` agent commands, new routes, the `pooltime view` mode and card, and the status line clause. Same
  crate, same gates (fmt, clippy, tests).
- **Kotlin Multiplatform** for the clients: new screens in the existing app (`apps/mobile`, Android and iOS) behind
  the assistant flag, written in shared code so the web client project can reuse them in a browser target. The
  assistant only adds routes and snapshot fields; clients render them.
- **Claude** only inside `judge` and `compare` runs on agent machines, which can read the repos, memory and
  transcripts there; the server never runs a model itself and never holds a model credential.
- **Additive only**: new routes, two new agent commands behind a new capability, optional snapshot and report-answer
  fields. Older agents, views and apps keep working; with the assistant off nothing changes.

### Where it runs

A new `assistant` module inside the fleet server (`pooltime server`, or the server inside `pooltime serve`). It is
off unless `[fleet.assistant] enabled = true`. The fleet server is the always-on, backed-up host, already sees
every machine's sessions, already routes commands to agents and already sends pushes.

State lives in `fleet.db` (new tables, each row tagged with its profile) plus one owner-editable rules file per
profile, `fleet/assistant/rules/<profile>.md`, which is the source of truth for that profile's standing rules
(re-read when it changes). Decision history is also exported to
`fleet/assistant/decisions.md` for reading without the app.

### The loop

Event-driven, not polled on a long timer (the "misses urgent items between polls" complaint about Duet):

- **Snapshot changes** from the registry (the same feed `push/watch.rs` uses): a session becomes blocked, its
  status turns `waiting`, it finishes, its PR/CI badge changes, it vanishes.
- **Timers** from the plate: each tracked item has a `next_check` (e.g. "after Sunday's maintain run", "re-check
  Sentry daily for 7 days", a snoozed held item's reminder).
- **Captures**: a new idea, an owner answer, a correction.

Each event becomes at most one **judgement** per (session, stall fingerprint). The fingerprint is the session id,
its `needs` text and its transcript length, so the same stall is never judged twice and never pinged twice.

### Not talking over the owner

*Designer's call.* A stall is judged only after it has persisted for a grace period (default 90 s), and only if
the owner hasn't messaged that session in the last 10 minutes (from the transcript, any view or the app). Just
before a reply is sent, the session's fingerprint is checked again; if it changed (the owner or the session moved
on), the reply is dropped and the stall re-judged if still stuck. The app and view mark a session as "assistant
is answering…" while a judgement is in flight, with a "leave this to me" toggle per session.

### Detecting stalls

From the snapshot (`state`, `status`, `needs`, `activity`, PR badges) and the transcript tail the agent already
serves:

| Stall | Signal |
|---|---|
| Question | `blocked` with `needs` text, or a pending AskUserQuestion |
| Permission | `blocked` on a tool approval (`needs` starts "approve …") |
| Offer | `done` and the last assistant text ends on an optional next step ("Want me to…?", trailing `?`) |
| Loose ends | `done` while its PR is open, CI is pending or failed, or background work it started is still listed. Loose ends that ask the owner nothing go to To check, not Needs you, and push nothing |
| Silent end | `done` after an API error or interrupt with work unfinished |
| Waiting | "waiting on CI/merge queue/…" with no watch armed |
| Buried ask | the session asked the owner something in its text but kept working (state `working`), so nothing is blocked and the ask is easy to miss (owner: long RV sessions do this) |

Buried asks are found by a cheap scan of each finished turn's assistant text for questions aimed at the owner. The
assistant answers them like any other stall (the reply is queued as the session's next message), or surfaces them
in Needs you marked "asked mid-thread · it kept going", with when the session will need the answer if it said.

### Drift check

*Owner request:* something like Claude Code's auto-mode classifier that checks each step is heading the right way,
not down a rabbit hole. At each turn end, a cheap judgement compares what the session did in that turn (tool calls,
files touched, its summary) with its ask and plan (the first prompt, the plan file or todo list if any, and the
idea's brief for assistant-started builds). When the work clearly isn't in the plan for a sustained stretch
(default 30 minutes or 3 turns), it nudges the session back ("that isn't in the P6 plan, back to P6.2") and
records it. If the detour might be intended, it nudges and also shows an "Off course?" item so the owner can say
"let it continue". Drift checks are sampled per turn, never per tool call, to stay in budget.

### Judgement runs

A new agent command, `judge`, runs a headless, read-only `claude -p` on the machine that has the session's repo,
in the session's own profile:

- tools: `Read, Grep, Glob` only (no edits, no shell); `--no-session-persistence`; `--json-schema` output;
  read access to the profile's memory folders and transcripts, the repo, and the rules text passed in the prompt.
- input: the rules, the session's name/project/state/needs, and its transcript tail.
- output: `stall`, `verdict` (`reply` | `hold` | `leave`), `ask_type`, `reply` text, `owner_question` with steps,
  `reason`, `precedent` (the rule, memory file, PR or past answer it followed), `confidence`, and a
  `decision_key` naming the kind of decision (e.g. `merge-own-pr/<repo>`) for learning.

The judge prompt says to look before deciding and to cite precedent. A medium-confidence verdict is labelled
"guessed" everywhere it appears.

### Acting

Through existing fleet commands only: `reply` (the session's next message), `dispatch` (start a session), `stop`.
Rules for acting:

- **Deploys are separate from merges.** A standing merge rule never covers a deploy that deletes or purges data,
  runs an irreversible migration, or changes something public; the assistant merges and holds the deploy for the
  owner (found in the usability review: a retention purge would otherwise have shipped under "merge own PRs").
- `reply` with **high** confidence: sent.
- `reply` with **medium** confidence: sent only if the step is reversible and stays private (no merge to a shared
  branch, no publish, no message to anyone); otherwise held as "check my guess". Shown as "guessed" with undo.
- `hold`: becomes a **Needs you** item, pushed once.
- Replies to offers say yes and tell the session not to stop to ask that kind of thing again; replies to loose
  ends tell it to finish them.
- Permission prompts: the assistant never approves a tool permission. It replies with a route that avoids the
  blocked command where one exists, or holds. (Whether a reply can answer a pending permission dialog at all is
  unverified; the builder must check and otherwise treat permission stalls as hold-or-reroute.)
- **Undo**: tells the session to revert the step, or for a merge opens a revert PR.

### Autopilot levels: opt in per project and per session

*Owner request:* start with the assistant managing low-risk work in a few places and widen it as trust and data
grow; treat projects with different rigour. Two settings, per project, overridable per session:

**Level**: how much it may do.

| Level | Notices stalls | Judges them | Sends | Use |
|---|---|---|---|---|
| `off` | no (fleet state only, no transcript text read or stored) | no | no | other people's or work profiles |
| `watch` | yes, lists them in Needs you with the session's own question (loose ends that ask nothing go to To check) | no | no | the default: free, no model runs |
| `shadow` | yes | yes, and shows "I would have said …" beside each item | no | gathering data before trusting it |
| `safe` | yes | yes | only low-risk steps (below); the rest held with its suggested answer ready | first real use |
| `autopilot` | yes | yes | everything the acting rules allow | trusted projects |

**Low-risk steps** (what `safe` may send): continue with the session's own recommended next step when it is
reversible and private; finish loose ends on its own branch (fix CI, push, re-arm a watch); "continue" after a
silent end; answer a question only when a standing rule answers it word for word (a cited rule, not a guess).
Never at `safe`: merges to a shared branch, releases, deploys, anything that leaves the machine or the repo.

**Keyword screen** (code, not rules): after the hard limits and the confidence check, a fixed word list (merge,
release, tag, deploy, publish, public, force pushes, delete, drop, `rm -r`, purge, migrate, pay, paid, purchase,
invoice, price, email, message, slack, tweet, post, secret, token, password, credential, key) is matched against
the session's question, the judge's question and the reply: whole words, any case, with simple endings and noun
forms ("merged", "deployment", "migration", "publication"). A match holds the reply ("keyword screen: WORD").
At `safe` it always holds. At `autopilot` (and so in what `shadow` records) it gives way only at `relaxed` care
when the judge cited a standing rule and the profile's rules file has one to cite (a list item outside
"Always ask"). It over-holds on purpose: a held item only means the owner is asked.

**Care**: how sure it must be, whatever the level.

| Care | Sends at | Merges / releases | Learning | Drift check |
|---|---|---|---|---|
| `strict` | high confidence only; guesses are always held | held unless a rule scoped to this project allows it | proposes a rule for the owner to accept; never adopts one alone | after 15 min or 2 turns off plan |
| `normal` | high; medium if reversible and private | per the rules | adopts after 3 consistent answers | after 30 min or 3 turns |
| `relaxed` | high; medium if reversible | per the rules | adopts after 3 consistent answers | after 60 min |

Care also picks the judge model: `strict` always uses the profile's default (strongest) model, `normal` and
`relaxed` a cheaper one for routine stalls. Hard limits apply at every level and care.

**How a session's setting is found**: the session's own override, else its project's setting, else the default
(`watch`, `normal`). The profile caps it: a profile set to `off` (by default every profile that doesn't use the
pool, e.g. a work profile) keeps all its sessions at `off`. A global **Pause** caps everything at `shadow` until
resumed. Assistant-started builds (Phase 2) default to `autopilot` with their project's care.

**Where it is set**: from the app, `pooltime view` (`l` on a project or session) or the CLI (`pooltime view
assistant level shop-app safe --care strict`). Stored on the fleet server; the config file only sets defaults and
profile caps. Every change is logged in Activity.

**Data to decide with**: each project shows how its last decisions went, so raising a level is an informed call.

- In `shadow`, when the owner answers an item the assistant would have answered, a cheap judgement compares the
  two (same intent or not) and records **matched** or **differed**, and what kind of decision the owner's answer
  made (its ask type). The compare runs whether the owner answers from the item or replies to the session any
  other way through the fleet (a view's reply, the phone app) while the session still stands at that stall, on
  the session's own machine and profile. The owner can also mark a would-reply right (`k`) or wrong (`w`) by
  hand, with no model run; a compare never overrides that mark.
- In `safe` and `autopilot`, a sent reply is **kept** only when the owner confirms it (`k`), **undone** or
  **marked wrong**; otherwise it is **unreviewed** and counts toward nothing.
- Per project: "shadow: 18 of 20 matched · 2 differed (both merges)". The figures count from when the project's
  level was last set (a care change keeps them), over the last 14 days at most.
- Raise to `safe`: at least 15 would-replies that `safe` itself would have sent (its rules and the keyword
  screen, at the project's care), at least 90 % of them matched by an owner answer whose ask type is known and
  not always-ask; none, matched or not, where the owner's answer was of an always-ask type; and nothing undone
  or marked wrong. Raise to `autopilot`: at least 15 kept replies and nothing undone or marked wrong. After an
  undo or a "wrong" at `safe` or above it suggests stepping down.
- A suggestion is shown and logged once; it comes back only when its figures grow materially (15 more decisions
  for a raise, one more undo or wrong for a lowering). `x` on the project dismisses it until then. It never
  changes a level by itself.

### The plate

Everything being tracked, each with a state, a one-line summary and when it is next checked:

- sessions it is steering (all personal background sessions, and its own builds);
- waiting-on-time items (a scheduled run, a quiet period before closing something);
- PRs it is carrying to merge;
- ideas in flight;
- held items, with snooze ("do it later" → pick a time; re-pushed once at that time).

Summaries are one line per session, rewritten when the session's turn ends (borrowed from Claude Code's agents
view), and tell the next step and what the assistant will do next.

### Threads: everything a session was asked to do

*Owner request:* sessions often run several things at once (a feature plus a few bugs, one thing leading to the
next), and a session can lose track of something the owner asked for days ago. The assistant keeps a **thread**
for each separate thing a session is doing or was asked to do:

- **Sources**: the owner's asks (the first prompt, later messages, mid-thread asides such as "also, Route B shows
  the wrong duration"), the session's own plan or todo list, things that came up along the way, mock comments, and
  idea or drift decisions that turn into work.
- **Status**: working, waiting on the owner, not started, paused (parked on purpose, e.g. a drift detour kept on a
  side branch), done (with evidence: a commit, PR, merged change, test, or
  the session saying so with something to point at), or **lost track** (an ask with no progress, not in the
  session's plan, after a quiet period; or the session finished without doing it).
- **Follow-up**: for a lost thread the assistant asks the session ("Is the GPX timezone bug fixed?") by default and
  records the answer; a session that admits dropping it picks it back up, or the owner can move it to its own
  session or drop it. If the follow-up doesn't resolve it, it goes to "To check" on Today.
- **Where it shows**: in each session's view ("Threads in this session", the ones needing attention first) and
  combined for the whole project on the project page ("Everything asked or started in …", lost track first, done
  collapsed), so the owner can see a project's status across sessions at a glance. `pooltime view` gets the same in
  its session peek and a project view.

Threads are kept up to date by the same per-turn scan as buried asks and spotted ideas, so they add no new
polling. Each thread links back to the message where it was asked.

### Ideas spotted in sessions

*Owner request:* ideas that come up inside sessions shouldn't be lost. The same per-turn scan flags idea-like
asides ("later we could…", "a follow-up would be…") and adds them to Ideas as **spotted**, quoting where they came
from. The owner can file one to the project's backlog on its tracker, start it, or dismiss it. Each project names
its tracker in the fleet config (e.g. Linear for one product, GitHub issues for another). Filing follows a learned
rule once the pattern is clear (e.g. "ideas from this project go to its backlog").

### Ideas → shipped

1. **Capture** from anywhere: the app (Ideas composer), the view, `pooltime idea "…"`, and an MCP tool
   `capture_idea` so any session can hand one over ("note that for later"). The MCP tool posts to the fleet
   server with the machine's agent credential through a new capture-only route (machine tokens still cannot
   start sessions). **Owner decision:** ideas captured by a session (rather than typed by the owner in the app,
   view or CLI) land as "proposed" and need one tap from the owner before research starts, since a session may
   have read untrusted text. Ideas the owner types go straight through.
2. **Quick check**: only if the idea is ambiguous at the level of "which product/repo is this", one question
   on the spot.
3. **Research**: a longer judge run (read-only plus web search) that mines memory, repos, specs, PRs and past
   sessions, and writes down every decision history answers with its precedent.
4. **One batch of questions** for what history doesn't answer and the owner would want to decide (the ask-first
   types). One card, all questions at once (borrowed from Devin's batched requests). None if history covers it.
5. **Build**: dispatches a background session in the right repo with a brief: the idea, the decisions and
   precedents, the owner's answers, the rules, and "do not stop to ask; the assistant answers for the owner". The
   session uses the project's normal flow (design → plan → build → review), but section sign-offs go to the
   assistant, not the owner.
6. **Carry to shipped**: the build session is supervised like any other: PR → CI → merge → release → deploy
   wherever the rules allow, then one push: "X is live", with the decisions made on the owner's behalf.

### Activity log

*Owner request:* every response and correction is tracked. The activity log records everything the assistant did
(replies, nudges, holds, merges, filings) with why and precedent, and everything the owner said to it (answers,
free-text replies, right/wrong, corrections, rule edits, take-overs). It's filterable by project, session and kind,
it's the evidence learning draws on, and every entry links to its session.

### Learning rules

- Every held item the owner answers, and every handled item they mark right or wrong, is evidence for its
  `decision_key`.
- After **3 consistent answers and no corrections** for the same key, with no ambiguity in how they were
  answered, the assistant adopts a rule, writes it to that profile's rules file with its evidence, and says so once in the feed and
  under "Tidied up by itself": "I'll stop asking about X; undo". (The owner's words: once it's sure, it shouldn't keep asking.)
- A correction ("wrong — ask me next time", or free-text feedback on a rule or a handled line) removes, narrows
  or rewrites the rule and records an always-ask entry for that key where it applies.
- **Maintenance like memory**: the assistant merges overlapping rules, narrows rules after corrections, and prunes
  rules unused for a long time or made obsolete (e.g. the thing they refer to is gone). Each change appears once
  under "Tidied up by itself" in Rules, with undo.
- The owner can search, edit, remove and give free-text feedback on any rule except the hard limits.
- **Hard limits that are never learned away**: contacting people becomes at most "draft ready, one tap to send";
  spending money is always asked; secrets and deleting others' data are always asked.
- Rules are scoped (a repo, an org, all personal repos) and say where they came from; the Rules screen groups them
  by scope.

### Starting rules

Seeded from the owner's memory and the stall mine:

- **Never ask**: merge own PRs on personal repos after green CI; pooltime releases; push reviewed commits;
  re-arm CI/merge-queue watches; apply the session's own recommendation when not ask-first; small follow-ups;
  big-chunk ticket splits; fix flaky or pre-existing failures; post-release upgrade of dev machines; don't
  re-confirm standing rules.
- **Always ask**: money; going public outside pre-approved channels; contacting people (draft only); new
  direction, scope or visual taste (show options side by side); secrets, keys, production config, force pushes,
  deleting others' branches or data; physical/console steps.
- **Repos others share**: open PRs and answer reviews; merge or contact people only where the owner already does
  that kind of thing there (scoped rules decide, per repo/org).
- **Profiles**: see "Profiles are separate tenants" below. Phase 1 builds on the fleet profiles work (#84, #87,
  #89), which lands first.

### Profiles are separate tenants

*Owner decision:* each Claude profile (personal, work, …) is its own tenant for the assistant. Work automation runs
on the work profile's own Claude account, the employer's spend, and nothing crosses between profiles.

- **Spend**: judge and compare runs always run in the session's own profile (its settings dir, so its own account
  or the pool, whichever that profile uses). A work session is never judged on the personal pool, and the reverse.
  Each profile has its own budget: the pooled profile a share of the pool (§Budget), any other profile a daily run
  cap of its own.
- **Rules**: one rules file per profile (`fleet/assistant/rules/<profile>.md`). The personal starting rules (merge
  own PRs, releases, …) seed only the pooled profile; another profile starts with the hard limits and an empty
  never-ask list, so nothing personal is assumed at work. Hard limits are shared, in code.
- **Context**: a judge run gets only its own profile's memory folders, transcripts and rules; learning evidence,
  figures, ideas and threads are kept per profile and never feed another profile's decisions.
- **Data**: every stored item, activity entry, setting and figure carries its profile. Per profile, `store_text`
  decides whether derived text (questions, replies, reasons, owner answers) is kept on the fleet server. Default:
  on for the pooled profile, **off for every other one**, so work text never sits on the owner's personal server.
  With it off, the server keeps only references (session, stall kind, level, outcome) and fetches the text live
  from the machine (the existing `peek`) when the owner opens an item; a verdict's text lives in memory only.
- **Levels**: each profile has a maximum level, a default level and a default care. Defaults: the pooled profile
  is uncapped; every other profile is capped at `off` until the owner raises its cap, and then starts at `watch`
  like any project.
- **Surfaces**: the app and view show one profile at a time or all of them with the profile label (the profiles
  work's switcher); Projects group by profile; pushes carry the profile label (§Pushes); the status line in a
  session counts only that profile's items.
- **Later connectors** (the triage project: Slack, email, texts, Linear, MCP servers): configured per profile, and
  a profile's assistant only reads and acts through its own profile's connectors. A work message never reaches the
  personal assistant, and the reverse.

### Surfaces

**Session screen**: the app's current full session screen stays as it is for viewing and controlling a session
(owner decision). The assistant only adds two things to it: messages it sent on the owner's behalf are labelled,
and a Take over / Hand back switch.

**Layout** (clickable prototype: `docs/superpowers/specs/assets/2026-12-15-assistant-prototype.html`, placeholder data; v8,
after the owner's notes, a role-played usability review and a cleanliness pass).

*Owner decisions:* **everything lives under its session.** Questions, mid-thread asks, drafts waiting for OK,
mocks waiting for comments, drift checks, guesses and spotted ideas all sit inside the session they came from,
because the owner answers by opening that session and reading a little history for context ("I don't want things
dispersed"). Tabs: **Today · Projects · Ideas · Activity · More** (More holds Rules, Chat, Pool and the
assistant's settings). The goal is a calm, clear structure that never overloads: what needs the owner is
unmistakable, and everything else recedes.

- **Today** is a headline ("Four sessions need you"), one line on what was handled since the owner last looked, and
  a short list of sessions that need them: one line per session saying what it needs and its urgency once
  ("Needed in about 20 min", "Draft waiting for your OK"). Below that, a quieter "To check when you have a minute"
  list (deletes data, off plan, new rule, guess), also one row per session. "N sessions working" and "N ideas
  spotted" are collapsed lines. No inline actions on Today; clicking a row opens its session with the item in focus.
- **The session view is where the owner acts.** Top: what it needs (the question with suggested answers and Snooze;
  a draft to edit and send; a held deploy with the risky line; drift choices; a guess to confirm), with "if you
  don't answer" and "why it came to you" as two quiet lines. Then recent history with the ask highlighted, then
  its mock (latest version and open comments, opening full-width to annotate) and ideas it mentioned. A composer is
  pinned at the bottom with Take over, Stop, Rewind and Files. On desktop it opens as a right-hand pane beside the
  list; on the phone it's full screen with Back. This is the assistant's layer over the existing session screen,
  which stays available unchanged for the full transcript.
- **Projects** list their sessions, needs-you first, with the project's goal and plan progress.
- **Ideas** show which session each came from and link there; Build it / Just note it when typing one.
- **Activity** has timestamps and day headers, links every action to its rule, and shows corrections with the rule
  before and after. Rule changes the assistant makes itself are logged here.
- **Visual and copy:** neutral greys; one amber accent for "needs you"; red only for real risk (e.g. deleting
  data); no decorative pills, borders or icons; hierarchy from type and spacing; short first-person copy ("I
  handled 7 things since you last looked at 23:40").
- **Deploys** that delete data, run irreversible migrations or change something public are held even when the
  merge was covered by a standing rule, and a held deploy counts as **needs you** (shown with a red "Deletes data"),
  not as something to check later.
- **Nothing that needs action can be missed, nothing else clutters** (quality pass, prototype v8): "To check" lists
  one row per item even when its session also needs the owner; snoozed questions stay visible as a collapsed line
  with "bring it back now" (and warn if the snooze passes the question's deadline); every action updates its thread,
  session line, history and Activity together and can be undone; Activity entries that are still open say so and
  link to their session; "lost track" is shown in plain bold, not red, because red means real risk.
- The session view runs: needs you → recent history → to check → mock → threads (done collapsed), so the context
  for an answer is right under the question.

**`pooltime view`**: the existing list stays as it is, with three additive touches, plus a new Assistant mode
and an item card.

- *Existing list*: the header's third line gains one quiet clause when the assistant is on ("3 need you · 7
  handled since 23:40"); a session the assistant is acting on shows "answering…" or "answered 2m ago" in its
  detail text; a session at `shadow` or above shows its level at the right edge in grey. Nothing else changes.
- *Assistant mode* (ctrl+s cycles to it, after Machines, only when the server has the assistant on): Needs you
  (one line per session: project · session, what it needs, level, age, deadline), To check, Handled and
  Working as collapsed counts, then Projects with level, care and the shadow/kept figures. Keys: `enter` item card,
  `o` open the session (the existing full-screen attach), `r` reply in your own words, `t` take over / hand back,
  `l` level, `c` care, `x` dismiss, `u` undo, `P` pause all (`p` stays the profile switcher from the profiles
  work, and the mode shows only the chosen profile's sessions).
- *Item card* (`enter`): the question with numbered suggested answers, "if you don't answer" and "why it came to
  you" as two grey lines, "I would have said …" in shadow, the last few history lines with the ask marked, a
  one-line threads summary, and the reply line at the bottom. It is the TUI form of the app's session view; `o`
  goes to the full session.

Sketches (placeholder data; column widths are the builder's):

```
 ▐▛███▛█   Claude Code fleet · pooltime v1.14.0 · Claude Code v2.1.350
▝▜██████▀  New sessions: placed automatically   pool 6/8 · wk 3.7 used · 5.0 left
 ▝▝   ▝▝   2 machines · 9 sessions · 3 need you · 7 handled since 23:40

 Needs input
 ✻ checkout-v2     shop-app       Deploy deletes old orders: OK to run?          12m      shadow
 ✻ router-vlans    homelab        Reboot the switch, then say done                40m        safe
 Working
 ⠋ route-sync      trip-planner   answering…                                        1h   autopilot
 Done
 ✻ release-1.14    pooltime       answered 2m ago                                   3m   autopilot
```

```
 Assistant · 3 need you · 7 handled since 23:40 · 5 working             budget 4% of 15% this week

 Needs you
 ▸ shop-app · checkout-v2       Deploy deletes 1,204 old orders: OK to run?     shadow     12m
   trip-planner · route-sync    Asked mid-thread: export archived routes too?   autopilot  1h · needed in ~20m
   homelab · router-vlans       Console step: reboot the switch, then say done  safe       40m

 To check
   shop-site · seo-fixes        I would have fixed "recieve" on 3 pages         shadow

 Handled since 23:40  7 ▸       Working  5 ▸

 Projects            level       care      last 2 weeks
   shop-app          shadow      strict    18 of 20 matched · 2 differed (both merges)
   homelab           safe        relaxed   16 sent · 15 kept · 1 unreviewed · move to autopilot?
   trip-planner      autopilot   normal    23 sent · 19 kept · 3 unreviewed · 1 undone
   shop-site         shadow      strict    4 of 4 matched
   work profile      off

 enter card · o open · r reply · t take over · l level · c care · u undo · P pause all · ? help
```

```
 shop-app · checkout-v2                                         shadow · strict · held 12m
 ─────────────────────────────────────────────────────────────────────────────────────────
 Deploy runs migration 0042, which deletes 1,204 orders older than 2 years. OK to run it?

   1  Run it now        2  Hold until Monday        3  Deploy without the purge

 If you don't answer: nothing deploys; merged PR #218 waits.
 Why it came to you: deletes data (always asked).
 I would have said: 3, deploy without the purge.

 Recent
   23:41  you       ship the retention work tonight
   23:52  session   Merged #218 after green CI
 ▸ 23:53  session   Ready to deploy. Migration 0042 purges orders older than 2 years. Run it?

 Threads  2 working · 1 done · 1 lost track (GPX timezone bug)

 › your answer, or 1-3                           enter send · o open session · t take over · esc back
```

**Status line**: `pooltime statusline` (already wrapped into connected profiles' status line) gains an assistant
clause after the pool segment, from a local cache the machine's agent writes (counts and levels only, no session
text, no network call; counts only for the profile the status line runs in, from its `--wrap <profile>`):
`✻ 3 need you` in amber when something needs the owner, nothing when nothing does; and in
a session the assistant supervises, its level (`autopilot · strict`, `shadow`). Clicking isn't possible in a status
line, so it only points the owner to the view or app.

```
~/git/shop-app  main  Opus 5.5 │ pool 6/8 · wk 3.7 used · 5.0 left │ ✻ 3 need you · shadow · strict
```

**Pushes**: only for a new held item, a snoozed item coming due, and something shipped. Never
progress. Uses the existing Firebase push and the categories of the approved notification-settings design
(2026-12-15). *Builder's call, settled by the designer:* for sessions at `safe` or `autopilot`, the assistant
becomes the source of needs-you pushes for the sessions it supervises: the generic "needs input" push and its
reminders are deferred while a stall is being judged, and fire only if the verdict is `hold` (the held item is
the needs-you push; reminders then follow the owner's notification settings). A session it replies to never
pushes. Sessions below `safe` (other profiles, assistant off, `watch`, `shadow`, paused) push exactly as today.

**No brief** (owner decision): Today itself is the catch-up, since it shows what needs the owner and the live
state of everything else.

### What the server stores

Turning the assistant on changes a promise in `docs/fleet.md` (transcripts leave a machine only when a view asks,
and the server keeps them in memory only). *Designer's call:* for supervised profiles, the agent adds the last
assistant text (capped, e.g. 2 KB) to its session report when a session ends its turn, and the server persists
derived text: questions, replies, reasons, summaries and the decision log. Watched profiles send and store none of
it. `docs/fleet.md`'s security section is updated in Phase 1, and turning the assistant off deletes its stored
text after a configurable retention (default 30 days).

### Budget

The assistant has its own allowance per profile (see Profiles are separate tenants). For the pooled profile it is
a share of the pool's weekly capacity (default 15%, configurable), shown in
Today's header. *Designer's call:* judgement and research runs carry a marker (their own project
label in the pool's request attribution, e.g. `pooltime-assistant`), so `usage_by_project` counts them and the
allowance is measured from the pool's own usage over all its accounts. When the fleet server can't reach a pool
(not inside `pooltime serve` and no pool configured), the allowance falls back to a cap on judgement runs per day
and "pause when tight" is off. Judgement runs use a cheaper model where the decision is routine and the default
model for research and ambiguous calls. Near the allowance it stops non-urgent work (research, summaries) before
judgement of stuck sessions; when the pool forecast is tight it pauses itself rather than compete with the
owner's sessions.

## Related projects (split from this one)

The owner's notes added two pieces that are big enough to be their own projects, each with its own design:

- **Web client**: the app on a desktop browser, so the owner can manage everything from a desktop and use Claude
  Code directly only to dig into a session. Likely a web target of the existing Kotlin Multiplatform app (Compose
  Multiplatform for web on Wasm is Beta; Android, iOS and desktop are stable), served by the fleet server.
- **Mocks & artifacts with live annotation**: sessions publish mocks and assets to the fleet; the app and web show
  them with versions; the owner comments on a specific element from any device; each comment goes to the session,
  which publishes the next version and marks the comment done (borrowing from Claude's artifacts).

The assistant's surfaces are designed to work in both, but this project doesn't depend on either.

## Phasing

1. **Supervisor**: stall detection, `judge` command, acting rules, decision log, Needs you + Handled in the app
   and view with free-text reply, Open and Take over, single pushes, per-profile rules files, profiles as separate tenants, autopilot levels and care per
   project and session with the shadow/kept figures, the view's Assistant mode and item card, and the status
   line clause.
2. **Ideas**: capture (app, view, CLI, MCP tool), research, one question batch, build dispatch with brief, carry
   to shipped.
3. **Plate and snooze**: tracked items with next checks, waiting-on-time items, summaries, project grouping.
4. **Learning**: decision keys, evidence, adopted rules with undo, corrections, Rules tab.

The owner may reorder 2–4; 1 is the base for all of them.

## Left to the builder

- Database schema, the exact judge prompt, the `decision_key` taxonomy, and the summary-rewrite trigger.
- How `judge` gets the transcript tail (reuse the transcript route) and the memory folders for a profile.
- Whether a fleet reply can answer a pending permission dialog (verify; otherwise hold-or-reroute only).
- Model choice per judgement type within the budget rules.
- App and view layout details within the prototype's structure.
