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
- A server without `list_states`: states are worked out from stages and sessions, and closing says that it needs a newer server.
- The assistant's row in the session list also says what waits to be closed (`asks.close`, `steps`, `announced`); what only wants to be closed doesn't make it amber.

## 3. Answers at once, and closing (begun, on `worktree-assistant-page-answers`)

**Start here**: branch `worktree-assistant-page-answers`. It is #835's branch plus `fix/web-answers-at-once` (answers from the browser) and what follows. It has no pull request yet; its base is
`worktree-assistant-page-list-parts`. `cargo check` and the code build; 14 tests of `fleet::view` still say what was so before (below).

### Built

- **An answer goes at once** (`mod.rs`): `HOLD`, `HOLD_FOR_GOOD` and `HeldState::Holding` are gone, a new answer is `HeldState::New` and due now. `Lists.held`, `Sending`, `Waiting`, `Sent`, `answer_sent`,
  `dialog_sent` and `given` stay: the answers in the browser build on them. The cursor stays on the answered row, so that `Enter` changes it.
- **What the row says** (`rows.rs`: `on_its_way`, `unread`, `read_yet`): "on its way", "sent to the assistant · not read yet[ for 12m]", "the assistant has read it". It names who really reads it; a session's own dialog counts as read
  once that took the answer. Too late is a 400 with the code `read` (go by the code, `refused_as_read`): "It has read your answer already: say below what is different.", with the words put into the field.
- **The second `Enter`** (`is_for_good`, `App::is_sure`, `Page.sure`): only for a question that is `for_good`, when the picked option is its `yes`, or it has no `yes`, or the words are their own. The bottom line then says "can't be
  undone: enter once more to answer “…”"; any other key takes it back; within 0.4 seconds it is the same key held down.
- **Closing** (`press.rs`, all of it untested): `1` on a row under "Finished" or on "fine to go on?" posts `requests/R5/close` with `shown`, the state's `press` as the JSON it came as, never through a struct. The row stays and says "closed just now" or
  "passed just now", isn't counted, and `Enter` takes it back (`requests/R…/reopen`, to `press.items[0].request`, which for a pass can be a part). It leaves after 8 seconds, or 60 while the cursor is on it (`App::fine_leaves`).
- **`2`, something is missing**: a line under the row (`Page.missing`, `Spot::Tell`), sent as a message with `about` and `missing: true`; the row then leaves its place among the finished ones.
- An opened finished request has both as deeds (`Spot::Fine`, `Spot::Missing`), with "with its 3 parts" or "only its part …".
- A server without `list_states`: no key is offered, and `1` says that closing needs a newer one. Without a `press` from a newer server (the assistant hasn't read their last words): "not yet".
- On the own page, a step that only they pass says "only you: “fine, close it” on the list".

### Left

1. **Old tests that say what was before** (`cargo test --lib fleet::view` names them): `an_answer_held_when_a_session_opens_is_held_again_when_it_closes` (look whether `Go::Stop` can still happen at all, or goes),
   `a_number_and_enter_answer_and_the_next_question_opens`, `after_what_can_not_be_undone_enter_changes_it` (now: takes a second `Enter`, and a given answer for good can't be changed), two in `asked`, five in `leaves`, two in `levels`,
   one in `scripts`, one in `web`. Then `tests/it/fleet_list_page.rs` ("goes to release", "waits for the assistant") and `tests/it/ask_page.rs` ("waits for the assistant"), not run yet.
2. **New tests**: close, take back, take back refused, a close that fails, pass (also of a part), something is missing (sent, failed, `Esc`, cursor moved away), a server of before, `press` missing, the second `Enter` and each way out of it, held-down `Enter`,
   the cursor after an answer, a digit right after rows moved, counts while a row says "closed just now", windows narrower than 60.
3. **Pictures** in `tests/drawn.rs`: `pressed`, `answered`, `after`, `closing`, `closed`, `wish`, `wish_sent`, beside the approved ones of the same name, and the pass row (below).
4. **`docs/fleet.md`**, "The page of a list": the keys `1` and `2`; the paragraph "An answer goes out after 5 seconds, 10 for what can't be undone"; what it says of a yes to a change; the text of a step that only they pass. Look at `docs/mobile.md` and the older designs for the same.
5. The gates of `AGENTS.md`, `tests/it` and the browser tests; then the pull request, as a draft.
6. **All three parts**: the real pictures at the three sizes beside the approved ones, by the builder and by a fresh agent from pictures only; the seven small faults (the design, "What is unclear today"), each checked in the built page; a fresh review of the code; label `ux:assistant`.

### The picture that is still owed

The owner's step in the middle of a request (`state` `pass`) is a row under Needs you that no approved picture has. **The owner sees it once before the merge**, at rest and after `1`, in one picture from the built page; the assistant "Pooltime Assistant" shows it, with any other
difference that is more than small. Built in `rows/needs.rs`, `step_of_theirs`, not pictured yet:

    ? Postcode check: fine to go on?   then: released · on the test shop since 18:10          the assistant    2h
    ✓ Postcode check   passed just now

### Traps

- `press` can be missing on a request of state `close` or `pass`: a part, or the assistant hasn't read the last answer.
- Two presses on one request that the assistant wasn't told of are taken back together. Taking back is possible for a minute at least, and is refused (400) where the request was closed otherwise since.
- While the cursor is among the requests their places are kept (`Page.pinned`): what has to move although the cursor is there needs `Page::unpin`.
- A change of how the assistant works never takes a second `Enter`: it can be taken back.
- Permission prompts go at once, and only once all of them was in view.
- `.take()` on a JSON value leaves null, which isn't a missing key: tests remove the key.
- Times in the page are in the computer's own time zone. A test that has a clock time in its text fails in the checks, which run in UTC: run `TZ=UTC cargo test --lib fleet::view` too.
- The server's side and the phone say "passed", "closed" in the same words: `docs/fleet.md`, "The state of a request".

## How to run and picture the page

- Its tests: `cargo test --lib fleet::view` (20 seconds once built), `cargo test --test it fleet_list_page`.
- Its screens: `DRAWN=$PWD/.scratch/built cargo test --lib page::tests::drawn -- --ignored` writes the made-up shop of the pictures as text and HTML, at 140×40, 120×30 and 80×24, each under the name of its picture. Add a state in `all()` of `tests/drawn.rs`.
- The approved screens as text are in `assets/2026-12-31-assistant-page-redesign/screens/`: `diff` each with the built one of the same name. `tools/` there has the scripts that made the pictures.
- The real `pooltime view` against a fleet server in the same process: `tools/real_view_shots.rs`, as its head says. Never against the live fleet.

## Checks before the review

The built page beside the approved pictures, state by state, at the three sizes. A fresh agent does the same with only the two sets of pictures. Not done yet for any part; so far only the texts were compared.

## Where the built page differs from the pictures

Of the first part:

- Notes in the bottom line (such as "Set: …") are white; in the pictures they are grey.
- Under 135 columns an open area has one line more, with who set it and how many decisions, as its row has no room for them.
- *Others*, one line under the sessions: sessions of the project that are not the assistant's.
- The band of what it may decide says how often its pick was the owner's, as the page did before.
- "only you", without "“fine, close it” on the list": part 3 adds it.
- A few words are longer at 80 columns than in the picture.

Of the second part:

- "live since yesterday 18:10 · release 2.4" where the picture has "live in the shop since …": the first words are the name of the last step that passed, the last ones what the assistant says.
- A permission prompt says "images wants your permission" until it was opened once: only then does the view read what it is for. After that it says "images wants to run a command".
- What the assistant proposes is asked in words that fit every proposal: "May it go by a new rule? Merging: …".
- "in 20h" for a look later the same day, and "tomorrow, 08:00" for the next.
- At 120 columns the top row says "ctrl+x: settings" where the longer text has no room beside all numbers.
- *Finished* under "Since you were here", one line for what was closed or is done without a step of theirs; the assistant wanted this, no picture has it.
- Titles get more room in windows wider than 140 columns.
- An opened request scrolls only as far as it has to, so more of the page stands above it than in the picture.

Of the third part, as far as it is built (to be compared once its screens are drawn):

- "fine, close it" says "with its 3 parts" where it has parts; no picture has one with parts.
- When all that is finished was just closed, the line says "Finished", without the question and the number.
- After `2`, until the server has the words, the row says what they wrote and "on its way".
