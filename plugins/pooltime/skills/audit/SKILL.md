---
name: audit
description: Audit this project's Claude Code setup (CLAUDE.md, AGENTS.md, .claude/ files, .mcp.json, project memory) against the pooltime fleet rule, and clean up what assumes one machine, relies on secrets on disk, keeps files outside the checkout or uses memory as a status log.
argument-hint: "[report]"
disable-model-invocation: true
---

Mode: `$ARGUMENTS` (`report`: report only; empty: report, then fix; anything else: a scope or an
extra instruction; confirm what you take it to mean before fixing).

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
- **Files outside the checkout:** instructions, scripts, settings or memory that put scratch
  files, downloads, reports or tool output in `/tmp`, `$TMPDIR`, a job's `tmp` folder,
  `~/Downloads` or loose in the home folder, for output meant to be read later, instead of the
  checkout's `.scratch/`; and such files on this machine now: the specific files and subfolders
  those name, and entries in `/tmp`, `$TMPDIR` and `~/Downloads` named after the project. Never a
  whole shared folder (`/tmp` itself). Not temp files a script or test makes and removes itself
  (`mktemp` with a cleanup, sockets), nor a tool's own state or config folder (`~/.<tool>/`): a
  move carries those. List them by path and size; don't open secret-looking ones.
- **Status in memory:** PR or branch states, "in flight", "next steps", dated progress logs,
  handoff dumps, "READ FIRST" snapshots, deploy histories. Status lives in the tracker and PRs.
- **Cruft:** duplicates (`*.from-*` copies), superseded or contradicting entries, guidance the
  fleet rule already gives, index lines that don't match their files.
- **Work only on this disk:** untracked reports, artifacts or notes in this session's worktree.

## 4. Report and agree

Show the findings grouped as above: file, a short quote (a secret by its key name only), the fix
in one line. With `report`, stop
here. Otherwise ask with the AskUserQuestion tool about what is the user's to decide: filing
issues or moving scripts into a public repo, deleting instead of archiving, changing user-level
files, other sessions' worktrees, deleting anything in `~/Downloads` or loose in the home folder
or otherwise outside the checkout that may matter to the user, changing repo scripts or the
repo's `.gitignore`, and removing guidance from repo files that teammates without
pooltime may rely on. Decide the rest yourself and say what you decided.

## 5. Fix (memory last)

- **Secret values** found in memory or repo files: remove them (never archive them), and tell
  the user to add the key to Bitwarden (`pooltime secrets add`) and rotate it. Rewrite the
  instructions to `pooltime secrets run <collection> [--only NAME,...] -- <cmd>`, and list the keys
  the user must add, with where each one is used today.
- **Repo files:** in a worktree, fix the instruction files, and move helper scripts into the repo
  once scrubbed of home paths, hostnames and account names; commit, push, open a PR with a
  conventional title. Never commit gitignored files.
- **Follow-ups:** search the tracker first, then file what is worth keeping, without names,
  emails, paths or hosts.
- **Work only on this disk:** commit it, attach it to its PR or issue, or move it to storage the
  project already uses.
- **Files outside the checkout:** point instructions at the checkout's `.scratch/` (created with
  `mkdir -p .scratch && echo '*' > .scratch/.gitignore`); a repo script that writes there adds
  `/.scratch/` to the repo's `.gitignore`. Clones of other repos stay outside (a checkout inside
  the checkout blocks a move). Each file found: still needed goes into its session's `.scratch/`;
  worth keeping goes where it lasts (git, its PR or issue, project storage; a fact worth knowing
  into memory); a secret is listed by path and key names only, for the user to add to Bitwarden
  (`pooltime secrets add`), and its copy deleted only once they confirm it is there; the rest is
  deleted, once the user agreed (step 4) where it may matter to them. Leave alone, or ask about, a file open in a process (`lsof`), changed in the last day,
  or under a running session's job folder.
- **Running sessions:** message this project's other sessions (`ListAgents`, then `SendMessage`):
  ask each to move the scratch files it made outside its checkout into its `.scratch/`, put what
  is worth keeping where it lasts, delete only what it made and no longer needs, and reply with
  what it moved where and what it left. Include these limits in the message: leave alone files
  open in a process or used by another session; list secret files by path and key names only and
  keep them until the user confirms they are in Bitwarden; ask the user (AskUserQuestion) before
  deleting anything else that may matter to them.
- **Memory:** copy each file you change or remove into `memory/archive/<YYYY-MM-DD>/` first,
  with any secret value already taken out.
  Merge memory folders doctor listed with `pooltime agent share --adopt-memory <slug> <repo>`
  (default profile; merge by hand in another). Rewrite kept files to durable facts
  (decisions with their reason, preferences, gotchas, pointers to docs), dropping what the repo
  or the fleet rule already says. Re-read `MEMORY.md` just before rewriting it as a short grouped
  index, one line per file, with a first line saying `archive/` is history, not guidance.

## 6. Finish

Report what changed (files, PR, issues), what was archived and where, which files moved out of
`/tmp` and the home folder and where to, what the other sessions replied, and what is left for the
user (keys to add or rotate, decisions they deferred).
