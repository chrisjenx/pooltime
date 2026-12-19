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
  commits, uncommitted and untracked work) and its small local config files, to another machine.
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
- **Bulk.** Move every session of a machine (e.g. "laptop → @remote") in one action, before
  closing the lid.

## Non-goals

- Live migration of running work. Background shells, subagents, dev servers, port tunnels and
  running builds do not travel. The session is wound down first and comes back idle.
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

The server coordinates. Each step is a command to an agent, acked like today's commands, so
the server always knows which step a move is at. Move state is persisted on the server, so a
server restart mid-move resumes or fails cleanly, never forgets the move.

1. **Request.** View or app: `POST /fleet/v1/sessions/{id}/move {"to": "<machine>|@remote|@local",
   "force": false}`. The server resolves the target. A move to the machine the session is
   already on is refused. Refused also when the target is offline or doesn't serve the session's
   profile, or when the target or source agent lacks the new `move` capability.
2. **Lock** (source agent). Takes the session's lock, the same one rewind uses. While held,
   replies, stops, removals and rewinds of that session are refused with "the session is being
   moved to mini-a". The row shows **Moving → mini-a · <step>**.
3. **Wind down** (source agent). If the session is idle and has no background work, skip.
   Otherwise send it a system-style message: *"This session is about to move to another
   machine. Stop any background shells, dev servers and subagents you started, finish or stop
   the current step, then reply 'ready to move'."* Then wait until it is idle with no background
   work (the existing activity heuristic), up to a limit (default 10 minutes). On timeout the
   move fails and the session is unlocked, untouched. `force` skips the wait and stops whatever
   is running.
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
       bundle.
   - **Local files:** git-ignored files in the checkout that are local config, not build
     output. Included: files whose name starts with `.env` or contains `.local` (`.env.local`,
     `settings.local.json`, `local.properties`, `.claude/settings.local.json`). Each must be at
     most 1 MiB, and the total at most 10 MiB. Never anything under a build or dependency folder
     (a fixed list plus whatever the repo's cleanup config already treats as build output). Files
     over the limit are listed, not sent. *(The owner wants `.local` files kept in step; the
     exact pattern list is the builder's call within that.)*
   - **No checkout:** only the conversation and the folder's path. The target needs the same
     folder to exist (moving non-git folders is refused with a clear message, unless the folder
     is empty of files the session touched; builder may simply refuse).
   - A pack over the cap (default 200 MiB, configurable on the server) fails the move at this
     step. The error names the biggest parts.
6. **Send.** Source uploads the pack to the server in resumable 4 MiB chunks, like the existing
   upload, but into a durable machine → machine pack store (see "Unknown outcomes and
   restarts").
7. **Unpack** (target agent).
   - Repo: find it, else clone it (the existing clone-on-dispatch path: GitHub, SSH then HTTPS).
     Fetch from the remote, then fetch the bundle. *(My call:)* the move is refused at step 1
     for a repo with no GitHub remote that the target lacks. Such a repo would need its whole
     history bundled. A target that already has the repo works whatever the remote is.
   - Folder: **always a new linked worktree** in the target's repo, on the session's branch, at
     the WIP state. The WIP commit's changes are put back in the work tree as uncommitted
     changes, so the session sees exactly what it left. The target's main checkout and any
     worktree already on that branch are never touched. If the branch is checked out there
     already, the worktree uses a new local branch `<branch>-moved-<n>` tracking the same
     upstream, and the resume note says so. *(Builder's call: the "never touch an existing
     checkout" rule wins over keeping the exact branch name.)*
   - Subfolder: the session's folder relative to the repo root is kept.
   - Local files: written into the new worktree.
   - Conversation: transcript and sidecars written into the target profile's
     `projects/<folder for the new path>/`. Paths inside the history are left as they were.
   - Trust the new folder for the profile, as clone-on-dispatch does.
8. **Resume** (target). Start the session as a background job resuming the transcript, with the
   same name and model, and a first message: *"[pooltime] This session moved from laptop to
   mini-a. Your folder is now `<path>` (was `<old path>`). Branch `<b>`. Background shells and
   servers from before the move are not running; start again what you still need. Rebuild
   anything that needs build output."* The target agent reports the new row; the server links
   it to the old session (same `client_ref`, a `moved_from` field) so the view and app keep it
   selected, with its pins, colour and push subscriptions.
   - **Must verify first (spike):** how to start a *new* background job onto an existing
     transcript copied from another machine. Candidates: `claude --bg --resume <id>`, or
     `--bg` plus `--resume` with `--fork-session`. Whether the session keeps its id or gets a new
     one decides how the server links the rows. Rewind already proves `claude -p --resume`
     reads a transcript by id from `projects/<folder>/`. The spike also checks whether a
     schedule (`CronCreate` / `/loop`) comes back on resume.
   - *Fallback (my call):* a new or forked session id is fine. The server re-links the row by
     move id, carrying pins, colour, name and push subscriptions across. If no form of resume
     takes a copied transcript at all, the build stops and comes back to the owner.
9. **Clean up the source** (only after the target reports the session running).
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

### Unknown outcomes and restarts *(my call, from the builder check)*

**Rule: never two copies.** When in doubt, the session stays stopped and is flagged for the
owner. It is never respawned on a guess.

- **Fencing.** The server gives each move an id and a single "resume grant". The target checks
  the grant with the server just before it starts the session, and starts it only if the move
  has not been aborted. Once the grant is taken, the server never tells the source to respawn
  unless the target later confirms it never started the session (or stopped it).
- **Lost ack.** Say the target went offline or its ack was lost after the grant was taken. The
  move then shows **"Moved? — unknown"**, with the source session stopped (not removed) and
  both places named. When the target comes back, it reports what it did and the move finishes or
  aborts on its own. The owner can also pick a side by hand: resume here, or resume there.
- **Durable records.** Both agents keep a move record on disk (`moves/<move id>.json` under
  the agent home). The in-memory session lock is rebuilt from it at agent start, so an agent
  restarted mid-move (crash, sleep, self-update) carries on or aborts cleanly. A session is
  never left stopped and forgotten.
- **Self-update** waits while the agent has a move in progress, with the same deferral it
  already uses for busy sessions.
- **Packs are stored durably** on the server. They don't use the view uploads store (that one
  is view → machine, 1 hour, in memory). Packs get their own machine → machine store on disk,
  so a server restart resumes the transfer. A server-wide cap (default 1 GiB of packs held at
  once) refuses new moves when full. Packs are deleted on unpack or after 24 hours.

### Bulk move

`POST /fleet/v1/machines/{name}/move-all {"to": "@remote", "force": false}`, plus `pooltime
fleet move --all laptop @remote` and an action in the view and app. The server moves sessions
up to 2 at once, each placed separately, so `@remote` spreads them by
load. Idle sessions are included, and so are scheduled ones (see below).

Busy sessions *(my call)*: a bulk move sends the wind-down message to **every** busy session
at once at the start, rather than two at a time. That way the waits overlap and the whole bulk
move takes about one wind-down limit (10 minutes), not one per session. A session still busy
at the limit is reported as **skipped (busy)** and left running, untouched. `force` stops them
instead. It reports per session: moved, failed with why, or skipped as busy.

Scheduled sessions *(my call, depends on the spike)*: if Claude Code brings a session's
schedule back on resume, nothing more is needed. If it doesn't, the resume note tells Claude to
re-create its schedule. After the resume, the agent checks (with the existing `session_cron`
detection) that a schedule exists again, and if not flags the session as
**"schedule not restored"** in the view and app. It never fails silently.

### Where it appears

- **View (TUI):** a "Move to…" action on a session (key to be picked by the builder, shown in
  the hint row), with a picker listing `@remote`, `@local` and each online machine with its
  load line. The row shows the move's step while it runs and the error if it fails. `@remote`
  / `@local` in new-session prompts.
- **App:** the same action in the session menu; the step shown on the session; a push when a
  move finishes or fails (existing push plumbing).
- **CLI:** `pooltime fleet move <session> <target>` and `--all <machine> <target>` (admin or
  view token).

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
  profile) is carried only where it is keyed by session id and found by the spike. Anything
  else starts fresh.
- MCP servers, plugins and settings come from the target's own profile (already kept in step by
  fleet config sync).
- A session whose folder is outside any git checkout can't be moved (step 5).

## Testing

- Unit: pack contents (WIP commit via a temporary index, bundle excludes fetched commits, local
  file selection and caps, build folders excluded), unpack into a new worktree with an existing
  checkout untouched, step state machine on the server (each failure point → expected end
  state), `@remote` / `@local` parsing and resolution, bulk scheduling.
- Integration with fake `claude` and two agents in temp dirs (no network): a full move, a
  move failing at each step, a server restart mid-move.
- Manual: laptop → mini over LAN and over VPN, mini → laptop, mini → mini. Done on the sandbox
  mini setup, never the live profiles until the owner OKs it.

## Left to the builder

The spike in step 8. The exact command split and the server's move-state storage. The
wind-down message wording and timeout. The local-file pattern list. Keys in the TUI. The
default for `location`.
