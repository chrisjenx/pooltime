# Assistant by project

`pooltime view`'s Assistant mode by project: the projects first, collapsed, and one page per project
where every decision of every session in it is settled in one pass. Four steps, each a pull request
that is useful alone:

1. **View only**: the projects, the project page, held answers. Works on the data the server already
   sends.
2. **Judge**: a short topic per decision, several questions in one decision, and guesses marked as
   guesses.
3. **Project summary**: one sentence on where each project stands.
4. **Format**: everything a decision says in a place of its own, and once.

Every example here is made up.

## Why

The flat list had one row per stalled session, sorted by age, and one card per row. A project's
decisions were scattered between other projects' rows, answering one put the cursor on another
project, and nothing said where a project stood.

## Rules that hold in every step

- **What is sent without the owner doesn't change.** Past answers and guesses only shape what is
  suggested. `act::decide` works from the verdict, the level and the care, and from nothing in the
  brief.
- **A reply that matters is asked about.** Nothing is suggested from a rule of thumb, a habit or a
  guess where the question or the reply names an act that can't be taken back (`CANT_UNDO` in
  `src/fleet/guess.rs`). The card's own check decides what asks y/n, before anything
  else. The recommendation asks when the item is always the owner's or the keyword screen names it;
  another numbered pick asks when the screen names its words, or when it only says yes ("Yes", "Go
  ahead", "OK", "Do it") and the screen names the question. One that declines or waits is never asked
  about for what the question names. That holds on an item that is always the owner's too, on the page
  and on the card alike. Words the owner typed are never screened.
- **One key, one answer.** No key agrees to or sends more than one. No click agrees, picks or sends.
- **An answer is never lost quietly, and never reads "sent" before the server confirmed it.**
- **Profiles are separate tenants.** No count, list, sentence or model call spans two.
- **Look.** Grey for information; dark grey and dim only for rules and the empty reply line; amber for
  what needs the owner; red for a named risk; lavender for keys, numbers and the cursor. Everything
  is cut at a word.

## Moving around

Projects, a project's page, an item's card, the session. `→` goes one step in and `←` one step back.
`enter` on a page only sends.

## Step 1: the view

### The first screen

```
 Assistant · 8 decisions in 3 projects                                           budget 4% of 15% this week

 Needs you                                                              sessions          level      wait
❯ acme/shop-app             4 decisions · 2 answers ready               12, 5 working     safe         3h
    Pick the empty-cart line: I'd say "Keep the short one" · 3 more

  acme/trip-planner         3 decisions                                 7, 3 working      shadow       2h

  acme/homelab              1 decision · physical step                  1, none working   shadow       9h

 Nothing needs you
  acme/analytics            4 working                                   4, 4 working      safe
  acme/infra                I handled 3 since 13:46                     2, 1 working      autopilot

 Since 13:46 I handled 3 for you
```

- One line per project. An "answer ready" is a decision whose brief recommends a reply. A project
  with one decision names its always-ask risk instead.
- Only the project under the cursor has a second line: its first decision, with the suggestion.
- Most decisions first, then the longest wait. Worked out on entering the screen and kept while it
  shows.
- Blank rows go first when there is no room, then it scrolls by whole projects.
- Several profiles: a block for each, with its own counts and budget.
- Under 100 columns: the name, the count and the wait.

### The page

```
 acme/shop-app · 3 decisions left · 1 answered            12 sessions, 5 working · safe · oldest 2h
 ──────────────────────────────────────────────────────────────────────────────────────────────────
 Sessions  12: 3 wait on you · 6 working · 3 done
 Open      #88 open, checks passed · #91 draft

 Decisions                                                     enter sends · u takes it back for 5s
  Pick how much traffic the flag starts with.  you said "Start at 5%" · sends in 3s · u take it back

❯ Pick the short or the friendly empty-cart line.                                checkout-copy · 2h
    Going on   The empty-cart screen has two drafts in PR #88. Both passed review.
    I'd say    1  "Keep the short one"                                                    tab agree
               You said this the last 3 times a shop-app session asked you something.
      1  Keep the short one  ← I'd say
      2  Use the friendly one

  Decide whether two coupons stack.                                                    coupons · 1h
    Coupons work on one order.                                           no suggestion · 2 options

 Working  6 ▸
```

- The decision under the cursor is the item card drawn small: its brief, its picks, its agree key and
  its risk check are the card's own code.
- An answer ready first, then the longest wait. Fixed when the page opens; new decisions go last.
- The title is what the decision needs; `Needs you` repeats it only when the title was cut. Answers
  are never cut: they are what a number sends.
- Closed decisions take two lines. When the page doesn't fit they take one, then it scrolls by whole
  decisions.
- Sections under the decisions: Working, To check, Handled. Open when there is nothing to decide.
- From 158 columns the page keeps 118 and the right side shows what the open decision's session said.
- With nothing left, `enter` goes to the next project of the same profile.

### Sending

1. `enter` with words on the line. Where the card would ask, the footer asks; only `y` goes on.
2. The decision closes to one line and the answer is **held for 5 seconds**. `u` takes the newest one
   back, with its words on the line again.
3. Then it is sent, one request per answer: `sending…`, and `sent 13:53` once the server confirms.
4. After the owner's own answer or `x` moved the cursor on, `enter` and the keys that act at once are
   dropped for 600 ms, and `tab`, which can only fill the line, for 150 ms. After a move the owner didn't cause, `tab` and `enter` are for 400 ms
   and the others for 1.5 seconds. A dropped key says so and puts the end off to 150 ms after it, so a
   key held down acts once and a steady hand never sticks.
5. Words that came back wait for `tab` when the cursor lands on them by itself.

| Event | What happens |
|---|---|
| The page is left, by any key | What is held goes at once. |
| Quitting, the terminal closes or fails (`SIGHUP`), `SIGTERM` | What is held goes at once; the view waits up to 3 seconds and, where it still can, prints a line for each answer: `not sent`, or `not confirmed` when the server may have it. |
| The session has moved on, or can't be checked (409) | The decision opens again with the words and why. `enter` there asks "Send anyway?". Never asked over something being written. |
| The server refuses it, or can't be reached | The same, without "Send anyway?". |
| No answer in time | `not confirmed`, never "sent" and never "not sent"; the view asks the server what became of it. Without stored text the server can't say: it stays so, and is asked once. |
| The item was resolved or changed during the hold | Not sent; the words come back. |
| The session is moving to another machine | It waits for the move, or goes when the page is left. |
| The assistant is turned off | Not sent; the words are kept and said at the end. |

Why hold at all: a wrong number and `enter` is otherwise in the session, and costs a correction and a
wasted turn. Why not collect answers and send them together: sessions wait longer, a pile is easy to
forget, and the y/n becomes a run of `y`.

## Step 2: topics, several questions, guesses

The item judge writes more, in the same run. All of it is optional, so older agents and servers keep
working:

| Field | Limit | What |
|---|---|---|
| `topic` | 24 characters | What is being decided, as a noun phrase: "Empty-cart copy". It becomes the title. |
| `parts` | 2 to 4 | Only when the session asks more than one thing: `label`, `ask`, `options`, an optional `pick` and its `basis`. An option over 120 characters is left out, never cut: it is what a number sends, and the question says how many aren't listed. `sign_off` says whether the question asks for an approval. Without the judge's, a dialog of the session's own that asks several things is taken apart the same way, with no picks. |
| `look_first` | 40 characters | What the owner must see before answering ("the new layout in PR #88"). No guess on that sign-off; one on another question beside it stays. |

**A suggestion is grounded or a guess, and looks it.** The difference is the label, the weight and
the word "guess", so it survives a monochrome terminal:

| Place | Grounded (a rule, a habit, a precedent) | Guess (`guess`, `session`) |
|---|---|---|
| Label | `I'd say`, the words in bold | `My guess`, normal weight |
| Why | starts with the ground | starts "No rule or past answer of yours covers this.", and never says "guess" a second time |
| Reply line | `tab to say: Keep the short one` | `tab to say my guess: Keep the short one` |
| The y/n | `physical step: send "Later"?` | `your product call, my guess: send "…"?`; for a reply built from several questions `…: send these 3 answers?` |

- Guesses are for taste and product calls and ordinary questions with no ground. Never for an act
  that can't be taken back, a permission prompt, secrets, money, going public, contacting someone,
  deleting, a physical step, or a sign-off of something the owner hasn't opened.
- The judge settles the verdict, the reply and how sure it is first, as if it would not guess.
- The server keeps a guess only on a held item, only when it is one of the item's answers, and never
  where the kind of decision, or the words of the question, of what it needs or of the reply, are the
  owner's alone. The words come in two tiers. An act that can't be taken back, a sign-off and a step
  in person bar a guess. The softer words of the keyword screen ("message", "key") don't: agreeing to
  such a guess asks y/n. A payment word in the question of a decision about direction is what the
  decision is about, and bars nothing, unless the question asks to make the payment; in the answer it
  does. A bare "yes" is also read against what was said around the question. The judge's own `reversible: false` bars a guess too. With something to look
  at first, a question keeps its guess only when the judge says it asks for no sign-off and it doesn't
  read as one. The view drops such a guess too, for an older server.
- `act::decide` reads the judge's text as it was written. Only what is filed and shown is cleaned, so no
  cleaning can take away a word that would have held a reply.
- A suggestion that doesn't say what it rests on counts as a guess, and so does a "habit" when none of
  the owner's own answers was shown to the judge.
- A guess travels as `recommend_action: "guess"`, set by the agent and again by the server. An older
  view shows every `reply` as "I'd say"; it doesn't know this action and shows nothing, and an older
  server drops it. One thing is left to an update: the reply a server from before this files with a held
  item (one the judge wasn't sure of) shows as "I'd say" in a view from before this, as it always did.
  A new view marks it as a guess.
- Tests pin that the same verdict with and without a guess gives the same decision at every level and
  care.

**Several questions** show one under the other, one of them marked. A number answers the marked
question and moves on; `tab` agrees to the marked question only; `backspace` goes back one. With all
answered the last one stays marked: a number changes it, `tab` does nothing. The same key is ignored
for 250 ms after it answered one, and after an ignored press every key that answers is, until 250 ms
without one: `1 1 2` puts the 2 on no other question at any speed. A key held down may answer
two; it never sends. The reply
is built from the labels and the picks ("Colour: green. Size: not yet."; a label that is empty, only
punctuation or used twice gives way to the question's own words), is
screened as a whole, and goes with one `enter` once every question is answered.

The judge also stops writing answers that state a result nobody has produced (a physical step offers
"Done", "Not now", "Can't: …"), adds no standing instruction to a reply on an always-ask item, and
writes no question where the session asked nothing concrete. Open items without a brief are looked at
again, once after a start, within the budget, and never at a level that sends.

At the source: the question and its options come from the session's open dialog (the keyword screen
still reads Claude Code's one line with the options); no home folder's path in a question; no
"(Recommended)" in a reply; loose ends that ask the owner something need them.

## Step 3: where each project stands

One model call per project writes two lines of at most 110 characters:

- `overall`: where the project is and what it is stuck on. The second line of the project on the first
  screen, and the first of its page.
- `moving`: what goes on without the owner.

It reads one profile's briefs, session states, pull requests and handled replies, as fenced data: no
transcript, repo, memory or tools. It returns those two lines and nothing else, so it can neither
suggest nor send anything.

- **When**: 60 seconds after something the lines would say changed; at most once in 10 minutes, after 6
  runs in a day once in 30, after 12 once in 60. Never on a timer, never because a view opened, and not
  while the assistant is paused. The server keeps what each was written from (the open items, which
  sessions work and which are finished, the pull requests' states and how their checks ended) and
  compares: a session's own changing line, checks that start again, a failed lookup and a machine that
  goes offline are no change. A failure doubles the wait, and after three over the same state only a
  change is tried. The waits outlive a restart.
- **Where**: on an agent with the `summarise` capability that serves the profile. Not at `watch` or
  below, nor for a profile capped there. Sessions below `shadow` or taken over by the owner are left out,
  also when their machine is offline. Two accounts under one profile name are never merged: the lines are
  about one of them, the one that may be written about, and of two the pooled one.
- **Cost**: its own cap, `daily_summary_cap` (60 per profile per day), apart from the judge's, inside
  the assistant's allowance. Its last quarter is kept for projects with fewer than 3 runs that day.
- **Kept** like a brief: stored where the profile stores text, else in memory.
- **Without it** a project is one line, and the page shows its sessions and open pull requests, as in
  step 1. Once something changed, or the owner answered, both lines are grey and carry `as of 13:40`; after
  a day, or with nothing left to decide, the facts show instead. Lines that still hold are dated after 3
  hours. On the first screen, under the cursor, a dated sentence gives way to the topics.
- **Many decisions** are summed up by what they need from the owner; the topics are listed under the line.
- **Room**: one line each. On a short page `Moving` goes after the blank lines, and `Overall` once the
  closed decisions are on one line each. Under 100 columns the first sentence shows under the cursor where
  nothing scrolls off for it, and never on the page.
- **A failing pull request** is a red `1 PR failing` on the project's row, from the check states, no model.
- **A project that needs nothing** keeps to its one line on the first screen; its sentence shows under the
  cursor and on its page.
- **Never "nothing needs you" over an open decision**: the server takes that sentence out, in whatever words
  and wherever it stands. With nothing left, the facts show until something changes.

## Step 4: how a decision reads

A decision answers three questions, each in its own place: what it needs, what is going on, what the
assistant would answer. This replaces how steps 1 and 2 drew the open decision.

```
❯ Kettle photo                                                   kettles · y/n first · 1h
    Pick the photo that leads the page.
    Open       The page has no picture yet
    Done       Both photos are cropped
               The captions are written

    My guess   1  The red kettle                                                 tab agree
               2  The blue kettle
    Why        It is the brighter one.
```

- **Order**: title, what it needs, facts, a blank line, the answers, why. One renderer draws it on the
  page and on the card.
- **Title**: the topic (28 characters), else the first clause of what it needs, or all of that up to 48.
- **What it needs**: the closed row's second line, unlabelled, so opening a decision moves nothing. For
  several questions, their labels. Left out only where the title says it as drawn. A decision without
  a topic waits on one line. One that is left as it is asks nothing: grey, and "Wait" is no answer.
- **Facts**: one to a line, four at most, blocked, open, then done, the state said once for a run. An older brief's summary is
  one sentence to a line under `Going on`, three at most.
- **Answers**: one to a line, never cut or reworded. The suggestion is printed once: its label is
  `I'd say` (bold) or `My guess`. What they all open with is grey after the first.
- **Why**: one line, without "no rule covers this" (the label says so) or "I'll ask first" (the title
  line's `y/n first` does). When it asks, and in what words, is unchanged.
- **Fitting**: what gives way goes in a fixed order: blank lines, closed rows' second lines, facts after
  the second, why, all facts. Never the title, what it needs or an answer. What is left out is counted,
  blocked ones by name. The card gives way in the same order before it scrolls, breaks no answer off, and
  has the rest under `more`.
- **No suggestion** is `No guess` and one line of why.
- **At y/n** the whole reply can be read: it takes the room there is, and scrolls.
- **A reply to several questions** has one answer to a line and is sent as one message.
- **First screen**: a decision to a line under the cursor's project, three at most. Sessions in a folder
  of their own are one `No project`; each keeps its own level.

**The judge** writes `facts` (`done`, `open` or `blocked`, and a text of at most 60 characters) in place
of `summary`, a why of at most 80, and answers that differ in their first two words; a session that asks
two things gets `parts`, each a question of at most 45 characters that names none of its answers. The
server keeps four facts of 72 characters, blocked ones first of all, and opens the why with the label of the
question it is about.

| Rule | Why |
|---|---|
| The agent writes every fact into `summary` too | An older server screens guesses by it and keeps it; an older view shows it. |
| A bare "yes" is read against every fact, before anything is cut | A fact can name what the yes allows. |
| What is sent is still decided from the judge's raw text, never from the brief | Shorter words must not loosen anything. |
| One question may carry an answer backed by a rule or a past answer, a merge too | You settled a like one: agreeing should take one key. y/n still comes first. |
| A second look that fails, or finds no answer where a backed one stood, takes nothing away | It is about words, not about the decision. |
| Open items without facts are read again once, one every 5 minutes, within the budget, only at a level that can't send and with an agent that has `judge_facts` | Otherwise what is open today would keep its paragraph. |

## Left for later

- Related decisions from different sessions side by side.
- Threads and plan progress on the page.
- The same grouping in the phone app and the session list.

## Rejected

| Alternative | Why not |
|---|---|
| Sub-headings in the flat list, or the list behind a toggle | It groups, but neither collapses nor curates. |
| Opening a project in place | It pushes the other projects off the screen. |
| One key that agrees to every suggestion | The reflex the y/n is there to stop. |
| A colour for guesses | Lost in monochrome; amber and red have their meanings. |
| Merging decisions of different sessions into one answer | Each session needs its own words. |
| Composing the project sentence without a model | It gives one sentence per session, in a row. |
| Writing the project sentence when a view opens | A wait on every open, and a cost that follows how often one looks. |
