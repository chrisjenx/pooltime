# Assistant Sessions Experiment Plan

> **History.** This is the plan as it was on 27 December 2026. The try-out went further: the assistant passes on the owner's answers,
> asks questions of its own, may decide by a rule the owner said yes to, and the fleet got new features for it. What it is now, what came
> out, and what is left are in the design document (below) and in #434.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Two assistant sessions running for a week, one on the busiest project and one on a loose one, each keeping the
list of what the owner asked for beside its chat.

**Architecture:** One Claude Code plugin, loaded with `--plugin-dir` for these two sessions only, holds the role, the hooks,
a small list program and the pane. All of it works on plain files in one folder per project. A collector, a process of its
own, reads sessions' states on all machines over the fleet's SSH and writes what is new to those files. The assistant waits
on it with one background command that ends when there is something to do, which wakes it.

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
- The owner reads the pane, not prose. A title has at most 30 characters. The chat holds two things: a one-line receipt for
  what the owner sent, and answers to what they asked, in 60 words or fewer. A wake-up changes the list and writes nothing.
- Sessions run on a remote machine. No emulators, builds or tests in the assistant.

## Review Focus

- A message with several requests and some praise: every request on the list, the praise named as left out.
- The owner types while the assistant is in a long turn: stored and sorted. An assistant that died shows as down in its pane
  and to the other assistant within 5 minutes; it is never silent.
- A machine can't be reached: said once, the last known states kept, nothing called finished or gone.
- A check script hangs, prints rubbish or fails: the stage reads `unknown`, never passed.
- The list is written by two processes at once, or cut off by a crash: no request is lost.

---

### Task 1: The list

**Files:** `harness/assistant-spike/bin/asks`, `lib/store.py`, `tests/test_asks.py` (Python)

**Interfaces, in `$ASKS_DIR`:**

- `settings.json`: project, profile folder, machines, the tracker's write tools allowed, approved hashes. Written by the start
  script and by the owner's approval only
- `messages.jsonl`: `{id, at, text, images, source: owner|worker NAME|session NAME, key, status, left_out}`
- `list.json`: `{project, stages, requests, setup}`, written whole to a temporary file and renamed, under `fcntl.flock`
- `history.jsonl`: append-only; `asks rebuild` makes `list.json` from it
- `questions.json`: open questions to the owner, the workers' written by the collector, the assistant's by `asks question`

A request: `{id, title, words, from, own, stage, state, who, links, parent, passed: {stage: {by, proof, at}}, last_sign, done_at}`.
A stage: `{name, group, check, kinds}`. Quiet is 4 hours everywhere.

| Command | Does |
|---|---|
| `asks hear --source S [--key K]` | stores a message once per key, prints its id |
| `asks sort M FILE` | `{requests: [{title, words, own?, parent?}], left_out: [{quote, why}]}`. Refuses words that aren't in the message (spaces and case ignored) and an empty result |
| `asks set R key=value…`, `asks note R TEXT` | title, state, stage, who, links, parent; a line of history |
| `asks pass R STAGE --by session --proof TEXT` | a stage told by a session; `owner` only through the hook |
| `asks check [R]` | runs approved checks, 30 s each, 4 at once: `passed`, `not yet`, `unknown` |
| `asks try CHECK URL…` | runs a check that isn't approved yet, during set-up; changes nothing |
| `asks question TEXT --options A,B --pick N --why TEXT [--for R]` | a question for the owner; the order never changes while it is open |
| `asks close R --note TEXT` | refuses while a stage that applies has not passed |
| `asks propose FILE` | the set-up page or a change to it: stages, sessions to take on, requests found, schedules, questions |
| `asks show [R\|--unsorted\|--all\|--short]` | open requests, 40 lines at most; `--short` 15 lines for the phone |

- [ ] **Step 1: Write the failing tests**: `test_sort_refuses_words_not_in_message`, `test_sort_keeps_what_was_left_out`,
  `test_hear_same_key_once`, `test_close_refuses_open_stage`, `test_check_timeout_is_unknown`, `test_check_rubbish_is_unknown`,
  `test_unapproved_check_does_not_run`, `test_two_writers_lose_nothing` (20 processes at once), `test_rebuild_equals_list`,
  `test_cut_off_history_line_is_skipped`
- [ ] **Step 2: See them fail**: `python3 -m unittest discover harness/assistant-spike/tests`
- [ ] **Step 3: Write it.** Built-in checks: `pr-merged`, `pr-checks`, `issue-closed`, `in-release` (the merge commit is in the
  newest release's tag). Others are files in `$ASKS_DIR/checks/`: request as JSON on stdin, one line out
  `passed|not yet|unknown<TAB>proof`
- [ ] **Step 4: See them pass. Commit.**

### Task 2: The hooks

**Files:** `harness/assistant-spike/plugin/hooks/{hooks.json,guard.py,hear.py,stop.py}`, `tests/test_hooks.py`

- `UserPromptSubmit` → `hear.py`: stores what the owner typed, with the paths of its images, and tells the assistant its id.
  Tagged messages, notifications and slash commands are not the owner's. A bare `1` to `9` answers the top open question; a bare
  `approve` approves the set-up page as it was last shown, with the hashes of its checks; a bare `list` is answered with
  `asks show --short`.
- `PreToolUse` → `guard.py`:
  - `Write`, `Edit`: only under `$ASKS_DIR/checks/` and `$ASKS_DIR/drafts/`, so never the list, its history or the settings.
  - `Bash`: one command, no `; & | > <` outside quotes, no backtick or `$(` outside single quotes. It is `asks` (but `rebuild`),
    `watch next|peek|safe-to-remove`, `ls cat head tail wc grep` on paths in the worktree or `$ASKS_DIR`, `git`
    (`log show diff status fetch`, `branch --list`, `worktree list`, no `--output`), or `gh` (`pr|issue|run|release` with
    `view list diff checks status`, and `issue create|comment|edit|close`).
  - Refused: `Skill`, `AskUserQuestion` (an open dialog would block every wake-up), `NotebookEdit`, `fleet_move`. `Agent`: only `Explore`.
  - `fleet_stop` and `fleet_remove`: only for a session it started, after `watch safe-to-remove` said yes within 10 minutes.
  - Other MCP tools: the reading ones, and the tracker's writing ones named in the settings.
- `Stop` → `stop.py`: holds the turn, once per reason, when a message is unsorted or nothing waits on the collector: "run
  `watch next` in the background and write nothing".

This guards against drift. It is not a wall: a check script can do whatever a session's shell can.

- [ ] **Step 1: Failing tests**: a table of 50 commands and tool calls with allowed or refused, among them `git push`,
  `git branch -D x`, `gh pr merge 1`, `cat a > b`, `asks note R1 "$(id)"`, `gh issue create --title 'a; b'`; each kind of prompt
- [ ] **Step 2: Write the hooks. Step 3: See them pass. Commit.**

### Task 3: The collector

**Files:** `harness/assistant-spike/bin/{collect,watch}`, `lib/remote_read.py`, `tests/test_collect.py`

`collect` runs by itself, started by the start script, one per project. Every 60 s it runs `remote_read.py` on each machine (here
directly, elsewhere `pooltime ssh M -- python3 -I -`, 20 s limit), which reads `jobs/*/state.json` of the profile's sessions in the
project, and from each transcript what came since the last look. It writes `sessions.json`, `questions.json`, `messages.jsonl`,
an `events.jsonl` for the assistant, and its own heartbeat. Every 10 minutes it runs `asks check` and copies the folder to the second machine.

- **What the owner typed** in a worker, and the first prompt of a session nobody else started: stored whole with `asks hear`, once per
  message uuid. From 200 characters it counts as unsorted; shorter ones are a note. Not the owner's: tool results, tagged
  messages, compaction summaries, interrupts, what was there before the first look.
- **Events**, urgent ones at once, others held for 3 minutes and joined: `asks`, `idle: NAME: its last line`, `failed`, `still for 4h`,
  `new session`, `gone`, `quiet: R12`, `can't reach MACHINE`, `OTHER assistant is down`.
- `watch next` waits for events, prints up to 10 lines and ends; after 2 hours it ends with `restart this, write nothing`.
  `watch peek NAME`: last text, branch, changed files, unpushed commits. `watch safe-to-remove NAME`: clean, pushed, nothing
  running, no open question.

- [ ] **Step 1: Failing tests** on made-up state files and transcripts: each event once; nothing about the assistant itself, another
  profile or project; a machine that fails gives one line and no `gone`; the owner's words kept whole and the rest left out; a session
  that moved to another machine isn't new
- [ ] **Step 2: Write it. Step 3: See them pass, run it for real and read what it says. Commit.**

### Task 4: The pane

**Files:** `harness/assistant-spike/plugin/hooks/register.tsx`, `plugin/types/index.d.ts`, a test beside them

Reads the files every 2 s. Two forms:

- **Wide (60 columns and up):** title, state in words, dots, age. With up to 3 stages, a dot each. With more, the current stage in
  words with a mark for how we know (`●` checked, `◐` said), and dots only for where it goes out, once it has landed. A parent
  shows `3 of 7` and opens to its unfinished children.
- **Narrow:** title, stage in a word, age.

Groups: **For you** (a question open under the cursor, with up to 3 options and the pick), **Asked by you** (quiet first, amber), **Done**
(for 24 hours), one line for the rest. Stages that are the owner's are amber. On top right: `watching`, or `not watching` and
`assistant down` in red. A batched last stage reads `next release`, not an empty dot. The set-up page takes the pane until
approved: only what came out wrong, with an **Approve** button and `changed since you looked`.

Keys with the pane in focus: `enter` details in place, `1`-`3` answer, `x` puts `not this: R12 ` in the prompt, `n` nudges.

- [ ] **Step 1: Tests** at 49 and 78 columns, loose and complex, with an empty list and a broken file
- [ ] **Step 2: Write it. Step 3: Look at it** in an attached background session at 120 and 175 columns. **Commit.**

### Task 5: The role

**Files:** `harness/assistant-spike/plugin/agents/assistant.md`, at most 700 words around these rules:

- **Sort first.** Every message of the owner's becomes requests in their words; name what you left out. Then one line: how many, and
  what was left out. When unsure whether something is a request, list it.
- **Never repeat what the list shows.** On a wake-up change the list and write nothing.
- **Hand out** to the session that has the issue or branch, else a new one. Write to it as the owner would: their words, their
  pictures, the issue, what is decided. No ids, no reporting duty.
- **Read before you ask** a worker anything.
- **Done means checked.** A worker saying so is said, not done.
- **The owner's decisions** become one question on the list, with options, your pick and one line of why; and `fleet_needs_you`, so that the
  session list shows it. Never in the chat, never twice.
- **A worker's question to the owner is the owner's.** Add your pick to the list, send the worker nothing.
- **After the owner writes in a worker, leave it alone** for two hours.
- **Remove a worker** only after the check passes and you have written down what it did.

- [ ] **Step 1: Write it. Step 2: Try it** on a made-up project with a message of 6 requests, a picture and one line of praise, and on a
  worker's question. Read what it did against the design's anti-goals. **Commit.**

### Task 6: Start, replace, stop

**Files:** `harness/assistant-spike/bin/assistant` (`start`, `replace`, `stop`, `status`), `README.md`

- `start`: makes the data folder and a worktree of the project, starts the collector, then `claude --bg --plugin-dir …
  --agent …:assistant --add-dir $ASKS_DIR --name "<project> assistant"`.
- `replace`: asks for a hand-over note (300 words), starts a new one with the list and the note, removes the old one. The collector
  asks for it after each compaction.
- `stop`: ends the session and the collector, keeps the data.
- First prompt: set-up as in the design ("Setting one up"). It takes on no session and starts no work until the owner approves.

- [ ] **Step 1: Write it. Step 2: Start, replace and stop one on a made-up project. Commit and push.**

### Task 7: A fresh review

- [ ] A new reviewer reads the branch against this plan, tries to lose a request and to get the assistant to build something.
  Fix what matters.

### Task 8: The loose project

- [ ] Start it. Read its set-up page, compare its stages with five finished pieces of work, then show the owner.
- [ ] Day-one checks: the prompt hook on what the owner types in the attached session; the role after a compaction (`/compact`);
  the session still awake after 90 minutes with only `watch next` running; a message typed during a long turn; the session
  killed, and flagged.

### Task 9: The busiest project

- [ ] Record the baseline from the hub session's transcript: requests, lost ones, words per request, time until handed out.
- [ ] Start the assistant. Its open requests come from every message the owner wrote to the hub, put through `asks hear` and `sort`; the hub
  is only asked what is missing. The owner approves the set-up page.
- [ ] Tell the hub in one message: it keeps its watching of errors, and passes on requests with one sentence, without acting on them. What it
  finds goes on the list as the assistant's own.
- [ ] Set today's Assistant to `watch` for both projects: it keeps the question dialog and judges nothing. (`off` would take the
  dialog away.)
- [ ] To go back: the hub sorts again, the level returns to `shadow`, `assistant stop`. The issues hold all of the work.

### Task 10: The week

- [ ] Every day, by hand: the owner's messages against the list; five random stages against the truth; words the owner had to read, words written on wake-ups;
  usage by project. A lost request stops the week for that project until its cause is fixed. In the private data folder, numbers only in the issue.
- [ ] On day 4 replace one of them, and look for what the new one doesn't know.
- [ ] After day 7: the design's go on, change or stop. Then remove both, the branch and the data the owner doesn't want.
