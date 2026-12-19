# Moving a session between machines

## Why

The owner starts many sessions on the laptop. Some of them are long-running and should keep
going indefinitely, but they die whenever the laptop sleeps, goes offline or travels. They belong
on the Mac minis. The reverse case happens too: something is built on a mini, then the owner
wants it on the laptop to check out, build and keep working on locally. Today the only way across
is to start a new session and re-explain everything.

Separately, the owner targets machines by name (`@laptop`, `@mini-1`). Most of the time they
only mean "somewhere remote", and placement should pick the mini.

## Goals

- **Seamless move.** One action moves a session, with its conversation, its code (branch,
  commits, uncommitted and untracked work) and its git-ignored files that aren't build output
  (plans, docs, QA output, `.env*` / `*.local*` config), to another machine.
  The session resumes there as the same conversation and carries on. Laptop → mini is the common
  case; mini → laptop and mini → mini work the same way.
- **Not instant, but visible.** A move can take minutes (VPN, big repo). The view and the app
  show where it is (winding down → packing → sending → unpacking → resuming) and, on failure,
  which step broke and what state was left.
- **Safe.** The session is locked for the whole move. Nothing is lost at any step: on failure
  before the resume, the session comes back where it was.
- **`@remote` / `@local`.** Each machine is tagged `local` or `remote`. `@remote` (and
  `@local`) work wherever `@machine` works today, in new sessions and as a move target, and
  placement picks among the tagged machines.
- **Ongoing work keeps going.** Schedules (`CronCreate`, `/loop`), long-running MCP tasks and
  watch loops move with the session and carry on on the target. The common case: build
  something on the laptop, then move it to a mini to watch CI with `babysit` / `ship` and keep
  going while the laptop is off.
- **Same identity.** Ids are relinked on every machine, the server, the view and the app, so
  the moved session is the same session everywhere (pins, colour, name, push, peers).

## Non-goals

- Live migration of processes. Background shells, subagents, dev servers, port tunnels and
  running builds are stopped on the source. What the session still needs is started again on
  the target, from the handover (step 3) and the carried schedules (step 5), not copied as
  running processes.
- Bulk moves ("everything on the laptop → @remote"). The owner expects them to be rare (long
  work shouldn't start on the laptop at all). A later addition on top of single moves.
- Build output, dependency folders and caches (`target/`, `node_modules/`, `build/`, `.gradle/`,
  DerivedData…). The target rebuilds them.
- Rewind history from before the move. Claude Code's file snapshots stay on the source. On the
  target, a conversation-only rewind to before the move still works, but a code rewind does not
  (see Limits).
- Moving a session whose source machine is offline. The source must be online to pack it.
- Interactive (non-`--bg`) sessions. Only fleet background sessions are listed today.

## Anti-goals (a failure even if it works)

- Work-in-progress or `.env`-style files pushed to GitHub. Several of the owner's repos are
  public.
- The owner's own checkout on either machine changed under them. A move never rewrites files in
  a main checkout that already exists on the target, and never discards anything on the source.
- Two copies of the same session running at once (on source and target), or a session silently
  lost between them.
- Gigabytes of build output shipped, making a move slow.
- Git-ignored plans, docs or QA output left behind.

## Approaches considered

- **A. Through the fleet server. Chosen by the owner.** The source agent packs a git bundle
  (only the commits the target can't get from the repo's remote) plus a work-in-progress commit
  and the conversation files. It uploads the pack with the existing chunked upload; the target
  agent downloads it. This reuses connections that already work anywhere the fleet works, VPN
  included. Nothing has to reach the laptop and nothing lands on GitHub. The cost is that packs go
  through the small server LXC (about 8 GB disk), so they need a size cap and must be deleted
  once used.
- **B. Through GitHub** (push a `pooltime/move/…` branch). Simplest, but it puts unfinished
  work, and possibly local config, on GitHub, some of it public. Ruled out.
- **C. Machine to machine** (SSH or the port tunnel). Fastest on a LAN, but the laptop on VPN
  is often unreachable from a mini, and it needs SSH trust between every pair of machines.
  Ruled out.

## Design

### Tags: `local` / `remote`

- New agent setting `location = "local" | "remote"`, set with
  `pooltime agent set --location local|remote`, reported in `MachineReport` and the view's
  machine row. Default: `remote` when the agent runs as a headless service, else `local`. The
  owner sets the laptop to `local` explicitly. Older agents report nothing and count as
  `remote`. *(Builder's call; the owner may prefer one explicit default.)*
- Kept separate from `role` (heavy/light). Role is about capacity, location is about where
  the machine is. Both are used: `@remote` filters by location, then load-aware placement picks
  among the results as today.
- `@remote` / `@local` are reserved target words in `NewSession::parse` (view and app),
  checked before machine names. A machine literally named `remote` or `local` keeps working by
  that name only when no machine carries the tag. *(Builder's call.)* The hint line says
  `@remote → mini-a (least loaded …)`, the same as placement's reason today.
- The same words work as move targets.

### The move, step by step

The server coordinates. A move can take far longer than one command round trip (rewind's
replies must fit in 8 minutes; commands are re-offered at most 5 times). So `POST …/move`
answers `202` with a move id at once. Each command only **starts** a step. Progress and results
come back in the agent's regular report as `{move id, step, state}`, and the server's state
machine advances from those. Move state is persisted on the server, so a server restart
mid-move resumes or fails cleanly, never forgets the move.

1. **Request.** View or app: `POST /fleet/v1/sessions/{id}/move {"to": "<machine>|@remote|@local",
   "force": false}`. The server resolves the target. A move to the machine the session is
   already on is refused. Refused also when the target is offline or doesn't serve the session's
   profile, or when the target or source agent lacks the new `move` capability. Also refused
   when the target's Claude Code version is older than the source's or outside the tested range
   (as rewind checks), and when the checkout is mid-rebase, mid-merge or mid-cherry-pick, has
   submodules with local commits, or uses Git LFS for changed files. Each refusal says why.
2. **Mark as moving** (source agent). A persisted "moving" marker on the session (in the
   agent's move record), checked before the in-memory session lock. While it is set, stop,
   remove and rewind are refused with "the session is being moved to mini-a". **Replies are
   still allowed** during wind-down: pooltime's own wind-down message goes through, and so does
   the owner's answer if the session asks a question. The real session lock is taken only from
   step 4. The row shows **Moving → mini-a · <step>**.
3. **Wind down and hand over** (source agent). Send the session a message: *"This session is
   about to move to another machine. Finish or stop the current step. Stop the background
   shells, dev servers and subagents you started. Then reply with a short handover: what was
   running, and what you need to start again on the new machine to carry on (for example 'watch
   CI run 123 for PR 45', 'dev server on :3000')."* Schedules and loops are **not** cancelled:
   pooltime carries them (step 5). Wait until the session is idle with nothing in flight except
   wake kinds (`is_wake_kind`: crons and loops waiting to fire, which would otherwise never
   count as idle), up to a limit (default 10 minutes). The handover reply is kept
   for step 8. On timeout the move fails and the session is unlocked, untouched. `force` skips
   the wait and stops whatever is running, with no handover. An idle session with no
   background work and no schedule skips the message.
4. **Stop** (source). `claude stop`. From here on, a failure restarts the session on the source
   (`claude respawn`), as rewind does.
5. **Pack** (source). Everything goes into one pack file:
   - **Conversation:** the session's transcript and its sidecar files (tool results, subagent
     transcripts, anything else Claude Code keeps under the session's id in the profile's
     `projects/<folder>/`), plus the job's name, model, colour, pins and the view's metadata
     (`client_ref`, rename).
   - **Code:** when the folder is in a git checkout:
     - the branch name, HEAD, and the remote's URL.
     - a work-in-progress commit of the whole work tree (tracked changes and untracked,
       not-ignored files) built in a temporary index, exactly as rewind's safety ref is. The
       checkout's own index and files are untouched.
     - a `git bundle` of the commits the target cannot fetch: HEAD and the WIP commit, minus
       what the source sees on its remote-tracking refs. A branch already pushed makes a tiny
       bundle. The target runs `git bundle verify` after fetching. If a prerequisite is missing
       (a force-push or a deleted merged branch left the source's tracking refs stale), it asks
       for a fuller bundle, cut at the merge-base with the default branch.
     - Lost by design, and said in the resume note: the staged / unstaged split (everything
       comes back unstaged) and stashes. Other unpushed local branches (for example stacked
       PRs) are not carried; step 1 lists them as a warning.
   - **Ongoing work:** the session's live schedules and loops, read with the existing
     `CronTracker` (transcript `CronCreate` / `CronDelete` rows) plus `inFlight` `session_cron`:
     cron expression, prompt, recurring or one-off, creation time (the 30-day expiry is kept).
     Also the project's own durable schedules (`.claude/scheduled_tasks.json` in the session's
     folder).
   - **In-flight commands:** what was running when the wind-down began, read from the
     transcript: background shell commands (exact command line), `Monitor` watches and MCP task
     calls (server, tool, arguments). They are listed in the resume note so the session can
     start again the ones it still needs (for example the same `gh run watch 123`). Only the
     session can own its shells and tasks, so pooltime lists them rather than starting them.
   - **Ignored files** (owner's pick: everything except build output). Many of the owner's
     repos git-ignore their plans, design docs, QA output and notes, which must travel with the
     session. So every git-ignored file in the checkout is carried **unless** it is build,
     dependency or cache output:
     - **Skipped folders:** a built-in list (`target/`, `node_modules/`, `build/`, `dist/`,
       `out/`, `.gradle/`, `.kotlin/`, `DerivedData/`, `Pods/`, `.next/`, `.nuxt/`, `.turbo/`,
       `.cache/`, `.venv/`, `venv/`, `__pycache__/`, `.build/`, `.swiftpm/`, `.idea/`, `.DS_Store`
       files, `*.log`; the builder may extend it), plus whatever the agent's cleanup already
       treats as build output for that repo.
     - **Size limits:** each file at most 5 MiB, and all of them together at most 50 MiB.
       Files over a limit are skipped.
     - **Always carried:** files the session itself wrote or edited (Write/Edit tool paths
       from the transcript, inside the checkout), even over the per-file limit, up to the
       pack's cap. Also `.env*` / `*.local*` files whatever folder they are in, outside the
       skipped ones.
     - **Per repo:** an optional `.pooltime/move` file (gitignore syntax) with `+path` lines to
       always carry (for example `+qa-output/`, past the size limits) and `-path` lines to
       never carry.
     - **Nothing disappears silently:** the move's progress and the resume note list what was
       skipped and why, biggest first, so a missing build folder shows up and can be added to
       `.pooltime/move`.
     - Written into the new worktree on the target at the same relative paths.
     - Rejected: only the files the session touched (misses script output: QA screenshots,
       test reports), and only a per-repo list (every repo needs setting up first).
   - **No checkout:** only the conversation and the folder's path. The target needs the same
     folder to exist (moving non-git folders is refused with a clear message, unless the folder
     is empty of files the session touched; builder may simply refuse).
   - A pack over the cap (default 200 MiB, configurable on the server) fails the move at this
     step. The error names the biggest parts, including untracked, not-ignored build output that
     ended up in the WIP commit (a missing `.gitignore` entry).
6. **Send.** Source uploads the pack to the server in resumable 4 MiB chunks. **From here on the
   source is not needed**: the laptop can sleep or close. Cleanup of the source (step 9) waits
   until it is back.
7. **Unpack** (target agent).
   - Repo: find it, else clone it first, the same way a new session on a machine without the
     repo does (clone-on-dispatch: GitHub, SSH then HTTPS). A brand-new machine only needs to be
     joined to the fleet. Fetch from the remote, then fetch the bundle. A repo the target can't
     clone (no GitHub remote, or one the target can't reach) is refused at step 1 in v1 (see
     Phasing).
   - Folder: **always a new linked worktree** in the target's repo, on the session's branch, at
     the WIP state. The WIP commit's changes are put back in the work tree as uncommitted
     changes, so the session sees exactly what it left. The target's main checkout and any
     worktree already on that branch are never touched. If the branch is checked out there
     already, the worktree uses a new local branch `<branch>-moved-<n>` tracking the same
     upstream, and the resume note says so. *(Builder's call: the "never touch an existing
     checkout" rule wins over keeping the exact branch name.)*
   - Subfolder: the session's folder relative to the repo root is kept.
   - Ignored files: written into the new worktree.
   - Conversation: transcript and sidecars written into the target profile's
     `projects/<folder for the new path>/`. Paths inside the history are left as they were.
   - Trust the new folder for the profile, as clone-on-dispatch does.
8. **Resume: prepare, then commit** (target, server). Two phases, so the server's record is the
   single point where the move happens:
   - **Schedules, way A (owner's pick):** before the session starts, pooltime writes every
     carried schedule (session-only ones included) as a **durable** entry into the new
     worktree's `.claude/scheduled_tasks.json`, so Claude Code re-arms them itself when it
     starts there. No model is involved. The worktree is new, so no other session picks them up.
     **Way B (fallback)**, used automatically if the spike shows A can't work (private format,
     `--bg` not reading the file, or "session-only" when Claude Code can't tell which
     organisation it is signed in to): the resume note asks the session to re-create the exact
     list with `CronCreate`. Either way, pooltime then **verifies** each schedule is armed (via
     `CronList`-visible state: `session_cron` in `state.json` or new `CronCreate` rows). If one
     is missing, it re-sends the list once, then flags the session **"schedule not restored"**.
     Rejected: pooltime owning schedules itself (an MCP tool plus a hook redirecting
     `CronCreate`). It would fight Claude Code's own tools, which babysit, ship and `/loop` call
     directly.
   - **Prepare** (target): resume the session as a background job onto the transcript, same
     name and model, **idle**: no first message, nothing it can act on. With way A, the
     schedules only become live at commit: they are written in the commit step, before **Go**,
     not at prepare. Check the
     transcript is complete (same last message as the pack). Report **prepared**.
   - **Commit** (server): record the move as committed, durably. Only then tell the target to
     go on. Before commit, an abort is always safe (the target stops its idle copy and removes
     its worktree). After commit, the source is never respawned. The commit is the only moment
     ownership changes.
   - **Go** (target): send the first message: *"[pooltime] This session moved from laptop to
     mini-a. Your folder is now `<path>` (was `<old path>`). Branch `<b>`; all changes are
     unstaged. Your schedules are running again: <list> (way B: "Re-create these schedules
     exactly, with CronCreate: <cron, prompt, recurring>"). These were running before the move
     and are not now: <in-flight commands>. Your handover was: <handover>. Start again what you still need, and rebuild anything that needs build
     output."* Then verify that each schedule is armed again (new `CronCreate` rows or
     `session_cron` in `state.json`). Re-send the list once if one is missing. If it is still
     missing, flag the session **"schedule not restored"** in the view and app. That is never
     silent.
   - **Ids.** Wherever the session's id changes (session id, job id, transcript name), it is
     relinked everywhere: on the server and in every view and app (pins, colour, name,
     `client_ref`, push subscriptions, rewind points, the cross-machine peer list) and on both
     machines. The moved session is the same session to the owner. A `moved_from` field keeps
     the history.
   - **Must verify first (spike):** how to start a *new* background job onto an existing
     transcript copied from another machine. Candidates: `claude --bg --resume <id>`, or
     `--bg` plus `--resume` with `--fork-session`. Whether the session keeps its id or gets a new
     one decides how the server links the rows. Rewind already proves `claude -p --resume`
     reads a transcript by id from `projects/<folder>/`. The spike also checks whether a
     schedule (`CronCreate` / `/loop`) comes back on resume.
   - The spike also checks that resume accepts a transcript whose rows carry the old machine's
     `cwd` under a different `projects/<folder>`; whether crons survive `claude stop` →
     `claude respawn` on the source (the abort path relies on it; if not, the abort path writes
     them durable too); whether a resume brings crons back by itself (then step 8 must not
     re-create them, or they double); and for way A, the `scheduled_tasks.json` format, whether
     a `--bg` resume reads it, and that the entries survive Claude Code's own restart there.
   - The spike also checks that relinking (keeping the same id, or rewriting ids when Claude
     Code insists on a new one) causes no trouble in Claude Code itself, for example with
     `claude agents`, `respawn`, rewind or peer messaging. If no form of resume takes a copied
     transcript at all, the build stops and comes back to the owner.
9. **Clean up the source** (only after commit in step 8, and whenever the source is next
   online).
   - `claude rm` the source job.
   - The WIP commit becomes a ref `refs/pooltime/moved/<session>/<UTC time>` in the source repo,
     never deleted by pooltime, like rewind refs.
   - A linked worktree that pooltime or Claude created for this session (under the agent's or
     Claude's worktree folders) is removed, but only when everything in it is in the WIP ref.
     A main checkout or any other worktree is left exactly as it was, uncommitted changes
     included. The owner may later find the same changes in two places. That's accepted, since
     the target has them in a new worktree.
   - Unlock.
10. **Failure handling.** Each step's error names the step, what was done already, the safety
    ref if made, and whether the session is running again on the source. Failures before 8
    leave the source running, and the target's half-made worktree is removed. A failure at 8
    where the target **confirms it did not start the session** leaves the source running. The
    target's worktree is kept and reported for the owner to delete (the source still has
    everything).

### Unknown outcomes and restarts

**Rule: the original wins until the copy confirms** (owner's rule). The source session is the
original. It is stopped during the move but never removed until the target has confirmed in
step 8 that it has everything and is running. Until then, any doubt resolves to the original.

- **Commit point.** Ownership moves only when the server durably records the commit (step 8),
  and the copy can't act before that. So there is no window where both copies can do work:
  - before commit, the original owns the session. An abort respawns it on the source, and a
    target that comes back later finds the move aborted and removes its idle copy.
  - after commit, the copy owns it, and the source only ever cleans up.
- **Timeouts.** If the target hasn't reported **prepared** within a limit (default 15 minutes
  after the pack is uploaded, longer while it is still cloning and reporting progress), the
  server aborts the move. After commit there is no timeout back to the source. A target that
  disappears after commit shows the session as on that machine, offline, like any other.
- **Owner override.** A stuck move can be aborted by hand from the view, app or CLI, with the
  same effect.
- **Durable records.** Both agents keep a move record on disk (`moves/<move id>.json` under
  the agent home). The in-memory session lock is rebuilt from it at agent start, so an agent
  restarted mid-move (crash, sleep, self-update) carries on or aborts cleanly. A session is
  never left stopped and forgotten.
- **Self-update** waits while the agent has a move in progress, with the same deferral it
  already uses for busy sessions.
- **Packs reuse the existing upload store.** It already keeps files on disk (`fleet/uploads/`);
  only its index is in memory. Persist that index, and add a machine-as-uploader path next to
  the view one. One shared disk budget on the server (today 1 GiB total, 100 MiB a file; move
  packs get their own per-file limit of 200 MiB inside that budget).
- **Packs hold secrets** (`.env*` files, transcripts). They are stored 0600, never logged by
  name or content, and deleted at commit or abort, else 2 hours after upload.

### Where it appears

- **View (TUI):** a "Move to…" action on a session (key to be picked by the builder, shown in
  the hint row), with a picker listing `@remote`, `@local` and each online machine with its
  load line. The row shows the move's step while it runs and the error if it fails. `@remote`
  / `@local` in new-session prompts.
- **App:** the same action in the session menu; the step shown on the session; a push when a
  move finishes or fails (existing push plumbing).
- **CLI:** `pooltime fleet move <session> <target>` and `pooltime fleet move --abort
  <session>` (admin or view token).

### Protocol and compatibility

- New capability `move` on agents. The server only offers move when both ends have it. Older
  views simply don't show the action.
- New commands: `MovePrepare` (lock, wind down, stop, pack, upload), `MoveUnpack` (download,
  unpack, resume), `MoveFinish` (source cleanup) and `MoveAbort` (unlock, respawn on source,
  remove target leftovers). Each is idempotent per move id, so a re-delivered command does not
  repeat a step.
- New `location` field on `MachineReport` / view machine rows. `moving` state on session rows
  (`{to, step, started_at}`), and `moved_from` on the new row.

## Limits (to document)

- After the move, rewinding the **code** to a prompt from before the move is not possible (the
  snapshots stayed on the source). Conversation rewinds still work.
- Claude Code's per-session state outside the transcript (todo lists, plan files under the
  profile) is carried where the spike finds it keyed by session id. Anything else starts
  fresh.
- MCP tasks are carried as handover only in v1: a task is bound to the old client's MCP
  session, so the target restarts it from the handover (for CI watching, a fresh watch of the
  same run) rather than continuing the same task.
- MCP servers, plugins and settings come from the target's own profile (already kept in step by
  fleet config sync).
- A session whose folder is outside any git checkout can't be moved (step 5).

## Phasing

1. **Spike** (go / no-go): resume of a copied transcript with old `cwd`s, id relinking, cron
   behaviour across stop/respawn and resume. A no-go comes back to the owner.
2. **`@remote` / `@local`**: its own PR. It doesn't depend on the move.
3. **Move v1:** GitHub repos (cloned on the target when missing), wind-down and handover,
   schedules re-created and verified, prepare/commit, persisted upload index.
4. **Later, if needed:** a full-history bundle for repos the target can't clone; continuing MCP
   tasks rather than restarting them (v1 lists the exact calls to restart); bulk moves; keeping the exact branch name when the target
   has it checked out.

## Testing

- Unit: pack contents (WIP commit via a temporary index, bundle excludes fetched commits, local
  file selection and caps, build folders excluded), unpack into a new worktree with an existing
  checkout untouched, step state machine on the server (each failure point → expected end
  state), `@remote` / `@local` parsing and resolution, schedule capture and re-arm, id relinking.
- Integration with fake `claude` and two agents in temp dirs (no network): a full move, a
  move failing at each step, a server restart mid-move, a target that comes back after the
  move was aborted, a repo the target has to create from a full bundle.
- Manual: laptop → mini over LAN and over VPN, mini → laptop, mini → mini. Done on the sandbox
  mini setup, never the live profiles until the owner OKs it.

## Left to the builder

The spike (step 8: resume of a copied transcript, id relinking, where schedules, loops and
MCP tasks live and how to re-arm them). The exact command split and the server's move-state storage. The
wind-down message wording and timeout. Extending the skipped-folder list. Keys in the TUI. The
default for `location`.

## Spike results (2026-12-19, Claude Code 2.1.353) — these override the steps above where they differ

Run in two sandbox config dirs and two folders with different paths (two "machines"). **GO.**

- **Resume keeps both ids.** Copy `projects/<slug>/<sid>.jsonl` into the target profile under the
  slug of the new folder (slug = absolute path with every non-alphanumeric character replaced by
  `-`), then `claude --bg --resume <sid> --name=<name> [--model=…] -- "<note>"` in the new folder.
  It prints `backgrounded · <job>`, with the **same session id and job id** (the job id is always the
  first 8 hex of the session id), remembers the conversation, keeps writing the same transcript, and
  `claude agents`, `respawn`, `stop` and `rm` all work. Rows carrying the old machine's `cwd` caused
  no trouble. **So no id relinking is needed**; the server only has to move the session's holder
  from source to target at commit (today the first machine to report an id keeps it).
- **Name** is not carried by the transcript: pass `--name` on resume.
- **No job record for that id may exist on the target** when resuming. With one, passing flags
  starts a *copy* (new ids), and waking it without flags reuses its old saved folder. Unpack runs
  `claude rm <job>` first when the target has a stale record for the id (from an earlier move away
  from it); the transcript survives `rm`. Resuming a still-running session also starts a copy, so
  the source must be stopped first (it is: step 4).
- **What to carry** from the profile: `projects/<slug>/<sid>.jsonl`, `projects/<slug>/<sid>/`
  (`subagents/`, `tool-results/`), `tasks/<sid>/`, `file-history/<sid>/`, `session-env/<sid>/`.
  The transcript's slug is the **worktree** path when the session entered one (background sessions
  in a git repo do), so find `<sid>.jsonl` across all slugs. `jobs/<job>/` is rebuilt by the resume:
  don't carry it. Never carry `sessions/`, `daemon/`, `shell-snapshots/`, `backups/`, `jobs/pins.json`.
- **Worktrees.** A background session in a git repo works in `<repo>/.claude/worktrees/<name>` on
  branch `worktree-<name>` (Claude Code blocks Write/Edit outside one). That is "a worktree Claude
  created" for step 9. The target creates its new worktree under `<repo>/.claude/worktrees/` too.
  `claude rm` refuses while that worktree has unpushed commits; the source cleanup passes the
  `--discard-unpushed` value it prints only after the moved ref holds those commits.
- **Session-only crons come back by themselves.** Claude Code re-arms them from the transcript's
  `CronCreate` rows on resume (and on `respawn`, and on stop + wake). Missed slots are not caught
  up. So step 8 does **not** write them anywhere: carrying the transcript carries them. Way A/B above
  applies only to verification: after Go, `jobs/<job>/state.json` must show `inFlight.kinds`
  containing `session_cron` (and `selfWake: true`) when the source had live session crons, else
  "schedule not restored". After `claude stop`, `inFlight` still says `session_cron` (stale): don't
  trust it on a stopped job.
- **Durable crons** live in the project folder's `.claude/scheduled_tasks.json`
  (`{"tasks":[{"id","cron","prompt","createdAt","recurring","maxAgeMs","createdBySessionId",
  "createdByPid","createdByProcStart","createdInProject","createdUnderSignIn"}]}`) and are armed by
  any session started there. The mover carries the entries with `createdBySessionId == <sid>`,
  **keeping their ids** (same id: one fire per slot; a different id doubles), and writes them into
  the new worktree's file with `createdInProject` set to the new folder. The file is the only
  source, so on the source the moved entries are removed at cleanup.
- **Prepare / commit, simplified.** Because the resume itself is what starts the session (and its
  crons fire at once), **Prepare** is unpack + verify only, with no process started. **Commit**
  records ownership on the server; **Go** runs the resume. Before Go nothing on the target can act,
  so an abort before commit is always safe; after commit, a failed Go is retried on the target (the
  owner can still pick "resume on the source" by hand, which is safe while the target reports it
  never started the job).
