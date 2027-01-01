# The redrawn assistant's page: how it is built, and how far it is

The design: [the redesign](../specs/2026-12-31-assistant-page-redesign-design.md), approved on its six pictures. The server's side is
#807, described in `docs/fleet.md`, "The state of a request" on its branch.

Three pull requests, each on top of the one before and each usable by itself. They merge together, in one go, once the last one is green, so
that no release has a half-redrawn page. #802 merges first, then #807.

Each is merged by `gh pr merge --squash` with a subject and a body of its own: the state comment on #807 says why GitHub's default text must not be used.

## 1. The assistant's own page (built)

`Ctrl+X` on the page, or the list's last line, leads to what it may decide, how work gets done and its sessions (`src/fleet/view/page/rows/itself.rs`).
What is open there is `Behind` in `mod.rs`; the actions are in `levels.rs`. #799 and #800 are in it.

## 2. The list in four parts (built)

In `src/fleet/view/page/rows/`: `needs.rs` (with the top row and its counts), `since.rs` (with the line over the field), `work.rs` (with an opened request). `data::states` takes what the
server says of each request, or works it out with the server's own code. A finished request only opens so far: the press comes with part 3.

- **Needs you**: "who asks · since" in the band. Questions, permission prompts, changes of what it decides (as plain questions), what it will do unless they say no, steps that only they
  pass, and "✓ Finished: fine to close?" as one line with a number. The top row's count counts these things, each once.
- **Since you were here**: what it decided, what they asked with the answer, and in one line what was closed or went live. What is `finished` without a step of theirs belongs here.
- **Work**: `!` stuck (red, with why), `●` being worked on, `◷` waiting, `▸` queued. Title, who and how long ago in columns of 34/14/11 (from 130 columns), 31/13/10 (from 110), 26/10/8.
- **The assistant**: the line that leads to its own page.
- **A request opened**: you asked, how far, its parts, who, you wrote; then the deeds: open the session, see pictures, write, drop.
- The bottom line says only what is so at the cursor. `Tab` is always the chat. Jumps go over the new parts. What is done is no part; `Ctrl+F` finds it.
- The list is read again when a head's `rev` is higher or its `mark` differs.
- A server without `list_states`: states are worked out from stages and sessions. That closing needs a newer one is said with part 3.
- While the owner is at the keys among the requests, those of the work keep their places, for 20 seconds after the last key (`STEADY`). What begins to need them, or is over, moves at once.
- The assistant's row in the session list also says what waits to be closed (`asks.close`, `steps`, `announced`); what only wants to be closed doesn't make it amber.

## 3. Answers at once, and closing

- An answer goes at once and can be changed until it was read: "on its way", "sent to the assistant · not read yet", "the assistant has read it". The row names who really reads it.
  Too late is a 400 with the code `read` (go by the code): "it has read your answer already: say below what is different". A session's own dialog counts as read once it took the answer.
  `HeldState::Holding`, `HOLD` and `HOLD_FOR_GOOD` go; `Lists.held`, `Sending`, `Waiting`, `Sent`, `answer_sent`, `dialog_sent` and `given` stay, the answers in the browser build on them.
- A second `Enter` only when the question is `for_good` and the picked option is `yes`, or `yes` isn't set, or the words are their own.
- Permission prompts go at once, and only once all of them was in view.
- `1` closes a finished request; for a few seconds "closed just now" is green and `Enter` takes it back (`reopen`, until the assistant was told). `2` is "something is missing", with words.
- `reopen` goes to the request in `press.items[0].request`, which for `pass` can be a part. `items` has all that a press passes, with their titles: say "with its 3 parts".
- `press` goes back to the server as the JSON it came as (`shown`), never through a struct.
- The owner's step in the middle of a request (`state` `pass`) is a row under Needs you:
  `? Postcode check: fine to go on?   then: released · on the test shop since 18:10          the assistant    2h`, white the question, grey the rest.
  `1` "fine, go on", `2` "something is missing"; after `1` "passed just now". No approved picture has it: **the owner has to see one**, at rest and after `1`, before the merge.
- A wish that was sent stands in one line over the field: "sent just now: …".
- On the own page, a step that only they pass says "only you: “fine, close it” on the list".

## Checks before the review

The built page beside the approved pictures, state by state, at 140×40, 120×30 and 80×24: `DRAWN=<folder> cargo test --lib page::tests::drawn -- --ignored` writes the made-up
shop of the pictures as text and HTML; `assets/2026-12-31-assistant-page-redesign/tools` has the scripts that made the pictures. A fresh agent does the same with only the two sets of pictures.

## What is left for the first two parts

Both are built, and nothing in them is known to be wrong. Fresh agents read both up to the commits named here, and what they found is fixed.

**#809, the assistant's own page** (at 9e122b61):

- Not read yet: 9e122b61, the merge of main. `src/fleet/view/mod.rs` was settled by hand there: `Msg::ListNotSet` stays, with main's `route::in_words`.
- Checks: all passed on GitHub for that commit. They have to pass again if main is taken in once more.

**#835, the list in four parts:**

- Not read yet:
  - 408b8763, the answer to the last review: the cursor stays with what its line was in, and a drop that is over moves no words.
  - 0b90f90f: what waits for the user is what the server says waits (`Whole::waits_at`, which `data::asks` uses).
  - What was settled by hand in two merges: the export lines of `src/fleet/server/lists.rs` (3f56ef94), and in 5bf64748 `lives::of`, which the page calls without a time. With a server of
    the version before, a question left to the assistant is therefore `waiting` and never `stuck`.
  - The merges of #807 up to 1207e3f9 (6ed941e9, 5bf64748, 0110b8dd) brought its code as it is; that is reviewed there.
- Checks: the tests of the fleet, lint and docs passed on a Mac with #807 as of 1207e3f9. GitHub still has to run them on the newest commit, with Linux.
- Comparing pictures of the real view with the approved ones is done with part 3, for all three.

## Where the built page differs from the pictures

Of the first part:

- Notes in the bottom line (such as "Set: …") are white; in the pictures they are grey.
- Under 135 columns an open area has one line more, with who set it and how many decisions, as its row has no room for them.
- *Others*, one line under the sessions: sessions of the project that are not the assistant's.
- The band of what it may decide says how often its pick was the owner's, as the page did before.
- "only you", without "“fine, close it” on the list": comes with part 3.
- A few words are longer at 80 columns than in the picture.

What the owner can't do any more on that page, for them to hear:

- **Fold the sessions again.** Once *Its sessions* is unfolded it stays so until they leave the list, as the approved picture has no row for it. Nothing stands below the sessions but *Others*.
- **See beside each step how many requests passed it and how many wait there.** The step now says what shows that it is done, which the picture has in that place. The numbers still stand in a step with a script, once it is opened.
- **Have an area and a step open at the same time.** Both are on one page now, and `Esc` has to close the one they look at. Opening one closes the other; what was typed there is kept.

Until a level that was set is on the list, that area takes no other.

Of the second part:

- "live since yesterday 18:10 · release 2.4" where the picture has "live in the shop since …": the first words are the name of the last step that passed, the last ones what the assistant says.
- A permission prompt says "images wants your permission" until it was opened once: only then does the view read what it is for. After that it says "images wants to run a command".
- What the assistant proposes is asked in words that fit every proposal: "May it go by a new rule? Merging: …".
- "in 20h" for a look later the same day, and "tomorrow, 08:00" for the next.
- At 120 columns the top row says "ctrl+x: settings" where the longer text has no room beside all numbers.
- *Finished* under "Since you were here", one line for what was closed or is done without a step of theirs; the assistant wanted this, no picture has it.
- Titles get more room in windows wider than 140 columns.
- An opened request scrolls only as far as it has to, so more of the page stands above it than in the picture.
