# A moved session takes what it depends on outside its checkout

Status: built. Extends `2026-12-19-session-move-design.md`; secrets per
`docs/specs/2026-12-19-deploy-secrets.md`.

## Why

The owner, 2026-12-20: "When I call pooltime move, I shouldn't have to ask it. The agent shouldn't
have to know. Everything should move over for it without it asking or knowing. It should just work
without any additional interactions." A moved session had to ask for a manual handover: copying a
state folder and keys by hand.

The case that must work: a session in a repo's main checkout depends on

- a state folder outside the repo, `~/.<project-state>/` (results, caches, logs, small tools, ~41
  MB), used through shell commands that name its paths;
- in it, a 64-byte signing key (mode 600) that the repo's own tool reads, so the transcript never
  shows it being read;
- three keys of a shared env file in home (`~/.<infra>.env`, many unrelated keys) that its commands
  `source` or read;
- its project memory (`projects/<slug>/memory/`) and the profile's `rules/`;
- a built tool at a repo-relative path (git-ignored build output), and a JDK, python3 and rsync.

## Decisions

1. **Target by load.** `pooltime fleet move <session>` with no target, `fleet_move` without `to`,
   and the route with `to` empty or missing all let the server's placement pick, exactly as for a
   new session (least loaded, the session's profile served, the `move` capability, never its own
   machine). `@remote` / `@local` were already placement among tagged machines.
2. **Project memory and rules.** Config sync carries `rules/` (a default `[share] dirs` entry) and
   the memory of the repos it knows, but only when `[share]` is on, which is off by default. So
   the move always carries both, merged: a file missing on the target is written, an equal one is
   left, one older there is replaced (the old copy kept, see 6), one newer there is kept. With
   sync on and the files in step this changes nothing. Memory is looked for under the slugs of the
   repo's main checkout, the checkout and the session's folder (newest copy of each file wins) and
   written under the slug of the target's main checkout for the repo, where Claude Code reads it.
3. **Outside-repo state.** Found at the move from the transcript's tool inputs: Read, Write, Edit,
   NotebookEdit, Glob and Grep paths, and the path words of Bash commands (`~/`, `$HOME/`,
   absolute, or relative with a `/`, read against the row's `cwd` and any `cd` before it in the
   same command; a glob is cut at its folder). Each path in home rolls up to its folder directly
   in home; under `~/.config`, `~/.local/share` and `~/.local/state` one level deeper. Only hidden
   folders are carried (a non-hidden one such as `~/Documents` is reported, never carried: they
   are the owner's data containers). Never carried: other repos (a `.git` on the way), `~/.claude*`,
   `~/.pooltime`, `~/.codex`, credential folders, `~/Library`, caches, package managers and
   toolchains (a fixed list: `~/.cache`, `~/.cargo`, `~/.rustup`, `~/.gradle`, `~/.m2`, `~/.npm`,
   `~/.nvm`, `~/.pyenv`, `~/.sdkman`, …), editors and shells, logins under `~/.config` (`gh`,
   `gcloud`, `op`, Bitwarden, pooltime, …), and anything `files::sensitive` matches. Inside a
   carried folder, `node_modules`, `.venv`, `venv`, `__pycache__`, `.git` and nested checkouts are
   left, links are reported. Files keep their modes (less group/other write) and modification
   times. Cap: **1 GiB** in all before compression, refused before the session is told anything
   (and at packing); the pack's own 200 MiB server limit still applies after compression, and its
   error names "home folders" as a part. The source's folders are left exactly as they are, so the
   source keeps its copy, as `.left` does for ignored files.
4. **Secrets never travel as files.** A file in a carried folder is a secret when
   `files::sensitive` matches it or it is private (no group/other bits), unless it is empty, a
   `.lock` or a `.pid`. Env files the session sources or reads (by name `.env`, `*.env`, `.envrc`,
   `.env.*`, or a sourced file in a carried folder whose every line is `[export ]NAME=…`) are secrets too, wherever
   they are. Neither is ever packed (the pack refuses a sensitive path under `home/` on both ends).
   The source reads only the env file's **names**; the keys needed are the names that appear in
   the session's commands, the repo's tracked files (`git grep -w -F`) or the carried folders'
   small text files (machine variables like `PATH` excluded).
   - **Files** are restored at the same path, mode 0600, from the Deploy item named
     **`file:~/<home-relative path>`**: a Secure Note whose notes are the file's bytes in standard
     base64. Notes, not an attachment, because the fleet's read-only member reads notes in the same
     `bw list items` it already makes (no extra download step, nothing written to disk by `bw`).
     Cap 4 KiB of file (Bitwarden caps an encrypted note at 10,000 characters); a private file over
     it is left on the source and reported.
   - **Env files** are restored at the same path: missing, it is written with only the needed keys;
     present, only the needed keys it lacks are appended, in one block marked with the move's id,
     its other lines untouched; 0600 either way. A file sourced but with no key needed is made
     empty when missing, so `source` works.
   - A target that already has the file, or the keys, keeps its own and reads nothing.
   - Values go through `SecretSource::entries` (the `pooltime secrets run` path: creds only in
     `bw`'s environment, one unlock, locked on every path) and are held as `Secret` until written.
     They never reach a transcript, log, argv, the manifest or the server.
   - **Missing from Deploy:** the target checks first, before it clones or unpacks anything. When
     something is missing the unpack fails, so the move aborts before its commit and the session
     runs again on the source. The error lists the names (never values) and one command for the
     source machine: `pooltime secrets add Deploy --env '~/<file>:A,B' --file '~/<path>'`, after
     `export BW_SESSION="$(bw unlock --raw)"`. It uses the owner's own `bw` and data folder with
     the owner's `BW_SESSION` (never stored), refuses pooltime's private `bw` folder, reads every
     value first (nothing is added when one is missing), passes each item to `bw create item` as
     base64 JSON on **stdin**, never argv, discards what `bw` prints, and leaves items already
     there. Retrying the move then works. A target without a `pooltime secrets` login fails the
     same way, saying to run `pooltime secrets setup` there.
5. **Build output and toolchains** are not carried. Commands run by path from inside the checkout
   that git ignores are listed; the target names the ones missing in its worktree in the resume
   note, to rebuild. Toolchains come from command names (`java`, `gradle`, `./gradlew`, `mvn` →
   JDK; `python3`, `pip` → python3; `rsync`; `node`, `npm` → node) and from the files run (a `#!`
   interpreter, a JVM launcher script); the target checks `PATH` plus Homebrew, SDKMAN and
   `~/.local/bin`, treating macOS's `/usr/bin` stand-ins for `java` and `python3` as missing
   without a JDK or the command line tools, and reports what it lacks. Nothing is installed.
6. **Inside the existing move.** Detection runs at the start (to refuse an oversize folder before
   the wind-down) and again at packing. The pack gets `home/`, `memory/` and `rules/` entries and
   `manifest.deps` (paths and names only). The target merges and restores at the end of unpack,
   recording what it wrote in its move record; an abort removes what it made, puts replaced files
   back from `<agent folder>/moves/<id>.replaced/` (kept until the record is pruned, a week) and
   takes its block out of env files. The source's upload step says what goes; the resume note
   tells the session what came, what was restored (names), what stayed and what is missing.
   Nothing new is asked of the session or the owner.
7. **Compatibility.** A new agent capability `move_deps`. The server sets `deps` on `MoveStart`
   only when both ends list it; without it the source packs as before, so an older target never
   sees the new entries (an older source ignores the field).

## Limits

- Paths a tool reads without the transcript naming them (a config file the repo's tool opens by
  itself) are found only when they sit in a folder the session named.
- The env key heuristic needs the key's name to appear somewhere the source looks; a key read
  under a computed name is missed (the move then succeeds without it, and the note lists what was
  restored).
- One shared Deploy collection: secrets of different projects with the same file path or key
  name collide (the deploy-secrets spec's advice applies: a collection per project when needed).
- Linux targets can restore secrets (the reader is portable), but `pooltime secrets setup` is
  macOS-only today, so a Linux target has no login and refuses moves that need secrets.
