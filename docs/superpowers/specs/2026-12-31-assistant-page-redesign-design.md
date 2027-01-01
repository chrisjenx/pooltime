# The assistant's page, redrawn

Status: **a proposal in pictures. Nothing is built until the owner has said yes.** Follows #658 and #660.

## Why

After the first day with the page (1.91.0) its owner said three things:

- It is not clear what the flow is, and what is work in the pipeline, what is the assistant's own (settings, sessions, details).
- The same thing shows in two places, a question they had just asked for one.
- There "appears to be a ton of work" with no way to tell whether a thing is being done, is stuck, or waits for something. Six built
  requests stood under "You look" and got the comment "Is this done?".

They also never set how much the assistant decides: pressing Esc in an area sets nothing, and the page does not say so.

## What is unclear today

Found by using today's page as a newcomer would (first look, answering, how far is a thing, entering a wish, who works on what,
changing a level, getting back out), at 140x40, 120x30 and 80x24, with a made-up list as full as a real one: 35 open requests,
parts under parents, questions, a proposal, news, 13 sessions.

1. **No part has a name but two.** Questions come without a title. "Found", "What it decides", "How work gets done here" and
   "Sessions" are four lines at the end of a three-page scroll, and look like four more requests.
2. **A thing stands in two places.** A question stands at the top, and its request under "waits for your answer". What was just
   entered stands under "Since", and as a request under "not started". A change of a level is one line at the top
   (`⇄ What it decides: Releases ●○○ ask me → ●●○ ask about some`, a question) and the same line under "Since" (it happened).
3. **The groups are the project's steps, and steps don't say who acts.** "building 9" does not say whether anybody builds.
   "stands still", "waits for your answer", "not started" and "done" are mixed in as if they were steps. Session names are not on the rows.
4. **What is finished does not say so.** A built request under "you look" reads like one more row of work.
5. **In a small window the first screen shows no work at all**, and nothing says how much there is below.
6. **Changing a level takes five steps**, the picker says "enter to leave it as it is", and Esc closes without a word.
7. **The footer talks about what the cursor is not on** ("esc closes the question" while the cursor is three pages down).

Today's page was also run as the built `pooltime view` against a test server, with a list made through the server's own
routes and tools (32 screens at 140x40). It showed the same page, and more that the redraw has to get right:

- Enter on "Sessions" at the end unfolds it below the window. Nothing scrolls; only `↓ sessions` in the rule says so.
- A question that can't be undone shows two lines that start with `1`: "1 counts as your yes for: Can't be undone", then "1 Delete them".
- The row under "everything passed, about to be closed" says nothing after its title, and a request under "waits for your
  answer" says only "started".
- A session's question first reads "reading what it asks…", and a permission prompt "wants your permission" until it is opened.
- Opening a request closes the open question, and it stays closed after Esc.
- A session that only vanished from its machine's report stayed listed as working.
- The line to pause or turn off shows only for an assistant that was set up and approved; for another list the page ends at "Sessions".

## The new page

![Today beside new](assets/2026-12-31-assistant-page-redesign/1-today-and-new.png)

### The layout and its rules

Four parts, each with its name on a rule, always in this order:

| Part | What stands there | What does not |
|---|---|---|
| **Needs you** | Only what has something to press: a question, a permission prompt, a proposal of the assistant's as a plain question, and what is **finished: fine to close?** | Anything the owner can't act on. |
| **Since you were here** | What happened without them: what the assistant decided by itself, answers to what they asked. | Anything still open: it stands in its own part. |
| **Work** | Every open request once, under what happens with it. | Requests that only wait for an answer (they stand with their question), and the project's steps. |
| **The assistant** | One line: it is on, how many sessions, and the way to its own page. | Its levels, rules, steps and sessions: those are on its own page. |

The rules the drawing follows, and the building should keep:

1. **A thing stands in one place.** A question and the request it is about are one row, under Needs you. A comment stands in its
   request. A proposal is a question until answered, and after that a line on the assistant's page.
2. **Needs you is only what can be pressed.** Amber is its colour and nothing else is amber.
3. **Every open request has exactly one state**, and the top row counts the states with the words of the group titles:
   `5 to answer · 3 to close · 2 stuck · 9 being worked on · 7 waiting · 18 queued`.
4. **What does not move looks different from what moves.** Stuck is red and first; being worked on is green with the time its
   session was last active; waiting says for what and when somebody looks next.
5. **A request with parts stands once.** It takes the state of its parts (stuck before worked on before waiting before queued),
   says "2 of 4 parts done", and its parts show only inside it and are not counted.
6. **The project's steps show only in an opened request**, where they say how far it is.
7. **The bottom row speaks only about where the cursor is**, and its right end says where ← or Esc leads.
8. **Nothing is said twice on one screen.** A column's title says what the column holds; rows don't repeat it.

### The states, and where each comes from

What the server works out for a request today is its place: still, a stage, in work, closing, waits, not started, done, found
(`src/fleet/list/stands.rs`). A session counts as there when it exists and has not ended.

| The page says | Means | From what the list holds today | What is missing |
|---|---|---|---|
| `? …` under **Needs you** | A question waits for the owner. | The list's open questions, the dialogs and permission prompts of its sessions, its proposals. | Nothing. |
| `✓ finished: fine to close?` | Every step but the owner's own has passed. | Its stage is one of the group `yours`. | The owner's press as a pass; since when, and a proof in the owner's words (1 and 2 below). |
| `! stuck` | Nobody is on it, or its session did nothing for a long time. The assistant has to get it going again. | The place "still" (it is due and no session is there). | A session that is there but idle or stalled (4), and when the assistant was told (5). |
| `● being worked on` | A session works on it now. Shows the session, when it was last active, what it says. | A stage or "in work" with a session; the session's activity (`active`, `background`) and its last line. | That the state follows the activity (4). |
| `◷ waiting` | Nobody has to act until something outside happens. Shows for what and the next look. | "waits", and a next step with its time (`next.look`). | For what, apart from what comes after it (3). |
| `▸ queued` | Nobody has begun it. | "not started" and "found". | Nothing. |
| gone from the page | Closed. | "done". It shows once more under "Since you were here" when it closed without the owner's yes (a project without a step of theirs). | Nothing. |

The project's steps (planned → building → in review → …) in an opened request:

![One request, opened](assets/2026-12-31-assistant-page-redesign/4-a-request.png)

### After an answer

![After an answer](assets/2026-12-31-assistant-page-redesign/2-answering.png)

**The answer goes out at once; there is no wait of 5 seconds.** Its line stays and says "sent to the session cart · not read
yet"; until the session has read it, Enter on the line changes it. Then it says "cart has read it" for a moment and leaves. The
next question is open; the cursor stays on the answered line, never on a choice of the next one. An answer in the owner's own
words stays on its question's line too, and is not repeated elsewhere. A question that ended without the owner keeps its row,
with the reason, until they leave the page.

An answer that can't be undone ("Delete the 340 orders for good") can't be changed afterwards, so the bottom row asks for Enter
once more before it goes. That is a second press, not a wait.

This replaces the hold of today's page (5 seconds, 10 for what can't be undone). The fix for answered questions that stay was
drawn with the hold; its other states are as here. An answer from the question's page in the browser shows the same way, at once.

### Closing what is finished

![Closing what is finished](assets/2026-12-31-assistant-page-redesign/3-closing.png)

`1` on a finished row closes it, at once. Its row stays a few seconds and says "closed just now", so that Enter can take it
back. `2` opens the field for what is missing; those words go to the assistant about that request, and it moves back under Work.

In a project without a step of the owner's, finished requests need no yes. They stand under "Since you were here" as "finished".

### The assistant's own page

![The assistant's settings and sessions](assets/2026-12-31-assistant-page-redesign/5-settings.png)

`Ctrl+X` anywhere on the list, or Enter on its last line. In the order of the set-up page the owner approved: on or paused, with
"Pause it or turn it off…"; **What it may decide by itself**; **How work gets done here**; **Its sessions**.

Each area is one row: its level, what the assistant does at that level, who set it and when ("unchanged since the set-up" says
plainly that nobody ever chose), and how often it decided. Enter on an area shows the three levels at once. The bottom row says
what Enter would do and that Esc changes nothing; after either it says what happened ("Nothing changed: Releases stays at “ask
about some”." or "Set: from now on it makes every release without asking you.").

### In a small window

![80 columns](assets/2026-12-31-assistant-page-redesign/6-small-window.png)

The same parts in the same order. The top row still counts everything, so work that is below the first screen is at least named.

### A wish, an idea or a question

The field stays where it is, with that placeholder. What was sent stands in one line over the field until the assistant has
sorted it ("it becomes work, or is answered under Since you were here"), then only in the place it went to.

More states are in [the folder of pictures](assets/2026-12-31-assistant-page-redesign/): 120 columns, the lower part of the list,
the assistant's page closed and with its sessions open, a level after Esc and after a change.

## Keys

As elsewhere in `pooltime view`. ↑↓ move, Enter opens or sets, digits answer what the cursor is on, Tab is the chat.

- **← and Esc are one step back**: an open question, request or area folds first; then the assistant's page goes back to the
  list, and the list to the session list. Esc also empties the field first, as today. With text in the field ← moves in the text.
- **Opt+↑/↓ jump between parts**: Needs you, Finished, Since you were here, Work and each of its groups, The assistant. On the
  assistant's page: What it may decide, How work gets done here, Its sessions.
- **Ctrl+X** opens the assistant's page, whose first line is pause and turn off. It is the key that opens that box on the
  assistant's row in the session list.

The assistant's row in the session list turns amber with its number of questions (a fix of its own). That number is the page's
"to answer"; what is "to close" should count with it or be named beside it, so that the row and the page's top row agree.

## What goes away

- The groups "stands still" and "waits for your answer", and the project's steps as groups of the list.
- The count "1 change" and the line `⇄ What it decides: …`, at the top and under "Since". A proposal is a question; a change
  the owner made is on the assistant's page ("your yes, yesterday").
- "Change the level…" as a line to open before the levels show.
- "What it decides" and "How work gets done here" as two screens of their own, the Sessions fold and the pause line on the
  list: one page.
- Tab turning what was typed into an answer to the open question. Tab is always the chat; "In my own words" is the way to
  answer with text.
- "4 found by the assistant" on the folded queue. It shows inside the opened queue.
- The hold of 5 or 10 seconds before an answer goes out.

Nothing else the page can do today is lost.

## What the list has to keep or offer

The page can't show all of this from what a list holds today. For the building part:

1. **The owner's press on a finished request**: "fine, close it" passes their own step (with the view's token and what was
   shown, as an answer does); "something is missing" is words about that request.
2. **Since when, in words the owner reads**: the time the last step before theirs passed, and a proof they can read ("release
   2.4", "on your machines since yesterday 18:10").
3. **What a request waits for**, apart from what happens after it.
4. **One state, worked out by the server** from the list and from what its session does, so that the view and the phone say
   the same. Today a session that exists and did nothing for hours counts as working.
5. **When the assistant was told** about a stuck request.
6. **A comment belongs to its request**, and is not news as well.
7. **An answer that is sent at once can be changed until it is read**: the server takes a second answer to the same question
   while the first is unread, and says when it was read.

## What fresh eyes stumbled over

Two rounds: an agent that got only pictures and the seven tasks, nothing of the thinking behind them.

First round (18 pictures). All of it is changed in the pictures here:

- The keys were said three times (on the row, in a column title, in the bottom row), and rows repeated their column's title.
- "stuck" was amber and looked like something the owner had to do.
- A gauge of the steps stood beside "3 of 5 parts done" and the two disagreed. The gauge went; steps show in the opened request.
- The assistant's proposal asked for a level its settings already showed.
- After an answer the cursor landed on the first choice of the next question, which deleted data.
- "Since you were here" held things that still waited for the owner.

Second round (14 reworked pictures). Changing a level, Esc and the four groups of Work were found clear. Changed after it:

- The assistant's settings were hidden below the fold: the top row now says `ctrl+x: its settings, pause`.
- A row "it closed without you" contradicted "you look: only you".
- Phrases said twice: the level a row is at, "enter takes it back", when the assistant was told.
- In 80 columns "8 need you" was one number for two things: now "5 to answer · 3 to close".

Left as they are, on purpose: the signs `▣ ✦ ✎` and the cursor `❯`, which are the view's own everywhere; "stuck" in red though
it is the assistant's to fix, because the owner asked to see at once what does not move.

## Open

Two choices are the owner's:

1. **The assistant's settings and sessions on a page of their own** (as drawn, my pick: the list is then only about work), or
   at the end of the list as today.
2. **An answer goes out at once and can be changed until it is read** (as drawn, my pick), or the hold of 5 seconds stays.

Decided here, and easy to turn: the top row counts everything and not only what needs the owner; "Since you were here" stands
before Work; after how long without a sign of life a session counts as stuck (drawn: 3 hours; the building part should take the
time from what the fleet already calls stalled).

Not drawn: the phone. Its list should say the same states with the same words once the server works them out (4 above).

## How the pictures were made

`tools/` in the folder of pictures: `design.py` holds the new screens as text, `final.py` makes the pictures (headless Chrome),
`today_full_list.rs` is the test that renders today's page with the full made-up list (its head says where it goes).
