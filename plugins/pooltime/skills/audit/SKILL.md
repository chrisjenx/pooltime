---
name: audit
description: Audit this project's Claude Code setup (CLAUDE.md, AGENTS.md, .claude/ rules, agents and hooks, project memory) against the pooltime fleet rule, and clean up what assumes one machine, keeps secrets on disk or uses memory as a status log.
argument-hint: "[report]"
disable-model-invocation: true
---

Audit this project so its sessions understand their setup: any fleet machine, temporary checkouts,
keys from `pooltime secrets`, lasting work in git, the issue tracker or project memory.
`$ARGUMENTS` is `report` to only report; anything else (or nothing) means report, then fix.

## 1. Read the baseline

Read the profile's `rules/pooltime-fleet.md` (in `${CLAUDE_CONFIG_DIR:-~/.claude}`) and any other
user rules there. That is the model the project must fit; don't repeat it in the project's files.

## 2. Gather (read only)

- The repo's instruction files: `CLAUDE.md`, `AGENTS.md`, `.claude/rules/`, `.claude/agents/`,
  `.claude/skills/`, `.claude/settings.json` (hooks), and the scripts they name. Skip
  `.claude/worktrees/`, `node_modules` and build output.
- The project memory: `projects/<slug>/memory/` in the profile, where `<slug>` is the main
  checkout's path with `/` and `.` turned into `-`. Worktree slugs of the same repo
  (`…--claude-worktrees-…`) can hold memory too; read them all. Read `MEMORY.md` first, then every
  file it points to and every file it doesn't.
- Never print a secret value you come across; name the file and the key only.

## 3. Find

- **Secrets on disk:** keys kept in `.env` or other local files, `~/.android`, `~/.ssh`, the
  Keychain, `bw unlock` output written to a file, recipes that `source` an env file. They belong
  in Bitwarden, used through `pooltime secrets run`.
- **One-machine assumptions:** absolute home paths (`/Users/<name>`, `/home/<name>`), "on the
  laptop" or "on the Mac", a fixed emulator, device or AVD, `~/Downloads`, `/tmp`, Claude job tmp
  dirs, the main checkout instead of the session's worktree, helper scripts that live outside the
  repo; emulators, simulators or browsers started with a window by default (they should run
  headless unless the user is watching).
- **Status in memory:** PR or branch states, "in flight", "next steps", dated progress logs,
  handoff dumps, "READ FIRST" snapshots, deploy histories. Status lives in the issue tracker and
  PRs.
- **Cruft:** duplicates (`*.from-*` copies), superseded or contradicting entries, guidance the
  fleet rule already gives, an index line that no longer matches its file.
- **Work that would be lost:** untracked scratch in worktrees, reports or artifacts that exist
  only on this disk.

## 4. Report and agree

Show the findings grouped as above: file, a short quote, the fix in one line. With `report`, stop
here. Otherwise ask with the AskUserQuestion tool only about what is the user's to decide: filing
issues in a public tracker, deleting rather than archiving, changing user-level settings or rules,
anything touching another profile. Decide the rest yourself and say what you decided.

## 5. Fix

- **Memory:** first copy every file you change or remove into `memory/archive/<YYYY-MM-DD>/`.
  Rewrite each kept file to durable facts (decisions with their reason, preferences, gotchas,
  pointers to docs); remove duplicates and what the repo or the fleet rule already says. Rewrite
  `MEMORY.md` as a short grouped index, one line per file.
- **Status and follow-ups:** file each open follow-up worth keeping in the project's tracker,
  then drop it from memory.
- **Secrets:** never move or read them yourself. Rewrite the instructions to
  `pooltime secrets run <collection> [--only NAME,...] -- <cmd>`, and list the keys the user must add
  from their own machine (`pooltime secrets add`), with the files where each one sits today.
- **Repo files:** in a worktree, fix the instruction files and move helper scripts into the repo;
  commit, push and open a PR with a conventional title.
- **Lost work:** commit it, attach it to its PR or issue, or move it to storage the project
  already uses.

## 6. Finish

Report what changed (files, PR, issues filed), what was archived and where, and what is left for
the user (keys to add, decisions they deferred).
