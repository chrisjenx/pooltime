# Session move v2: check first, move the worktree whole, verify before switching

Status: approved by the owner 12-20, after a design review (Fable, 12-20) whose answers are folded in below.
Built (12-21): 1a #239, 1b #243, 1c #249, 1d #251, the end-to-end tests #255, 3a `move_tree` #262, 3b git over
ssh #279, PR 4 removal #286 (v1.48.0). Replaces the code transport and checkout rules of
`2026-12-19-session-move-design.md`. `2026-12-20-move-dependencies.md` (memory, rules, state
folders, secrets from outside the checkout) is superseded since 2026-12-21: see the owner rules.

## Why

Owner, 2026-12-20: "I have a feeling we made it too complex and are missing steps that make it
reliable, IMO we should almost literally just be moving the worktree and the claude session to the
different box (minus large build files) … ask the project to clean build files and then we just
move everything over."

Live testing on 12-19/12-20 found nine move bugs, each fixed separately. A review (Fable, 12-20)
traced them to three causes:
- **The carry machinery:** the bundle cut, the WIP commit as the transport, and the selective
  ignored-file copy with its caps and modes. Bugs: modes lost, detached HEAD left out of the bundle,
  go-home and main-checkout edge cases.
- **No check before the source stops:** the target looks at nothing until the session is already
  stopped and packed. A target-side problem therefore always costs a wind-down and a restart.
- **Tests fake `claude`:** the driver tests use a shell-script `claude` that only learned each
  behaviour after it broke live (`claude rm` refusing a dirty worktree, the "blocked" label,
  stand-in pids).

## Goals

- **Moves the work tree whole.** The session finds everything it had: tracked, untracked and
  ignored files, minus build output. Nothing decides file by file what to carry.
- **Never stops a session for a move that can't succeed.** The target checks everything it can
  first.
- **Never switches over to a copy that isn't verified.**
- **Every failure note says what failed**, with the real error text.
- **Tested end to end** with real `claude` and real git.

Non-goals: changing the move-dependencies behaviour, the server-driven state machine or the
`@remote`/`@local` placement.

Anti-goals:
- WIP commits published to a shared remote when the fleet can carry them itself.
- Deleting anything the project needs, such as `.env` files or notes, in the name of cleaning.

## Decisions (owner, 12-20)

1. **Fable's four steps**, in order: pre-flight and verify; real end-to-end tests; rsync transport;
   then removal of the old machinery.
2. **Build output.** The wind-down asks the session to clean its build files with the project's own
   tool (`cargo clean`, `./gradlew clean`, …). The copy also excludes known build folders for node,
   go, rust, gradle/java, iOS/Xcode, python and similar, plus the project's own exclude list
   (`.pooltime/move` `-` lines). Long term, a per-project pooltime config (yaml-style) describes the
   project: build dirs, clean command, what to exclude.
3. **Git.** The target fetches the session's commits straight from the source machine's repo over
   `pooltime ssh` (`git fetch` through the fleet tunnel), into
   `refs/pooltime/incoming/<move>/`. If that fails, the fallback is the git remote: the source
   pushes a temporary branch (commits only; the WIP stays out of git) and the target fetches it,
   then the branch is deleted. The transport, the order and the branch name were settled later:
   see "Settled after review".
4. **A session on `main` whose target main is ahead** gets a same-name worktree at its own commit.
   It joins the target's main checkout only on a clean fast-forward. The merge added in PR 218 is
   dropped.

## The flow

1. **Check (new, the session still running).**
   - The source measures the work tree after excludes and runs today's refusals (`git.rs` `refuse`:
     rebase in progress and the like).
   - The target answers a new `move_check`: repo present or clonable; the destination path free or
     a same-name worktree possible; free disk at least the measured size plus a margin; git,
     `claude` and rsync versions; `pooltime ssh` back to the source works (else the remote
     fallback is possible); the move-dependencies plan.
   - Any refusal ends the move with the session untouched, and the session or CLI is told why.
   - `fleet_move --check` / `pooltime fleet move --check` runs only this step.
2. **Wind down**, as today. The message also asks the session to clean its build output. It then
   stops.
3. **Git.** The source keeps the moved ref (`refs/pooltime/moved/…`) as today; it is the undo. The
   target fetches the session's branch or HEAD (decision 3).
4. **Checkout on the target.**
   - The session's old checkout if it left one unchanged (go home).
   - Else the main checkout on a clean fast-forward (decision 4).
   - Else a worktree with the source's worktree name, `git worktree add` at the session's commit.
     The `-moved-<n>` suffix only on a name collision.
5. **rsync the work tree** over `pooltime ssh`, source folder to target folder, without `.git` and
   with the excludes. Modes are kept, retries are the same command, and there are no size caps (the
   check measured the size).
6. **Verify.**
   - The target computes its work-tree hash (today's `tree_now`: tracked, untracked and not-ignored
     files) and compares it with the source's, sent in the manifest.
   - It also compares the ignored files' list and sizes.
   - A mismatch aborts before the switch, with the difference named.
7. **Conversation, crons, dependencies:** as today, via the pack (small) or the same rsync.
8. **Switch and resume**, as today.
9. **Clean up on the source.** `git worktree remove` for a worktree the move verified, with
   `claude rm` only for the job record (no more fighting its dirty-worktree refusal). Bounded
   retries, then "kept, remove by hand" with the error text.
10. **After the resume (new):** the target confirms the session is listed once, on the target
    only, and both move records are closed. The inbound record stuck at "running" is fixed here.

## What goes, what stays

| Today | v2 |
|---|---|
| Bundle with the default-branch cut | Dropped. `git fetch` over `pooltime ssh`, remote fallback. Kept for old agents only. |
| WIP commit as the transport | Kept only as the verification hash and the source's moved ref. |
| Ignored-file selector, `+` rules, 5/50 MiB caps, mode handling | Dropped. rsync with excludes. |
| `.left/` copies on the source | Dropped: everything was copied and verified. |
| go_home | Kept for unchanged checkouts. A removed worktree is recreated at the same path. |
| adopt main + merge-on-ahead | Fast-forward only; else a same-name worktree. |
| `claude rm` removing the folder | `git worktree remove` after verification; `claude rm` for the job only. |
| Stand-in holds, crons, the server state machine | Kept. A `Checking` step is added before `WindingDown`. |
| Pack upload through the server | Kept for conversation files, dependencies and old agents. |

## Mixed versions

New steps are gated on agent capabilities (`move_check`, `move_rsync`). The server uses rsync only
when both agents advertise it, and the check only when the target does. Old agents get today's
path. Removal (step 4) waits until the fleet's minimum version has both.

## The four PRs

1. **Check and verify** on today's transport: `move_check`, the `Checking` step, `--check`, the
   target's tree-hash verification before the switch, error text in every failure note, bounded
   cleanup retries, the post-resume check. Also: the clean-build ask in the wind-down, and the
   main-ahead rule (decision 4).
2. **End-to-end tests:** a harness that runs two real agents with real `claude` and git on one
   machine (two profiles or two homes), driven through the server. The matrix: linked worktree,
   main checkout, detached HEAD, no upstream, dirty target main, target main ahead, repo missing on
   the target, a round trip home, a handover worded "wait for instructions". Run before each
   release (not in CI, which has no `claude`).
3. **rsync and git-over-ssh transport** behind `move_rsync`, with the remote fallback.
4. **Removal** of the bundle cut, the selector and its caps, `.left/`, the merge-on-ahead, and the
   `claude rm` folder handling, once the whole fleet is on PR 3's version.

## Settled after review (12-20)

The review found gaps; these are the builder's calls, settled here.

- **Build on PR 231's transport.** PR 231 already copies the move's files with rsync over fleet SSH:
  the source pushes into the target's inbox (`agent move-inbox`), and the server's pack is the
  fallback. v2 changes *what* is gathered (the whole work tree minus excludes, instead of the
  selector) and adds git over ssh. It doesn't add a second transport. `move_rsync` keeps its
  meaning. The whole-tree mode is a new capability, `move_tree`, next to `move_check`.
- **Direction.** Files: the source pushes, as in PR 231, under the existing trust check (the
  target takes shells from the source). Git: the target fetches from the source over the same
  link, so the check also confirms the source takes shells from the target. If it doesn't, the
  source pushes the pinned ref into the target's inbox repo instead.
- **Git details.**
  - An ssh URL with `GIT_SSH_COMMAND` using the move's own ssh config, as in PR 231. Never
    `ext::`.
  - The source always writes a pinned ref `refs/pooltime/moving/<sid>/<move>`, even when the tree
    is clean.
  - The target fetches only that ref and the session's branch, with an explicit refspec and
    `--no-tags`.
- **Remote fallback.**
  - The branch is `pooltime/move/<move-id>`, never the session id, because the repo may be public.
  - The check proves push access with `push --dry-run` before the session stops.
  - No push when HEAD is already on the remote. Pushes use `--no-verify`.
  - The target deletes the branch after a verified fetch. Agents sweep stale `pooltime/move/*`
    branches on start and on abort.
- **A session on `main` with the target's main ahead:** folder `.claude/worktrees/<branch>`
  (`main`), branch `main-moved-<n>` (today's `pick_branch`), upstream kept.
- **No ssh:** a `[shell] enabled = false` agent still moves. The pack carries the same whole-tree
  file list, with the same verify. The pack stays permanently; PR 4 removes only the selector.
- **Excludes** (build output, plus secrets per the owner rules below) apply only to git-ignored paths. A tracked or WIP file under `build/` is always
  copied. `.git` is excluded when anchored (`/.git`). A nested repo or a submodule's `.git` file
  is refused by the check (as today: nested checkouts). Links are listed, not copied (see the owner rules below).
- **Existing checkouts** (go home, fast-forward): git first, then the copy. No `--delete`. An
  overwritten ignored file is backed up (`--backup-dir` into the move's folder), so undo restores
  it.
- **Verify.**
  - The source sends its path list and the tree hash of those paths.
  - The target hashes the same list, so local excludes, autocrlf and LFS settings can't change the
    set.
  - Ignored files: the source's set must be present, with sizes matching; equality is not
    required.
  - A mismatch in a shared main checkout re-captures once before failing.
- **Abort and undo.**
  - The clean step can't be undone: the wind-down asks the session to run the project's clean,
    never `git clean -x`, and a cancel note says the build output is gone.
  - Abort deletes the incoming refs, the fallback branch and a new worktree (`remove --force`).
  - Source cleanup re-checks the tree against the captured hash, then `git worktree remove
    --force`.
- **Step 10:** the target closes its inbound record; the source's record closes at its cleanup
  (the source may be asleep).
- **Failure text:** notes visible to the server name no paths, as in PR 231. The session's own
  note and the agent log carry the detail.
- **Mixed versions:** `--check` against an old server or target says "needs a newer pooltime" and
  does not pass. PR 1's verify needs no protocol change: the expected tree is the bundled WIP
  commit's.
- **Trust:** the agent's own ssh isn't bound by the Claude guard rules. Ids and paths are
  validated on both ends, as in PR 231.

### Owner rules from the move-dependencies work (still binding)

- **Secrets never travel in the transfer.** They go only through Bitwarden Deploy. The whole-tree
  gather therefore excludes files that `moves/secrets.rs` classifies as secrets or credentials (`.env*`,
  keys, credential markers). Those are listed, and are restored from Deploy as today.
- **When in doubt, a file stays on the source and is listed** (fail closed). A symlink in the tree
  is not copied: it is listed, because the inbox refuses links.
- **Superseded 2026-12-21:** "moves carry everything the session uses", home state folders too.
  A move carries only the work tree, the conversation and its schedules: what a session uses
  elsewhere is an endless list to maintain, and often one machine's own.
- **The inbox checks** (no symlinks, name rules, counts, size) apply to the whole-tree gather too.

### PRs, re-cut

- **1a.** `move_check`, the `Checking` step, `--check`. The check enforces today's caps and
  refusals up front and returns typed findings, so later checks need no protocol change.
- **1b.** Verify before the switch (WIP tree), the error text in notes, bounded cleanup retries,
  closing the inbound record.
- **1c.** The main-ahead rule: drop merge-on-ahead and `Home.ahead_ok`.
- **1d.** (Superseded 2026-12-21, removed: no home folder is carried.) Stale home folders on the source (from a live report, 12-21: a session started on the old
  machine would use an outdated state folder, such as a crawl's politeness ledger). Rule agreed
  with the move-dependencies owner:

  - The source copy of a carried home folder is never deleted at move time.
  - Once the target has confirmed the restore, and no other session on the source machine (in
    any profile) uses that folder, it is renamed to `<dir>.moved-<YYYYMMDD>`. A
    `.pooltime-moved` marker says where it went and when.
  - If another session uses it, the folder stays in place and gets only the marker.
  - Renamed copies are cleaned up after 14 days, like the transferred and superseded folders.
  - The source's note says what was renamed.

  Also: the shared fleet rule (#235) says that files outside the worktree come with a move only
  as the move's note lists, and everything else stays on the old machine.
- **2.** The end-to-end harness.
- **3.** `move_tree`: the whole-tree gather, the clean ask, git over ssh with the remote fallback,
  home records for Claude-made worktrees (so a removed one is recreated), `git worktree remove`
  cleanup, and the size, rsync and ssh-back checks.
- **4.** Removal of the selector, its caps and `.left/` once the fleet has `move_tree`.

## Left to the builder

The exact exclude list per ecosystem; how the end-to-end harness gets two `claude` profiles on one
machine; the rsync flags (`-a` into a fresh folder, `--partial`; no `--delete`, see "Settled after review"); the check's disk margin.

## Open

- Each rsync runs as an agent-to-agent `pooltime ssh` session. The fleet's guard rules for remote
  commands must allow the agent's own transfer, and only that.
