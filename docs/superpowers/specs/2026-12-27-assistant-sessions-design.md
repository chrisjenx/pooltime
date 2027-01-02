# Assistant sessions: one session per project that you talk to, and that runs the others

Status: **decided on 30 December 2026: it gets built, as a part of pooltime.** The first version was approved on 27 December, the
try-out first. This one has what the try-out showed until 30 December, the direction and the parts in their order. "You" is the
owner of the fleet. Issue: #434.

## On one page

### What it does for you

Each project gets one session, its **assistant**. You tell it what you want, and it starts other sessions that do the work,
follows each one to its end and removes it. It builds nothing itself. It keeps a **list**, on a page of its own: first the questions
that wait for you, from all of the project's sessions, then what you asked for and how far it is. You answer in the list or on the
phone, and the answer goes to the session that asked. The aim: nothing you ask for gets lost, and you needn't open the other
sessions to know where things are.

### The decision, and the direction

Decided on 30 December: assistants become part of pooltime. pooltime pools your subscriptions, and on top of that it is to do for
you what people run Hermes Agent or Claude Duet for: something that is always there, takes what you ask for, and sees it through.

- **For anyone who installs pooltime**, not only for the fleet it was tried on. So setting one up is a part of its own (#658), and
  each part below says what a new user gets from it.
- **It runs on what you have**: your subscriptions, your machines, and plain Claude Code sessions that you can open at any time.
- **Projects first, then the rest.** An assistant for mail, calendar and private matters comes last, on services you connect to
  Claude Code. What those two products do beyond that is under "Beside Hermes Agent and Claude Duet".
- **You say how much it decides**, for each area, from manual to full auto. Set-up suggests where to start, from your project and
  your past sessions, and the assistant suggests changes as you go.

The tests that were a condition before (a fresh assistant that carries on from the list, a count by hand) no longer decide whether it
is built. They are still done, as they tell what has to be better: see "What the try-out was to tell".

### What the try-out showed

Two assistants have run on two projects since 27 December, on tools made to be thrown away.

**Good**

- Questions from all sessions stand in one place, with their pictures, and most can be answered there or on the phone.
- Sessions get cleaned up: on 28 December neither project had a finished one left over.
- It learns: it suggests from your past answers, and may decide only by a rule you said yes to. Whether a decision really fits the
  rule is not checked by code yet.
- Several parts were useful on their own and are in pooltime already, such as answering another session's question.

**Bad**

- **Getting an answer back to the session that asked was the hardest part.** Most of it works now, but by detours, and through the
  assistant. A yes to a question that a session only wrote in its text, not in a question box, still can't arrive as yours, so you
  may be asked twice.
- The list moved while it was being used, so a press could land on something not read yet. That needed rules of its own.
- Sessions collected job after job until the rule "one session, one job".
- An assistant that stopped stayed down until somebody started it. Since 29 December a helper on their machine starts both again. If
  that machine goes down, still nobody is told: both run on it, and their lists are there, with a copy on a second machine.

**Not known yet:** whether every request got onto the list, how much less you read, what it costs, and whether a fresh assistant
can carry on from the list alone. The last is still to be tried. For the others no figures are recorded.

### The parts, in their order (proposed)

Each part ships by itself. Sizes compare the parts with each other; they are guesses. "A new user" has just installed pooltime and
turned on fleet mode, which one machine is enough for.

| | Part | Needs | What a new user gets | Size |
|---|---|---|---|---|
| 1 | Answers straight from pooltime (#509) | nothing | nothing to see yet, unless a session of theirs keeps a list of questions (a board): an answer to it on the phone then counts as theirs, also where the session asked in its text | medium |
| 2 | The list in pooltime (#659) | 1 | nothing to see yet: this is where an assistant's list lives, so that it outlives a session and a machine | large |
| 3 | The list's page in the view (#660) | 1, 2 | nothing to see yet: only somebody with an assistant has a page | large |
| 4 | News from pooltime (#661) | 2 | a session's pull requests in the session list, and what it is for once an assistant starts sessions | medium |
| 5 | Set-up (#658) | 2, 3, 4 | **their first assistant**, on its page | medium |
| 6 | Starts again on another machine (#576) | 2, 4, 5 | an assistant that outlives its machine; with one machine only: a fresh one in place of a conversation grown too long | medium |
| 7 | The phone, and all assistants in one place (#662) | 2, 5 | what they asked for on the phone, and the questions of all their assistants together | medium |
| 8 | Permission prompts (#575) | 5; counting is out already | the assistant allows the kinds of command they agreed to | medium |
| 9 | Routines (#663) | 2, 4, 5 | "look at this every morning": kept by pooltime, with what came of it on the list | medium |
| 10 | An assistant for everything else (#664) | 5, 9 | a brief from their mail and calendar, reminders, private matters | large |

1 and 2 go one after the other, 3 and 4 beside each other, then 5. 6 to 9 need nothing from each other, so their order can change.

**What changed in the order**

- **The page is new, and comes before set-up**: nobody new should start with the narrow panel of the try-out.
- **Set-up was behind "starts again".** Now it comes first, since before it nobody new has an assistant at all. What "starts again"
  was to do on one machine comes from elsewhere: sessions go on by themselves after a reboot since 1.84.0 (a real reboot is still to
  be tried, #613), and part 4 wakes an assistant that is asleep or whose process ended when there is news.

### Decided by you on 30 December

1. **How far:** projects first, then the rest (part 10).
2. **How much it decides** is set for each area, from manual to full auto, also for releases and the like. The assistant may suggest
   more where your sessions clearly show that you want it. Spending money it automates only if you ask for that.
3. **The list has a page of its own** by default, with the chat to be seen from there, and a place to type ideas, wishes, suggestions
   and questions for the assistant to deal with. The narrow panel goes.
4. **An assistant whose machine is down starts on another one** without asking. You hear of it only if that fails.

5. **pooltime may pass on your answer as your own next message**, where a session asked in its text and not in a dialog. Only words
   you typed or a choice that session itself wrote, only while its question is the last thing it said, and you see the whole message
   before it goes (#509).

Nothing that the first parts need is open. Each new screen still comes to you as pictures before it is built.

---

The rest is for whoever builds it. These words say what a line is worth:

- **Decided**: the owner decided it, on the day given.
- **Try-out**: how it works there. It has been used, but nobody decided that the product has to do the same.
- **Proposed**: not decided for the product, and not tried. Where it was in the version approved on 27 December, that is said.

## What the owner decided

**27 December** (#434 and the first version of this document)

- One assistant session per project. The owner talks to it, and it runs the project's other sessions.
- It only delegates. It starts sessions freely, follows each through, and removes them once their work is done and checked.
- What sessions need goes through the assistant, so that it can stop double work, start scheduled work, watch how fast work gets
  through, and look ahead.
- The other sessions are normally out of sight, under Automated. They stay plain Claude Code, without extra tools or instructions.
- The main screen is the list of what the owner asked for, with stages that each project defines for itself. The assistant
  proposes them, with scripts to check them, when it is set up.
- The normal session list stays, and an assistant is opened from it.
- Agents decide, pooltime helps. It shows what helps to see and act, and nothing more.
- Parts of the old Assistant that no longer fit are removed.
- A try-out comes first.
- Still in force from before: two keys to answer, never three; a question comes with its picture and context; past answers and
  guesses only shape suggestions; merges of product changes, releases, money and whatever can't be undone are the owner's;
  profiles never mix.
- The phone screens for an assistant's questions, as drawn (#453).

**28 December**

- **An assistant manages its automated sessions end to end**, and nobody has to watch or clear them by hand (#434).
- **Each project agrees to that for itself**: the set-up page gets the point "It removes finished sessions, also ones you started"
  (yes / only its own). Until the yes it removes only what it started (#434).
- **One session, one job**, to its end, with what that job broke; the next thing gets a new session (#434).
- The look of Allow and Deny. An assistant may answer a prompt by itself when that is safe (#462). The design for it, with its
  three steps in order (#575).
- Which prompts it may answer is no fixed set: it grows out of what each project's sessions ask for. What is never allowed is
  fixed, and pooltime enforces it. "Needs you" is for a session that stands still, not for one that still works (#462).
- In the pooltime project, one rule by which its assistant decides: finished screens that match the approved pictures but for
  small differences are merged without a second look (#551, AGENTS.md "UI changes").

**28 and 29 December**, for the list (#434)

- What the owner has open changes only by what they do.
- New questions stack up closed, at the end.
- A press never answers something they haven't had time to read.
- The arrows go from choice to choice.

**30 December**

- Assistants are built, as a part of pooltime, for anyone who uses it (#434).
- Projects first, later an assistant for everything else.
- How much an assistant decides is tuned for each area, from manual to full auto. Set-up scans the project and its sessions before it
  offers this, and it is adjusted over time by how the owner answers. The assistant may suggest automating what was the owner's until
  now, where the sessions clearly show that they want it; spending money only if they ask for it. This replaces "merges of product
  changes, releases, money and whatever can't be undone are the owner's" above as a fixed rule.
- The list has a page of its own by default, with the chat to be seen from there and a field to type in.
- pooltime may pass on the owner's answer as their own next message to a session that asked in its text, within the limits in #509.
- An assistant may start on another machine by itself; the owner hears of it only if that fails.
- Setting one up, for anyone, as in the pictures under "Set-up (#658)": one repository at a time, one page to approve.
- After a reboot, a power cut or a crash, sessions go on by themselves with what they were doing (#613, out since 1.84.0; a real
  reboot is still to be tried).

**Also decided**, with no day noted in the issue: the old, server-side Assistant and its ctrl+n screen go (#482). And on 26
December: a question can offer to have a session do a job that was meant for the owner (#428, not built).

**Asked for, not decided in detail:** that assistants restart by themselves (29 December, #576).

## Principles, and when it has failed

1. **Agents decide, pooltime helps.** Code refuses only where something is the owner's.
2. **The other sessions don't know that any of this exists.** They get a good first message, no numbers of the list and no duty to
   report. The try-out bends this in three places (see "One session, one job").

It has failed, even if it works, when the owner has to read the assistant's prose to know where things are; a question waits
because the assistant is busy, asleep or broken; something shows as done because a session said so; the owner finds out late that
something was answered for them; or a loose project has to fill in stages it doesn't use.

Not part of this: a new issue tracker; one assistant over several projects; mail, chat and calendars built into pooltime itself. The next
section says why, now that the direction is wider. Work profiles come later, and nothing here may make them harder.

## Beside Hermes Agent and Claude Duet

Read on 30 December 2026 in their own pages; both change quickly.

**Which products.** *Hermes Agent* is Nous Research's open-source agent. *Duet* is taken to be Anthropic's Claude Duet. There was
another Duet, at duet.so, an agent for small teams; that address now leads to a product of another name.

- **[Hermes Agent](https://github.com/NousResearch/hermes-agent)** runs on a machine of yours, with a model of your choice. You talk
  to it in a terminal, its app or [a messenger](https://hermesagent.com/docs/user-guide/messaging). It has
  [a memory](https://hermesagent.com/docs/user-guide/features/memory) and writes its own skills, runs
  [routines](https://hermesagent.com/docs/user-guide/features/cron), and has
  [a board](https://hermesagent.com/docs/user-guide/features/kanban) from which it hands tasks to several agents. Of the
  [440 stories its site collects](https://hermesagent.com/docs/user-stories), 82 are about development, the largest group, then 70
  about personal matters (bills, house hunting, reminders) and 64 about running a business.
- **[Claude Duet](https://claude.com/product/claude-duet)** runs at Anthropic, comes with a paid Claude plan and is
  [out of its preview](https://claude.com/changelog/claude-duet-out-of-research-preview) since 10 December. It
  [looks through your mail, calendar and other services](https://support.claude.com/en/articles/17631495-get-started-with-claude-duet)
  every few hours, sends a brief each morning, drafts replies, prepares meetings, and is made to ask before it sends or
  pays, though not always in a task you scheduled. It keeps a list of
  tasks, and it can [start Claude Code sessions and write to them](https://claude.com/resources/articles/claude-duet-waitlist-lifted).
  It isn't offered in the EEA, the UK and Switzerland yet.

**What somebody who uses one of them would miss in pooltime**

| They have | Here |
|---|---|
| Routines, and work it begins by itself (both) | Claude Code's own schedules, each inside one session. **Part 9** |
| Set up in minutes: Duet needs nothing installed, Hermes one command | a pool, then fleet mode, then an assistant. **Part 5** has to make that short |
| One conversation for everything (Duet; Hermes' main agent) | one for each project. **Part 7** puts the questions of all of them in one place |
| Mail, calendar, briefs, purchases (Duet most, Hermes with set-up) | nothing. A session can use the services connected to Claude Code, and the fleet can share their sign-ins. **Parts 9 and 10** |
| Talking to it from Telegram, WhatsApp, Slack and so on (Hermes) | the phone app; for Slack a plugin that brings a waiting session's question and takes the answer. Later: the assistant's questions through it |
| Any model, also one of your own (Hermes) | Claude, and ChatGPT accounts through the pool |
| A memory of you that grows (both), and skills it writes (Hermes) | Claude Code's own memory and skills, the same on every machine; suggestions from past answers; rules you said yes to |
| Voice, a browser of its own, documents (both) | what Claude Code can do |

**What pooltime has that they don't**

- **It works on what your Claude plans include, and on several plans at once.** Duet uses up the one plan it belongs to. Hermes'
  own sign-in to Claude [uses only extra credits bought on top](https://hermesagent.com/docs/integrations/providers) of a Max plan.
  It can sign in with ChatGPT plans too, [change between accounts](https://hermesagent.com/docs/user-guide/features/credential-pools),
  and hand work to Claude Code.
- **A session can move to another machine with its work**, and you can open each one and write in it. The other two can start Claude
  Code sessions as well; that they can move one isn't in the pages read.
- **The answer goes into the dialog of the session that asked**, and the questions of all of a project's sessions stand in one list,
  with their pictures. Duet's list of tasks marks what waits for you too.
- **Done means checked** by code, along stages each project defines. Hermes' board does this for the required checks of a pull
  request; pooltime's stages go on to the release or whatever the project calls done.
- **Each decision made by a rule is listed with that rule**, and you can take it back. Standing rules as such Duet has too.

**What stays out, and does the new direction speak against it?**

| Left out until now | Now |
|---|---|
| One assistant over several projects | **Stays out.** What the others have is one place to talk, and that can be had without mixing projects: part 7 shows the questions of all assistants together. The assistants stay apart, so none carries one project's business into another |
| Mail and calendar | **The direction does speak against leaving them out for good:** they are most of what Duet is for. But pooltime builds no mail client and no connector. With part 9 a routine can use what is connected to Claude Code, and part 10 is an assistant that belongs to no project, with a design of its own |
| Chat | **Stays out of pooltime itself**, comes as plugins, as Slack does today. After part 7 |
| Paying, booking, phone calls | **Stay out** as something pooltime does. Whether an assistant may spend money is the owner's to raise, never suggested |
| Any other model, a shop for skills, a memory of its own | **Stay out.** Claude Code has the last two; pooltime carries them from machine to machine |
| A new issue tracker | **Stays out** |

pooltime's README says that pooling subscriptions may be against the providers' terms. That holds for assistants too, and as they
work without being asked each time, set-up says what they run on.

## How it works in the try-out

The code is on `spike/assistant-sessions` under `harness/assistant-spike`: about 5,300 lines and 3,700 of tests. It is never
merged.

```
 you ── list beside the chat, or the phone ──► assistant ── starts, messages, removes ──► the other sessions
                     ▲                            ▲                                              │
                     └────── files in one folder ─┴────── collector (looks every minute) ◄───────┘
```

- **The assistant**: a background Claude Code session with a role file, hooks and two tools of its own, `asks` (the list) and
  `sessions` (the others).
- **The collector**: a separate process, one per project. Every minute it reads the state and the conversation of the project's
  sessions on each machine, over pooltime's SSH, and writes down what is new. Every 10 minutes it runs the checks and copies the
  folder to a second machine.
- **Waking**: the assistant keeps one command waiting in the background, which ends when there is news. When that is missing at
  the end of a turn, a hook sends it back once. Urgent news goes at once, the rest is gathered for 3 minutes, and that a session
  went idle for 20.
- **Its limits** are a hook that allows a short list of commands and tools. That guards against drift. It is not a wall: a check
  script can do whatever a shell can.

**Added on 30 December** (#434):

- An open pull request of the project that hasn't moved for a day and that no session is on is told to the assistant once, and again
  after four days, unless it was left on purpose.
- So is a session that the assistant started without tagging it automated, unless the owner took the tag off or wrote there.
- Machines are read from the fleet before each look, so one that is renamed, joins or leaves needs nothing done.
- A question the owner closed without an answer stays closed until they open it.

### What the owner asks for

**Try-out**

- What the owner types is stored before the assistant reads it. The assistant turns it into **requests**, each with the owner's
  exact words, and names what it left out and why. Code refuses while a part of the message is neither. A message still unsorted
  after 10 minutes turns amber.
- What they type in another session is read there and stored too. Long messages have to be sorted; short ones are a note.
- A request has a title, the words, a stage, a line on how it stands, who has it, links, parts (one level) and a history. What the
  assistant starts of its own accord is kept apart and folded.
- **Stages** are the project's own, each in one of four groups: `waiting`, `moving`, `yours`, `done`. They can apply to some kinds
  of request only.
- **Checks** pass a stage. Four are built in: pull request merged, its checks passed, issue closed, in the newest release. Others
  are scripts that the assistant writes. In the regular rounds a script runs only as it was when approved. The assistant can run
  one before that, to try it, so the approval is no wall. One that fails, hangs or prints something else counts as `unknown`,
  never as passed.
- `●` is checked or the owner's own yes, `◐` a session said so. A session's word is refused where a check can tell. A stage in
  `yours` passes only by words the owner really typed, or by their answer to a question about that request. Code checks that the
  words exist, not that they were a yes, nor that typed words were about this request.
- The assistant can close a request only when all its stages have passed, with a note on what was done and decided.
- **Quiet**: no sign of life for 4 hours, also from its sessions, and nothing waits for the owner. The assistant hears of it, and
  the row turns amber.

### Answering

**Try-out.** Three ways a session asks, and what happens to the answer:

| The session asks | On the list | The answer reaches it |
|---|---|---|
| in a question dialog | by itself, as soon as the collector sees it | through `fleet_answer`, into that dialog, as the owner's |
| in its text | when the assistant has judged that it is the owner's to decide | as a message from the assistant, with the question it answers |
| for a permission | counted in red on top, with a link to the session | only from the owner, in the session, the view or the phone |

What a dialog needed, one by one:

- **A dialog goes as one.** With several questions in it, each answer is kept until all are given.
- **A dialog that Claude Code hasn't written to the conversation** is read from the session's state, and is picked in the list
  like any other from pooltime 1.81.0 (#565). With an older version the list only leads to the session.
- **Two dialogs of one session** get their answers one after the other: pooltime takes one only for the dialog opened last.
- **An answer that pooltime refuses** (another dialog is open, the machine doesn't reply) is kept and goes in at its turn. After
  three refusals the question comes back to the owner.
- **A dialog that died** with an update of pooltime is asked again: the session is stopped and told to ask the same once more, and
  the kept answer goes in by itself. With other options the owner looks again. If it doesn't ask again within 15 minutes, it gets
  the answer as a message. Nothing is stopped while something runs in the session; the answer waits. Since 1.80.0 this is only
  needed for dialogs with several questions (#537).
- **A question that is over** can be settled by the assistant, with a reason. Its dialog is closed by stopping the session, only
  when none of its questions is open any more and nothing runs there.
- **An answer not meant** can be taken back while it has gone nowhere. Else the session is told at once.
- **A busy assistant** takes the answer later. The question folds at once, and shows again if the answer hasn't arrived after 15
  minutes.

**What needs the owner's own yes** (to push, merge, build, spend, delete, …) has to be asked by the session in a dialog. Claude
Code tells a session not to take another session's message for the user's approval, and that is right. The assistant asks the
session to do so. A question that comes again brings the earlier answer as its suggestion, for one press.

**Code holds this back:** the assistant can send into a dialog only the owner's recorded answer to that very question, word for
word, and only when no question of that dialog lacks one. An answer that goes as a message isn't checked: there the exact words
are only asked of the assistant.

**Decided** (30 December), and being built with #509: when the owner presses an answer, pooltime delivers it, not the assistant: into
the dialog where there is one, else as the owner's own next message to that session, with the question it answers. As their message
it goes only if they typed the words or picked a choice that session itself wrote, its question is still the last thing it said, and
they saw the whole message. A choice that the assistant wrote goes as the assistant's message, as today. No tool call of a model may
do any of this.

It needs a security review first: who may send as the owner, a question whose text the assistant wrote, a session that has gone on
meanwhile, and profiles kept apart. And for a press in the view: a session runs as the same user, so a program could use the view's
token or `pooltime view reply` (#349); a reply from the command line has to be told apart from a press. Also wanted: a way to close a
dialog as "no longer needed", clearly not as the owner's answer (#462).

The first version let the assistant hold a question back for up to 2 minutes. That was never built: a question shows at once, and
the suggestion is added when it comes.

### The list

**Decided** (30 December): it gets a page of its own (part 3), drawn in "The list's page in the view" below. What follows is the panel of the try-out; its rules hold for the page too.

```
 shop                                            3 to answer · 9 open · 4 finished

 3 questions waiting for your answer

   ? Build the card like this?                                                 2h
     ▣ See 2 pictures, and what was said
   1 Yes  ✦ my pick
   2 No, change this…
   3 ✎ In my own words
     ✦ It has less to read, as you asked for the last one.
     asked by Shop: cards ↗

   ? Which line for the empty cart?                         in Shop: copy      20m
   ? What did the script print?                                                 5m

 What you asked for

 building  2
   Coupon stacking         tests are running                                    1d
   Refund flow             3 of 7                                               2d

 ▸ Finished  4   latest: Address step
 ▸ The assistant's own jobs 4
 ▸ Sessions 9
 ▸ my pick was yours 8 of 10 times · 1 rule
```

(A made-up project.)

**Decided:** the four rules of 28 and 29 December above. **Try-out**, how they are kept:

- **A fixed order.** A question keeps its place. What comes and goes by itself, such as a session at a permission prompt, stands
  under the questions and is only counted on top.
- **Nothing opens or closes under their hands.** An answer of theirs opens the next question. One that ends without them keeps its
  rows for 10 minutes and says how it ended; only then the next one takes its place, unless another stands open.
- **No press by accident.** An answer goes out at one press only while the list is in use and what stands there has been there for
  1.5 seconds. Any other press only marks it: `press again`. A double press counts once, and Enter is for the choice the owner was
  on.
- **Own words** are always the last choice.
- **A page for each question**: its pictures with captions, what the owner said to them before, what the session wrote, the
  options and links. A question that speaks of pictures and has none is reported to the assistant.
- **Commands to copy**: what the owner is to run stands there whole, with the machine it is for and a button that copies it.
  Limits: 900 characters, 10 lines, nothing hidden. A question that asks to run something and has no command is refused.
- A question of the assistant's own has at most 140 characters, the decision first. It is to offer at most three choices and one
  line of why. A session's dialog comes as the session wrote it.
- `not watching` or `assistant down` on top, in red, when that is so.

**Left:** a question that can't be picked in the list and becomes answerable while it is open still moves its choices up two rows
(#434).

### Suggestions, decisions and rules

**Decided** (30 December): how much an assistant decides is set for each area, from manual to full auto.

**Proposed**, how that works:

- **The areas, their three levels and where each starts are under "Set-up (#658)"**, approved by the owner except what is marked *Proposed* there. "It removes finished
  sessions, also ones you started" is now the area cleaning up: *ask about some* is only its own, *don't ask* is all.
- What the project's own instructions allow becomes a level, and from then on the level counts. What they require always holds.
- **Up** only by the owner's yes, in the view or the app and never in a session (#349). The assistant may ask for it when their
  answers show it, but not for money. **Down** at any time, also by the assistant itself, after an answer against its pick or a
  decision that was taken back.
- **What can't be undone can't be taken back.** So above *ask me* it says first what it will do, and waits a set time for a no.
- **The server refuses a decision above the level.** It works out the area itself where it can (a merge, a release, money); elsewhere it
  has only the assistant's word, and the page shows which area was used. What fits several areas has the lowest of their levels.
- A rule in the owner's words still says *how* to decide. Without one it goes by the project's instructions and past answers.
- Permission prompts keep their own design (#575): what is never allowed there is fixed, whatever the level.

**Try-out:**


- Every question has a sort (look, wording, merge, …). How often the suggestion was the owner's answer is counted for each sort.
- After three right ones in a row the assistant is told that it may propose a **rule** in one sentence. It is asked not to for
  merges to a product, releases, money or what can't be undone, unless the owner brought it up, and to propose at most two a day.
- Only the owner's yes makes it a rule. Then the assistant may decide by it. Each decision is listed with the rule, the owner can
  take back each one, and can end a rule.
- **Weak spot:** code checks only that the rule exists. That a decision fits it, and the limits on proposing, are only asked of
  the assistant.

**In the version approved on 27 December, not tried:**

- A yes to a rule, a stage, a script or a schedule is given in the view, not in a session (#349). In the try-out it is a press in
  the assistant's own session. Proposed besides: with the owner's own login, so in the app too.
- A switch for each project, "Suggests" or "Answers by your rules". The levels take its place.
- The server checks each answer that is given by a rule. With the levels it also checks the area.

### One session, one job

**Decided** (28 December). **Try-out:**

- A start is refused unless its prompt has a `Done when: …` line and a fixed paragraph: only this job and what it breaks, anything
  else into an issue, then clean up and stop. That the line can be checked is asked of the assistant.
- The list refuses a second job for a session, unless it is a part of its first, or the owner asked for it in that session. What
  runs on a schedule is left out. A message that hands a session more work is not stopped by code.
- The assistant hears when a session opens a pull request that isn't its job's, has its conversation compacted, or works on after
  its job is over. Every three hours it sees what each session is for beside what it does.
- Sessions that the owner started and steers stay theirs and get no new jobs.

**Model and effort (try-out).** Both are chosen for each start, and one without is refused (the effort behind a setting). Small
work and waiting get the smaller model at medium effort, real work the larger one at medium, high effort is rare. When the hard
part is over, the session is stepped down while it runs (`fleet_tune`). What the owner picked for a session stays.

**Where this bends "plain Claude Code".** The first message has the fixed paragraph. It also tells the session to say when it
waits for something outside, since pooltime removes an automated session 30 minutes after its turn ended. And a session may be
told to ask in a dialog.

**Proposed:** a session's job, its pull requests and how often it was compacted are kept by the server, so that a view can show
them. pooltime then also knows what a session waits for, and the session needn't say so.

### Cleaning up

**Decided** (28 December): end to end, and each project agrees for itself. **Try-out:**

- A session goes when its own part is finished, not when the request is: what is left to a release or a deploy, the checks see
  without it.
- Code says whether it is safe: all committed and pushed, no stash of its branch, no file that git ignores but build output and
  scratch folders (those go too, and the scratch folders are named), nothing running, no question open, no stage that still needs
  it, and no word from the owner there for 4 hours. The answer holds for 2 minutes.
- Its worktree goes with it. A session that ran in the project's own folder goes alone.
- pooltime tells a project's assistant about abandoned worktrees (#523). The assistant is asked to throw away nothing that is
  saved nowhere else without the owner's yes; code doesn't check that.
- Both projects of the try-out have the yes for removing all finished sessions.

The point on the set-up page is the area "Cleaning up" there ("Set-up (#658)").

### What an assistant has on its list asks once

In pooltime since 1.77.0 (#473, for #454). The list is published as a **board** (`board.json`, #457), which names exactly the
waits it stands for. Those sessions don't show under Needs input, push or remind a second time; the assistant shows there once,
with its number of questions. Always shown: a permission prompt, a flag that the board doesn't name, and everything again once the
board hasn't been written for 10 minutes. The assistant raises no flag for what is on its list.

### Permission prompts

- **For the owner: out** since 1.80.0, as Allow and Deny in `pooltime view` and in the app (#503, #504, part of #462). It is a
  setting of each machine. The phone shows the prompts of an assistant's sessions first. The agreed look had the buttons in the
  assistant's list too; that isn't built, and the list only links to the session.
- **By the assistant: not built.** The owner approved the design on 28 December, in this order: count which kinds come up and what
  the owner answers; a security review; then real screens to the owner, the offers and the answers. Until then the server refuses
  every session (#575).

In short, that design: a yes needs pooltime's fixed rules, the owner's yes to that kind of command in that project, and the
assistant's judgement. The assistant can say `allow` or leave it to the owner, never deny. Deleting, sending, secrets, installs
and what leaves the worktree are never a kind. A yes to a kind given inside a session is never taken. All of it is in #575.

### The phone

**In pooltime** (#464, #478, from 1.77.0): an assistant opens on **For you**, one question at a time with its pictures, own words,
and a few seconds to take an answer back. Its chat is one tap away. It reads the same board as the server, so any session can use
it. **Try-out:** in an assistant's chat, `ask me` brings the questions as dialogs, one by one.

**Built** (#662, 31 December, [as approved](assets/2026-12-31-phone/approved.png), [other moments](assets/2026-12-31-phone/approved-other.png),
[as it is](assets/2026-12-31-phone/built.png), [other moments](assets/2026-12-31-phone/built-other.png)): the assistants stand on top of the session list,
*Answer 3 questions* leads through what all of them ask, and each has a page with its questions, what the owner asked for and how far it is, and a field to
write to it. With that the three points of #453 are settled: own words are the last numbered answer, the chat stays in reach while typing, and the page has the
field for the assistant. What sessions ask by themselves, and their approvals, stay under *Needs input*, as in the approved picture.

**Left:** changes of what an assistant decides and its scripts on the phone (pictures 14 and 21 of the list's page), what happened since the owner was last
there, and set-up (#658). Later: a chat without the steps.

**The alert** (#798): the phone tells once of what waits at an assistant, its own questions and what only the owner can settle for the
sessions it looks after, and those alert no more themselves ([push.md](../../push.md#one-alert-for-an-assistant)). Decided: no reminders, as a new question alerts again; the
phone app in use counts as looking; the sessions' own dialogs stand on the assistant's page in the app, so that the alert leads to all it counts; what the
assistant proposes to change doesn't alert.

### Starting again

**Try-out**, what happens today (#576):

- The collector is started again by the assistant when it has been silent for 5 minutes.
- The assistant's own session too, since 29 December: a helper on their machine looks once a minute and brings back one that crashed,
  was stopped or was removed, with its conversation. After three starts that didn't help the owner is told. With their machine
  down (both are on the same one), nobody notices.
- A changed role or a new hook gets there by itself at a quiet moment: no turn, no dialog, nothing typed, the owner away for 10
  minutes. Changed scripts count at once.
- A real reboot wasn't tried. Other sessions go on by themselves after one since 1.84.0, also still to be tried for real (#613);
  pooltime leaves these two to their own helper.
- A long conversation isn't replaced by itself either. There is a command for it, with a note of at most 300 words; it is
  still to be tried.

**Decided** (30 December): it starts on another machine without asking, and the owner hears only of a failure. **Proposed**, how
(#576): the server knows which sessions must always be up, and gives an assistant to one machine at a time, for a
limited time that the machine renews, so that there are never two. When its machine is gone, a fresh one starts on another from the
list alone; the conversation is brought along only if that turns out to lose too much. The owner hears of it from the server, and
only when no machine could take it. As in the first version, a fresh assistant also takes over after a compaction or a long day,
instead of one conversation that goes on for ever.

## What the try-out was to tell

| Question | What came out by 29 December |
|---|---|
| Does it keep every request? | Not counted. Code makes it say what became of each part of a message |
| Does it stay out of the work? | The hook refuses edits, builds and tests. How often it tried isn't recorded |
| Can it write its own stages and checks? | It proposes them and the owner approves. How many checks were right at the first go isn't recorded |
| Do plain sessions do? | Nearly: three small additions (see "One session, one job") |
| Is it there when needed? | Questions from dialogs reach the list without it. Answers wait while it is busy. It restarts since 29 December, on its own machine only |
| What does it cost? | Not measured |
| Does it survive? | Still to be tried |

The first version set the bar for going on: no request lost, at least 9 in 10 at the right stage when looked at by hand, the owner
reads at most half of what they read before, and would rather keep it than go back. It is no longer the bar, since the decision is
made. **Proposed, when each is still done**, with only the numbers in #434:

- **A fresh assistant that carries on from the list alone: before part 6 is designed**, which stands on it.
- **Requests and stages counted by hand: before part 2 is designed**, which takes the rules for them over, and again a week after
  part 5.
- **What it costs: before part 5 is out**, from the pool's figures for each project. Somebody with one subscription has to know what
  share of it an assistant uses before they turn it on.

More that it taught:

- **It leans on files that Claude Code doesn't promise to keep as they are**: conversations and session states. Some dialogs were
  missing from the conversation, words that pooltime had typed looked like the owner's, and an automatic summary looked like a
  question. The product should read them in one place, where pooltime does already.
- **What stood in the chat or in an earlier question was not seen.** So each question carries all it needs: pictures, command,
  what was said before.
- **Checks can use up GitHub's hourly limit.** A round now asks for each thing once, and keeps for a week what can't change any
  more.
- **A plugin and plain files go far.** What they can't do: outlive a machine, deliver as the owner, restart themselves.

### In pooltime already

Made for the try-out or because of it, and of use without an assistant:

| What | Since |
|---|---|
| A link to a session opens it (#437) | 1.73.0 |
| `fleet_answer`: the owner's answer into another session's dialog (#445) | 1.74.0 |
| Model and effort for a started session (#470), and for a running one (#475) | 1.75.0, 1.77.0 |
| Boards (#457), and no second "needs you" for what is on one (#473) | 1.76.0, 1.77.0 |
| Questions on the phone (#464, #478) | 1.77.0, 1.78.0 |
| Abandoned worktrees told to the project's assistant (#523) | 1.79.0 |
| Open questions survive an update (#537); Allow and Deny (#503, #504) | 1.80.0 |
| Questions that aren't in the conversation (#565) | 1.81.0 |
| Permission prompts counted by kind (#577) | 1.82.0 |
| Sessions go on by themselves after a reboot or a power cut (#613) | 1.84.0 |

## The list's page in the view (#660)

**Redrawn on 31 December** ([its design](2026-12-31-assistant-page-redesign-design.md)): what stands where on the page, its top and bottom rows and the
assistant's own page are as there. What is said here of questions, answers, changes and scripts still holds where the redesign doesn't say otherwise.

**Decided:** the owner approved pictures 1 to 10 on 30 December, with the chat over the whole window, and 11 to 14 right after. The pictures are the
design; the text says what they can't show. The project in them is made up. After the yes, the names of levels and areas were brought in line with
the set-up's, and one example was replaced; the layout is the approved one. Built: 1 to 13. Left: 14 (the phone), what else needs a yes (15 to 21,
#349), *What it decides* from `ctrl+x` on the assistant and what the page says of the set-up (#658), and how often a rule held something back (nothing
counts it). Two things have no approved picture of their own; the owner said yes to them on 31 December: what can't be undone stands [on the page for its 24
hours](assets/assistant-page/built/what-cannot-be-undone.png) with a way to say no, and *don't ask* for spending money takes a limit. A dialog with several questions, which no picture has, asks one after the other, with the answers so far above.

| | |
|---|---|
| 1 | [A morning with 8 questions and 25 requests](assets/assistant-page/01-a-day.png) |
| 2 | [Back after five hours](assets/assistant-page/02-back-after-hours.png) |
| 3 | [Answering](assets/assistant-page/03-answering.png) |
| 4 | [Typing a wish, an idea or a question](assets/assistant-page/04-typing.png) |
| 5 | [The chat, and back](assets/assistant-page/05-the-chat.png) |
| 6 | [Further down, and one request opened](assets/assistant-page/06-further-down.png) |
| 7 | [A small terminal](assets/assistant-page/07-small.png) |
| 8 | [When nothing waits](assets/assistant-page/08-nothing-waits.png) |
| 9 | [When something goes wrong](assets/assistant-page/09-when-it-goes-wrong.png) |
| 10 | [Long questions, several choices, a command for the owner](assets/assistant-page/10-other-questions.png) |
| 11 | [A change of how much the assistant decides](assets/assistant-page/11-a-change-of-what-it-decides.png) |
| 12 | [After the yes](assets/assistant-page/12-after-the-yes.png) |
| 13 | [The one place for all of it](assets/assistant-page/13-what-it-decides.png) |
| 14 | [The same on the phone](assets/assistant-page/14-change-on-the-phone.png) |
| 15 | [A script that wants a yes](assets/assistant-page/15-a-script.png) |
| 16 | [A long script, or a small window](assets/assistant-page/16-a-long-script.png) |
| 17 | [When it changed](assets/assistant-page/17-when-it-changed.png) |
| 18 | [Steps, sessions, a schedule](assets/assistant-page/18-steps-sessions-schedules.png) |
| 19 | [After the yes](assets/assistant-page/19-after-the-yes.png) |
| 20 | [When something is missing](assets/assistant-page/20-when-it-does-not-go-through.png) |
| 21 | [The same on the phone](assets/assistant-page/21-on-the-phone.png) |

```
shop assistant                                               8 to answer · 1 change · 12 in work

 ? Show the delivery day in the cart like this?                                      cart    3h
   Today the cart says “2 to 4 days”. 9 customers asked for the day last month.

 ❯ ▣ See 2 pictures: today, new   in your browser
   1 Yes  ✦ my pick: you wanted less to read, and this is one line
   2 Yes, but only on phones
   3 No, leave it as it is
   4 ✎ In my own words

 ? Which line for the empty cart?                                                    cart    2h
 ? Release now? 2 fixes, both checked                                                        1h
 …

 ⇄ What it decides: Releases   ●○○ ask me → ●●○ ask about some                               5m

Since yesterday, 18:40
 ▸ went out  2   Postcode check, Faster search
 ▸ decided without you  2   merged Order mails go out twice, removed a finished session

What you asked for
 stands still  2
   Search by colour             its session ended in the night, a new one starts now         6h
   Slow product images          the tests failed 3 times, a second session looks at it       5h
 building  5
   Coupons can be combined      3 of 5 parts done                                            1d
 …
──────────────────────────────────────────────────────────────────────────────── ↓ 25 requests ──
❯ tell the assistant what you want, or ask it something
─────────────────────────────────────────────────────────────────────────────────────────────────
  enter to see the pictures · 1-4 to choose · tab for the chat              esc closes the question
```

### What stands on it, from the top

1. **The name, and two numbers**: what waits for an answer, and what is in work (without what hasn't started or waits for an answer).
   The row under it is always there and mostly empty: trouble with the assistant itself stands there, so nothing moves when it comes.
2. **The questions**, the oldest on top, new ones closed at the end. A permission prompt is one of them. The one that is open shows
   all it takes to answer. Under them, apart, a change of what the assistant decides (below).
3. **Since they were last here**, with the time: answers to what they typed, what went out, and what was decided without them, each
   with its rule and a way to take it back or to be asked again. While they are here, what they type stands in this place too, as
   *Just now*.
4. **What they asked for**, by stage: first what stands still, with what happens next, then the project's stages in their order.
   What waits for an answer, what hasn't started and what is done are one line each.
5. **One line each** for what the assistant found by itself, what it decides (and how often its pick was theirs), its sessions, and
   pausing, turning off or changing the set-up.

At the bottom, always: the field, and a line that says what `enter` does now. Orange is only for what needs the owner.

### Keys

| Key | |
|---|---|
| `↑` `↓` | from choice to choice, then from row to row; `PgUp` `PgDn` a page, `opt+↑/↓` to the next part |
| a number | goes to that choice of the open question, while the field is empty. In a question that takes several it ticks. Typing on makes it text, and the choice or tick goes back |
| `enter` | does what the bottom line says. A text that is only a number is never sent |
| typing | goes into the field, but on *In my own words*, on *Deny* and on *Tell the assistant something about this*, where it goes there |
| `tab` | the chat. With text in the field and a question open: moves the text to that question's *In my own words*; `enter` then sends it, `esc` puts it back |
| `→` | with an empty field: opens the session of the row they are on |
| `←` | in the chat or a session, on an empty line: back to the same spot of the page. On the page, with nothing typed where the cursor is: one step back, as `esc`, in the end to the session list |
| `esc` | closes what is open; else clears typed text at the second press (`ctrl+y` brings it back); else back to the session list |
| `ctrl+f` | finds, also in what is done and answered |

A click on a row is that row and `enter`. All else is as in the session list, a new line and line editing included.

### Answering

- **Nothing is picked when a question opens.** The cursor stands on its pictures, on *Show all of it*, on the command to copy, or
  nowhere. So `enter` alone never answers, and any answer is a number and `enter`.
- **An `enter` too soon** (within 1.5 seconds after the question came up) isn't taken: `not sent: enter again`. A number counts at once.
- **After an answer** the question folds to one line and the next one opens. For 5 seconds the answer hasn't gone: `↑` and `enter`
  open it again. The same as long as it couldn't be handed over, and the row says why. Changed after it arrived, the session is
  told.
- **What can't be undone** says so in red, has no pick of the assistant's, and its choice names what happens ("Delete the 340 orders
  for good"). After it no other question opens, and it goes only after 10 seconds, so `enter` right there still changes it.
- **A permission prompt** keeps the rules of today's box: nothing picked, no number answers it (the bottom line then says `↓ to choose`), all of
  the call has to have been in view before Allow can be picked, and words typed on Deny go with it.
- **Each choice** has under it what the session said about it. *In my own words* is always the last.
- **Pictures** open in the browser, with what was said around them; the question stays open.
- **An answered question leaves by itself** once the assistant, or the session that asked, has the answer: its row says so for 5 seconds
  first. Until the assistant has read it the row says that the answer waits, and since when, also after they left the page and came
  back. What it led to stands at the request. An answer in their own words stands under *Just now* until it is sorted, and not before
  its question has left. A session's question leaves also when that goes on without saying why: mostly it was answered there, and the row
  could only say that it no longer waits.
- **A question that ends without them** keeps its row, with how it ended, until they leave the page.

### A change of what the assistant decides

Another level for an area, or a new rule. The owner asked that it be clearer than one more question on the list. The areas, the levels
and their signs are those of the set-up (#658).

- **Apart from the questions**, under them, with the sign `⇄`, the area and the levels before and after. The top row counts it by itself
  (`1 change`). No session waits for it, so it never opens by itself, also not after the last answer.
- **Open, it has a frame**, which no question has: what the assistant does today, what from now on, why, and one or two of
  their own past answers, each with what would have happened instead. An answer that doesn't fit the change is counted and shown too,
  and a yes with a condition is no plain yes. The step suggested is the largest that all of their answers bear out.
- **Nothing is picked**, and a number and `enter` answer it. What was asked before the change stays theirs to answer.
- **After the yes** the frame says what holds now, since when, and how to take it back, until they leave the page. For the first 10 seconds
  nothing has changed yet. Next time the change is a row of its own under *Since …*, with who made it.
- **Each decision names its level or rule**, a clean-up the reason instead, and under its area in *What it decides* it needs neither. It offers to undo it and to be asked again.
- **Down it goes by itself** after a decision they undid or an answer against its pick ("Suggestions, decisions and rules"), with a row that
  says so. Up only by their yes.
- **A rule they said yes to** may widen or narrow what the set-up's levels mean, such as what counts as a fix. The stricter area still counts.
- What *ask about some* means for releases in the pictures is an example; the table in "Set-up (#658)" says what is decided.
- **What it decides** is the one place for all of it: each area with its level, its rules (whose words, since when), what was decided by
  each in 30 days, and what isn't to be suggested again. A level can be changed there, a rule removed, a decision undone. It is reached from
  the page, from `ctrl+x` on the assistant, and on the phone from the menu.
- **On the phone** it comes after the last question, never between two, and its choices weigh the same: no large button for the yes.

### A script, steps, sessions: what else needs their yes (#349)

**Decided** (31 December, on pictures): the owner found a first version too long and approved the short one, if it is clear why it asks, what
the script does, and that an automatic check has read it. Pictures 15 to 21 have these three. So scripts come to this
screen only once #715 is out. **Proposed**, not asked: what a yes covers, a change in the 10 seconds, no reply, masked text, a yes when the check
couldn't be made, and how steps and sessions look.

It is a change like the one above: same place, sign, frame, choices and way back. What differs is that there is something to read before a yes.

- **The first line says that it would run by itself from now on.** People take it for the permission prompt of one command. Then one line
  each: why (what goes wrong today), what it does, where it runs, and what the automatic check said. Then the exact words, and that it can do
  there whatever the owner can. Who wrote it, past examples and what it is given open on a press.
- **What the automatic check said (#715)** is one of three: it `found nothing dangerous`, it `has a doubt` and which, or nothing has checked it. Never
  "safe", and never a check that didn't happen: a result counts only for exactly the text shown. "Why" and "what it does" are the words of a
  session, which the frame says on a press; the result is about the script and doesn't vouch for them. The text of a doubt is shown as data.
- **The result can come while the frame is open.** Until then the row says `not yet, it is being read`, and the yes is grey with that reason. The
  result fills the same row, so nothing moves. If the check couldn't be made, or none came within 5 minutes, the row says that nothing has checked
  the script, and the yes is there. A result is a part of what the yes covers: one that comes later, also in the 10 seconds after a yes, needs a
  new look.
- **The yes comes once all of the script was in view**; no is there from the start. A script that doesn't fit is one row and has the whole
  window when opened; the choices are only in the frame. Until then `1` stays in its place, grey, with the reason, so no number changes its
  meaning.
- **As in a permission prompt**, lines that seem to delete are red, counted and named in the yes, and while something is masked there is no yes.
  The server takes only scripts of plain characters up to 8000, so nothing else is hidden; what it can't show whole gets no yes all the same.
  Long lines wrap here, so that nothing is out of sight.
- **What a yes covers:** the text of the script, the step or steps it decides, why, what it does, the script it replaces and the result of the check, all as shown. The machines
  are only information: any that is up and has the project may run it. A file of the project that the script starts isn't covered.
- **Another script for a step** shows the lines that differ, and every line that seems to delete, changed or not. A difference is enough only
  against a text that has their yes or that was wholly in view in this frame; else all of the new one has to be. The old script runs until the
  yes.
- **Changed while it is open:** nothing moves, the yes turns grey, and one row shows what is new. A yes is never carried over to other words.
  This holds in the 10 seconds after a yes too: it goes with what was on the screen at the press, and when the server refuses it, `✓ Changed`
  becomes `Not approved`. Leaving the page sends it at once, as an answer.
- **No reply from the server** is `Not confirmed`, as the yes may have arrived. Sending it again does no harm. A no after it, when the yes
  had arrived, says that the script is approved and how to take it back; it never looks like a no that counted.
- **Steps** show the whole way before and after. Each step that is new, moved, gone or changed says who or what passes it, for what kind of
  request, whether the assistant may at its level, and whether written words may. One that loses its check says so in amber.
- **Sessions** are named with their machine and what they were asked. What the frame says about removing them follows the level of cleaning up. **A
  schedule** shows the exact words its session gets, and comes with #663.
- **Several at once** stay several changes, one row each, also when a list of the try-out moves in.
- **How work gets done here** is one more line at the end of the page (on the phone in the menu): each step, what passes it, since when, whether
  its script runs, and the way to take it back. Only the owner can: a session's word is enough again then, also after a second script.

**Built** in the view (31 December): scripts, stages, and *How work gets done here* ([beside the pictures](assets/assistant-page/built/)). What the server lacked for it is there: a script's
change names its step, one yes is to both, taking it back takes the check from the step, a change says who wrote it and which one it follows, and "don't suggest it again" holds for any script for that step
until the owner asks. Different from the pictures:

- No past examples, only who wrote it: nothing may run a script before the yes, so nobody knows what it would have said.
- The text of a doubt is one of pooltime's own sentences with the numbers of the lines, as the check gives no other.
- A script that looks as if a credential is in it never gets to the page: the server refuses it.
- One script is for one step, and none takes the place of a check of pooltime's own.
- *How work gets done here* says what a script last said of a request that waits, in place of when it last ran.

**Not built:** the phone, sessions to take on as a change, and schedules (#663).

Checked twice by somebody who had never seen such a script. What that changed: nothing said who vouches for it, "read" claimed more than anybody
can know, and a line that deletes could hide among the unchanged ones.

### What they type

- It is kept by pooltime before the assistant reads it, and stands under *Just now* at once, in their words, on two rows: the words, and what
  became of them. So an answer or a state fills a row that is there already.
- One message can become several things. The new rows come below, and the questions above never move.
  - **A wish**: its title, and who is on it.
  - **A question**: the answer, its first line saying it. `enter` shows the rest. While something is looked up: by whom.
  - **An idea for later**: where it is kept.
  - **Something about a request, or an answer to a question**: which one it was taken for. Words from the field are never sent to a
    session as the owner's answer.
- An answer stays under *Since …* until they have left the page once with it in view. After that it is under *done*, and `ctrl+f` finds it.
- If the assistant is busy or down it says so there (`waits for mini-1`). If the message couldn't be kept it stays in the field:
  `Not sent: … Enter tries again.`

### What stays still

- Nothing opens, closes or folds by itself, and only an answered question leaves. A click just after one left does nothing. A row that changes its stage moves only while the cursor isn't among the requests, and an open
  request stays where it is.
- When rows come in above it, the row the cursor is on stays at its height in the window.
- How many rows a long stage shows is worked out when the page opens or the window changes. What is in work is never folded; the
  page scrolls, and the rule over the field says what is further down.

### The chat

The assistant's own session over the whole window. pooltime keeps the top row for itself: the project, how many questions wait, and the way back.
The place in the list and the text in the field are kept. A wide window doesn't show both side by side: the owner chose one at a time.

### Small windows

- The open question comes first, whole, with its choices. Longer than the window: its start, *Show all of it*, what it asks, the choices.
- Under 20 rows the other questions become one line, and the field has one rule instead of two. Under 60 columns the session's name and all counts but `to answer` go,
  and the reason for a pick stands with *Show all of it*.

### What it needs from the list (#659)

Beside what the try-out's files hold: when the owner last left the page; for each question whether it can't be undone, a caption for each
picture and the text of each choice; for each message what became of each part, with the answer as text; for each decision its rule
and whether, and how, it can be taken back; for each request the next step in one line, and the group of its stage. For a change: the area, both levels or the rule's exact words, the
past answers it comes from with what would have happened, since when it holds, and whose yes it was.

For a script, steps or sessions (#349): the exact words and their digest, the session it comes from, the machines it may run on, the words of
the last yes, and when it last ran.

### What the try-out's panel had, and where it is

Everything it showed has a place. *Nudge* and *not this* are now *Tell the assistant something about this* and *Drop it…*, which first
says what happens to the session and its pull request. `not watching` and `assistant down` are the row under the name. The page to
approve a set-up is #658's.

### How it was checked

Somebody new to it was the owner for a day with 8 questions and 25 requests, in a large and a small window, twice. What that changed: a
second `enter` could have allowed a command, nothing told what had happened in five hours away, what can't be undone looked like
any other question, and answers pushed the list down. Somebody else did the same for a change of what the assistant decides: a second
`enter` could have granted it, and its own example spoke against it.

## Set-up (#658)

**Decided** (30 December, on pictures): the way through, one assistant for each repository and set up one at a time, and a level for
each area. The owner then asked for a pass that makes it clearer, and for it to be built. The pictures here are the ones after that
pass: the way is the approved one, names, wording and layout are from the pass. What is marked **Proposed** the owner hasn't decided. The project in the pictures is made up. The times on them are aims, not measured.

It is for somebody who has just installed pooltime and knows nothing of assistants. They type nothing and make one decision: the page.

| | Step | Picture |
|---|---|---|
| 1 | **Find it.** One row on top of the session list, with the name of the repository they are in. Without that list: the last line of `pooltime setup` names `pooltime assistant`, which opens the same screen | [1](assets/2026-12-30-assistant-setup/1-find-it.png) |
| 2 | **Start.** What it is, what it uses of their plan, repository and machine filled in, one key | [2](assets/2026-12-30-assistant-setup/2-start.png) |
| 3 | **It reads**, and changes and starts nothing. They can leave; the row in the list and the phone say when the page is ready | [3](assets/2026-12-30-assistant-setup/3-reading.png) |
| 4 | **One page to approve.** How work gets done here, how much it decides, what it found, which sessions it watches | [4](assets/2026-12-30-assistant-setup/4-the-page.png), [at 80x24](assets/2026-12-30-assistant-setup/4b-the-page-80x24.png), [levels](assets/2026-12-30-assistant-setup/5-how-much-it-decides.png) |
| 5 | **Its own page opens** and asks what to start with. What they type themselves it starts at once | [first minute](assets/2026-12-30-assistant-setup/6-first-minute.png), [ten minutes later](assets/2026-12-30-assistant-setup/7-ten-minutes.png) |

Besides: [something is missing at the start](assets/2026-12-30-assistant-setup/8-something-missing.png),
[something goes wrong later](assets/2026-12-30-assistant-setup/9-later-trouble.png),
[pause and turn off](assets/2026-12-30-assistant-setup/10-pause-off.png),
[another repository](assets/2026-12-30-assistant-setup/11-another-one.png), and the phone:
[start](assets/2026-12-30-assistant-setup/12-phone-start.png), [the page](assets/2026-12-30-assistant-setup/13-phone-page.png),
[after the yes](assets/2026-12-30-assistant-setup/14-phone-after.png). The assistant's own page is only hinted at in these pictures:
"The list's page in the view (#660)" above counts, also for how a question is answered (nothing is picked when it opens), and for
its screens on the phone #662. In picture 9 the assistant moves to another machine by itself: that is part 6 (#576). Until then its
row only says that the machine is offline.

### The page

```
  Assistant for shop                                                                nothing starts until you approve

  How work gets done here                                         your last 5 merged pull requests all went this way
    asked → building → 2 checks pass → merged (squash) → released (version tag)

  How much it decides by itself                        set from how you worked · when two apply, the stricter counts
  ❯ Merging          ●●○ ask about some  merges fixes once the checks pass, asks for the rest
                                         because you merged your last 14 fixes without changing anything
    Releases         ●○○ ask me          before every release   ✦ it suggests “don't ask”
    Visible changes  ●○○ ask me          shows you pictures first, also for a fix
    Starting work    ●○○ ask me          what it finds waits for you, what you ask for starts at once
    Cleaning up      ●●○ ask about some  removes its own finished sessions, never yours
    Spending money   ●○○ ask me          anything beyond your Claude plan; it never suggests more
    Can't be undone  ●○○ ask me          deleting data, rewriting history and the like

  Found, and put on your list                                                 from 12 open issues and 3 pull requests
    #188  Coupon can be used twice
    …
  Your sessions stay yours
    It watches    coupon rounding, postcode check                               what they ask you comes on its list too
    Leaves alone  checkout copy                                                                    you wrote in it today

    1. Approve and start
    2. Something is wrong, tell it…
```

- **How work gets done here** are the project's own stages. Where finished work went another way, it says so there ("4 of 5; one was
  released without a merge").
- **Something is wrong** takes a sentence; the assistant corrects the page and shows it again. `esc` is "not now", and the page stays.
- **Proposed:** at most two questions of its own can stand above the answers, only where nothing it read tells and the levels don't cover it, each
  with its pick filled in.
- The same page is there later, to change anything on it, with what the assistant used of the plan this week.
- On the phone the button first goes to the levels, if they weren't on the screen yet, and approves only then.

**Built** (31 December, pictures 4, 4b and 5): [as it is in the terminal](assets/2026-12-30-assistant-setup/built). The words of the levels are
those of the assistant's own page, and what was found says beside its title what would be put on the list.

**Built** (31 December, pictures 1, 2, 3, 8 and 11): the same folder has them. Different from the pictures, each small:

- The machine is said to be "online", as pooltime doesn't know whether it is always on.
- While it reads, three rows instead of four, each with what was really there when it looked. `ctrl+x` asks before it stops.
- Turning the session list on from `pooltime assistant` came later: see "From the pool alone" below.
- Where GitHub isn't signed in, that is said before the start, with a way to start all the same.
- **Proposed:** the folder is trusted only by the yes to a screen that names it, only on that machine and in that profile, and not as the owner's own
  trust, which would go to all machines. The plugin is added in the background after the start.

**Built** on the phone (31 December, pictures 12 to 14): [the start](assets/2026-12-30-assistant-setup/built/12-phone-start.png),
[the page](assets/2026-12-30-assistant-setup/built/13-phone-page.png), [after the yes](assets/2026-12-30-assistant-setup/built/14-phone-after.png).
Different from the pictures, each small:

- The words are those of the terminal and the server. What is checked on GitHub stands on the page too, as in the terminal.
- After the yes its page opens (#662), with what it asks first. Pausing and turning off are not in its menu yet.
- The notification is the one of any session that needs its owner: "Assistant for shop", "Needs you: one page to approve. Nothing starts before you do."
- **Proposed:** the yes needs how work gets done and all levels on the screen, for just that page, and 1.5 seconds more; the start needs all that it says
  on the screen in the same way. When another page comes meanwhile,
  it says so and has to be read again. A remark typed and not sent holds the yes back. A yes goes at once or not at all: nothing waits on the phone to be sent later.
- **Proposed:** a page with something on it that the app doesn't know takes no yes from it, nor does a start that would do something it can't show.

### How much it decides

Ids are for the server; the words are what people see. A level that isn't described is not offered.

| Area (id) | ask me (`ask`) | ask about some (`some`) | don't ask (`all`) | Starts at |
|---|---|---|---|---|
| Merging (`merge`) | before every merge | merges fixes once the checks pass, asks for the rest | everything, once the checks pass and another session reviewed it | what the scan shows |
| Releases (`release`) | before every release | *Proposed:* releases that hold only fixes | every release | ask me |
| Visible changes (`look`) | pictures first, also for a fix | *Proposed:* asks unless it matches pictures they approved | *Proposed:* shows them afterwards | what the scan shows |
| Starting work (`start`) | what it finds waits | *Proposed:* starts fixes it finds | *Proposed:* starts whatever it finds | ask me |
| Cleaning up (`cleanup`) | before removing any session | its own finished sessions | also ones they started | ask about some |
| Spending money (`money`) | anything beyond their Claude plan | not offered | *Proposed:* only with a limit they type | ask me |
| Can't be undone (`irreversible`) | before each | not offered | *Proposed:* says it first, and waits for a no | ask me |

- **A fix** repairs what is broken and adds or changes nothing else. When in doubt it is none. Where people see the repair, the level
  of visible changes counts too. Pictures 5 and 13 still have the earlier sentence; this one counts.
- **A release** isn't by itself something that can't be undone: it has its own area. One that also deletes data, say, is both, and
  the stricter counts.
- The start follows from what they did (merged without a change, released right after a merge), and the page says what that was. With
  nothing to go by: *ask me*. Cleaning up starts higher for everybody, as decided on 28 December: what it started, it clears away.
- Releases and what can't be undone never start higher, whatever the scan shows; the page only suggests it. Money isn't even suggested.
- What they ask for themselves starts at once, whatever the level of starting work.
- Later it suggests a change, with the answers it follows from: yes, no, or don't suggest it again. **Decided** (on pictures): it isn't
  one more question on the list but stands apart, see "A change of what the assistant decides" above, which counts where the set-up's
  picture 5 still shows a question. A yes to it is one of those only the owner can give (#349).
- **Proposed:** with cleaning up at *ask me*, the server's own removal of finished automated sessions (after 30 minutes) is off for
  the assistant's sessions. Today it knows no levels.
- What holds for every level is under "Suggestions, decisions and rules". Nothing counts before the page is approved.

### What is found out, and what may be missing

**Proposed**, in this order:

- **Repository:** of the folder the view was started in; on the phone the one worked in last. Else, and for a second assistant, a
  list of those they worked in. One repository for each assistant for now. A product in two repositories gets two; one for both
  was drawn, and put off.
- **Machine:** one that is always on and has the repository, else one that can clone it (pooltime clones from GitHub only), else this
  one, with a word on what happens while it sleeps. Automated sessions don't start on a machine marked `local` today. With no
  other machine, an assistant and its sessions may; the start screen's word on sleep covers it. A single machine on which set-up
  turned fleet mode on has no location set, and counts as remote.
- **How it merges and ships:** the project's instructions and docs, its rules for the main branch, its checks, its last merges and
  releases. Where the docs and what happened differ, what happened counts, and the page says so.
- **What to put on the list:** at most about five of the open issues and pull requests, those that matter most or stand still.
- **Sessions:** those of this repository. One they wrote in today is left alone.
- **How they worked:** what became of the last pull requests and releases, and their answers in past sessions of this repository.

| Missing | What happens |
|---|---|
| No fleet mode, only the pool | `pooltime assistant` says what turning it on does and asks once. **Proposed:** it runs the fleet server in the pool's own process, on this machine only, joins this machine and a view with admin rights, and installs the agent as a service. `pooltime fleet off` undoes all of it, and is new |
| Repository unknown to the machine's agent, or its folder not trusted in Claude Code | **Proposed:** added and trusted when they press Start, and the start screen says so. Without it no session starts there |
| No plugin in the profile | installed with it, and said there |
| Not a git repository, or no remote | it offers to make a private one on GitHub, or waits until they add one. Nothing is made without that press |
| GitHub not signed in | it goes on, and says what it then can't see. A remote elsewhere is the same case without the sign-in |
| Profile that must not store text | no assistant there, and the screen says why |
| Reading fails, or takes over 15 minutes | the row says why, `enter` tries again |

**Built** (1 January, the first and last part of picture 8): *from the pool alone*. `pooltime assistant` asks with the picture's words and
turns it on; how is in `docs/fleet.md`, "On one Mac, with only the pool". What the text above left open:

- Claude Code doesn't take the certificate of a server that only this Mac reaches, so its tools go through the agent's loopback relay, with a
  key that isn't the token. Without the relay nothing is turned on.
- The agent's clean-up of old conversations, build output and caches is off there: it is made for machines that only work.
- A start that stops halfway is taken back at once. `fleet off` keeps the assistants' lists, and turns the assistants off first.
- The repository's folder is known to the agent from where the command was run, with its neighbours. Another one is cloned from GitHub.
- macOS only, as messages between sessions are.

### Pause and turn off

`ctrl+x` on its row, or the last line of its page, opens one box with the three choices. It never stops anything at the first press.

- **Pause:** it starts, merges, releases and removes nothing. Its sessions finish; what they ask stands under Needs input. An answer to
  a question from before the pause is kept, and acted on after it. The same box, or its page, has *Resume* in place of *Pause*.
  **Proposed**, since today automated sessions stay in their own group while they wait, push nothing, and are removed 30 minutes
  after they finish: while the assistant is paused the server lists its waiting sessions under Needs input, pushes for them and
  doesn't remove its finished ones. They keep the tag, as `fleet_tag` can't give it back once a view took it away.
- **Turn off:** its session ends, and nothing wakes it (#661, #576). Its sessions lose the automated tag and are the owner's. Pull
  requests stay open. The list and the levels are kept; setting it up again offers them, or a fresh start.
- Turned off while it reads: what it read is dropped.

**Built** (31 December, pictures 9 and 10): [as it is in the terminal](assets/2026-12-30-assistant-setup/built). Different from the pictures, each small:

- The row says how many sessions are at work, not how many build. What the assistant used of the plan this week isn't there: the fleet counts
  that for no single assistant.
- With its machine offline the row says that it waits for it. Whether another could take over is #576's.
- That it was paused or turned off stands in green in the bottom line.
- The box opens on its first choice; `enter` counts only after 1.5 seconds. *Set-up* leads to the assistant's page, to change what was approved.
- **As proposed**, in the way that can be changed later: a paused assistant's session loses the tag only in what views and pushes get, and only while it
  waits for its owner. The stored tag stays, so after *Resume* all is as before.
- What waits for the owner is amber on the row, not only its star (1 January, after they had missed five questions in the list), and counts proposals and what
  the assistant's own sessions ask: `3 questions · 1 change to approve · May I close #188?`. One that stopped or is offline says it too.
- A turned-off assistant's own session stays among the completed ones, as *turned off*: removing it would lose what was said.
- **Proposed:** a paused assistant's session can't call `fleet_needs_you`, as no automated one can. It asks in a dialog, which is pushed.

### Choices made, and why

- **A row in the list, not a new command to learn.** Who needs an assistant already looks at the list. The command is for those who
  don't have it yet, and leads to the same screen. Not in the plugin: a yes has to be given in the view or the app (#349).
- **Read first, ask after.** A form at the start would ask what can be found out.
- **Levels with words.** "Full auto" for everything is one press away for nobody: each area says what it means there.
- **The owner's sessions stay in their groups.** Watching one changes nothing about it.
- **No limit on sessions at once.** The start says that they count as the owner's own.
- **Known weak spots:** `ctrl+x` opens a box here and stops elsewhere; the row for a new assistant stands above Needs input, so it can
  be hidden (for all repositories at once), and becomes "+ Set up another assistant" in the Assistants group once there is one; spending money looks like the other levels, but moves only by hand.

### Done when

A person who knows nothing of this document gets from `pooltime setup` to an approved page without help, on one machine, and can say
afterwards what the assistant may do without asking. Each screen is held against its picture (AGENTS.md, "UI changes").

## The parts, one by one (proposed)

The two assistants go on with today's tools until the part that replaces each of them is out.

1. **Answers straight from pooltime** (#509). For every board, answered in the phone app. A press in the list beside the chat
   still goes through the assistant's session until part 3: pooltime can't tell it from the model's own commands. Security review
   first. Its own design is written with #509.
   - *Needs* nothing.
   - *Done when* an answer given on the phone while the assistant is busy or down reaches the session as the owner's, and the
     session doesn't ask again.
2. **The list in pooltime** (#659). The owner's messages, requests, stages, checks, questions, rules, the level of each area and
   history on the fleet server, for each profile and assistant (one belongs to one project or, with part 10, to none); the tools
   of the try-out become tools of the fleet, for assistants only. Checks run on a machine that has the project, and only as
   approved, so the screen for the yes comes with this part: what is proposed, from which session, in its exact words (#349),
   drawn and approved before it is built. Both lists of the try-out are taken over: their assistants start at *ask me* and keep
   their rules, and the owner sets the rest on the same screen.
   - *Needs* part 1: an answer from the phone goes to its session by itself, and the list notes it. One pressed in the terminal
     still goes through the assistant until part 3, so the try-out's way of delivery (kept answers, dead dialogs, tries) stays
     until then.
   - *Text:* the list holds what the owner wrote, and until now pooltime says that it stores no prompts. So the README and the
     retention page say what is kept, where and for how long. A profile whose text must not be kept can't have an assistant yet,
     and there is no setting for that any more: this part adds one.
   - *Done when* the machine of an assistant can be lost and nothing of its list is.
3. **The list's page in the view** (#660), as drawn and approved (its own section above). Opening an assistant shows it,
   over the whole window. It has a field for ideas, wishes, suggestions and questions, which the assistant sorts, finds out about,
   files, answers, hands out or follows up. The chat can be seen from there. The view takes the press, so an answer goes straight
   to its session, once a reply from the command line can be told apart from a press (#349).
   - *Needs* part 1 for the answer and part 2 for the list. It can be built beside part 4.
   - *Done when* an owner answers, asks and adds wishes there without opening the chat, and the panel is gone.
4. **News from pooltime** (#661). The server knows most of it already: states, dialogs, prompts, boards. It adds each session's
   job, pull requests and compactions, shows the job and the pull requests in the session list (drawn and approved first), and
   wakes the assistant, also one that is asleep or whose process ended, but never one that the owner turned off. The rest of what
   the collector does moves too: pull requests that stand still, sessions without their tag. Following the machines needs nothing,
   the server knows them. With it a way to close a dialog as no longer needed, clearly not as the owner's answer (#462): built, see
   "Closing a question that is over" in `docs/fleet.md`.
   - *Needs* part 2: news belongs to a request, and the owner's words from other sessions have to go somewhere.
   - *Done when* the collector is gone, and an assistant whose process was killed is back at the next news.
5. **Set-up** (#658). Role, hooks, limits and the board for the phone ship with the pooltime plugin. The assistant scans the
   project and its past sessions, tries its stages on finished work and shows one page to approve: stages and what came out wrong,
   sessions to watch, open requests found and a level for each area. Until the yes it starts nothing. Pausing it and turning it
   off are part of it, and so is the group of assistants on top of the session list, on the phone too. The way is approved, with pictures of each step: "Set-up (#658)". Looks worth doing now and then come
   with routines (part 9).
   - *Needs* parts 2, 3 and 4. What an assistant costs has to be known by then.
   - *Done when* a third project runs on it, and somebody who knows nothing of the try-out has set one up without help, on one
     machine.
6. **Starts again on another machine** (#576), and is replaced by a fresh one when its conversation gets long.
   - *Needs* part 2 (it starts from the list), part 4 (it is woken) and part 5 (how one is started). The try-out of a fresh one
     first.
   - *Done when* a real reboot and a lost machine have been tried, and there were never two of the same.
7. **The phone, and all assistants in one place** (#662), each screen drawn and approved before it is built. The list of work on
   the phone, the questions of all assistants together, and the three points of #453.
   - *Needs* part 2 for the work and part 5 for anyone to have an assistant.
   - *Done when* an owner with two assistants answers for both, and sees what each has under way, from the phone without opening a
     chat.
8. **Permission prompts** (#575), in the order the owner approved. Counting is out since 1.82.0.
   - *Needs* counts to look at, and part 5 for the assistant that answers. The security review can be done before.
   - *Done when* a kind of command the owner agreed to no longer stops a session, and nothing else is ever allowed.
9. **Routines** (#663). What is to be done again and again is kept by pooltime, not by a session: when, for which project, in
   whose words, and what came of it. Each run is a session of its own with one job. What it finds comes to the assistant as news,
   and is on the list only when there is something. The assistant proposes them, the owner says yes on the same page as to rules
   (#349). One that was missed while no machine was up runs once. It needs a design of its own.
   - *Needs* part 2 (where they are kept, and the yes), part 4 (what came of it) and part 5.
   - *Done when* a routine runs for a week, on more than one machine, while the session that proposed it is long gone.
10. **An assistant for everything else** (#664): mail, calendar, reminders and private matters, through the services connected to
    Claude Code. It knows nothing of the projects' business, nor they of its. It needs a design of its own with a security review:
    what it may read and send, what of it is stored, and what the text of a mail can make it do.
    - *Needs* part 5, and part 9 for the brief each morning.
    - *Done when* somebody gets that brief from their own mail and calendar, and answers what it asks where they answer for a
      project.

Later, each with a design of its own: findings and slow builds as the assistant's own requests; "Have a session run it" (#428,
approved, to be fitted to the list as it is now); an assistant's questions through the Slack plugin; work profiles.

**How we know that it works**, a week after part 5: every request in the owner's messages is on the list (read by hand); none was
quiet for over 5 hours unseen; nothing was `●` that wasn't so; no question took over 2 minutes longer to reach the owner than
without an assistant; the owner reads at most a fifth of the words for each request that they read before.

## What goes

**Decided and done** (#482): the server-side Assistant and its ctrl+n screen are gone, their code since 1.84.0. So the second
mode on `ctrl+n` that the first version drew is gone too: assistants are found in the session list.

- Its rules files are the owner's words, so they stay where they are. Nothing reads them any more.
- The approved web and phone designs of 15 December stay when the old documents go.
- **Lost without an assistant:** a question in the text of a finished or still working session is listed by nobody. A project
  without an assistant session has only its sessions' own rows.

**The try-out goes** when part 5 can take over its two projects: `assistant stop` for both, then the branch, the copy of the plugin
and the data.

## Left to the builder

Tool names and shapes, table layouts, how news is gathered, where checks run, the exact list of commands an
assistant may use, and the wording. The numbers above (4 hours quiet, 10 minutes unsorted, 1.5 seconds before a press counts, …) are the try-out's,
chosen by whoever built it, and open to correction.
