# Assistant sessions: one session per project that you talk to, and that runs the others

Status: a draft for the owner's decision around 3 January 2027. The first version was approved on 27 December 2026, the try-out
first. This one is brought up to date with the try-out as it stood on 29 December, and is not approved. "You" is the owner of the
fleet. Issue: #434.

## On one page

### What it does for you

Each project gets one session, its **assistant**. You tell it what you want, and it starts other sessions that do the work,
follows each one to its end and removes it. It builds nothing itself. Beside its chat stands a **list**: first the questions that
wait for you, from all of the project's sessions, then what you asked for and how far it is. You answer in the list or on the
phone, and the answer goes to the session that asked. The aim: nothing you ask for gets lost, and you needn't open the other
sessions to know where things are.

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
- An assistant that stops stays down until somebody starts it. Both run on one machine: if that goes down, nobody is told. Their
  lists live there too, with a copy on a second machine.

**Not known yet:** whether every request got onto the list, how much less you read, what it costs, and whether a fresh assistant
can carry on from the list alone. The last is to be tried around 31 December. For the others no figures are recorded.

### What building it would take (proposed)

Each part ships by itself and is of use before the next. Sizes compare the parts with each other; they are guesses.

| | Part | What you get | Size |
|---|---|---|---|
| 1 | Answers straight from pooltime (#509) | your press reaches the session as yours, without the assistant in between | medium |
| 2 | The list in pooltime | it outlives a session and a machine | large |
| 3 | News from pooltime | pooltime itself tells the assistant what happened, and knows what each session is for | medium |
| 4 | Starts again by itself (#576) | an assistant that is down comes back, on another machine if need be | medium |
| 5 | Set-up for any project | one command and one page to approve; a third project | medium |
| 6 | Screens | assistants on top of the session list, the work on the phone too | medium |
| 7 | Permission prompts (#575) | the assistant allows the kinds of command you agreed to; counting them can start at any time | medium |

**Proposed:** build it in this order if the fresh assistant carries on well, a count by hand finds no lost request and at least 9
in 10 at the right stage, and you would rather keep it than go back. If you stop instead, the answers on the phone, Allow and Deny
and the rest under "In pooltime already" stay; the assistants, their copy of the tools and their data go.

### Still to be decided, by you

1. Build it, let the try-out run on, or stop.
2. May pooltime pass on a press of yours as your own next message, where a session asked without a dialog? (part 1)
3. Releases, money and what can't be undone are yours. In the try-out you could still make a rule for them if you brought it up.
   Keep that? Proposed: no, pooltime refuses it whatever the rule says. What a project's own instructions already allow, such as
   pooltime's releases, stays as it is.
4. Where does the list stand? The version you approved had a page of its own in `pooltime view`; the try-out has it beside the
   chat. Proposed: it stays there, and you see pictures first. (part 6)
5. May an assistant that is down start on another machine without asking you? Proposed: yes, and you hear only of a failure. (part
   4)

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
  fixed, and pooltime enforces it. "Needs you" matters when a session is really stuck and does nothing (#462).
- In the pooltime project, one rule by which its assistant decides: finished screens that match the approved pictures but for
  small differences are merged without a second look (#551, AGENTS.md "UI changes").

**28 and 29 December**, for the list (#434)

- What the owner has open changes only by what they do.
- New questions stack up closed, at the end.
- A press never answers something they haven't had time to read.
- The arrows go from choice to choice.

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

Not part of this: email, chat and calendars; one assistant over several projects; a new issue tracker. Work profiles come later,
and nothing here may make them harder.

## How it works in the try-out

The code is on `spike/assistant-sessions` under `harness/assistant-spike`: about 4,100 lines and 2,100 of tests. It is never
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

**Proposed** (#509): when the owner presses an answer in the view, the app or the list, pooltime delivers it, not the assistant:
into the dialog where there is one, else as the owner's own next message to that session, with the question it answers. Only a
real press or typed words may do that, never a model's tool call. It needs a security review first: who may send as the owner, a
question whose text the assistant wrote, a session that has gone on meanwhile, and profiles kept apart. Also wanted: a way to
close a dialog as "no longer needed", clearly not as the owner's answer (#462).

The first version let the assistant hold a question back for up to 2 minutes. That was never built: a question shows at once, and
the suggestion is added when it comes.

### The list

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

**Decided** (27 December): past answers only shape suggestions, and what can't be undone is the owner's. **Try-out:**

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
- A switch for each project, "Suggests" or "Answers by your rules", off at first. Proposed: it goes. Without a rule the assistant
  decides nothing, and each rule needs its own yes.
- The server checks each answer that is given by a rule. Proposed besides: it refuses one for a release, money or what can't be
  undone, but for what the project's own instructions already allow.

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

**Missing:** the point on the set-up page. It has to be there before a third project gets an assistant.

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

**Left** (#453): the field for own words looks like the message field of a chat; the way to the chat is hidden while typing; with
a question open there is no field to write to the assistant. Later: the list of work, a chat without the steps, a push for each
question.

### Starting again

**Try-out**, what happens today (#576):

- The collector is started again by the assistant when it has been silent for 5 minutes.
- The assistant's own session is not. The other project's assistant notices and tells the owner. With one assistant only, or when
  their machine is down (both are on the same one), nobody notices.
- A changed role or a new hook counts only after a restart by hand. Changed scripts count at once.
- What happens after a reboot was never tried.
- A long conversation isn't replaced by itself either. There is a command for it, with a note of at most 300 words; it is to be
  tried around 31 December.

**Proposed** (#576): pooltime starts an assistant that is down, with its conversation, on another machine if its own is gone, and
the owner hears of it only when that didn't work. After a start it waits for news by itself. A new version of its role reaches it
at a quiet moment, never in a turn or with a dialog open. Tried once with a real reboot. And as in the first version: a fresh
assistant takes over from the list after a compaction or a long day, instead of one conversation that goes on for ever.

## What the try-out was to tell

| Question | What came out by 29 December |
|---|---|
| Does it keep every request? | Not counted. Code makes it say what became of each part of a message |
| Does it stay out of the work? | The hook refuses edits, builds and tests. How often it tried isn't recorded |
| Can it write its own stages and checks? | It proposes them and the owner approves. How many checks were right at the first go isn't recorded |
| Do plain sessions do? | Nearly: three small additions (see "One session, one job") |
| Is it there when needed? | Questions from dialogs reach the list without it. Answers wait while it is busy, and it doesn't restart |
| What does it cost? | Not measured |
| Does it survive? | To be tried around 31 December |

The first version set the bar for going on: no request lost, at least 9 in 10 at the right stage when looked at by hand, the owner
reads at most half of what they read before, and would rather keep it than go back. **Proposed:** the first two are counted by
hand before the decision, and the words too if there is something to compare them with, from the private data, with only the
numbers in #434.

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

## The parts, one by one (proposed)

The two assistants go on with today's tools until the part that replaces each of them is out.

1. **Answers straight from pooltime** (#509). For every board, so also for the phone. With it a way to close a dialog as no longer
   needed. Security review first. *Done when* an answer pressed while the assistant is busy or down reaches the session as the
   owner's, and the session doesn't ask again.
2. **The list in pooltime.** The owner's messages, requests, stages, checks, questions, rules and history on the fleet server, for
   each profile and project; the tools of the try-out become tools of the fleet, for assistants only. Checks run on a machine that
   has the project, and only as approved, so the screen for the yes comes with this part: what is proposed, from which session, in
   its exact words (#349), drawn and approved before it is built. Both lists of the try-out are taken over. A profile that keeps
   no text can't have an assistant yet. *Done when* the machine of an assistant can be lost and nothing of its list is.
3. **News from pooltime.** The server knows most of it already: states, dialogs, prompts, boards. It adds each session's job, pull
   requests and compactions, and wakes the assistant. *Done when* the collector is gone.
4. **Starts again by itself** (#576), and is replaced by a fresh one when its conversation gets long. Needs 2 and 3. *Done when* a
   real reboot and a lost machine have been tried.
5. **Set-up for any project.** Role, hooks and limits ship with the pooltime plugin; one command starts an assistant. It reads the
   project, tries its stages on finished work and shows one page to approve: stages and what came out wrong, sessions to take on,
   open requests found, looks worth doing now and then, at most three questions, and the point about removing finished sessions.
   Until the yes it starts nothing. *Done when* a third project runs on it.
6. **Screens**, each drawn and approved before it is built. Assistants in a group of their own on top of the session list; a
   session's job on its row; the list of work on the phone, and the three points of #453.
7. **Permission prompts** (#575), in the order the owner approved. Counting needs none of the other parts.

Later, each with a design of its own: schedules kept by pooltime instead of by a session; findings and slow builds as the
assistant's own requests; "Have a session run it" (#428, approved, to be fitted to the list as it is now); work profiles.

**How we know that it works**, a week after part 5: every request in the owner's messages is on the list (read by hand); none was
quiet for over 5 hours unseen; nothing was `●` that wasn't so; no question took over 2 minutes longer to reach the owner than
without an assistant; the owner reads at most a fifth of the words for each request that they read before.

## What goes

**Decided** (#482): the server-side Assistant and its ctrl+n screen. They have been off for good since 1.77.0 (#483); what is left
is their code, in four steps that depend on none of the parts above. So the second mode on `ctrl+n` that the first version drew is
gone too: assistants are found in the session list.

- First moved out, since other things use them: answering a dialog, looking at a session, the record of what pooltime sent, and
  some pieces of the view. The list is in #482. After each step `fleet_answer`, the phone's answers and Allow and Deny are tried.
- `events = ["held"]` in a config keeps parsing.
- The rules files are the owner's words: they are asked before those are deleted.
- The approved web and phone designs of 15 December stay when the old documents go.
- **Lost without an assistant:** a question in the text of a finished or still working session is listed by nobody. A project
  without an assistant session has only its sessions' own rows.

If the owner decides against assistant sessions, the branch, the copy of the plugin and the data are removed, and #575, #576 and
#509 are closed or rewritten for what is left.

## Left to the builder

Tool names and shapes, table layouts, how news is gathered, where checks run, the exact list of commands an assistant may use, and
the wording. The numbers above (4 hours quiet, 10 minutes unsorted, 1.5 seconds before a press counts, …) are the try-out's,
chosen by whoever built it, and open to correction.
