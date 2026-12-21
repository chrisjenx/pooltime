# A moved session takes what it depends on outside its checkout

> **Superseded 2026-12-21.** A move carries only the work tree, the conversation and its schedules.
> What a session uses elsewhere is an endless list to maintain, and often one machine's own.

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
   machine), with two differences: a machine that can clone the repo counts, as it does for a named
   target, and machines with `move_deps` are tried first. `@remote` / `@local` were already
   placement among tagged machines.
2. **Project memory and rules.** Config sync carries `rules/` (a default `[share] dirs` entry) and
   the memory of the repos it knows, but only when `[share]` is on, which is off by default. So
   the move always carries both, merged so that **neither side loses an entry** (review, 12-20):
   a file missing on the target is written, an equal one left, and one that differs is never
   replaced. A memory file's incoming copy is written beside it as
   `<name>.from-<source machine>.md` (`-2`, … only for the session's other different copies of
   it, from other slugs), one per machine and copy, updated by a later move; a line pointing at
   it is appended to the target's `MEMORY.md`. A rule's incoming copy goes to
   `rules.from-<source machine>/` in the profile folder, outside `rules/`, which Claude Code loads
   recursively, so only the target's rules apply (re-review, 12-20); the note says where.
   `MEMORY.md` itself only gets the source's lines it lacks appended. With sync on and the files
   in step this changes nothing. Memory is looked for under the slugs of the repo's main checkout,
   the checkout and the session's folder; every different copy of a file goes (packed as
   `memory/<n>/<file>`), and all are written under the slug of the target's main checkout for the
   repo, where Claude Code reads it. Sensitive files are never carried from memory or rules.
3. **Outside-repo state.** Found at the move from the transcript's tool inputs: Read, Write, Edit,
   NotebookEdit, Glob and Grep paths, and the path words of Bash commands (`~/`, `$HOME/`,
   absolute, or relative with a `/`, read against the row's `cwd` and any `cd` before it in the
   same command; a glob is cut at its folder). Each path in home rolls up to its folder directly
   in home; under `~/.config`, `~/.local/share` and `~/.local/state` one level deeper. Only hidden
   folders are carried (a non-hidden one such as `~/Documents` is reported, never carried: they
   are the owner's data containers). Never carried: other repos (a `.git` on the way), `~/.claude*`
   and any profile folder the agent serves, `~/.pooltime`, `~/.codex`, credential folders,
   `~/Library` (so `LaunchAgents` too), the trash, caches, package managers, toolchains and their
   data (a fixed list: `~/.cache`, `~/.cargo`, `~/.rustup`, `~/.gradle`, `~/.m2`, `~/.npm`,
   `~/.nvm`, `~/.pyenv`, `~/.sdkman`, `~/.conda`, `~/.ghcup`, `~/.julia`, `~/.ollama`,
   `~/.local/share/uv`, …), virtual machines (`~/.minikube`, `~/.vagrant.d`, `~/.wine`, `~/.var`),
   editors, shells and browsers (`~/.zsh`, `~/.config/fish`, `~/.config/nvim`, `~/.vscode`,
   `~/.cursor`, `~/.mozilla`, `~/.config/google-chrome`, …), what starts at login
   (`~/.config/autostart`, `~/.config/systemd`), logins under `~/.config` (`gh`, `gcloud`, `op`,
   Bitwarden, pooltime, …), and anything `files::sensitive` matches. Inside a
   carried folder, `node_modules`, `.venv`, `venv`, `__pycache__`, `.git` and nested checkouts are
   left, links are reported. Files keep their modes (less group/other write) and modification
   times. Caps: **1 GiB** in all before compression, and the pack must fit the server's 200 MiB
   limit compressed. A folder over either is **left out with a note, never refusing the move**
   (review, 12-20): before the wind-down the biggest folders are dropped until the rest is under
   1 GiB, then their compressed size is measured (zstd at the pack's level) against what is left
   of 200 MiB after the conversation and a 16 MiB margin, and the biggest compressed ones dropped
   until they fit; the list is kept on the move record. If the pack still comes out over the
   limit, the biggest remaining folder is dropped and it is made again. A folder left out keeps
   its secrets and env files (restored from Deploy, they cost the pack nothing): the manifest
   lists it in `secret_folders`, where the target writes only secrets. The source's folders are
   left exactly as they are, so the source keeps its copy, as `.left` does for ignored files.
   On the target, a home file is written only inside a folder the manifest lists (and in no
   profile folder there).
4. **Secrets never travel as files.** Re-review (12-20): a "private + key-like name" rule alone
   packed tools' logins with plain names (`~/.config/sops/age/keys.txt`, `doctl/config.yaml`,
   `~/.fly/config.yml`, an `auth.json`, a `cookies.txt`); a third review (12-20) found bare
   name substrings too wide (`hotkeys.json`, `author.txt` became required secrets) and readable
   files skipping the checks. A file in a carried folder is:
   - a **secret** (restored from Deploy, required) when `files::sensitive` matches it, or it is
     private (no group or other access, `mode & 0o077 == 0`) and either its first 4 KiB hold key
     material (`-----BEGIN `, `AGE-SECRET-KEY-`, `PuTTY-User-Key-File`, `"private_key"`,
     `"refresh_token"`, `"access_token"`) or its name is a key's by whole word parts or
     extension (`*.key`, `*_key`, `*-key`, `api_key`, `apikey`, `*.pem`, `*.p12`, `*.pfx`,
     `*.seal`, `*.jks`, `*.keystore`, `*.gpg`, `*.asc`, `*.age`, `*.kdbx`, `id_*`, or a part
     `token`, `secret`, `credential`, `password`, `passwd`, `signing`, plurals too) **and** it
     looks like a key: bytes that are not text, or one word of 16 to 1024 key characters, at
     most 64 KiB (this keeps a raw signing key with no PEM armour a secret);
   - **left** (neither packed nor required, listed in the note as a private file left on the
     source) when the name or content check hits but it is not that: readable by others, or
     named like a key without looking like one; when it is private and not data; or when it is
     private data holding a credential anywhere in it (`-----BEGIN `, `PRIVATE KEY`,
     `AGE-SECRET-KEY-`, `Bearer `, `ghp_`, `github_pat_`, `xoxb-`, `xoxp-`, `AKIA`,
     `"refresh_token"`);
   - **data**, carried with its mode, otherwise: readable by others, or private and looking like
     data (SQLite's header, `.db`, `.sqlite`, `.log`, `.jsonl`, `.ndjson`, `.csv`, `.parquet`,
     empty, or over 64 KiB).

   The folders of tools' logins are never carried: `sops`, `age`, `glab-cli`, `doctl`, `railway`,
   `wrangler`, `fly`, `netlify`, `heroku`, `stripe`, `kaggle`, `turborepo` (under `~/.config` and
   as `~/.<tool>`). Env files the session sources or reads (by name `.env`, `*.env`, `.envrc`,
   `.env.*`, or a sourced file in a carried folder whose every line is `[export ]NAME=…`) are secrets too, wherever
   they are. Neither is ever packed (the pack refuses a sensitive path under `home/` on both ends).
   The source reads only the env file's **names**; the keys needed are the names that appear in
   the session's commands, the repo's tracked files (`git grep -w -F`) or the carried folders'
   small text files (machine variables like `PATH` excluded).
   - **Files** are restored at the same path, mode 0600, from the Deploy item named
     **`file:~/<home-relative path>`**: a Secure Note whose notes are the file's bytes in standard
     base64. Notes, not an attachment, because the fleet's read-only member reads notes in the same
     `bw list items` it already makes (no extra download step, nothing written to disk by `bw`).
     Cap **2 KiB** of file: Bitwarden caps an encrypted note at about 10,000 characters, and base64
     plus encryption (base64 again, with its header) must fit. A secret file over it is left on
     the source and listed in the note as "too big for a secret", never silently.
   - **Env files** are restored at the same path: missing, it is written with only the needed keys;
     present, only the needed keys it lacks are appended, in one block marked with the move's id,
     its other lines untouched; 0600 either way. A file sourced but with no key needed is made
     empty when missing, so `source` works. An env file there that is a link (stow, chezmoi) is
     followed when its real file is in the home folder and in no never-carried place or profile,
     and the keys merged into that file; any other link, or a place a move never writes, leaves
     the keys out with a line in the note, never failing the move. Key names must be variable
     names.
   - **Deploy collisions.** When the source can read Deploy (it has a `pooltime secrets` login),
     it compares the values of the keys the session uses with Deploy's, by SHA-256 of the trimmed
     value in memory (as `secrets add` does), and puts only the names that differ in the
     manifest; the target's note names those it restored. This runs before the wind-down, never
     waits for another `bw` user, and gives up after 20 seconds, so a stopped session never waits
     on Bitwarden. Not read (no login, busy, an error) or too slow: the note says the keys were
     not compared.
     `pooltime secrets add` does the same for a name already in the collection and says so by
     name.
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
6. **Inside the existing move.** Detection runs at the start (to fit the folders to the caps
   before the wind-down) and again at packing. The pack gets `home/`, `memory/` and `rules/`
   entries and `manifest.deps` (paths and names only). The target merges and restores at the end
   of unpack. **Every change is journaled before it is made** (`<agent folder>/moves/<id>.deps.journal`,
   one synced JSON line each: a folder made, a file made, a file replaced with where its old copy
   is, an env file merged with its mode before, lines appended with the length before and the
   lines); no value is ever in it. Every write goes through a fixed temporary name beside its file
   (`.<name>.pooltime-move`, synced before the rename), so an undo or the next try removes one a
   crash left. An abort tells the restore (a blocking task the abort can't cancel) to stop
   before its next file and waits for it, then undoes the journal last change first: files and
   empty folders it made go, replaced files come back from `<id>.replaced/` with their own mode
   and time, the env block and the line end it added come out and the file's mode comes back,
   its appended lines come out (and only them). When a replaced file can't go back, the journal
   and the old copies are kept. The lock an abort waits on is per move. A restart in the middle undoes the journal before the secrets are
   checked again, so a second try restores everything again. The source's upload step says what
   goes; the resume note tells the session what came, what was restored (names), what stayed (all
   of it, not a sample) and what is missing. Nothing new is asked of the session or the owner.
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
