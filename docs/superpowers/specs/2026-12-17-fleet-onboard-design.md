# Fleet onboarding in one command: design

Date: 2026-12-17. Status: implemented on `feat/fleet-onboard`.

## Goal

Turn a fresh Mac (or Linux box) into a fleet agent with one line, and keep running with the laptop
off. Only the pool has to stay available; nothing set up depends on the machine that started it.

## Shape

One setup script, two triggers.

- **Server.** `pooltime server add-machine NAME [--role heavy|light] [--capacity N]
  [--repo NAME=GIT_URL]… [--profile DIR] [--gui] [--ssh TARGET]` mints a machine join code and
  stores the options with it. It prints the code on stdout and a one-liner on stderr:
  `{ curl -fsSL[k --pinnedpubkey sha256//SPKI] https://HOST/fleet/v1/join/SECRET/install.sh || echo 'echo … >&2; exit 1'; } | sh`.
  A plain `curl … | sh` exits 0 having run nothing when the fetch fails (a spent code is a bare
  404); the `|| echo` turns that into a message and exit 1. The URL is the secret, so it shows in
  `curl`'s argv and shell history: it is printed with a leading space, and it works only until
  the machine joins (10 minutes at most).
- **Admin API.** `POST /fleet/v1/machines/join-code` (admin view tokens only) does the same over
  HTTP and answers `{name, url, code, expires_in, script_path, one_liner}`. `check: true` only
  validates and returns the URL. Rate limit: 10 codes per admin per 10 minutes (429 with
  `Retry-After`). Every call is logged without the code.
- **Laptop.** `pooltime fleet onboard [user@]host [--name] [--role] [--capacity] [--repo]…
  [--profile] [--gui] [--dry-run]` is a thin wrapper: check the server and SSH, mint a code via the
  API, fetch the script, upload it over `ssh -T` stdin into a `mktemp` 0600 file, run it with
  `ssh -t` (so `sudo` can ask on the terminal), delete it, then poll until the machine is online
  with its repos. `--dry-run` prints the script with `<join code>` in place of the code.

## Script route

`GET /fleet/v1/join/{secret}/install.sh` sits outside the version gate and needs no token: the
secret is the authorisation. It answers only for an unused, unexpired machine code that was minted
with a URL and trust; fetching does not redeem it. Anything else (malformed, unknown, view code,
used, revoked, expired) is a bare 404. Responses carry `cache-control: no-store`.

## The script

POSIX `sh`, `set -eu`, everything inside `main()` (so `curl | sh` does not feed the rest of the
script to a command reading stdin), idempotent, macOS and Linux. Options are single-quoted shell
variables in a header; the body is a fixed template (`src/fleet/setup/agent-setup.sh`) with
`install.sh` inlined.

1. Prerequisites: Command Line Tools (stop with `xcode-select --install` advice), git, curl, tar.
2. pooltime: `brew` if present (tap formula), else the release tarball via `install.sh` with the
   per-asset SHA-256 checked. Claude Code if missing. `gh`/`jq` with brew.
3. Join with `pooltime agent join --code-file -` (code on stdin, with `CLAUDE_CONFIG_DIR` set to the
   profile). Skipped if already joined under this name; stops if joined under another.
4. Configure: profile (default `~/.claude-personal`), clone repos, `agent set` with the absolute
   `claude` path (the launchd service has no login PATH), SSH target, role and capacity, then
   `agent trust --all`. Inference: if the profile's `settings.json` has no `ANTHROPIC_BASE_URL`,
   note "inference not configured: run `pooltime agent setup …`".
5. Service: LaunchDaemon (`--headless`, sudo) by default on macOS, LaunchAgent with `--gui` (needs
   a logged-in GUI session), systemd user unit plus linger on Linux. Reinstalled only when settings
   changed. Steps that need sudo run with `/dev/tty` as stdin, since under `curl … | sh` stdin is
   the pipe and pooltime only lets sudo prompt on a terminal.
   A stop after the join says how to finish without the spent code: the step's command by hand
   and `agent doctor`, or a new `add-machine` code, whose script skips the join.
6. `pooltime agent doctor`, then a list of what needs a human at the console.

The script never echoes the code or keys; a failed join's output is filtered for the code.

## Server state

- `join_codes` gains `url`, `trust` (fingerprint or `system`) and `setup` (JSON options).
- `join_hosts` records the host each machine joined through; `add-machine` warns when its URL is
  loopback or a host nobody joined through.
- `join.json` (0600) holds the default join URL and trust: `pooltime server join-url`.
- `pooltime server promote NAME` turns a view into an admin.

## Agent additions

`agent join --code-file FILE|-`, `agent trust` (sets `hasTrustDialogAccepted` in the profile's
`.claude.json`), `agent set --claude PATH`, `agent doctor` (server and token, claude, repos trusted,
inference, profile id) and `pooltime doctor` skipping pool checks on an agent-only machine.

## Profiles

A profile's id is its settings folder's name without leading dots. `fleet onboard` defaults the
remote profile to this shell's `CLAUDE_CONFIG_DIR` at the same place under the remote home, and
warns when no other machine serves that profile id.

## Left to a human

Remote Login (when not already over SSH), Energy settings (never sleep, restart after power
failure), FileVault or auto-login for a GUI agent, Xcode and its platforms, Android Studio,
`gh auth login`, and typing the `sudo` password once.

## Tests

No network. The script runs in a sandbox of stub commands under `/bin/sh` (fresh mac, re-run is a
no-op, resume after failure, missing CLT, bad then good checksum, Linux, GUI, joined under another
name, code never in logs). Header snapshot with `sh -n` under sh, bash and dash. Onboard runs
against a fake remote and fake API. Integration tests drive the in-process fleet server: admin
only, 401/403/400/429, single use, 404s, and real `curl` with the pinned key.
