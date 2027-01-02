# How pooltime keeps state the same between devices: an audit

1 January 2027, at commit d0164695. Nothing in the product was changed for this. The tests are in
`tests/it/state_sync/` and `StateSyncTest.kt`.

## The short answer

The question was whether poorly built sync and state code is what breaks the app.

**Partly.** The way the session list travels is sound: the app gets the whole list each time, so a
lost update repairs itself with the next one. What is weak sits around it: streams that stay with a
server or machine that is no longer the right one, parts that each work out for themselves whether a
session waits, and messages and notifications that are handed over once with nobody checking. More
than half of the faults that came back (27 of 47) have little to do with sync: they come from
reading Claude Code's files, from moves, restarts and settings.

So no rebuild. The audit proposed five steps; the owner chose something smaller (see "Advice").

## What was done, and what wasn't

- The app's own code (list, conversation, outbox, prompts, notifications) ran against a real fleet
  server over a connection that could be cut or hang. Machines and sessions were made up.
- The made-up machines are quicker than real ones: they report every second (really on a change or every
  10 s) and count as offline after 2 s (really 15 s). That can hide faults that need longer, and a rate
  such as "7 of 54 tries" is one of the test, not of daily use.
- The code of the server, the agent, the terminal view and its pages was read for state, but not every
  file (most of the code for moves wasn't). What comes from reading alone is marked so.
- **Not tested:** the real agent with a real Claude Code, iOS, the app's screens, the browser pages.
  The terminal view's rules were compared with the app's in each sequence, its program wasn't run.
- The history was sorted by reading 161 fixes and their descriptions. One cause was chosen for each,
  by judgement. Take the numbers as sizes, not as measurements.

## Map: who owns what

Path of everything in the list: Claude Code's files → the machine's agent (a full report when
something changed, and every 10 s) → the fleet server (in memory) → each screen (the whole list when
something changed, at most 4 a second).

| What the user sees | Who owns the truth | Own copies on the way | How old it can get | What repairs a lost step |
|---|---|---|---|---|
| A session's state and group | Claude Code; the agent works it out | server; app (also on disk); view | seconds | the next report, the next list |
| An open question | Claude Code | agent's hook, server, app's card, app's picks | seconds; a wrong "still open" has no limit | the next report, if the agent reads it right |
| A permission prompt | Claude Code | agent's hook; text read by each screen | seconds | the next report; not when the agent let go of the hook (#928) |
| "Needs you" flag | server (a script's: the agent) | every screen | seconds | kept on disk, next list |
| A message on its way | the phone's outbox | server's queue (memory), agent's journal | until the conversation shows it | tried again with the same id; the terminal view has no id |
| The conversation | Claude Code's file | app (also on disk) | **no limit** in the two proven cases below | reconnecting, which did not happen there |
| A change shown early ("working", a pin) | the command | each screen by itself | app 4 s, view 5 s or 20 s, page 10 s | the next list, if there is one (#926) |
| Machine online or offline | server | every screen | 15 s | a poll is enough to count as online (#923) |
| A phone notification | server | the phone | – | flags and news are tried again; a question is not (#927) |
| An assistant's list | server, with a version | screens ask for it every 1.5 to 30 s | 30 s | the next look; the best protected piece |

**No version anywhere in the main path.** Reports, lists and answers to commands carry no number and
no time. Nobody can say which of two is newer, nor how old one is.

**One fact, several rules.** These are findings by themselves:

- "Is a question open?" has 7 rules in the agent, "is a permission prompt open?" another 7
  (`open_dialog.rs`, `peek.rs`, `stall.rs`, `dialogs.rs`, `prompts.rs`, `at_prompt.rs`,
  `resume/was.rs`).
- "Does it wait for the user?" is worked out by the server, by the push code and by the app. The view
  uses the server's code; the app has a port written by hand in 5 files.
- In the app itself, the rule that shows a question's card and the rule that holds a message back
  differ. That is the case of 1 January: a message held for a question that no card showed.

## Findings

"Proven" means a test fails because of it. "Reading" means the code says so and nothing was run.

| # | What the user sees | Proven? | How likely | State |
|---|---|---|---|---|
| 1 | After an update of the pool the list stands still, then all machines are "offline", for up to 10 minutes | Proven | At any update while a model request runs; there were 46 releases in 11 days | #916, fixed by #921 |
| 2 | An open conversation freezes when its session moves; new questions don't show | Proven | At each move of an open session | #917, fix in #922 |
| 3 | A message kept while a machine was away answers a question the user never saw | Proven, by chance (7 of 54 tries) | After 15 s or more without that machine, if it asked meanwhile | #923, fix in #930 |
| 4 | A message is held for a question that is over | Proven for the app and server; the cause in the agent was found by the session that fixes it | Happened on 1 January | Being fixed |
| 5 | "Update pooltime on …" instead of the conversation, until the screen is opened again | Proven | Opening a session during a move, or soon after a server restart | #924, assigned |
| 6 | A question right after a reply doesn't show; the session stays under "Working". A second message can close a dialog of several questions | Proven | Short in a live fleet; without an end when nothing else changes. The second effect only with no hook beside the dialog | #926 |
| 7 | A question's phone notification never comes | Proven for the 60 s pause; the other three ways by reading | Seldom while the user is around | #927 |
| 8 | Changing the model takes Allow and Deny away from an open prompt | Reading; a test expects the first half | Low, but then only the terminal helps | #928 |
| 9 | After a server restart, machines stay offline for up to about 10 s | Reading | Each restart | Not filed: see step 2 |
| 10 | An answered question comes back for 1 or 2 seconds | Reading | Often, and short | Not filed: see step 5 |
| 11 | A machine shows as online while what it says is old | Reading | Rare: when listing its sessions fails | Not filed: see step 2 |
| 12 | The view doesn't notice a server that is connected and says nothing | Reading | Rare: a connection that is really dead ends within about a minute | Not filed: see step 2 |
| 13 | A start that timed out is offered again, which can give two sessions | Reading | Low | Not filed: see step 4 |
| 14 | A script's "needs you" goes after about an hour while the script still waits | Reading | Low | Near #900 |

**Dropped:** the terminal view's quick reply does not double by itself. After a timeout it says "may
have your reply already" and puts the text back, so it is there twice only if the user sends it
again. It should still carry an id, as the app's messages do (step 4).

**Checked against other work:** #897, #876, #883, #908, #820, #868, #866, #867, #865, #839, #826,
#489, #877 and #880 cover none of 1 to 8. #866 (words sent in the moment a question opens) is a
neighbour of 3, and step 3 settles both.

### The random sequences

Each sequence is about 60 random steps in one fleet of 2 machines and 3 sessions: questions, plans
and prompts open, are answered here or elsewhere, sessions stop, move and get a wake-up, machines go
silent, results are lost, the server restarts, the phone's connection is cut, down or hangs, and the
phone sleeps and returns. Then everything must be the same within 75 seconds.

**Result: 53 of 60 sequences end right, 7 don't** (seeds 11, 14, 16, 42, 46, 49 and 56), with moves of
the open session left out, as finding 2 would hide the rest.

- 11, 16, 49, 56: finding 5, each after a restart of the server and not only during a move.
- 42, 46: words went into a dialog of several questions, within 4 seconds of another message. Finding 6
  has that effect too, and a scenario of its own proves it.
- 14: words that were held for one question were let go when it was over, and met the next one, which
  opened in the same moment. Only step 3 settles that: a message has to say that it is no answer.

**With the fixes for 1, 2 and 3 together** (#921, #922 and #930), the scenarios for 2 and 3 pass. Of 34
sequences, which include the 7 above, those 7 fail and seed 28. That run was made before a last
correction to the made-up sessions (a plan takes no plain words); without the fixes, seed 28 failed
before that correction and passed after it. Why wasn't looked into. The list after an update (1) is
tested with a real pool and a plain client, not with the app.

Earlier runs had more failures. Those came from mistakes in the made-up sessions, which were corrected.

Run them with `StateSyncTest.kt` in `apps/mobile/core` (its head says how). The server half is in
`tests/it/state_sync/`.

## Why such faults slip through

1. **Each part is right by itself.** In 1, 2, 3 and 5 no single file is wrong. The fault lies in
   what one part believes of another. Reading the app piece by piece can't show that.
2. **The tests stop at the same borders.** The app's tests use a made-up server that always behaves,
   the server's tests a made-up client. No test had both, and none let time pass.
3. **Nothing on the screen says "this may be old".** So a fault looks like a strange state, and is
   reported as one.
4. **A second copy of a rule is corrected later, or never.** 19 merged changes were about that.

## History

15 December to 1 January: 86 of the 161 fixes were about wrong state (53 %). 47 of those 86 came
after an earlier change for the same fact. The longest chain, "a reply is shown until the session has
it, once", took 8 changes.

What each step would have saved, had it been there first (each fix is counted once):

| Step | Of the 47 repeated fixes | Of the 8 faults above (1 to 8) |
|---|---|---|
| 2. The list knows how old it is; streams end with their source | 0 | 4 (1, 2, 3, 5) |
| 3. One answer to "does it wait?" | 7 (#225, #438, #596, #615, #802, #864, #879) | 1 (4) |
| 4. Nothing is handed over just once | 11 (#148, #152, #153, #458, #459, #620, #724, #819, #873, #874, #876) | 1 (7) |
| 5. A version on reports, lists and answers | 2 (#479, #818) | 1 (6) |
| None of them | 27 | 1 (8) |

Two things stand out. The biggest saving is in step 4, not in the list. And step 2 would have saved
none of the old fixes, yet covers half of what this audit found: those faults were there, and nobody
had seen them for what they are. No step saves most of the 47, which speaks against one big change.

## Advice

**The owner's answer, 1 January: this is more than is needed.** Wanted instead are better practices: a
real contract for the API between app, server and agent, and the smallest set of tests that closes the
gaps, without making releases slower. That is looked into separately. The five steps below are not
being done; they stay here as what the audit found and weighed.

The random sequences stay out of the checks of pull requests for now, so that the checks don't get
longer. That was decided while finishing this work and isn't part of the owner's answer.

### Three ways

| | A. Go on case by case | B. Five steps on what is there | C. Rebuild: a log of changes with versions, which each screen replays |
|---|---|---|---|
| Contract between app, server and agent | None written down; each fix adds a rule | Four short rules, one for each of steps 2 to 5 | The order and content of every event, for ever |
| How a test holds all sides to it | Each side tests itself, as now | The random sequences: the app's real code and the real server, later the real agent | A replay test for each side, and for each pair of versions |
| Cost | Small each time; about half of the fixes were for a fact fixed before | 11 or 12 pull requests | All of agent, server, app and view, and both ways at once while older apps are in use |
| Risk | The same faults go on | Low: each step only adds fields, and can be taken back | High: a lost event is wrong for good, where a whole list repairs itself |
| Would have saved | – | 20 of 47 | By estimate the same 20: the other 27 aren't about how the list travels |

**Recommended: B.** C gives up the one thing that works well, and would not save more.

### The steps

Every step only adds fields that older apps, servers and machines ignore. Where a field is missing,
the newer side does what it does today.

**1. Make the random sequences a check of each change.** Small, no risk.
- Once 1 to 7 are fixed: a run on Linux with a few fixed seeds for each pull request, and a longer
  one each night. Until then the known faults would keep it red.

**2. The list knows how old it is.** Small to medium: one pull request each for server, app and view.
- *Contract:* every list says which server process made it and when, and for each machine how old its
  last report is. A stream ends when its server or its machine is no longer the one in charge. A
  machine is online only after a new report.
- *On the screen:* see "How the list knows that it is old".
- *Held to it by:* sequences with silent machines, restarts and a hanging connection, where the
  screen must either be right or say that it is old.
- *Risk:* a limit that is too short shows a warning for nothing.

**3. One answer to "does it wait?"** Medium: 2 or 3 pull requests.
- *Contract:* the server sends for each session what it waits for: kind, id, since when, whether it
  can be answered from here, and whether a message has to wait for it. App, view and notifications
  show that and work out nothing. A message that is no answer says so, and the agent refuses it while
  a question is open. The user can always send anyway.
- *Held to it by:* the sequences compare what the server says with what the made-up session is at,
  and no message may ever become an answer. Then one set of Claude Code's files for the agent's 14
  rules, which become one.
- *Risk:* the agent has a rule that may refuse plain messages after the user typed past a question
  (`dialog_is` in `peek.rs`, by reading). That has to be settled first.

**4. Nothing is handed over just once.** Medium: 3 pull requests that don't depend on each other.
- *Contract:* each message, answer, start and notification has an id, is kept until the other side
  says what became of it, and is done once however often it comes. The agent says which row of the
  conversation a message became, so the app needn't compare words.
- *Held to it by:* sequences that lose results; each text must be there once, or the phone must say
  that it isn't. Notifications with the fake push service.
- *Risk:* a second delivery where an older machine doesn't know the id. The app already asks for that
  ability before it tries again.

**5. A version on reports, lists and answers.** Medium: agent and server first, then app and view.
- *Contract:* a report says when its reading began; a list and a command's answer carry the number of
  the state they contain. A screen drops its own early change once a list has that number, and never
  by a timer.
- *Held to it by:* sequences in which reports come late or in the wrong order.
- *Risk:* numbers start again when a server restarts, so the process's name from step 2 goes with
  them.

Why this order: 1 guards the rest. 2 is cheap, and the user sees it. 3 and 4 save the most. 5 saves
least for its size, and needs 2.

### How the list knows that it is old

Today it doesn't. The app gives a silent connection up after 45 seconds. The view only
notices one that is dead, not one that is merely silent. Both show an old machine's sessions as true.
Until #921, a server that was no longer in charge even went on sending signs of life, so silence alone
is not enough.

With step 2 there are two numbers, both from what already runs:

- **30 seconds without a word from the server.** It sends at least a sign of life every 15 seconds,
  so two are missing by then. The list says "as of 14:02" and connects again.
- **30 seconds since a machine's last report.** It sends one at least every 10 seconds, so three are
  missing. Its sessions say "last heard of 40 s ago", although the machine still answers.

And the server that is being replaced ends its streams, so it can't keep a list alive. Nothing on the
screen is then older than 30 seconds without saying so.

## Left open

- Run the real agent, with a fake Claude Code, in the same sequences. That would test the 14 rules.
- Findings 9 to 14 are not proven.
- How long a real pool takes to finish its requests after an update was not measured.
