# Session rewind for fleet sessions

Status: stage 1 (agent, server, wire format, transcript reader). Stage 2 is the phone app's UI.

## Intent

Claude Code's own rewind (Esc Esc, or `/rewind`) lets you pick an earlier message of yours and put
the **conversation**, the **code**, or **both** back to just before it, then carry on from there
with that message in the prompt box to edit. Fleet sessions run in the background on other
machines, and the phone app has no terminal to press Esc Esc in. This brings the same rewind to
fleet sessions, through the agent that owns them, with the same three modes and the same result:
the session continues from the chosen point, as if the later turns never happened.

The Claude.ai app's "edit an earlier message" is the model for the phone: tap one of your
messages, choose what to put back, confirm, and the composer holds your old message to edit and
send. The old branch is not shown any more (Claude Code keeps it in the file as a dead branch).

## Goals

- The three modes of Claude Code's rewind: conversation only, code only, both.
- Any earlier prompt of the live conversation, not only the last one.
- The session keeps its job, name, pins and place in the list; it is the same session afterwards.
- Safe by default: a running turn is not cut (unless forced), a git checkout with changes gets a
  safety ref before files are overwritten, and the app shows which files a code restore will
  overwrite or delete before it happens.
- Views never show dead branches, whether the rewind came from pooltime or from Claude Code
  itself (Esc Esc in an attached terminal).
- Gated on Claude Code versions the flags were tested on, with a clear message elsewhere.

## Non-goals

- Restoring files Claude Code did not snapshot (changes made through Bash, by subagents, or by
  anything outside Claude Code's edit tools). Claude Code's rewind has the same limit.
- Rewinding subagent transcripts, or branching a session into a second session (`--fork-session`).
- Showing or switching to dead branches ("history of edits"). They stay in the file; a later
  stage could list them.
- Rewinding to the very first prompt of a session for the conversation: there is no row before
  it to cut at (see [Limits](#limits)). Code restore to it works.
- The phone UI itself (stage 2), and any TUI work: `pooltime view` opens Claude Code itself, where
  Esc Esc already works.

## What Claude Code does (2.1.346)

Tested on Claude Code 2.1.346 with a throwaway session in a temporary git repo and its own
`CLAUDE_CONFIG_DIR`.

**The transcript is a tree.** Every conversation row (`user`, `assistant`, `system`,
`attachment`) has `uuid` and `parentUuid`. A new row's parent is the row before it in the
conversation. A rewind does not delete anything: the next row is parented to the row before the
chosen prompt, so the old turns stay in the file as a dead branch. Resume follows the chain back
from the last row (and across a compaction through `logicalParentUuid`).

The chain alone is not the conversation, though: parallel tool calls make side leaves. An
assistant message with two tool calls is two rows `A1 → A2`; the results are `R1 ← A1` and
`R2 ← A2`, and the conversation continues from `R2`. `R1` is off the chain, yet it is part of the
conversation (Claude Code pairs it with its call). In real transcripts these side leaves are the
large majority of off-chain rows; rewound turns and abandoned API retries are the rest.

Streaming tool calls make a second kind: the first call's result is parented to the call
(`R1 ← A1`, on the chain) while the rest of the same message hangs off `A1` as a side branch
(`A1 → A2 → R2`). `A2` has the same `message.id` as an assistant row on the chain.

So "dead" means: off the chain, and either a conversation row itself or below one, where a
conversation row is a user row that is not only tool results, or an assistant row whose
`message.id` is not that of an assistant row on the chain. Everything else off the chain (tool
results, other parts of a live message, attachments, system rows) is live. Dead branches always
start with a conversation row: a rewind's old branch starts with the rewound prompt, an abandoned
API retry with its error row.

Checked against the ten largest transcripts on one machine (70 to 340 MB): of the off-chain user
and assistant rows, 95 to 99 % are parallel or streamed tool calls and results that this rule
keeps; every dead branch it finds starts with a human prompt (rewinds) or an API error row, plus
a few prompts typed while a turn ran that interrupted it (Claude Code writes them off the chain
and leaves them out on resume; they are not shown either).

**The leaf.** The last row in the file is not always on the conversation's live end while a turn
runs: tool results can be written after the call that the conversation continues from. The leaf
is therefore the last row that is neither a tool result nor an attachment. A rewind's new branch
always starts with such a row (the new prompt, or the cut's own rows), so the leaf is always on
the new branch.

**Prompts.** A prompt is a `user` row that is not `isMeta`, not a compact summary, and holds no
tool result. Claude Code marks typed prompts `origin: {kind: "human"}`; rows with another origin
(`task-notification`) are not prompts. Rows without `origin` (older versions, local commands)
are prompts unless their text starts with a local-command, bash-output or task-notification tag.

**File snapshots.** At each prompt Claude Code writes a `file-history-snapshot` row:
`{messageId, snapshot: {trackedFileBackups: {path: {backupFileName, version, backupTime,
realParentDir}}}}`, with the state every file it tracks had before that prompt. A file first
edited during a turn gets a `file-history-delta` row `{snapshotMessageId, trackingPath,
backup}` with its state before that edit. Backups are `<config>/file-history/<session>/<hash16>@v<N>`;
a `null` `backupFileName` means the file did not exist. Paths are relative to the session's folder
(`realParentDir` is the real path of the file's own parent folder, e.g. `<session folder>/notes` for `notes/one.txt`). A file edited again in a later turn gets a new
version at the next snapshot; a re-edit in the last turn leaves no row until the next prompt.

**Code only.** `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=1 claude -p --resume <sid>
--rewind-files <prompt uuid>`, run in the session's folder. No model call; it prints `Files
rewound to state at message <uuid>` and appends one `cost-state` row. Files created after the
prompt are deleted. Without the variable it fails with `File rewinding is not enabled`; with a
uuid that is not a prompt of the live chain, `is not a user message in this session`. It uses the
file history of the live chain only: a file touched only in a dead branch is not restored.

**Conversation only.** `claude -p --resume <sid> --resume-session-at <uuid of the row before the
prompt> "<local command>"`. The local command runs without a model call, and its rows are
parented at the cut, which makes the cut permanent. Compared:

| Command | Rows written at the cut | Shown in a transcript view |
|---|---|---|
| `/cost` (now `/usage`) | a meta caveat row, a `<command-name>/usage</command-name>` user row, a `local_command` system row with the cost table | the `/usage` row |
| `/context` | the same three, with the context table | the `/context` row |
| `/status` | two `local_command` system rows: `/status` and "`/status` isn't available in this environment." | nothing |
| `""` (empty) | nothing (fails: no deferred tool marker) | |

`/status` gives the cleanest cut: no user rows, nothing a view shows, and the smallest text in
the model's context afterwards. It is the one used.

`--resume-drops-turn <prompt uuid>` (with `--resume-session-at`) is a safety assertion, not a
different cut: it refuses unless the discarded range starts with that prompt and holds only that
one turn (`range does not start with the declared turn prompt`). It works for rewinding the last
turn and refuses any rewind further back, so it is not used; pooltime checks the cut itself
afterwards (below).

**The job must be stopped first.** Both flags refuse a running job: `That session is running in
the background (<job>). … claude stop <job> first`. `claude stop` is idempotent. After the cut,
`claude respawn <job>` brings the same job back idle at the cut, with no model call, and a later
reply continues from there: asked to list what it had done, the model named only the files of the
turns before the cut. `claude --bg --resume <sid> "<prompt>"` on the stopped job also wakes the
same job; on a running one it starts a copy under a new session id instead.

## Approaches considered

1. **Claude Code's flags** (`--rewind-files`, `--resume-session-at`), run by the agent. Claude
   Code does the restore and the cut with its own rules, so the result is exactly what Esc Esc
   does, including details pooltime would get wrong (path resolution, first versions, deletes,
   the snapshot cap). The flags are hidden and could change, hence the version gate and the
   checks after each step. **Chosen.**
2. **pooltime restores the backups itself** and writes the cut row itself. Works without the
   flags and on any version, but it writes Claude Code's internal files with guessed rules, and a
   wrong guess loses work or corrupts a session. Kept only as the source of the confirm step's
   preview (which files would change), never to write.
3. **Claude Code's SDK control protocol** (`rewind_files` over `--input-format stream-json`).
   Supported for SDK clients, but it needs a live SDK session of our own for the job, which fleet
   sessions are not (they belong to Claude Code's background service), and it has no
   conversation cut. Not used.

Fallback: when the flags are missing or refused (an untested Claude Code version), the agent
says so and does nothing; `[rewind] any_claude_version = true` in `agent.toml` tries anyway. The
preview keeps working, so the app can still show which files changed after each prompt.

## Wire format

New capability `rewind` (agents list it; the server refuses rewind commands to agents without
it with its usual "does not support this command").

`GET /fleet/v1/sessions/{id}/rewind-points` (view or admin token, like the transcript routes)
→ `RewindPoints`:

```json
{
  "session_id": "…",
  "supported": true,
  "unsupported": null,
  "cc_version": "2.1.346",
  "busy": false,
  "points": [
    {
      "uuid": "…",
      "at": "2026-12-13T17:29:16.160Z",
      "text": "Fix the login redirect and add a test",
      "truncated": false,
      "images": 0,
      "files": ["src/auth.rs", "tests/redirect.rs"],
      "conversation": true,
      "conversation_unavailable": null,
      "code": true,
      "code_unavailable": null,
      "uncovered": []
    }
  ]
}
```

- `points` are the prompts of the live conversation, oldest first.
- `text` is a preview: redacted like transcripts, at most 300 characters (`truncated` says so).
- `files` are the files a code restore to this prompt would overwrite or delete (paths relative
  to the session's folder; at most 200). The brief's first idea, the union of later snapshots'
  tracked files and deltas, lists every file ever tracked (snapshots carry all of them) and
  misses a file edited again in the last turn (that leaves no row until the next prompt).
  Instead each tracked file's state at the prompt (its backup in that prompt's snapshot, or for
  a file first tracked later, its first backup) is compared with the file on disk; files and
  backups are hashed once each.
- `conversation` is false, with a reason in `conversation_unavailable`, for the first prompt (no
  row to cut at) and for prompts from before the last compaction (below).
- `code` is false, with a reason in `code_unavailable`, when Claude Code has no snapshot of that
  prompt, it is older than the last 100 snapshots, a backup it needs is gone (swept), or it is
  from before the last compaction.
- `uncovered`: the paths of `files` a safety ref would not hold: outside the session's git
  checkout, or all of them when there is none (or git cannot read it). The confirm step warns
  about these.
- **Compaction.** Claude Code resumes a compacted session from its compaction on, and both flags
  refuse an older message: `--rewind-files` with "is not a user message in this session",
  `--resume-session-at` with "No message found" (checked on 2.1.346 with a throwaway session
  compacted by `/compact`; a prompt after the compaction rewound normally). The points before
  the last compaction stay in the timeline (the transcript still shows them) but can't be chosen
  for either mode.
- `supported`/`unsupported`: the machine's Claude Code version is outside the tested range (or
  rewind is turned off); the reason is a sentence for the user.
- `busy`: a turn is running; a rewind would be refused unless forced.

In the agent command (`Command::Rewind`) `mode` travels as a string, so a mode an older agent
does not know fails that one command instead of the agent's whole poll.

`POST /fleet/v1/sessions/{id}/rewind` (view or admin token), body
`{"message_uuid": "…", "mode": "conversation" | "code" | "both", "force": false, "dry_run": false}`
→ `{"machine": "…", "result": {"ok": true, "rewind": RewindOutcome}}` (the usual command
outcome; errors as `ok: false` and `error`):

```json
{
  "mode": "both",
  "message_uuid": "…",
  "prompt": "Fix the login redirect and add a test",
  "restore": ["src/auth.rs"],
  "delete": ["tests/redirect.rs"],
  "uncovered": [],
  "safety_ref": "refs/pooltime/rewind/<session>/20261213T173012.204Z",
  "safety_commit": "3f2c…",
  "restarted": true,
  "dry_run": false
}
```

- `prompt`: the chosen prompt's whole text (redacted, at most 64 KiB, `prompt_truncated` when
  cut) to put in the composer.
- `restore` / `delete`: the files the code restore overwrites with their earlier content, or
  deletes because they did not exist yet (each list at most 200; the restore itself is not
  limited). With `dry_run` nothing happens and these are what would happen (the confirm step);
  `safety_ref` is then `null`. A dry run works on a busy session without `force`. For a real
  rewind they are worked out again after the stop, since a forced turn may have edited files
  until then.
- `uncovered`: as in the points.
- `safety_ref` / `safety_commit`: present when the mode touches code and the folder is a git
  checkout with changes, or one of the files to restore or delete exists in it.
- `restarted`: the session was running before and has been started again (or is still starting;
  it comes back idle at the cut). A session that was stopped stays stopped.

The agent's steps have a fixed budget (`claude::rewind::BUDGET`, about 8 minutes: five `claude`
calls of up to 20 s each before and at the stop, two git steps of up to 45 s, four reads of the
prompts and file history (or of the cut) of up to 20 s, the two flags of up to 90 s each, and
the 10 s wait for the restart), and the server waits that budget plus a minute
for the answer (`claude::rewind::ANSWER_WAIT`, other commands: 1 minute), so a slow rewind still
reaches the view with its prompt instead of a timeout.

**Errors.** Anything refused before the stop changed nothing. After the stop, a failed step's
error says what was already done ("The files were restored", "Nothing was changed"), names the
safety ref and its commit when one was made, and says whether the session was started again
(when it was running before, it always is) or is stopped.

**Transcripts after a rewind.** Pages and the live stream show only the live branch. When the
conversation is rewound while a view streams it (by pooltime or by Esc Esc in a terminal), the
agent's next post is a reset: `{"reset": true, "entries": [newest page], "before": …, "after":
…}`, and the server sends it to views as a `history` event with `reset: true`, which the phone
app already treats as "start over with this page". A view resuming with `?after=` from before a
rewind gets the same reset page.

## Agent steps

For `rewind` (all on the session's machine, in the session's folder):

1. Find the job (`claude agents`), its folder and whether a turn is running.
2. Check the Claude Code version against the tested range (`[rewind]` in `agent.toml` can widen
   it or turn rewind off).
3. Take the session's lock. Replies, stops and removals of that session wait for it (up to 30
   seconds, then fail with "the session is being rewound"); a second rewind fails at once.
4. Validate `message_uuid`: a prompt of the live chain, after the last compaction. Conversation
   modes need a row before it (an id Claude Code wrote); code modes need a usable snapshot.
5. Code modes: find the git checkout. "Not a git repository" means no safety ref; any other git
   failure (git missing, a checkout git refuses to read, a timeout) stops the rewind here.
6. Work out the plan: which tracked files differ from their state at the prompt (restore) and
   which did not exist then (delete), and which of them a safety ref would not hold. `dry_run`
   answers with it here.
7. Read the job's row again (the steps so far can take a while, and a reply may have started a
   turn) and refuse a running turn (working, blocked on a question, subagents or background
   shells) unless `force`.
8. `claude stop <job>`. From here on, a failure answers as in [Errors](#wire-format) and the job
   is started again if it was running.
9. Code modes: work the plan out again (nothing runs now). In a git checkout with changes, or
   when a file to restore or delete exists in it: record the work tree (tracked and untracked
   files, plus every file to restore or delete even when ignored, `git add -f` with
   `GIT_LITERAL_PATHSPECS=1` so a name like `:foo` is that file) as a commit
   through a temporary index, and create `refs/pooltime/rewind/<session>/<UTC time with
   milliseconds>` at it (`update-ref <name> <commit> ""`: created, never moved). The real index
   and work tree are not touched. `git stash create` was the first idea, but it leaves untracked
   files out, and those are exactly the files a code restore deletes; `git add -A` alone leaves
   ignored ones out (`.env.local`). Restore with `git restore --source <ref> -- <path>`.
10. Code modes: `--rewind-files` (before the cut: once the prompt is on a dead branch Claude
    Code no longer accepts it). Check for `Files rewound`.
11. Conversation modes: `--resume-session-at <parent> "/status"`. Then read the transcript again
    and check that the live chain now ends past the cut, holds the parent and not the prompt, and
    that no assistant row was written.
12. If the job was running before, `claude respawn <job>`. The answer waits 10 seconds for it at
    most (a long session takes longer to come back). The lock is held until the background
    service has the new worker (its `has` op says `present` and `alive`, asked every 100 ms) or
    the respawn ends. Before that a reply would find no job (`ENOJOB`), queue its text and
    respawn the session a second time, and a prompt queued while a respawn starts can be lost:
    on 2.1.346 the respawn rewrote the job's state over a `queuedPrompt` written 0.4 s into it,
    and one written 0.2 s in was left queued and not sent. Once the service has the worker, a
    reply goes to it and waits while it loads (`ERESPAWNING`), like any reply to a starting
    session. The first answer that can't say (no socket, a service without `has`) stops the
    asking, and the lock is then kept to the end of the respawn. A reply has one limit for all
    of it (`REPLY_DEADLINE`, 50 seconds: the wait for the lock, finding the job and the
    service's retries), under the server's minute, so the view gets its answer.
13. Answer with the outcome.

`rewind-points` reads the transcript index (below) and the snapshot rows only; it runs no
`claude` command except `claude agents` and the (cached) version check.

## Transcript reader

`src/fleet/claude/chain.rs` keeps an index per transcript file, in memory on the agent: for each
row with a `uuid`, its byte offset, parent, a kind (prompt, assistant with its message id, tool
result, other), plus the offsets of snapshot rows. Ids are stored as 128-bit numbers. A parent
loop (a corrupt file) ends the walk instead of hanging it. It is built once per file and then extended with only the
bytes appended since (a file that shrank or was replaced is indexed again). On a 340 MB transcript
the first build reads the file once; later calls cost the appended bytes. The live chain is
recomputed only when the leaf moves somewhere other than onto the old chain's end, which only a
rewind (or an abandoned retry) does. At most 32 files are indexed at a time.

Pages (`transcript_page`, the live tail, peek) keep their byte offsets and simply leave out dead
rows. Subagent files are not filtered (they have no rewinds).

## App UX (stage 2)

1. **Entry.** A long press on one of the user's own messages in a session's conversation
   ("Rewind to here"), and a "Rewind" item in the session's menu that opens a timeline.
2. **Timeline.** `rewind-points`, newest first: each prompt's preview and time, and under it the
   files changed since ("3 files changed after this"). Disabled with the reason when `supported`
   is false; a note when `busy` ("a turn is running: rewinding stops it").
3. **Mode.** Three choices like Claude Code's: "Restore conversation and code", "Restore
   conversation", "Restore code". Unavailable ones are disabled with their reason (`code_unavailable`,
   or the first prompt for conversation).
4. **Confirm.** For code modes, a dry run lists the files that will be overwritten and deleted,
   and says a safety ref is made when the folder is a git checkout with changes. Copy as in Claude
   Code: "Files changed by Bash or subagents are not restored." A running turn asks again before
   sending `force`.
5. **Done.** The conversation reloads to the cut (the reset event does this), the composer holds
   `prompt` to edit, with the keyboard up; Send continues the session like any reply. A code-only
   rewind fills the composer too (the conversation is unchanged, so this is just a convenience;
   clearing it is one tap). The safety ref, when made, is shown with a copy action.

## Safety rules

- Never run while a turn is running, unless the user confirmed (`force`).
- Never write Claude Code's files: every change goes through Claude Code's own flags. pooltime
  only reads the transcript and backups for the preview.
- Before a code restore in a git checkout with changes, keep the work tree in a ref. Refs are
  never deleted by pooltime; `git for-each-ref refs/pooltime/rewind` lists them.
- The session lock keeps a reply from waking the job between the stop and the cut, or while it
  restarts.
- Nothing changes before the stop, so a forced rewind's turn cannot edit files after the safety
  ref was made; the plan is worked out again after the stop.
- Every step is checked; a failure stops the sequence and says which steps already ran.
- The prompt text returned is redacted like transcripts.

## Version gating

Tested range: Claude Code `>= 2.1.346` and `< 2.2.0` (the hidden flags have no compatibility
promise). Outside it, `rewind-points` answers `supported: false` with the reason and a rewind is
refused. `agent.toml`:

```toml
[rewind]
enabled = true              # false: refuse rewinds on this machine
any_claude_version = false  # true: try on versions outside the tested range
```

The daily Claude Code compatibility job is the place to extend the range.

## Limits

- Files changed through Bash, by subagents or outside Claude Code are not snapshotted, so not
  restored. Snapshots are capped at 100 per session and swept with Claude Code's other session
  files (about 30 days by default). A code restore silently overwrites edits made outside Claude
  Code since the prompt; the confirm step's list and the safety ref cover that.
- Prompts from before the last compaction cannot be rewound to, for either mode (Claude Code's
  flags refuse them).
- The first prompt cannot be rewound for the conversation (no row before it); start a new session
  with it instead.
- A file touched only in a dead branch (after an earlier conversation-only rewind) is not
  restored by a later code restore, as in Claude Code.
- Images pasted with the chosen prompt are not put back in the composer, only its text.

## Testing

- Unit tests with synthetic transcripts: a branched fixture (a rewound turn, parallel tool
  results, an abandoned retry, a compaction), the leaf rule mid-turn, incremental indexing and
  rebuild on a shrunk file, paging with dead rows, the reset on a rewind seen by the tail and on
  resume with an old `after`.
- Rewind points: prompts only from the live chain, previews, files changed, code availability
  (missing snapshot, missing backup, the 100 cap), first prompt.
- A fake `claude` script records every call: the command sequence per mode (stop, rewind-files,
  resume-session-at, respawn), refusing a running turn without `force`, the session lock (a reply
  waits for a rewind), the safety ref in a temp git repo (untracked files included), version
  gating and the override, uuid validation (unknown, dead, not a prompt).
- Server: the routes, roles, capability check, the long wait, and the reset push turned into a
  `history` event.
- Live check on a throwaway session with its own `CLAUDE_CONFIG_DIR`, `POOLTIME_HOME` and a
  localhost server: all three modes through the agent's command path.
