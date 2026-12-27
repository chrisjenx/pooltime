# Assistant sessions: one session per project that you talk to, and that runs the others

Status: approved by the owner on 2026-12-27, the experiment first. Replaces the supervisor of
`2026-12-15-assistant-design.md` and the screens of `2026-12-21-assistant-by-project-design.md`, step by step
(see "What goes").

## Intent

The owner runs a dozen or more Claude Code sessions at once. Their words: "The main issue I have is tracking what
each session is doing and that those are not forgetting what is asked of them." And: "I communicate directly with
those sessions and they manage all the other ones".

One of their sessions had already become this by itself. It was started to watch errors, and the owner began to hand
it all their feedback. What it did over five days, read from its transcript:

- **Sorting worked.** A message with 12 separate requests became issues and was handed to four sessions in 3 minutes.
- **Two of the 12 went silent**, and nothing told the owner.
- **It wrote far too much**: about 6,300 words in one night, for 5 messages from the owner.
- **Its conversation was compacted 12 times.** One question to the owner was asked twice, then lost.
- **It also built things itself**, so it was busy when it was needed.

So: keep the session that sorts and follows up, take its memory away from it, and show the owner a list instead of
its prose.

## What the owner decided

- One **assistant session** per project. They talk to it, and it manages the project's other sessions.
- It **only delegates**: "it can lead only and has to delegate, no work".
- It **runs the whole pipeline**: starts sessions freely, follows each through, then cleans up and removes them.
- They should not need to see the other sessions: "they should fall under 'Auto' most of the time".
- What sessions need goes **through the assistant**, so it can stop double work, start scheduled work, keep an eye on
  performance and be proactive.
- The **list of what they asked for, with its stages** is the screen they want. The stages must be **flexible**: one
  project is very complex, another is loose. "As long as the agent can define/provide tooling to decide different
  states", probably while the assistant is set up.
- The **normal session list stays**. An assistant is opened from it. A second mode for assistants is fine, but no
  hard commitment to an assistant-only flow.
- Parts of today's Assistant that make no sense any more **may be thrown away**.
- **Test first**: "we should probably test/experiment how far we can push the tooling". A list in the server and a
  better-equipped hub session are done together, starting with an experiment.
- **Agents are in charge**, "with us hinting/helping/showing/visualizing for them".
- **Only assistant sessions are "shackled"**. The sessions that build and fix "should not worry/care about us": no extra
  tools, no extra instructions.
- "Don't overload information": show what helps to see and act, nothing more.
- Still in force: two keys to answer, never three; a question comes with its picture and context; past answers and
  guesses only shape suggestions; merges of product changes, releases, money and whatever can't be undone are the
  owner's; profiles never mix.

## Two principles

1. **Agents decide, pooltime helps.** pooltime remembers, shows, reminds and wakes. It says "this has been quiet for 5
   hours" or "another session has this pull request", and the assistant decides what to do about it. Code only refuses
   where something is the owner's (see "Questions and needs").
2. **Workers don't know any of this exists.** A worker is plain Claude Code with a good first message, written as the owner
   would write it. It gets no request ids, no reporting duty, no new tool, hook or rule. What pooltime needs to know it
   reads from outside (state, dialogs, text, pull requests, commits), and the rest is the assistant's to find out by
   reading or asking in plain words.

## Goals

- Nothing the owner asks for is lost, whatever happens to a session or to the assistant.
- At a glance: what needs them, what is moving, what has gone quiet, what is really done.
- They type in one place per project, and the work lands with the right session or a new one.
- Setting up an assistant for a project is one action, and fits that project's own way of working.

## Non-goals

- Email, chat and calendar triage.
- One assistant over several projects. What spans projects is a roll-up made by the server.
- The phone app's screens. They get the same data later; until then the app keeps its session screens.
- A new issue tracker. The project's tracker keeps the details; the list holds what the owner asked and links to it.
- Work profiles in the first phases. Nothing here may make them harder.

## Anti-goals

It has failed, even if it works, when:

- the owner has to read the assistant's prose to know where things are;
- a question waits because the assistant is busy, asleep or broken;
- something shows as done because a session said so;
- the owner finds out late that something was answered for them;
- a loose project has to fill in stages it doesn't use;
- a worker spends words or turns on pooltime's bookkeeping, or behaves differently because it is watched.

## Approaches considered

- **A. A list in the fleet server, with an assistant session working on it.** The server keeps the requests, the stages
  and the questions, and wakes the session. A session that dies or compacts is replaced and reads the list. Costs the
  most to build.
- **B. Equip the existing kind of hub session with a plugin.** Quick to try, and the agent stays in charge. Alone it is
  still a chat to read, and its memory is still its conversation.
- **C. A chat with a live list beside it, as a Claude Code mod.** Feels native, but the chat may take over again. (Tried
  since: a mod's pane does draw in an attached background session, see "Checked already". The experiment uses it.)

**Picked: A and B together, found out by trying.** B gives the role and the tools, A the memory and the page. How much
of A must be code is what the experiment is for: beyond the memory and the wake-ups,
each part of the server is built only once the assistant has shown that it can't do it well by itself.

The first design (2026-12-15) rejected a lone long-running "chief of staff" session because a session ends turns,
compacts, hits API errors and gets stuck on permissions. That still holds, and is why memory, timers and questions
are kept outside it here.

## The experiment

One week, two assistants: one on the project with the most sessions, one on a loose project with few. Throwaway: nothing
of it ships as it is. The steps are in `docs/superpowers/plans/2026-12-27-assistant-sessions-experiment.md`.

**What is built for it**

- **The role**, as a plugin agent file with its limits. It may write only in its own folder in its worktree: the list, its
  stages and its check scripts. The hook refuses any other write and any shell command outside a short list.
- **The list**: a small command over one file there. Add a request with the owner's words, change its stage, note, close.
- **Stages and checks**, which the assistant writes and tries itself, with what any session there may run.
- **A collector** that wakes it, a process of its own: it reads the states of the project's sessions on every machine and says one line when one
  asks something, finishes, fails, has been still for 4 hours, or the owner wrote in it. The assistant waits for it with
  one background command, and a hook doesn't let a turn end without that. It outlives the assistant and says when that is down.
- **The page as a pane** beside the assistant's chat, drawn from the list by a mod in the same plugin. The owner opens the
  assistant from the session list and sees both.

Nothing changes in the fleet server or in what is installed on the machines.

**How it runs**

- **Workers** are started with today's `fleet_start` and not tagged automated, so the owner still sees them in their list
  for this week. That is the safety net: automated ones can't raise a flag and are removed after 30 minutes.
- **Questions** reach the owner as today, from the worker. The assistant gets them too, and writes its suggestion and what
  it would have joined or answered into the list. It answers none. So the week shows what the hold would have been worth.
- **Today's Assistant** is set to `watch` for these projects: it keeps the question dialog and judges nothing.
- **Merging, deploying, releasing** follow the project's own instructions, as they do now. The assistant gives a worker no
  permission it doesn't have, and takes none away.
- **The hub session** there now hands over its open requests, stops sorting, and goes back to watching errors. Its
  transcript is the baseline: requests lost, words written per request, time until handed out.
- **Clean-up**: the assistant removes the workers it started, by the rules under "Done, and cleaning up", and proposes the
  others.

**What it must tell us**

| Question | Look at | If it goes badly |
|---|---|---|
| Does it keep every request? | the owner's messages against the list, by hand | the server takes in and tracks messages (as below) |
| Does it stay out of the work? | edits and builds it tried | stricter limits |
| Can it write its own stages and checks? | how many were right at the first go | more built-in checks |
| Do plain workers do? | what it had to ask them, and what it got wrong about them | the server reads more from outside, never a tool for workers |
| Is it there when needed? | how long the owner and workers waited for it | questions bypass it sooner |
| What does it cost? | words the owner read, share of the pool | fewer wake-ups, shorter turns |
| Does it survive? | replace it mid-week with a fresh one that has only the list | a better hand-over note |

**Go on** when no request was lost, at least 9 in 10 were at the right stage when looked at by hand, the owner read
at most half of what they read before, and they would rather keep it than go back. **Change and run on** when one of
these misses for a reason that is clear. **Stop** when it needed the owner to keep the list right.

What the server certainly has to take over is the list, the owner's messages, the waking and the renewal, since all of
these must outlive a machine. Everything else in phase 1 is open until the week has shown a need for it.

After it, this document is corrected by what came out, and only then is the plan for the product written. The rest of
this design is the best guess before the experiment.

## The design

### Parts

```
 you ── pooltime view ──► fleet server ──────────────► assistant session (one per project)
         list, page        requests, stages, questions,   sorts, hands out, checks, suggests
                           timers, wake-ups, schedules            │ starts, messages, removes
                              ▲                                   ▼
                              └──── state, dialogs, PRs ◄──── workers (listed under Automated)
```

- **Server:** the only memory. It takes in what the owner writes, keeps requests and questions, runs the stage checks
  on agents, and wakes or replaces the assistant.
- **Assistant session:** a normal background Claude Code session on a remote machine, with a role from the pooltime
  plugin and tools on the fleet MCP server.
- **Worker:** any session the assistant started or took on. It is listed under Automated.

### Requests

A **request** is one thing the owner asked for.

| Field | What it holds |
|---|---|
| words | the owner's own words, quoted, and the message they are from |
| title | a few words, written by the assistant |
| stage | where it is, by the project's stages |
| who | the worker that has it, now and before |
| links | issue, ticket, pull requests |
| parent | another request, one level: a big piece of work shows as `3 of 7` |
| history | dated lines: handed to whom, asked, answered (by whom, on what), changed on the way and why, closing note |

What the assistant starts of its own accord (an error it found, a slow build) is a request too, marked **its own**. It
is folded on the page and never counts as something the owner asked.

**Nothing the owner writes is lost.** The server stores the message before the assistant sees it. That covers the
line on the assistant's page and the assistant's own chat (a prompt hook in the plugin reports it, in assistants only).

What the owner types in a **worker** is read from its transcript, from outside. Lines that pooltime or another session
delivered are left out, by the record the server keeps of them. The assistant gets it as a note, not as a message to
sort: most of it is "yes, go on". It makes a request of what is one.

1. A new message is **unsorted**. The assistant splits it with a tool that takes, for each request, a quote from the
   message. Code checks that each quote is in it.
2. It must also say what it left out and why ("praise", "answered at once"). The page shows that under the message.
3. A message still unsorted after 10 minutes shows amber, whatever the assistant is doing.

There is no confirm step. The owner sees the sorted list and can press `x` on a row for "not what I meant", with words.

### Stages

Each project has its own **stages**, an ordered list. The assistant proposes them during set-up, and the owner
approves them.

| Part of a stage | Meaning |
|---|---|
| name | a short word the project already uses: `spec`, `QA`, `main`, `live` |
| group | one of four that pooltime understands: `waiting`, `moving`, `yours`, `done` |
| check | how pooltime finds out that a request has passed it |
| quiet after | how long a request may sit here without a sign of life |
| applies to | optional: which kinds of request have it (`app`, `server`, `docs`) |

**Checks**, from the simplest up:

1. **Built in:** pull request opened, merged, its checks passed, a label; issue closed or in a named state; a commit
   contained in a tag, a release or the last successful run of a workflow; the pooltime version on a machine.
2. **A script** that the assistant writes and tests during set-up, for what only this project knows ("is this commit on the
   live server?"). It gets the request's links as JSON and answers `passed`, `not yet` or `unknown`, with one line of
   proof and an optional link. Limits: 30 seconds, no output but that answer, and it must only read.
3. **Told by a session**, where nothing can be checked, or only a session has the sign-in.

The page draws the difference: `●` checked by pooltime, `◐` a session said so, `○` not yet, `·` doesn't apply.
`unknown` shows as not yet, with why in the row's details.

- A stage in the group `yours` is passed by the owner's own answer to its question, and is then `●`.
- A stage that only a session can tell counts when a session other than the one that built it says so. It stays `◐`.
- A request is **done** when every stage that applies is passed in one of these ways, or the owner says so.

Two examples:

```
 loose    asked → on main → released
 complex  idea → spec* → ticket → building → QA → review → land* → release branch → backend · android · ios · web
```

(`*`: group `yours`, so a request there is under "For you". The last four are side by side: each applies or not.)

- A project may have **no stages at all**. Then there are two: `asked` and `done`, and done means its pull request is
  merged, or the owner or a second session said so.
- More than 3 stages don't fit as dots on a row. Then the row names the current stage in words, with a mark for how it is
  known, and dots only for where the work goes out. The details show them all.
- **Changing them later** goes the same way: the assistant proposes, the owner approves. Requests keep their place by
  stage name, and one whose stage is gone goes to the nearest earlier one.
- Stages and scripts are kept on the fleet server, per profile and project, not in the repo: repos may be public or shared.
  Scripts run on a machine that serves the profile, in a checkout of the project, with what a session there has.
  The server runs only the exact text the owner approved (by its hash); a changed script stops until approved. While it is
  being written, the assistant tries it in its own session, like any command a session runs. That a script only reads is
  asked of it and shown to the owner, not enforced.
- A project is one repository, as in the rest of pooltime. The key is an id of its own, not the repository's name, so
  that several repositories can become one project later. A request may link to any repository.

### Who has it, and double work

- The assistant hands out with one tool: `assign` a request to a session, or to a new one. The tool answers with
  other open requests and sessions that share its issue, pull request or worktree branch. The assistant decides what to do
  about it.
- A new worker gets a first message like one of the owner's: their words, the issue, what is already decided. It runs on a
  remote machine.
- **Clashes** between workers (two deploys, merges that cancel each other's builds) are the assistant's to order, by plain
  messages, as the hub session does now. pooltime helps by showing it what is deploying and merging. What that doesn't
  solve belongs in the project's own tooling (a merge queue, one release note file per change), and the assistant can suggest it.

### Questions and needs

Everything a worker needs of the owner (a dialog, a question in its text, a flag) is caught by the server, as now.

1. The server records it and tells the assistant at once.
2. The assistant may **hold it for up to 2 minutes**: to join it with the same question from another worker, to ask the
   worker for a missing picture, or to add its suggestion.
3. Then it shows, with or without that. When the assistant is in a turn, asleep past its wake-up or failing, it
   shows at once and the suggestion is added when it comes.
4. The phone push goes when it shows, not before.

The question dialog, its links and pictures, the two keys and the 5 seconds with `u` stay as they are.

**What the assistant may answer.** Each project has one switch, off at first:

| Setting | A question to the owner |
|---|---|
| **Suggests** (default) | always goes to the owner, with the assistant's pick |
| **Answers by your rules** | the assistant may answer when a standing rule of the owner's, word for word in the rules file, covers it. All else goes to the owner |

- Held in code, not in the prompt: an answer goes through a tool that the server checks (the rule is there, the
  keyword screen, the hard limits, nothing that can't be undone), as `act.rs` does today. While a worker has an open
  question for the owner, the plugin's hook refuses a message from the assistant to that worker, and names the tool.
- `Answered for you 2` is on the page whenever it isn't zero, with the rule, and `u` tells the worker to undo it.
- Work matters are the assistant's own: order, who does what, "rebase first", "this is a duplicate". Each such message
  is in the request's history.
- **Not held by code:** a worker can ask the assistant in a message and get an opinion back. The role says that what is
  the owner's goes to the owner, and the history shows what was said.

### Following up, and gone quiet

The server notices, so nobody has to remember:

- A request with no sign of life for its stage's `quiet after` (default 4 hours; no commit, no message, no change of
  stage, worker not in a turn) goes **quiet**. The assistant is woken once to look into it.
- Still quiet an hour later, it shows amber to the owner. No push.
- A worker that stops with its request open (crash, restart, dead shell, failed checks) wakes the assistant at once.

### Done, and cleaning up

A worker is removed when all of these hold, checked by code:

- its requests are done, or have moved to another session;
- it has no open question and nothing running or scheduled;
- its worktree has no commits that are on no remote, and no uncommitted work;
- the assistant has read what it did and written the closing note into the history: what was done, what was decided and
  why, what was left out. The worker isn't asked to write one.

Its worktree and local branch go with it. One that waits for the owner's look at a design sleeps and stays. A request
done stays on the page until the owner has seen it, then moves to `Done before`, where "why did it do that?" is
answered from the history, also when the worker is long gone.

### Workers in the lists

Workers take the place Automated sessions have today, with three rules changed for them:

| Automated today | A worker |
|---|---|
| can raise no flag, isn't looked at | its questions and flags go the way above |
| removed 30 minutes after it finished | removed by "Done, and cleaning up" |
| remote machines only | the same |

`o` on a request opens its worker. While the owner writes there it is **theirs**: it moves out of Automated, the
assistant sends it nothing and doesn't remove it, and what they write reaches the assistant as a note. It goes
back when they press `t`, or after 2 hours without a word from them.

### Screens

**The session list stays as it is.** Assistants get a group of their own at the top; a project without one looks as today.

```
  Assistants
❯ ◆ shop           2 for you · 1 quiet                                   mini-1   2m
  ◆ homelab        nothing for you                                       mini-2   9m

  Working
  ✻ try new parser ...                                                   laptop   1m

  ▸ Automated 12
```

- `enter` or `→` on an assistant opens its **page**. `←` goes back.
- What a project with an assistant needs is counted on its line, not listed again under Needs input.
- `ctrl+n` switches between the session list and the **Assistants mode**: the same assistants, each with what it needs of you
  open under it. Switching is remembered. Everything is reachable from either.

**The page** is what the owner liked (drawing 4), on the project's own stages:

```
 shop                                                       2 for you · 5 open · 2 done
 ─────────────────────────────────────────────────────────────────────────────────────
 For you
 ❯ Empty-cart copy: which line?                checkout-copy · 2 pictures            2h
   Deploy before or after the sale?            assistant                            20m

 Asked by you                                                  main  live  phone
   Coupon stacking                             in review · #91   ○     ○     ·      1d
   Bigger buttons in the app                   next build · #88  ●     ·     ○      7h
   Search finds nothing in Dutch               quiet since it was handed over       9h
   Refund flow                                 3 of 7                               2d

 Done and checked
   Address step                                live 9:12 PM      ●     ●     ·      1h

 ▸ Its own 4   ▸ Automated 6   ▸ Done before 31
 ─────────────────────────────────────────────────────────────────────────────────────
 ❯ tell the assistant
```

- `enter` answers (the question dialog opens in place), `o` opens the worker, `x` "not what I meant" or "not needed",
  `n` nudges, `?` shows a request's history and all its stages, `c` opens the assistant's own chat.
- What the owner types goes to the assistant. Images, skills and `@` work as in every other input.
- The assistant's replies don't show as chat. A sorted message shows as its requests; a real answer to a question of
  the owner's shows as one block, until they press a key. More is in the chat.
- Quiet rows are amber, and first among "Asked by you". Nothing else gets a colour but done.

### The assistant session

- **Role:** an agent file in the pooltime plugin (`agents/assistant.md`), the same for every project. The server starts it
  with `--agent`, on a remote machine, named `<project> assistant`, never tagged automated.
- **Limits:** no `Edit`, `Write` or `NotebookEdit`. Shell for reading only. Since a plugin agent's own hooks are ignored,
  the plugin's shared `PreToolUse` hook enforces this for sessions the server knows as assistants: it allows a short list of
  read-only commands and refuses the rest. Read-only subagents are allowed.
- **Project part:** stages, rules, schedules and settings come from the server when it starts and through its tools.
- **Tools** (fleet MCP server, for assistants only): sort a message; list, read and change requests; assign; note;
  suggest an answer; answer by rule; propose stages, a script or a schedule; close out a worker.
- **Kept alive by the server:** exactly one per profile and project. It is woken by a batch of events (at most once
  a minute, at once for the owner's words or a question), not by a timer. When it dies, its machine goes away, or it
  fails three times in a row, a new one starts elsewhere.
- **Renewed, not compacted:** after its context has been compacted once, or when idle after a day's work, the server starts a
  fresh one with the list and a hand-over note of at most 300 words, and ends the old one.
- **Written words:** its role asks for no reports. What it says goes into fields with a length limit.
- **Budget:** counted per project in the pool's usage. When accounts run low it holds back its own requests first, then
  schedules, never the owner's.

### Scheduled and proactive work

- A **schedule** is kept by the server (what, when, which project). When due, the server starts a worker for it, or
  wakes the assistant if it is only a look. It doesn't depend on an open session.
- The set-up proposes some, off until the owner ticks them: errors, abandoned pull requests, slow or flaky builds,
  dependencies.
- A finding becomes a request of its own (`Its own`), or nothing. "Nothing new" is never written anywhere.
- It may start on a finding by itself when the owner's rules allow that kind ("fix bugs you find"). Otherwise it is one
  suggestion under For you, at most three open at a time.
- **Performance** means how fast work gets through: build times, waiting pull requests, work done twice, quiet
  requests. It is one of the schedules.

### Setting one up

`/assistant` on the new-session line in a project, or `a` on a project in the Folder screen. Then:

1. The server starts the session. It reads the repo's docs, the tracker, the last 20 merged pull requests and the
   running sessions. It asks nothing that these answer.
2. It tries its stages and scripts on five pieces of finished work, and fixes what comes out wrong.
3. It shows **one page** to approve: the stages with that try-out, the sessions it would take on, open requests it found
   in them, the schedules it suggests, and at most three questions.
4. The owner changes what they like, in their own words, and approves with `enter`.

Before that it changes nothing: no session is taken on and no work is started. For a loose project the page may be
three lines.

### Rules, trust and profiles

- The rules file per profile and project stays, with its hard limits.
- Rules, stages, scripts, schedules and the "answers" switch change only with the owner's yes in the view. A session
  can propose, never set (this settles #349 for all of them).
- Everything here is kept per profile. A profile that keeps no text (`store_text` off) can't have an assistant yet: requests
  are the owner's words. Later project.

## What goes

About 90,000 lines are today's Assistant, tests included. In the new design:

| Stays, moved under requests | Goes |
|---|---|
| catching questions, dialogs and flags; which question an answer closes | the judge runs per stall, and `compare` |
| links and pictures of a question | five levels and three cares, replaced by one switch |
| the question dialog, held answers, `u` | figures, raise suggestions, `k` / `w` |
| answering a dialog from outside | "where each project stands" summaries |
| rules file, hard limits, keyword screen, record of what pooltime sent | To check, Your jobs, the projects screen, the card |
| pushes, budgets | asking the session first (the assistant does that) |

Issues #326, #324, #360, #364, #400 and #419 close or get rewritten, each with a line why.

Old and new run side by side only per project: with an assistant, the old Assistant leaves that project alone. The
old one is removed in phase 4, not kept as a fallback. A project without an assistant session then shows its sessions
under Needs input in the list, with the same question dialog.

## Phases

Each is used before the next, and the experiment may change all that follow it.

0. **The experiment**, above.
1. **List and assistant, one project.** Requests, sorting, `assign`, built-in and script checks, set-up, page, group in
   the list, questions through the assistant (Suggests only), renewal. On the project of the experiment.
2. **Workers out of sight.** Under Automated, closing notes, checked removal, quiet, "theirs" while the owner drives.
   Then the loosest project.
3. **Ahead of the owner.** Schedules, findings, performance, and "Answers by your rules". Then the most complex project.
4. **Removal** of what goes, once the first two projects have run on assistants for a week.
5. The phone app gets its own design on the same data.

## How we know it works

Checked on the first project after a week, against the hub session's own record:

- every request in the owner's messages is on the list (read by hand, 100%);
- none was quiet for over 5 hours without showing amber;
- no row was `●` for something that wasn't so;
- the owner reads at most a fifth of the words, per request, that they read before;
- no question took more than 2 minutes longer to reach them.

## Left to the builder

Table layouts, tool names and shapes, how events are batched, the exact read-only command list (start strict), how a machine
is picked for scripts, wording, and how today's code is split up to keep the left column of "What goes".

Calls made here by the designer, open to correction: the 2-minute hold, 10 minutes unsorted, 4 hours quiet, 2 hours to
give a worker back, renewing after one compaction, scripts kept on the server.

## Checked already

With a throwaway session (Claude Code 2.1.358, a plugin loaded for that session only):

- **A plugin's agent file works for a background session.** It kept its role and had no edit tools at the start, after a
  message from another session, and after being stopped and woken again.
- **The plugin's shared hook knows an assistant** by the `agent_type` it is given, and stopped each write through the shell.
- **The prompt hook tells other sessions' messages apart**: they come in a tag of their own.
- **A mod's pane shows beside the chat** of a background session opened with `claude attach`, at 175 and at 120 columns, and
  follows a file that changes within seconds. It opens by itself only from 144 columns; below that it must be asked for
  once.

**Not checked:** that the hook also fires for what the owner types in an attached session, whether the role survives a
compaction, and how long a session stays awake with only the watcher running. The experiment's first day covers these.
