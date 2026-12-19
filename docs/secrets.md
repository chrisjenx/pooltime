# Deploy keys: `pooltime secrets`

A session on any fleet machine can run a deployment itself, with the keys it needs, with nobody
there and the laptop off. The keys stay in your Bitwarden vault: a separate "fleet" account in your
Bitwarden organization can read one collection, and each machine reads the keys from there when a
command needs them.

```sh
pooltime secrets run Deploy -- ./deploy.sh
```

> **macOS only.** The login is kept in the Keychain. Elsewhere, `pooltime secrets` says it needs
> macOS.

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
none of them shown as you type, and never on the command line. It saves them in the login Keychain,
then logs in, unlocks, syncs and lists the collections the account can see:

```text
Saved the Bitwarden login in the Keychain (service pooltime-secrets).
The fleet account sees these collections:
  Deploy
```

- **Over SSH**, use `ssh -t mini-1 pooltime secrets setup` so there is a terminal to ask on.
  Without a terminal, `setup` refuses unless you pass `--stdin`, which reads exactly three lines:
  `client_id`, `client_secret`, master password. Only the line ending is taken off, and an empty
  line is refused.
- **If Bitwarden fails** (a wrong password, no network), `setup` prints the error and exits
  non-zero, but the login stays saved. Fix the cause, then check with `pooltime secrets list`, or
  run `pooltime secrets setup` again to change the login.
- **Where things are.** The Keychain items have the service `pooltime-secrets` and the accounts
  `bw-client-id`, `bw-client-secret` and `bw-password`. They are written and read through
  `/usr/bin/security`, so a machine with nobody at it reads them without a prompt (the login
  Keychain must be unlocked, as it is after login). pooltime runs `bw` with its own state folder,
  `~/.pooltime/secrets/bw` (mode 0700), so it never touches a `bw` login of yours. `bw` keeps the
  vault there encrypted, as it always does. pooltime itself writes no key to disk.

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
  have is an error. `run` exits with the command's exit code (128 plus the signal when a signal
  ended it), and passes on `SIGTERM` (and `SIGINT` when there is no terminal) to the command.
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
whether the login is in the Keychain, whether it unlocks, and which collections it sees. It never
shows a value or the account. A machine that was never set up shows `i deploy keys: not set up`,
for information, not as a failure.

## What is never shown

No value, `client_secret`, master password or account email goes into argv, a log, an error, the
fleet server or a file pooltime writes. They reach `bw` only in its environment, each in the step
that needs it; `bw`'s own error text is cleaned of them before it is shown.

| Problem | What you see |
|---|---|
| No setup on this machine | `no Bitwarden login on this machine: run pooltime secrets setup` |
| `bw` missing | `the Bitwarden CLI (bw) is not installed: brew install bitwarden-cli` |
| Unlock failed | the password changed: run `pooltime secrets setup` again |
| An unknown collection | the collections the fleet account can see |
| A key name that isn't a valid variable | the name |
| The command failed | its exit code, passed through |

## Limits

- **Masking is a guard rail, not a boundary.** A command can still leak a key in a form the
  masker doesn't know (split up, encrypted, sent to a server). The boundary is what the fleet
  account can read. Keep `Deploy` to deploy keys.
- **Every machine with the login can read all of the collection.** All machines share one fleet
  account, so one machine can't be revoked on its own.
- **A failed lock stops the run.** If `bw lock` fails after the keys were read, `run` reports it
  and the command does not run.
- **No rules guard its use yet.** Don't put `pooltime secrets run` in a profile's
  `permissions.allow`. Auto mode rules that allow it only for deploys you asked for come later.
- **Speed.** Unlocking and syncing take about 1 to 3 seconds per run.

## Revoking

Rotate the fleet account's API key and change its password in Bitwarden. Every machine then fails
to unlock until you run `pooltime secrets setup` on it with the new login. To take one collection
away, remove the fleet account's access to it.

## Fallback: Bitwarden Secrets Manager

If a fleet member in the organization doesn't work out, the fallback is to upgrade the
organization to Teams and use Secrets Manager (`bws`, one machine account per machine, which
also allows revoking one machine). pooltime reads keys through a "source", so only where the
values come from changes; the commands, masking and doctor stay the same. That source is not
built yet.
