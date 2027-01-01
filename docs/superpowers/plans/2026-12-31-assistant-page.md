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

## 3. Answers at once, and closing (built)

Branch `worktree-assistant-page-answers`, on top of #835, with `fix/web-answers-at-once` (answers from the browser) in it. Base: `worktree-assistant-page-list-parts`.

- **An answer goes at once** (`mod.rs`): a new answer is `HeldState::New` and due now. `Lists.held`, `Sending`, `Waiting`, `Sent`, `answer_sent`, `dialog_sent` and `given` stay: the answers in the browser build on them.
  The cursor stays on the answered row, so that `Enter` changes it. `Go::Stop` can still happen: an answer that couldn't be handed over waits 5 seconds, and a session opened and closed meanwhile gives it back to the view.
- **What the row says** (`rows.rs`: `on_its_way`, `unread`, `read_yet`): "on its way" until the list has it, as it can't be changed before; then "sent to the assistant · not read yet[ for 12m]", "the assistant has read it". It names who
  really reads it; a session's own dialog counts as read once that took the answer. Too late is a 400 with the code `read` (go by the code, `refused_as_read`): the page says so, with the words put into the field.
- **The second `Enter`** (`is_for_good`, `App::is_sure`, `Page.sure`): only for a question that is `for_good`, when the picked option is its `yes`, or it has no `yes`, or the words are their own. Any other key, a click elsewhere or a paste takes the first back.
  After the first it says so under the choice as well (`once_more`). A click doesn't confirm an `Enter`, nor the other way round, and the time runs from when the page with the question was on the screen (`page_shown`).
- **`Enter` held down is one** (`HELD_DOWN`, 0.7 seconds since the last one, `Page.entered`): it neither confirms, nor opens the answer again, nor takes a close back. A keyboard that begins to repeat later than that is seen by its next repeat: so an answer that can't be undone
  waits half a second (`REPEATS`), and another `Enter` meanwhile takes it back and asks anew (`not_sent_after_all`). What is left: such a keyboard, let go after exactly one repeat, can't be told from two presses (#859).
- **Closing** (`press.rs`): `1` on a row under "Finished" or on "fine to go on?" posts `requests/R5/close` with `shown`, the state's `press` as the JSON it came as, never through a struct. The row stays and says "closing…" until the server has it, then "closed just now" or "you said fine just now · then: released", isn't
  counted, and `Enter` takes it back (`requests/R…/reopen`, to `press.items[0].request`, which for a pass can be a part). It leaves after 8 seconds, or 60 while the cursor is on it (`App::fine_leaves`). Taken back it stays in its place.
  Not answered, it is asked again every 5 seconds (`presses_due`); `Enter` before it has arrived takes it back once it has. `Fine` stands with the words of a list (`Words.fine`), so what is under way goes on after they left the page; not while a session is open, then once they are back. An `Enter` within 1.5 seconds after the press takes nothing back: questions are answered with a number and `Enter`.
- **A number may begin words**: typed on within a second, `1. fix the cart` is text, and the close is taken back (`began_to_say`); after `2` a space, `.`, `:`, `)` or a digit does the same.
- **A press that became another** is not done within 1.5 seconds after the list that changed it (`Page.other`), nor just after the row under the cursor left.
- **`2`, something is missing**: a line under the row (`Page.missing`, `Spot::Tell`), sent as a message with `about` and `missing: true`. From then on the row isn't counted (`Page::is_settled`), and it goes to where it belongs once the list has the words.
- An opened finished request has both as deeds (`Spot::Fine`, `Spot::Missing`), with "with its 3 parts" or "only its part …".
- A server without `list_states`: no key is offered, and `1` says that closing needs a newer one. Without a `press` from a newer server (the assistant hasn't read their last words): "not yet".
- On the own page a step that only they pass says "only you: “fine, close it” on the list", or "fine, go on" where more comes after it.
- `Esc` with words in the field clears those first (twice), then folds what is open, as in the picture.

Tests: `tests/at_once.rs`, `tests/press.rs`, and `tests/it/fleet_list_press.rs` with the built view against a server.

### Left

Reviewed at af6a0e5b, all checks green there. Since then: ace342fe (a number pressed again soon after it was refused), and the merge of #835 as of 456e6d10 with #807 as of 5a45d280 in it. What was settled there: `App::land` sets `Page.other` where it moves the cursor off a
request, and `Spot::row` knows `Fine` and `Missing`. To do, in this order:

1. A fresh look at the parts of #809 and #835 that nobody has read ("What is left for the first two parts"), and what it finds.
2. A fresh look at ace342fe and the merge.
3. The gates of AGENTS.md on the final state, green checks on all three pull requests.
4. Merge after the release of 1 January and the owner's answer to the pictures, when "Pooltime Assistant" says so: #807, #809, #835, then this. With a title and text of its own: some old commits of #807 have an address that must not get into `main`.

### For the owner to see before the merge

Three pictures from the built page, sent to the assistant "Pooltime Assistant", which shows them: the owner's step in the middle of a request (`state` `pass`, `step_of_theirs` in `rows/needs.rs`; no approved picture has that row), at rest and after `1`; the words that differ; an opened request.

    ? Postcode check: fine to go on?   on the test shop since 09:00 · test.shop.example/cart · then: released          the assistant    2h
    ✓ Postcode check   you said fine just now · then: released

### Traps

- `press` can be missing on a request of state `close` or `pass`: a part, or the assistant hasn't read the last answer.
- Two presses on one request that the assistant wasn't told of are taken back together. Taking back is possible for a minute at least, and is refused (400) where the request was closed otherwise since.
- While the cursor is among the requests, those of the work keep their places (`Page.pinned`); what was just closed keeps its own by `Fine.since`.
- A change of how the assistant works never takes a second `Enter`: it can be taken back.
- Permission prompts go at once, and only once all of them was in view.
- `.take()` on a JSON value leaves null, which isn't a missing key: tests remove the key.
- Times in the page are in the computer's own time zone. A test that has a clock time in its text fails in the checks, which run in UTC: run `TZ=UTC cargo test --lib fleet::view` too.
- The server's side and the phone say "passed", "closed" in the same words: `docs/fleet.md`, "The state of a request".

## How to run and picture the page

- Its tests: `cargo test --lib fleet::view` (20 seconds once built), `cargo test --test it fleet_list_page`.
- Its screens: `TZ=Etc/GMT-3 DRAWN=$PWD/.scratch/built cargo test --lib page::tests::drawn -- --ignored` writes the made-up shop of the pictures as text and HTML, at 140×40, 120×30 and 80×24, each under the name of its picture. Add a state in `all()` of `tests/drawn.rs`.
- The approved screens as text are in `assets/2026-12-31-assistant-page-redesign/screens/`: `diff` each with the built one of the same name. `tools/` there has the scripts that made the pictures.
- The real `pooltime view` against a fleet server in the same process: `tools/real_view_shots.rs`, as its head says. Never against the live fleet.

## Checks before the review

The built page beside the approved pictures, state by state, at the three sizes: done by the builder for all three parts, by cells with their colours (`design.py` makes the approved ones, `write_them` the built ones; with `TZ=Etc/GMT-3` the clock times are
the same). A fresh agent did the same with only the two sets of pictures, and what it found is fixed or in the lists below.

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

Of the third part:

- An answer's row says "sent to the assistant · not read yet" where the picture has "sent to the session cart": an answer to a question on the list is read by the assistant, whoever asked. Only a session's own dialog goes to that session.
- The sign of an answered row stands under the other signs; in the picture it is one column further right.
- Once it was read, the cursor is still on that row; the picture has none.
- "fine, close it" says "with its 3 parts" where it has parts; no picture has one with parts.
- When all that is finished was just closed, the line says "Finished", without the question and the number.
- After `2`, until the server has the words, the row says what they wrote and "on its way".
- While a wish is typed, the bottom line also says "ctrl+j for a new line".
- At 80 columns: "2 something missing", and where to look and what comes after "fine to go on?" on a line of their own.
- After the first `Enter` on what can't be undone, an amber line under the choice says that it isn't sent yet; the picture has only the bottom line.
- Until the server has a close, its row says "closing…".
- "→ opens the session …" is not in the bottom line while the cursor is on an answered row.

Seen beside the pictures of all three parts, cell by cell with their colours, and kept:

- Notes (see the first part) and what is typed have other shades of white and grey.
- The dates are those of the day the shop is drawn on.
- Opening a request folds an open question, which stays folded when the request is closed: opening it again would move the rows under the cursor.
