# Assistant Sessions Experiment Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Two assistant sessions running for a week, one on the busiest project and one on a loose one, each keeping the
list of what the owner asked for beside its chat.

**Architecture:** One Claude Code plugin, loaded with `--plugin-dir` for these two sessions only, holds the role, the hooks,
a small list program and the pane. All of it works on plain files in one folder per project. A watcher script reads
sessions' states on all machines over the fleet's SSH and ends when there is something to say, which wakes the assistant.

**Tech Stack:** Python 3 standard library (list, hooks, watcher), a Claude Code mod in TSX (pane), `pooltime ssh`, `gh`.

**Spec:** `docs/superpowers/specs/2026-12-27-assistant-sessions-design.md`

## Global Constraints

- Nothing changes in the fleet server, the installed pooltime, the installed plugin or any profile's settings.
- **Workers get nothing**: no tool, hook, instruction, id or reporting duty. First messages read as if the owner wrote them.
- The assistant builds nothing. At this stage it answers no worker's question to the owner.
- It gives no permission to merge, deploy or release, and takes none away: the project's own instructions hold.
- Only sessions of the assistant's own Claude Code profile and project are read, listed or named.
- The code is on a branch that is never merged (`spike/assistant-sessions`, `harness/assistant-spike/`). The repo is
  public: no real names, projects or words in it. Real data stays in the data folder.
- Data folder: `~/pooltime-sessions/assistants/<project>/`, on the machine the assistant runs on, copied to a second machine
  every 10 minutes.
- The owner reads the pane, not prose. A title has at most 48 characters, a state line 60, a reply in the chat 60 words unless
  the owner asks for more.
- Sessions run on a remote machine. No emulators, builds or tests in the assistant.

## Review Focus

- A message with several requests and some praise: every request on the list, the praise named as left out.
- The owner types while the assistant is in a long turn, or while it is down: the message is stored and later sorted.
- The watcher can't reach a machine: it says so once, keeps the last known states, and calls nothing finished or gone.
- A check script hangs, prints rubbish or fails: the stage reads `unknown`, never passed.
- The list file is written by two processes at once, or cut off by a crash: no request is lost.

---

### Task 1: The list

**Files:** `harness/assistant-spike/bin/asks` (Python), `harness/assistant-spike/tests/test_asks.py`

**Interfaces — produces:** a folder `$ASKS_DIR` with

- `messages.jsonl`: `{id, at, text, source, status: "unsorted"|"sorted", left_out: [{quote, why}]}`
- `list.json`: `{project, stages: [...], requests: [...], updated}`, always written whole to a temporary file and renamed, under
  a lock (`fcntl.flock`)
- `history.jsonl`: append-only, one line per change; `list.json` can be rebuilt from it with `asks rebuild`

A request: `{id, title, words, from, own, stage, state, who: [session], links: [url], parent, passed: {stage: {by, proof,
at}}, waiting_on, last_sign, quiet, done_at, seen}`. A stage: `{name, group, check, quiet_after, dot, kinds}`.

| Command | Does |
|---|---|
| `asks hear` (text on stdin) | stores a message, prints its id |
| `asks sort M FILE` | `FILE`: `{requests: [{title, words, own?, parent?}], left_out: [{quote, why}]}`. Refuses a `words` or `quote` that isn't in the message (spaces and case ignored) and an empty result |
| `asks set R key=value…` | title, state, stage, who, links, waiting_on, parent |
| `asks pass R STAGE --by session\|owner --proof TEXT` | records a stage told by a session or by the owner |
| `asks check [R]` | runs the checks of open requests, 30 s each, 4 at once; result `passed`, `not yet` or `unknown` |
| `asks note R TEXT`, `asks close R --note TEXT`, `asks drop R --why TEXT` | history; `close` refuses while a stage that applies has not passed, unless `--owner` |
| `asks show [--quiet\|--unsorted\|R]` | the list in plain text |

- [ ] **Step 1: Write the failing tests**: `test_sort_refuses_words_not_in_message`, `test_sort_keeps_what_was_left_out`,
  `test_close_refuses_open_stage`, `test_check_timeout_is_unknown`, `test_check_rubbish_is_unknown`,
  `test_two_writers_lose_nothing` (20 processes `set` at once, all 20 in the history and the last state whole),
  `test_rebuild_equals_list`, `test_cut_off_history_line_is_skipped`
- [ ] **Step 2: See them fail**: `python3 -m unittest discover harness/assistant-spike/tests`
- [ ] **Step 3: Write `bin/asks`**. Built-in checks: `pr-merged`, `pr-checks`, `issue-closed`, `in-release` (the merge commit is
  in the newest release's tag). Others are files in `$ASKS_DIR/checks/`: request as JSON on stdin, one line out
  `passed|not yet|unknown<TAB>proof`
- [ ] **Step 4: See them pass. Commit.**

### Task 2: The hooks

**Files:** `harness/assistant-spike/plugin/hooks/{hooks.json,guard.py,hear.py,stop.py}`, `tests/test_hooks.py`

**Consumes:** `asks`, `$ASKS_DIR` from the plugin's `settings` file written at the start (Task 6).

- `UserPromptSubmit` → `hear.py`: what the owner typed goes to `asks hear`, and the assistant is told its id. Left out: text
  in `<cross-session-message`, `<task-notification`, `<system-reminder`, a slash command, and the watcher's lines.
- `PreToolUse` → `guard.py`, for `Bash`, `Write`, `Edit`, `NotebookEdit`, `Agent` and MCP tools:
  - `Write` and `Edit` only under `$ASKS_DIR`.
  - `Bash`: one command, no `; & | > <`, backtick or `$(` outside quotes, and it starts with `asks`, `watch`, `ls`, `cat`, `head`,
    `tail`, `wc`, `grep`, `git` (`log show diff status branch fetch worktree list`), or `gh` (`pr|issue|run|release` with
    `view list diff checks status`, and `issue create|comment|edit|close`).
  - fleet tools: all but `fleet_move`. Other MCP tools: only those whose name says they read. `Agent`: only `Explore`.
  - A refusal says: "You only delegate. Hand this to a session."
- `Stop` → `stop.py`: keeps the turn open, once per reason, when a message is unsorted or the watcher isn't running.

This guards against drift. It is not a wall: a check script can do whatever a session's shell can.

- [ ] **Step 1: Failing tests**: a table of 40 commands with allowed or refused, among them `git push`, `gh pr merge 1`,
  `cat a > b`, `asks show`, `gh issue create --title "a; b"`; each kind of prompt that is and isn't heard; `stop.py` lets the turn
  end on `stop_hook_active` with the same reason
- [ ] **Step 2: Write the hooks. Step 3: See them pass. Commit.**

### Task 3: The watcher

**Files:** `harness/assistant-spike/bin/watch`, `bin/remote_read.py`, `tests/test_watch.py`

**Produces:** `watch next`: runs until there is something, prints up to 10 lines, ends. The assistant runs it with
`run_in_background`. Its state is in `$ASKS_DIR/watch.json`, so nothing is said twice and nothing is missed between runs.

- Every 60 s it runs `remote_read.py` on each machine (here directly, elsewhere `pooltime ssh M -- python3 -I -`, 20 s limit). That
  reads the profile's `jobs/*/state.json` of the project's sessions, and from each transcript, from the last offset on, what the owner
  typed: user text that isn't a tool result, a tagged message or the session's first prompt.
- Lines: `asks: NAME: what`, `finished: NAME: detail`, `failed: …`, `still for 4h: …`, `new session: …`, `gone: …`,
  `owner wrote in NAME: "…"` (300 characters), `quiet: R12 …`, `unsorted for 10 min: M7`, `can't reach MACHINE`.
- Every 10 minutes: `asks check`, and a copy of the data folder to the second machine.
- After 2 hours with nothing it ends with `nothing new, look around once`.

- [ ] **Step 1: Failing tests** on recorded, made-up state files: each line once; no line for the assistant itself, for another
  profile or project; a machine that fails twice gives one `can't reach` and no `gone`; the owner's words cut out of a transcript with
  tool results and tagged messages in it
- [ ] **Step 2: Write it. Step 3: See them pass, then run it for real once and read what it says. Commit.**

### Task 4: The pane

**Files:** `harness/assistant-spike/plugin/hooks/register.tsx`, `plugin/types/index.d.ts`, `plugin/hooks/register.test.tsx`

**Consumes:** `list.json`, `messages.jsonl`; reads them every 2 s.

Drawn as the design's page, narrowed to the pane's width. Groups: **For you** (waiting on the owner), **Asked by you**, **Done** (until
seen, 5 at most), then one line each for its own, sessions and what was done before. Dots `● ◐ ○ ·` for up to 4 stages; under 50
columns the current stage in words instead. Quiet rows amber and first. An unsorted message shows on top as `sorting…`, amber after 10
minutes. When the file is older than 15 minutes with the watcher gone: `the assistant isn't watching`.

- [ ] **Step 1: Tests** for each group, for 40, 60 and 90 columns, for an empty list and for a broken file
- [ ] **Step 2: Write it. Step 3: Look at it** in an attached background session at 110, 144 and 200 columns. **Commit.**

### Task 5: The role

**Files:** `harness/assistant-spike/plugin/agents/assistant.md`

At most 900 words. It says: what it is for; sort first, then answer; whom to give work to (a session that has the issue, branch or
subject, else a new one); how to write to a worker; check before saying done; never say what the pane shows; what is the owner's
to decide; suggestions as a request's `waiting_on`; clean-up; the watcher after each turn; how it proposes stages.

- [ ] **Step 1: Write it. Step 2: Try it** on a made-up project folder with a message of 6 requests and one line of praise, and on a
  worker's question. Read what it did against the design's anti-goals. **Commit.**

### Task 6: Start, replace, stop

**Files:** `harness/assistant-spike/bin/assistant` (`start PROJECT`, `replace PROJECT`, `stop PROJECT`), `README.md`

- `start`: makes the data folder and a worktree of the project, then `claude --bg --plugin-dir … --agent …:assistant --add-dir
  $ASKS_DIR --name "<project> assistant"` in the profile it is run from.
- `replace`: asks the old one for a hand-over note (300 words), starts a new one with the list and the note, removes the old one.
- `stop`: removes the session, keeps the data.
- First prompt: set-up as in the design ("Setting one up"), without taking on a session or starting work until the owner approves.

- [ ] **Step 1: Write it. Step 2: Start, replace and stop one on a made-up project. Commit and push.**

### Task 7: A fresh review

- [ ] A new reviewer reads the branch against this plan, tries to lose a request and to get the assistant to build something.
  Fix what matters.

### Task 8: The loose project

- [ ] Start it. Read its set-up page, compare its stages with five finished pieces of work, then show the owner.
- [ ] Day-one checks: the prompt hook on what the owner types in the attached session; the role after a compaction (`/compact`);
  the session still awake after 90 minutes with only the watcher running.

### Task 9: The busiest project

- [ ] Record the baseline from the hub session's transcript: requests, lost ones, words per request, time until handed out.
- [ ] Start the assistant. It reads the hub's open requests; the owner approves its set-up page.
- [ ] Ask the hub session to hand over and to keep only its watching of errors. Set today's Assistant to `off` for the project.
- [ ] To go back: the hub sorts again, the level returns to `shadow`, `assistant stop`. The issues hold all of the work.

### Task 10: The week

- [ ] Every day, by hand: the owner's messages against the list; five random stages against the truth; words the owner had to read;
  usage by project. In the private data folder, numbers only in the issue.
- [ ] On day 4 replace one of them, and look for what the new one doesn't know.
- [ ] After day 7: the design's go on, change or stop. Then remove both, the branch and the data the owner doesn't want.
