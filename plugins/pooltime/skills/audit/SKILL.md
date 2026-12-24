---
name: audit
description: Audit this project's Claude Code setup (CLAUDE.md, AGENTS.md, .claude/ files, .mcp.json, project memory) against the pooltime fleet rule, and clean up what assumes one machine, relies on secrets on disk, wastes the machine, keeps files outside the worktree or uses memory as a status log. Asks before it moves or deletes anything.
argument-hint: "[report]"
disable-model-invocation: true
---

Mode: `$ARGUMENTS` (`report`: report only; empty: report, then fix; anything else: a scope or an
extra instruction; confirm what you take it to mean before fixing).

The goal: from now on nothing this project makes lives outside its worktrees. A move carries the
worktree and the conversation, nothing else, and the next machine may run another OS.

Nothing is moved, deleted, uploaded (committed, attached to a PR or issue, copied to storage) or
added to Bitwarden until the user said yes to it in step 4. Edits to instruction files in your
worktree, and their PR, need no yes.

## 1. Baseline

Find the profile folder with `echo "${CLAUDE_CONFIG_DIR:-$HOME/.claude}"` and read its
`rules/pooltime-fleet.md`, its other `rules/` files and its `CLAUDE.md`. The fleet rule is the
model the project must fit (the user's copy, even if they edited it). Without it, say so and stop.

## 2. Gather (read only)

- **Repo:** `CLAUDE.md` (also in subfolders), `CLAUDE.local.md`, `AGENTS.md`, `.mcp.json`,
  `.claude/` (`rules/`, `agents/`, `skills/`, `commands/`, `settings.json` and
  `settings.local.json` hooks, and the scripts they name). Skip `.claude/worktrees/`,
  `node_modules` and build output. Check the repo's visibility (`gh repo view --json visibility`).
- **Memory:** `<profile>/projects/<slug>/memory/`, with the slug from
  `dirname "$(git rev-parse --path-format=absolute --git-common-dir)" | sed 's/[^A-Za-z0-9]/-/g'`.
  Read `MEMORY.md`, then every file, indexed or not.
  `pooltime agent doctor` lists memory folders whose project folder is gone (a moved repo, a
  removed worktree).
- **Secrets by reference only.** Find them in what the instructions and memory say. Don't open
  `.env` or key files, keystores, `~/.ssh` or the Keychain, and don't run `security` or `bw`; for a
  `.env`'s key names use
  `grep -oE '^[[:space:]]*(export[[:space:]]+)?[A-Za-z_][A-Za-z0-9_]*=' <file> | sed -E 's/^[[:space:]]*(export[[:space:]]+)?//; s/=$//'`.
  Never print a secret value.

## 3. Find

- **Secrets on disk:** instructions that rely on a `.env` or other local file, a keystore,
  `~/.ssh`, the Keychain, `bw unlock` written to a file, recipes that `source` an env file, tokens
  in `.mcp.json`. They belong in Bitwarden, used through `pooltime secrets run`.
- **One-machine assumptions:** absolute home paths, "on the laptop" or "on the Mac", a fixed
  device or emulator, the main checkout instead of the session's worktree, helper scripts outside
  the repo, emulators, simulators or browsers started with a window by default (they should run
  headless unless the user watches).
- **Files outside the worktree:** instructions, scripts, settings, hooks or memory that put scratch
  files, downloads, reports, tool output or state in `/tmp`, `$TMPDIR`, a job's `tmp` folder,
  `~/Downloads`, a folder of the project's own in the home folder (`~/.<project>/`,
  `~/.config/<project>/`) or loose in it, instead of the worktree's `.scratch/`; and such files on
  this machine now: the ones those name, entries in `/tmp`, `$TMPDIR` and `~/Downloads` named after
  the project, and `<name>.moved-<date>` copies of this project's folders that an older pooltime's
  move left. Never a whole shared folder
  (`/tmp` itself). Leave out temp files a script or test makes and removes itself (`mktemp` with a
  cleanup, sockets), and installed tools with their own config and caches (`~/.cargo`, `~/.gradle`,
  `~/.config/gh`): they belong to the machine and are reinstalled on another, never moved. List
  the rest by path, size and last change; don't open secret-looking ones.
- **Results the user can't open:** instructions, scripts, hooks or memory that hand over a file in
  a way the fleet rule's "Showing the user a file" rules out: copying it to their laptop or
  Desktop, `open`, a local server, a folder, a type neither viewer shows (an archive, an Office or
  design file), or a path without checking the file is there.
- **Waste on a shared machine:** instructions, scripts or agents that
  - start an emulator or simulator for each session, worktree or agent, or without looking for a
    running one first, where the project's tests could share one;
  - start an Android emulator without a window and without `-gpu host` on a Mac (it then draws on
    the processor and takes several cores), or don't stop what they start when they finish or fail;
  - poll or wait with no time limit (`while ! …; do sleep …; done`, `tail -f`, `log stream`);
  - give Gradle, Kotlin or another build daemon far more memory or workers than the project needs,
    or start one per worktree that never ends when idle.

  Say what each costs now, when the machine shows it (`ps`, `adb devices`,
  `xcrun simctl list devices booted`).
- **State with no lasting copy:** results, ledgers, databases or downloads that would be costly to
  remake and exist only on this disk, in `.scratch/` too.
- **Status in memory:** PR or branch states, "in flight", "next steps", dated progress logs,
  handoff dumps, "READ FIRST" snapshots, deploy histories. Status lives in the tracker and PRs.
- **Cruft:** duplicates (`*.from-*` copies), superseded or contradicting entries, guidance the
  fleet rule already gives, index lines that don't match their files.
- **Work only on this disk:** untracked reports, artifacts or notes in this session's worktree.

## 4. Report and agree

Show the findings grouped as above: file, a short quote (a secret by its key name only), the fix
in one line. With `report`, stop here.

Otherwise ask with the AskUserQuestion tool. Group the questions so there are few, but each must
stand alone: the user may see only the question, so name in it every path and what happens to it
(a long list: several questions). Without a yes, leave it as it is. Ask about:

- **every file outside the worktree:** which to move into `.scratch/` (say that it goes when the
  worktree does), which to save to lasting storage (and where), which to delete;
- **state with no lasting copy, and work only on this disk:** where each is saved, and whether that
  place is public;
- **every secret found on disk:** whether you should add it to pooltime secrets for them, and to
  which collection (`pooltime secrets list`); name the file and keys, never the values;
- memory files to remove or merge (they are archived first, step 5);
- filing issues or moving scripts into a public repo, deleting instead of archiving, changing
  user-level files, other sessions' worktrees, changing repo scripts or the repo's `.gitignore`,
  and removing guidance from repo files that teammates without pooltime may rely on.

Decide wording and other edits to instruction files yourself and say what you decided.

## 5. Fix (memory last)

- **Secrets the user said yes to:** add them for the user, never printing a value or reading one
  into the conversation. They approve Touch ID on their laptop, so not while they're away.
  - Keys of an env file on their laptop (`local` in `fleet_machines`), run there:
    `pooltime secrets add <collection> --env '<file>:NAME,...'`. It reads one line per key: ask
    the user first whether any value spans several lines, and leave those to them.
  - Anything else (a file on another machine, a key file, a value of several lines): never copy it
    between machines. List the file and names for the user to add in Bitwarden themselves.

  Read what `add` answers for each name; it exits 1 when it left any out, after adding the rest.
  "added", or "already; left as it is" with nothing of a different value: it is there. "with a
  different value" means Bitwarden kept its old one, and "was not added" that an item of that name
  is in the way (it says why, and how to fix it in Bitwarden): the file may hold the only copy of
  the value, so leave it and tell the user what `add` said. "bytes long, over the ..." means it is
  too long for Bitwarden, and nothing in that command was added: run it again without that name,
  leave the file and tell the user. For the keys that are there,
  rewrite what used the file to `pooltime secrets run <collection> [--only NAME,...] -- <cmd>` and
  test that with a harmless read-only command, never a deploy (none: ask the user). Only once the
  key is confirmed there and works, ask whether to delete the copy on disk.
- **A secret value in memory, a repo file or git** also needs rotating: tell the user. Take it out
  of the file only once it is confirmed in Bitwarden, or the user says it is no longer needed;
  until then leave that file as it is, don't archive or commit it, and list it in step 6.
- **Secrets they said no to:** leave the file, and list the keys and where each is used.
- **Repo files:** in a worktree, fix the instruction files, and move helper scripts into the repo
  once scrubbed of home paths, hostnames and account names; commit, push, open a PR with a
  conventional title. Never commit gitignored files.
- **Follow-ups:** search the tracker first, then file what is worth keeping, without names,
  emails, paths or hosts.
- **Work only on this disk:** save it where the user agreed: a commit, its PR or issue, or storage
  the project already uses.
- **Files outside the worktree:** first stop new ones: point instructions, settings and scripts at
  the worktree's `.scratch/` (created with `mkdir -p .scratch && echo '*' > .scratch/.gitignore`);
  a repo script that writes there adds `/.scratch/` to the repo's `.gitignore`. A tool of the
  project's that keeps state in the home folder gets a setting or variable for its folder in
  `.scratch/<tool>/`; when worktrees share that state or it must outlive one, first set up saving
  it to and restoring it from lasting storage (next point), and check a restore. Clones of other
  repos stay outside (one inside the checkout blocks a move). Then do with each file what the user
  agreed: copy, check the copy, then remove the original. Leave alone, or ask again about, a file
  open in a process (`lsof <file>`), changed in the last day, or under a running session's job
  folder.
- **Results the user can't open:** rewrite them to leave the file in the worktree and link it by its
  full path, as the fleet rule says; have a script that makes many pictures also write one
  `html` page showing them.
- **Waste on a shared machine:** have the instructions name the project's one emulator or simulator,
  and its scripts use the running one, start it only when there is none, and stop it at the end
  only when they started it and no other session uses it (a test that needs a device of its own
  says why). Give every wait a limit. Stop nothing that runs now unless you started it: list it for
  the user. Lower a daemon's memory only after asking: the limit may be deliberate. A script that
  runs `xcrun simctl` with an emptied environment (`env -i`) passes on
  `SIMCTL_CHILD_CLAUDE_CODE_SESSION_ID`, which tells pooltime whose the simulator is.
- **State with no lasting copy:** give it a home the project already uses (git, its PR or issue,
  project storage) and have the instructions or the tool save to it periodically while it works,
  not only at the end, and say how to restore it: a session can be killed or its worktree deleted
  at any moment. No such storage: ask the user where.
- **Running sessions:** message this project's other sessions (`ListAgents`, then `SendMessage`):
  ask each to re-read `rules/pooltime-fleet.md` in its profile folder (it may have started before
  the rule changed); to keep every new file in its worktree's `.scratch/` from now on, and to show
  its user files only from the worktree, linked by full path, never copied to their laptop;
  to share the project's emulator or simulator, and stop those it started and no longer needs;
  to list the files it made outside its worktree; to ask its user (AskUserQuestion) before it
  moves or deletes any of them or saves them anywhere others can see; to save what couldn't be
  remade to lasting storage once agreed; and to reply with what it moved where and what it left.
  Include these limits: leave alone files open in a process or used by another session, and list
  secret files by path and key
  names only.
- **Memory:** copy each file you change or remove into `memory/archive/<YYYY-MM-DD>/` first
  (one still holding a secret value waits, above).
  Merge memory folders doctor listed with `pooltime agent share --adopt-memory <slug> <repo>`
  (default profile; merge by hand in another). Rewrite kept files to durable facts
  (decisions with their reason, preferences, gotchas, pointers to docs), dropping what the repo
  or the fleet rule already says. Re-read `MEMORY.md` just before rewriting it as a short grouped
  index, one line per file, with a first line saying `archive/` is history, not guidance.

## 6. Finish

Report what changed (files, PR, issues), what was archived and where, which files moved into
`.scratch/` or lasting storage, which secrets were added, what the other sessions replied, what
still lives or gets written outside a worktree and why, and what is left for the user (keys to add
or rotate, decisions they deferred).
