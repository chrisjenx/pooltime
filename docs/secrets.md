# Deploy keys: `pooltime secrets`

A session on any fleet machine can run a deployment itself, with the keys it needs, with nobody
there and the laptop off. The keys stay in your Bitwarden vault: a separate "fleet" account in your
Bitwarden organization can read one collection, and each machine reads the keys from there when a
command needs them.

```sh
pooltime secrets run Deploy -- ./deploy.sh
```

> **macOS only.** Elsewhere, `pooltime secrets` says it needs macOS.

## Setup in Bitwarden (once)

1. In your Bitwarden organization (Families works), create a collection (Bitwarden now also calls
   them "shared folders") named `Deploy`. Each key is a **Login** item whose **name** is the
   environment variable, such as `PLAY_STORE_KEY`, and whose **password** is the value. An item may
   instead hold several keys as **custom fields** (text or hidden), each field's name being the
   variable.
2. Create a Bitwarden account for the fleet, such as `fleet@example.com`, and invite it to the
   organization with **read-only** access to `Deploy` only. It takes one seat.
3. Signed in to the web vault as that account, create its personal **API key** (Settings,
   Security, Keys): a `client_id` and a `client_secret`.

## On each machine

Install Bitwarden's CLI, then give pooltime the fleet account's login:

```sh
brew install bitwarden-cli
pooltime secrets setup
```

`setup` asks for the `client_id`, the `client_secret` and the fleet account's master password,
none of them shown as you type, and never on the command line. It saves them in a private file,
`~/.pooltime/secrets/creds`, starts `bw` afresh, then logs in, unlocks, syncs and lists the
collections the account can see:

```text
Saved the Bitwarden login in ~/.pooltime/secrets/creds.
The fleet account sees these collections:
  Deploy
```

- **Over SSH**, use `ssh -t mini-1 pooltime secrets setup` so there is a terminal to ask on.
  Without a terminal, `setup` refuses unless you pass `--stdin`, which reads exactly three lines:
  `client_id`, `client_secret`, master password. Only the line ending is taken off, and an empty
  line is refused.
- **If Bitwarden fails** (a wrong password, no network), `setup` prints the error and exits
  non-zero, but the login stays saved. Fix the cause, then check with `pooltime secrets list`, or
  run `pooltime secrets setup` again to change the login. Each `setup` empties `bw`'s state
  folder, so `bw` logs in again with the login just given (after a rotated API key, a changed
  password or a different fleet account).
- **Where things are.** The login is in `~/.pooltime/secrets/creds`, a JSON file (`client_id`,
  `client_secret`, `password`) with mode 0600 in a folder with mode 0700. It is written atomically
  (a new 0600 file, then renamed over the old one). pooltime refuses to read it when it is a
  symlink, isn't yours, or others can read it, and says how to fix that. pooltime runs `bw` with
  its own state folder, `~/.pooltime/secrets/bw` (mode 0700), so it never touches a `bw` login of
  yours. `bw` keeps its login state and the vault there, the vault encrypted, as it always does.
  pooltime writes no deploy key to disk. It refuses a symlink in place of `~/.pooltime`,
  `~/.pooltime/secrets` or the state folder, and never changes permissions through one. A save
  cut short (a crash between writing the new file and renaming it) can leave a temp copy of the
  login, `.creds.tmp-…`, in the folder; the next `setup`, `list` or `run` removes it.
- **One at a time.** Every use of `bw`'s state (`setup` emptying it, and each `list`, `run` or
  doctor check from unlock to lock) holds a lock, `~/.pooltime/secrets/bw.lock`. A second
  `pooltime secrets` command on the machine, such as two deploys at once, waits for the first to
  finish with Bitwarden (the command itself runs after the lock is let go), and gives up after
  60 seconds with `another pooltime secrets command is using Bitwarden on this machine`. A vault
  found unlocked (a run killed before it could lock) is locked again first.
- **Why a file, not the Keychain.** Fleet sessions on a mini run under the agent's launchd daemon,
  and there the login Keychain is locked ("User interaction is not allowed"), even while someone
  is logged in at the console. A file works with nobody there, the same way `gh` keeps its token
  on the minis.

## Commands

```sh
pooltime secrets list                    # the collections the fleet account can read
pooltime secrets list Deploy             # the key names in Deploy, one per line
pooltime secrets run Deploy -- ./deploy.sh --prod
pooltime secrets run Deploy --only PLAY_STORE_KEY,FLY_API_TOKEN -- make release
```

- `list` shows names only, never values.
- `run <collection> [--only NAME,…] -- <command…>` unlocks the vault, syncs, reads the
  collection, locks the vault again, then runs the command with the keys added to its
  environment. Everything after `--` is the command, so its own flags are never taken for
  pooltime's. `--only` gives the command just the keys named; naming one the collection doesn't
  have is an error. `run` passes on `SIGTERM` (and `SIGINT` when there is no terminal) to the
  command.
- `run` exits the way `env` does:

  | Exit code | Meaning |
  |---|---|
  | 125 | pooltime itself failed: no setup, a Bitwarden error, an unknown collection or key |
  | 126 | the command was found but couldn't be run (not executable) |
  | 127 | the command was not found |
  | other | the command's own exit code, or 128 plus the signal when a signal ended it |
- The command's stdout and stderr pass through a masker: each value, and its base64 and
  URL-encoded forms, shows as `<redacted:NAME>`. Values shorter than 4 characters are not masked
  (they would mangle the output); `run` names them on stderr first.

How items become keys:

- A Login item gives `<item name>=<password>`, when the name is a valid variable name
  (`[A-Za-z_][A-Za-z0-9_]*`) and the password isn't empty.
- Each custom field of type text or hidden gives `<field name>=<value>`. Boolean and linked
  fields are ignored.
- A name that is not a valid variable is skipped, and `list` and `run` name it on stderr.
- A name that appears twice in the collection is an error naming it. Nothing runs.

**Several projects.** Give each project its own collection (`Deploy-app`, `Deploy-site`) when
their keys share names, such as two different `PLAY_STORE_KEY`s, and grant the fleet account
read access to each. Within one collection, use `--only` so a command gets just the keys it needs.

## Checking a machine

`pooltime agent doctor` has a few `deploy keys:` lines: whether `bw` is installed and its version,
whether the login is saved, whether it unlocks, and which collections it sees. It never
shows a value or the account. A machine that was never set up shows `i deploy keys: not set up`,
for information, not as a failure.

## What is never shown

No deploy key value, `client_id`, `client_secret`, master password or account email goes into
argv, a log, an error, or the fleet server. They reach `bw` only in its environment, each in the
step that needs it; `bw`'s own error text is cleaned of them before it is shown. No deploy key is
written to a file. The fleet account's login (`client_id`, `client_secret` and master password)
is the one exception, on purpose: `setup` writes it to `~/.pooltime/secrets/creds` so unattended
runs can unlock (see Limits).

| Problem | What you see |
|---|---|
| No setup on this machine | `no Bitwarden login on this machine: run pooltime secrets setup` |
| `bw` missing | `the Bitwarden CLI (bw) is not installed: brew install bitwarden-cli` |
| Unlock failed | the password changed: run `pooltime secrets setup` again |
| An unknown collection | the collections the fleet account can see |
| A key name that isn't a valid variable | the name |
| The command failed | its exit code, passed through |
| Bitwarden busy for over 60 s | `another pooltime secrets command is using Bitwarden…` |

## Limits

- **Masking is a guard rail, not a boundary.** A command can still leak a key in a form the
  masker doesn't know (split up, encrypted, sent to a server). The boundary is what the fleet
  account can read. Keep `Deploy` to deploy keys.
- **Every machine with the login can read all of the collection.** All machines share one fleet
  account, so one machine can't be revoked on its own.
- **A failed lock stops the run.** If `bw lock` fails after the keys were read, `run` reports it
  and the command does not run.
- **Any program running as you on the machine can read the login.** That includes every Claude
  session there: it can read `~/.pooltime/secrets/creds`, and with it the fleet account's API key
  and master password, and so every key in the collections that account sees. This is why the
  fleet account has view-only access to `Deploy` and nothing else. A later phase adds an auto mode
  rule that stops Claude sessions from reading the file. Until then, treat every session on a
  machine with the login as able to read all of `Deploy`. To revoke, see Revoking.
- **No rules guard its use yet.** Don't put `pooltime secrets run` in a profile's
  `permissions.allow`. Auto mode rules that allow it only for deploys you asked for come later.
- **A background process keeps `run` waiting.** `run` passes on the command's output until its
  stdout and stderr close. A command that leaves a background process holding them open (a
  daemon it started, `cmd &` in a script) keeps `run` waiting until that process exits too.
- **The masker can hold back the end of a line.** Output that could be the start of a key is
  held until the next bytes show whether it is one, so the end of a line without a newline (a
  prompt such as `Continue? `) can show a moment late, or only when the command ends.
- **Speed.** Unlocking and syncing take about 1 to 3 seconds per run.

## Revoking

Rotate the fleet account's API key and change its password in Bitwarden. Every machine then fails
to unlock until you run `pooltime secrets setup` on it with the new login; run it on each mini
that should keep access. A machine you don't set up again keeps a login that no longer works. To
take one collection away, remove the fleet account's access to it.

## Fallback: Bitwarden Secrets Manager

If a fleet member in the organization doesn't work out, the fallback is to upgrade the
organization to Teams and use Secrets Manager (`bws`, one machine account per machine, which
also allows revoking one machine). pooltime reads keys through a "source", so only where the
values come from changes; the commands, masking and doctor stay the same. That source is not
built yet.
