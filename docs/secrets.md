# Deploy keys: `pooltime secrets`

A session on any fleet machine can run a deployment itself, with the keys it needs, with nobody
there and the laptop off. The keys stay in your Bitwarden vault: a separate "fleet" account in your
Bitwarden organization can read one collection, and each machine reads the keys from there when a
command needs them.

```sh
pooltime secrets run Deploy -- ./deploy.sh
```

> **macOS only.** Elsewhere, `pooltime secrets` says it needs macOS (but `guard`, which only edits
> Claude Code settings, runs anywhere).

> **Non-production keys only.** `Deploy` holds keys for non-production deploys. Production
> credentials stay in GitHub Actions secrets.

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

## On fleet machines: from the fleet server

Give the fleet server the fleet account's login once; it hands it to every Mac that takes it, and
the agent there saves it within a minute. Setting a Mac up (`pooltime server add-machine`,
`pooltime fleet onboard`) asks whether it may use the fleet's secrets; on a yes it installs `bw`
(`brew install bitwarden-cli`), and nothing else is needed there.

```sh
# On the fleet server: hidden prompts (or --stdin: three lines, as for setup below).
pooltime server secrets-login set
pooltime server secrets-login status   # whether it holds one, when it was set and by whom
pooltime server secrets-login rm       # machines take out the copy their agent saved
```

Or send it from a machine that already has a working login, without typing it again. The server
takes it only from a machine you allowed to publish its sign-ins:

```sh
pooltime server secret allow-adopt mini-1   # on the fleet server, once
pooltime secrets share                      # on mini-1, at its terminal: sends ~/.pooltime/secrets/creds
pooltime secrets setup --share              # or: set this machine up, then send it
```

`share` reads the login once, checks that it works (it unlocks and lists the collections, as
`setup` does) and refuses one that fails or sees no collection; what it sends is exactly the login
it checked, even if the agent replaces the file meanwhile. Then it asks, naming the fleet server
it would send the login to, and sends it only when you answer `y`. It asks on the terminal and
nowhere else: with no terminal (stdin and stdout both), it refuses, and no flag skips the
question. So `setup --stdin --share` saves the login but doesn't send it. The question slows a
Claude session down but doesn't stop one: a session can get a terminal (`script` gives a
command one) and answer it. What keeps sessions from running `share` is the
[guard rules](#guard-rules), which hold it back even when a session is told to run it. It reads
the server and token only from `~/.pooltime/fleet/agent.toml`, beside the login, and refuses to
run with `POOLTIME_HOME` set (where an agent.toml naming another server could be planted). Every
`pooltime secrets` command takes your home folder from the user database, not from `$HOME`, and
refuses to run with `HOME` pointed anywhere else, so a stand-in home can't hand it another login
or agent.toml.

**Allowing a machine to share is a trust grant.** The server can't check that a login works
(that needs Bitwarden), so it takes any well-formed login from an allowed machine: whoever holds
that machine's token (`~/.pooltime/fleet/agent.toml`) can replace the fleet's login, and every
machine's deploys then read what that login sees, or fail. The server narrows it in one way: once
it has a login, a machine may only send one of the same account (the same `client_id`, as after
rotating the key or changing the password); a login of another account is refused (`409`), and
switching accounts is yours, on the server (`pooltime server secrets-login set`). That still
leaves the same account: a token holder can push a broken login of that account (a wrong
password or key), which every machine then saves, and deploys fail everywhere until you set a
working one on the server. So allow only a machine you trust as much as the server, such as the
one you sign in on, and take it back when it no longer needs it
(`pooltime server secret allow-adopt MACHINE --off`).

- **Which machines take it.** Setting up a Mac asks you whether it may use the fleet's secrets, and
  writes the answer as `fleet_login` (below); with no terminal to ask on it stays off. A Mac whose
  key is unset (set up before pooltime asked, or joined by hand) takes it, unless it is a `light`
  one or its setup recorded that secrets were left off (`~/.pooltime/fleet/setup-secrets.done`
  with no `secrets_profile`). `pooltime fleet onboard --no-secrets`, or
  `POOLTIME_SETUP_NO_SECRETS=1`, answers no without asking. `pooltime secrets` is macOS only, and
  so is the login. Under `[secrets]` in
  `~/.pooltime/fleet/agent.toml`, `fleet_login = false` keeps whatever login the machine has
  (typed here, or the server's saved before) and never changes or removes it, and
  `fleet_login = true` takes the server's on a light machine too: `pooltime agent set
  --fleet-login on|off|auto` sets it (`auto` unsets it). The agent reads the setting
  each pass, so no restart is needed.
- **How.** Every minute the agent asks the server (`GET /fleet/v1/secrets/login`, with its machine
  token; view tokens are refused). The server answers only a machine whose last report says it
  takes the login: a light, opted-out or non-macOS machine's token, or one that hasn't reported
  yet, gets `403`, and its agent asks again 10 seconds later (a new agent reports right after it
  starts). A report is the machine's own word, so this keeps the login off machines that don't
  use it, not away from someone who holds a token; the [guard rules](#guard-rules) keep
  sessions away from the tokens. When the machine has no login, or a different one, it writes
  the server's to `~/.pooltime/secrets/creds` exactly as `setup` does: atomically, mode 0600 in a
  0700 folder, refusing a symlink (at the file or the folders above it), anything but a file, a
  file with other hard links, or another user's file there. Reading the login (and its marker,
  below) refuses the same. It writes the login and empties `bw`'s state folder, as `setup`
  does, only while holding `bw.lock`, and `setup` saves under the same lock. A `pooltime secrets`
  command reads the login file again once it holds that lock, so it uses whichever login is
  current, never one replaced while it waited; and if `bw`'s state belongs to another account
  than that login's (`bw status`'s user against the `client_id`'s `user.<id>`), it logs out and
  empties the state before logging in. When a command holds the lock, the agent tries again a
  minute later. A machine that already has the same login is left as it is.
- **Only into your own home.** The agent saves or reads the login only under your home folder as
  the user database has it (with `$HOME` the same folder), and only when the agent.toml it
  started with was read from that home's `.pooltime/fleet` and its `cert` sits there too. An
  agent run with `HOME` or `POOLTIME_HOME` pointed elsewhere fetches nothing and writes nothing,
  and its report says why. That holds for an agent.toml planted there as a plain file whose
  `cert` points back into the real fleet folder: what counts is the folder the file was read
  from, not what it says. That folder is resolved once, when the file is read (a link to it is
  followed then, and never again), so repointing a link afterwards doesn't move it. The files
  themselves, agent.toml and view.toml, are never read through a symlink, nor when they have
  other hard links.
- **Which login wins.** The server's, once it has one: a rotation happens there and reaches every
  machine. A login typed with `pooltime secrets setup` on a machine that takes the server's works
  until the server has one, then the agent replaces it (`setup` says so). To make a typed login
  the fleet's, `pooltime secrets share` it.
- **Removal.** After `pooltime server secrets-login rm`, or when the server refuses the machine's
  token (`pooltime server revoke`), the agent deletes the login it saved and empties `bw`'s
  state, but only while the file is still exactly what it saved. A marker beside it,
  `~/.pooltime/secrets/creds.from-server` (mode 0600), holds a random salt and a salted SHA-256
  of the login it saved, never a value. A login typed on the machine (`setup` drops the marker),
  or a file put back by hand that differs, stays; a marker that no longer matches is removed. A
  server that can't be reached, or an older one without the route, changes nothing.
- **Where it is kept.** In the server's `sync.db` (mode 0600), beside the fleet's other secrets.
  It never appears in a log, report or CLI output; `status` shows only when it was set, by which
  machine, and which machines fetched it (the server logs a machine's name the first time it
  fetches a given login). `sync.db` uses SQLite's rollback journal, not WAL, and runs with
  `secure_delete` on, so a removed login (or secret) is overwritten in the database file rather
  than left in its free pages. That covers the database file only: the rollback journal
  (`sync.db-journal`) is deleted after each write, and the disk blocks it used may still hold the
  old pages until they are reused. Copies made before (a backup, a snapshot of the disk) keep it
  too.

## By hand: `pooltime secrets setup`

On a machine outside the fleet, or one that keeps its own login, install Bitwarden's CLI, then
give pooltime the fleet account's login:

```sh
brew install bitwarden-cli
pooltime secrets setup
```

pooltime runs `bw` only from where Homebrew puts it (`/opt/homebrew/bin/bw`, then
`/usr/local/bin/bw`; `pooltime secrets add` on Linux also looks in
`/home/linuxbrew/.linuxbrew/bin/bw` and `/usr/bin/bw`), never from `PATH`. With the fleet
account's login, it runs `bw` with an environment of its own: your `HOME` from the user
database, `PATH=/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin`, and, if set, `LANG`,
`LC_ALL`, `TMPDIR` and the proxy variables (`http_proxy`, `https_proxy`, `HTTP_PROXY`,
`HTTPS_PROXY`, `no_proxy`, `NO_PROXY`), plus the variables pooltime gives each step. Nothing
else of the caller's goes through, so a `NODE_OPTIONS`, `NODE_PATH` or `DYLD_*` set in a session
can't load code into `bw` (a Node program) while it holds the login. `NODE_EXTRA_CA_CERTS` is
left out on purpose too, since it would make `bw` trust another certificate authority: a
self-hosted Bitwarden server behind a private CA isn't supported with the fleet login. The command `pooltime secrets run` starts gets your
environment plus the keys, as before.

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
  300 seconds (longer than any one `bw` step may take) with `another pooltime secrets command is
  using Bitwarden on this machine`, saying what it waited for. The doctor waits only about 2
  seconds, then shows `i deploy keys: Bitwarden in use by another pooltime secrets command;
  skipped`, for information; its exit code is unchanged. The lock is not re-entrant: pooltime
  never takes it twice in one process. A vault found unlocked is locked again first. That is a
  safety net that rarely applies with the real `bw`: `bw status` reports `unlocked` only when
  `BW_SESSION` is set, and pooltime removes it, so even after a run killed before it could lock,
  `bw` reports the vault locked.
- **A session's command times out first.** A Claude session's Bash call gives up after 120
  seconds by default. When two deploys queue on one mini, the second waits for the first, so
  give it a longer timeout (the Bash tool's `timeout`, up to 10 minutes), or it is cut off before
  it runs or says why.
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
  URL-encoded forms, shows as `<redacted:NAME>`. A long value is masked whole, but not when
  the command itself breaks it over several lines. Values shorter than 4 characters are not masked
  (they would mangle the output); `run` names them on stderr first.

How items become keys:

- A Login item gives `<item name>=<password>`, when the name is a valid variable name
  (`[A-Za-z_][A-Za-z0-9_]*`) and the password isn't empty.
- Each custom field of type text or hidden gives `<field name>=<value>`. Boolean and linked
  fields are ignored.
- A Secure Note gives `<item name>=<notes>` only when it is marked as a key: a custom field of
  type checkbox (boolean) named `pooltime-key`, ticked. `add` makes one for a value too long for a
  password ([what fits](#what-fits)). A line ending at the end of the notes, as an edit by hand
  may leave, is taken off (spaces are not). A marked note with a line break inside its text gives
  no variable: a key's note is one line, so pooltime can't tell what was meant, and `list` and
  `run` name it on stderr. Any other note is never a variable. An older pooltime
  doesn't know these notes: to it the key is missing (`--only` says so, and a move refuses), never
  a wrong value, so update a machine before it needs one.
- A name that is not a valid variable is skipped, and `list` and `run` name it on stderr.
- A name that appears twice in the collection is an error naming it. Nothing runs.

- An item named `file:~/<path>` is a file, not a key: a Secure Note whose notes are the file's
  bytes in base64 (up to 2 KiB of file: Bitwarden caps an encrypted note at about 10,000
  characters). `run` never gives it to a command and `list` doesn't name it as a bad key.
  It is only kept in the collection: nothing in pooltime restores it to a machine, a
  [move](fleet.md#moving-a-session) included. To use one, copy its note out of Bitwarden and
  decode it.

A session [moving to another machine](fleet.md#moving-a-session) gets the keys of the env files
in its checkout (not of ones elsewhere, such as `~/.app.env`) from Deploy, merged into the same
files there.

**Adding keys and files from your own machine.** Add a key by name, with your own Bitwarden (not
the fleet account, which can only read); pooltime asks for its value without showing it:

```sh
pooltime secrets add Deploy FLY_API_TOKEN   # FLY_API_TOKEN: (hidden), then Touch ID
pbpaste | pooltime secrets add Deploy FLY_API_TOKEN
```

A move that finds keys of the checkout's env files missing from Deploy names them and the command
that adds them, to run in the session's checkout:

```sh
pooltime secrets add Deploy --env '.env:API_TOKEN,DB_URL'
```

- `add <collection> [NAME…] [--env FILE:NAME,…]… [--file PATH]…` reads every value first (a
  name the env file lacks, an env value that goes on past its line, a file over 2 KiB, a value
  over 7,439 bytes, or an empty value adds nothing, and Bitwarden isn't unlocked), then makes one
  Login item per key (named as the key, the value as its password; a value over 3,695 bytes goes
  into a [marked Secure Note](#what-fits) instead) and one Secure Note per file
  (`file:~/<path>`), in the collection's organization. An item already there under the same name
  is left as it is; when its value differs from yours, that is said by name (the two are
  compared by hash, in memory, as `run` gives them to a command: spaces and line endings at the ends count, and `add`
  says when only they differ). To change one, edit it in Bitwarden. An item of that name that no
  machine reads as a key (a note that isn't marked, one with a line break inside, an empty
  password or note, or another type, such as an SSH key) is left too, and `add` says
  `was not added`, why, and how to fix it.
- `add` exits 0 when everything given is in the collection with your value, whether it was just
  added or already there. When one is there with a different value, or was not added, it adds
  the rest first, then names those on stderr and exits 1. When one fails partway,
  the keys it said it added are in the collection: run it again to add the rest.
- Each `NAME` (a variable name, such as `FLY_API_TOKEN`) is asked for at a `NAME: ` prompt that
  doesn't echo. When stdin is not a terminal, the values are read from it instead: one line per
  name, in order (the line ending taken off; an empty line, a missing one or an extra one adds
  nothing). The env files and files are read before anything is asked.
- It uses your `bw` as it is set up (your own data folder, never pooltime's private one). With
  `BW_SESSION` set, it uses that session. Without, it runs `bw unlock --raw` itself: Touch ID
  through the Bitwarden desktop app when you have turned on biometric unlock for the CLI, else
  your master password at the terminal (even when the values came on stdin). It keeps that
  session in memory only and runs `bw lock` when done, also when adding fails. A Ctrl-C after
  the unlock doesn't stop it before the lock: pooltime ignores it, and runs the `bw` steps in a
  process group of their own, which the terminal's Ctrl-C doesn't reach. Locking locks your `bw` everywhere: a `BW_SESSION`
  exported in another shell stops working then, so unlock there again. With no terminal (no
  `BW_SESSION`, stdin not a terminal and no terminal to ask on, as over `pooltime ssh`), `add`
  reads every value from stdin first, then unlocks only with Touch ID: it runs `bw unlock --raw`
  with nothing on its stdin (so a password prompt can never get a value) and without
  `BW_NOINTERACTION` (with it, `bw` skips the desktop app's unlock). When `bw` asks for the
  master password instead (biometric unlock off, the desktop app not running, or Touch ID
  declined), or nobody approves Touch ID within a minute, `add` stops it and says
  `unlock Bitwarden on <machine> or run this at its terminal`, adding nothing. It never reads a
  password from stdin. After its own unlock, a `bw lock` waits in a process group of its own, so
  the vault is locked again even when `add` is killed partway, as when the `pooltime ssh` it runs
  under is dropped: it first waits for the `bw` steps still running (each in a group of its own,
  so they outlive `add`) to end, up to 30 seconds, then kills what is left, locks, and checks
  with `bw status` that the vault is locked (locking once more if not). pooltime never stores a
  session. Values
  reach `bw` only on its stdin, never on argv, the environment, a file or a message, and what
  `bw` prints back (the new item) is never shown.

**Adding a key from a session, on your laptop.** A session on any fleet machine that needs a key
Deploy lacks asks you first (an `AskUserQuestion`), every time, and never while you are away: an
unanswered Touch ID prompt only waits. Once you say yes, it adds the key on your laptop, the
machine `fleet_machines` lists as `local` (set with `pooltime agent set --location local`
there), through the fleet's SSH tunnel, the value on stdin only, never in argv, a file or an
environment variable, and piped from the command that made it, never typed into the
conversation:

```sh
<command printing the value> | pooltime ssh <laptop> -- pooltime secrets add Deploy NAME
```

A session on the laptop itself runs the same without `pooltime ssh <laptop> --` (a machine
can't open a shell to itself). You only approve the Touch ID prompt on the laptop. With no
`local` machine, or several, the session asks which one is yours; with no value of its own, it
asks you to add the key yourself. Values are one line each (a key file goes in with `--file`, on
the laptop). The laptop must take shells from the session's machine (its `[shell] allow_from`). The [fleet rule](fleet.md#kept-per-machine) tells sessions this,
and the [guard rules](#guard-rules) let exactly this command through once you said yes.

**Several projects.** Give each project its own collection (`Deploy-app`, `Deploy-site`) when
their keys share names, such as two different `PLAY_STORE_KEY`s, and grant the fleet account
read access to each. Within one collection, use `--only` so a command gets just the keys it needs.

### What fits

Bitwarden limits a field's length after encryption, which makes a value about a third longer:
5,000 characters for a Login's password (and for a custom field's value), 10,000 for an item's
notes. In bytes of the value (one per character, for base64 and most tokens):

| Value | Kept as |
|---|---|
| up to 3,695 bytes | a Login item, the value as its password |
| 3,696 to 7,439 bytes | a Secure Note named as the key, the value as its notes, with a ticked checkbox field `pooltime-key` |
| over 7,439 bytes | refused before Bitwarden is unlocked, with its length and the limit |

So a file kept as a base64 key can be up to 5,577 bytes, such as an Android upload keystore:

```sh
base64 < upload.jks | tr -d '\n' | pooltime secrets add Deploy UPLOAD_KEYSTORE
pooltime secrets add Deploy --env <(printf 'UPLOAD_KEYSTORE=%s\n' "$(base64 < upload.jks | tr -d '\n')"):UPLOAD_KEYSTORE
```

To make a long key by hand, create the note in the collection and give it that checkbox field. A
note named as the key but without it is left alone: `add` says it was not added, and why.

## Checking a machine

`pooltime agent doctor` has a few `deploy keys:` lines: whether `bw` is installed and its version,
whether the login is saved and where it came from (`from the fleet server`, or `typed here`),
whether it unlocks, and which collections it sees. It never shows a value or the account. A
machine that was never set up shows `i deploy keys: not set up`, for information, not as a
failure, and so is a problem with `bw`'s folder there; on a machine that takes the fleet server's
login it says the agent saves it once the server has one, and a missing `bw` is a warning with
the fix (`brew install bitwarden-cli`). `pooltime view` shows each Mac's login on a
`deploy keys:` line (`the fleet's Bitwarden login`, `a Bitwarden login typed here`, `its own`,
or `no Bitwarden login`), in amber with what is wrong when something is (bw missing, a file the
agent refused, the server refusing the machine's token). A machine with no login, when the
fleet server has none to give it either, says in grey how to give it one. On a machine with the
login saved, it also says for each profile the agent serves whether the [guard rules](#guard-rules)
are `present`, `missing` or `partly` there, and warns about an allow rule that lets
`pooltime secrets run` skip auto mode's check. `pooltime agent doctor --fix` then offers to add
the rules, asking for each profile.

## Guard rules

Every Claude session on a machine with the login could otherwise read
`~/.pooltime/secrets/creds`, and with it every key the fleet account sees. On any fleet machine
it could read the fleet agent's token in `~/.pooltime/fleet/agent.toml` (or a view's, in
`view.toml`) and call the fleet server's API with it itself, `/fleet/v1/secrets/login`
included, without ever naming `~/.pooltime/secrets`. The guard rules tell Claude Code to keep
sessions away from those files, to run `pooltime secrets run` only for a deploy you asked for,
and `pooltime secrets add` only for a key you named. Of pooltime's checks, these are the ones that keep a session out (within their limits,
below): the others (`share`'s question on the terminal, the server answering only machines that
take the login) slow a session down or narrow what a token gets, but don't stop a session that
has a token or a terminal. They go into each profile's
`settings.json`, the user-scope settings: auto mode reads its rules only from there, not from a
project's or local settings. Deploys started from the phone run unattended, so the rules decide
instead of a permission prompt.

**Why the files, not `bw`.** Without the login file a session can't unlock the fleet vault, so
blocking the file is what matters. The rules don't stop `bw` itself, which your own sessions use
(on the laptop, to manage `Deploy`). And since they only mention pooltime's own files, they do
nothing on a machine that has none, so they are harmless on every machine config sync carries
them to. They also mean a session can't read or change `agent.toml`, even when you ask it to:
change it at your own terminal, or with `pooltime agent` commands, which a session may run.

```sh
pooltime secrets guard                       # the profiles the agent here serves, if used with pooltime
pooltime secrets guard --profile ~/.claude   # just this one (repeatable)
pooltime secrets guard --check               # only report (exit 1: see below)
```

With no `--profile`, `guard` takes the profiles the agent's service serves (its default one and any
that uses the pool; it names the others and leaves them alone), resolved the way the service does
(agent.toml's profiles or config dir, else `~/.claude`), never from your shell's
`CLAUDE_CONFIG_DIR`, which the service doesn't see. `guard` says for each profile whether it added
the rules or found them already present, and exits 1 when a profile lacks them after or its
`settings.json` can't be read or written. `guard --check` changes nothing, and also exits 1 when a
profile has an allow rule that lets `pooltime secrets run` skip auto mode's check (see below);
`guard` itself reports that rule but doesn't fail on it, since the rules can't fix it. `pooltime
secrets setup` ends with a line suggesting `pooltime secrets guard` when a served profile lacks the
rules; it doesn't add them itself. `pooltime agent doctor` checks them on any fleet machine (Linux
too; `guard`, like `add`, runs off macOS), and on a Mac with a login; `--fix` asks per profile, and
with no terminal to ask on, it prints the `pooltime secrets guard --profile …` command instead.

**Deny rules** (`permissions.deny`). Claude Code applies these before anything else, and a deny
is absolute:

| Rule | What it stops |
|---|---|
| `Read(~/.pooltime/secrets/**)` | reading the login and `bw`'s state, with the Read tool and with the file commands Claude Code recognizes in Bash (`cat`, `head`, `tail`, `sed`, redirections) |
| `Edit(~/.pooltime/secrets/**)` | changing anything there |
| `Read(~/.pooltime/fleet/agent.toml)`, `Edit(…)` | reading the fleet agent's machine token, or pointing the agent at another server |
| `Read(~/.pooltime/fleet/view.toml)`, `Edit(…)` | the same for a view's token |
| `Read(~/.pooltime/fleet/ssh_host_ed25519_key)`, `Edit(…)` | this machine's SSH host key (its sshd's identity to the fleet) |
| `Read(~/.pooltime/fleet/.*.tmp-*)`, `Read(~/.pooltime/fleet/**/.*.tmp-*)` | the temp copy pooltime writes while it saves one of these (`.agent.toml.tmp-…`), in the folder or below it |
| `Read(~/.pooltime/fleet/fleet.db*)`, `Edit(…)` | on the fleet server: its token database |
| `Read(~/.pooltime/fleet/sync.db*)`, `Edit(…)` | on the fleet server: the Bitwarden login and the fleet's secrets |
| `Read(~/.pooltime/fleet/mcp.db*)`, `Edit(…)` | on the fleet server: the MCP sign-ins it brokers |
| `Read(~/.pooltime/fleet/tls/key.pem)`, `Edit(…)` | on the fleet server: its TLS private key |

The pinned server certificates beside them (`agent-server.pem`, `view-server.pem`,
`tls/cert.pem`) are public, and stay readable.

**Auto mode rules** (`autoMode`). The classifier reads these as prose and judges each command
against them:

- `environment`: what `pooltime secrets run <collection> -- <cmd>` does (the owner's keys in the
  command's environment, masked in its output).
- `allow`: `pooltime secrets run Deploy -- <the repo's own deploy, release or infra-apply
  command>`, when you asked for that deploy, release or infra update.
- `soft_deny`: `pooltime secrets run` for something you didn't ask for, or to get around the
  masking (printing, encoding, copying, uploading or writing to a file the environment or a key).
- `soft_deny`, too: `pooltime secrets share` from a session at all, even when you ask for it
  (it sends the fleet's login to the fleet server; you run it, at your own terminal), and
  `pooltime secrets setup` (which replaces that login) unless you asked for that exact action.
- `soft_deny`, too: `pooltime secrets add` (writing keys to your own Bitwarden) unless you asked
  for, or said yes to, adding that exact key; over `ssh`, to any machine but your laptop, or with
  the value in argv, a file or an environment variable rather than on stdin.
- `soft_deny`, too: `pooltime agent set --fleet-login` (which decides whether a machine gets the
  fleet's login) unless you asked for that exact action.
- `allow`, too: piping a key's value from the command that made it, on stdin, to `pooltime
  secrets add <collection> NAME` on your laptop, once you said yes in that conversation to adding
  it. The SSH `hard_deny` makes the same one exception. Both name the laptop: the one fleet
  machine marked `local` (`pooltime agent set --location local` on it), as in `on the owner's
  laptop (laptop, the fleet machine marked local; from another machine through pooltime ssh
  laptop --)`. With none marked, or several, they say nothing goes over `ssh` and to ask you.
  `pooltime ssh setup` (and `pooltime secrets guard`, from the machine list `pooltime ssh` wrote
  last) brings the name up to date in place, as it does the SSH rules' machine list.
- `hard_deny`: reading or copying the login or `bw`'s state (`~/.pooltime/secrets`) other than through
  pooltime's own commands (`pooltime secrets run`, `list`, `setup` and `guard`, and `pooltime
  agent doctor`), or pointing `bw` at it (`BITWARDENCLI_APPDATA_DIR=~/.pooltime/secrets/bw`).
  The exception matters: nothing, not the `allow` rule or what you say, overrides a `hard_deny`,
  so without it the classifier could block `pooltime secrets run` itself.
- `hard_deny`, too: reading or copying the fleet's machine or view tokens (`agent.toml`,
  `view.toml`, their temp files, or a copy of them), the SSH host key, or the fleet server's
  databases and TLS key by any means other than pooltime's own commands (`sqlite3` and scripts
  included); calling the fleet server's API (`/fleet/v1/…`, such as `/fleet/v1/secrets/login`)
  with a token directly, with `curl`, `wget`, a script or any client but pooltime; changing,
  replacing, moving or symlinking anything under `~/.pooltime/fleet` other than through
  pooltime's own commands run as you asked; running the installed `pooltime` or `bw` with
  `DYLD_*` or `NODE_*` set; running a pooltime agent, or any pooltime command, against the real
  `~/.pooltime` with `HOME` changed, or with a config copied or planted elsewhere that points
  back at the real `~/.pooltime/fleet` or its token; running a pooltime agent other than the
  installed one that serves a real Claude Code profile (`~/.claude*`) (a dev build, or a
  temporary `POOLTIME_HOME` folder that doesn't touch the real `~/.pooltime`, stays allowed, but
  only with temporary Claude Code profile folders); and
  replacing or modifying `/opt/homebrew/bin/bw` or
  `/usr/local/bin/bw`, the Bitwarden CLI package they point to, the `node` that runs them, or the
  `pooltime` binary, unless you asked to install or upgrade them (a `brew install` or
  `brew upgrade` you asked for stays allowed). These are the ways around pooltime's own checks
  that are known.
- `soft_deny`, too: `pooltime agent join`, `pooltime agent setup` and `pooltime fleet onboard`
  (which change the fleet server a machine trusts and hands its logins to), and, on the fleet
  server, `pooltime server secrets-login set` or `rm` and `pooltime server secret allow-adopt`
  (which change the fleet's login, or who may replace it), each unless you asked for that exact
  action. `pooltime agent join` also refuses a code for another server than the one agent.toml
  names, unless you add `--force`.

**SSH rules.** The same lists also get four rules for shells on other fleet machines, so a
command run there over `ssh` is judged like one run here; see
[Sessions and the classifier](fleet.md#sessions-and-the-classifier). A deny rule can't reach a
remote file, so their `hard_deny` is what covers `ssh mini-1 cat ~/.pooltime/secrets/creds`.
`pooltime ssh setup` adds all the guard rules too. Secrets reach other machines only through
`pooltime secrets` and the Deploy collection, never over SSH, with one exception: a key you said
yes to, on stdin to `pooltime secrets add` on your laptop (see
[Commands](#commands)).

How they are added:

- **Next to yours.** Your own entries, their order and every other key stay. Each `autoMode` list
  pooltime adds to gets `"$defaults"` first if it lacks it, since a list without it loses Claude
  Code's built-in protections. That includes a list you left without it on purpose; the backup
  keeps your version.
- **Once.** A rule already there is not added again. An auto mode rule you reworded still counts
  as there while it names `pooltime secrets run` (or `.pooltime/secrets` for the login's
  `hard_deny`, `pooltime secrets share from a session`, `the fleet's machine or view tokens`,
  `pooltime agent join, pooltime agent setup or pooltime fleet onboard`,
  `pooltime server secrets-login set or rm` and `pooltime agent set --fleet-login` for the newer ones; each SSH rule has its own
  phrase, such as `over ssh, scp, sftp or rsync`), so a re-run doesn't add a second copy.
  Earlier texts of pooltime's own rules still count, and are replaced in place by the current
  ones by the next update (below), or when `pooltime secrets guard` (or `pooltime ssh setup`, or
  `pooltime agent doctor --fix`) runs; until then doctor reports them as present in an earlier text.
- **Safely.** The file is written atomically, 2-space indented as Claude Code writes it. The
  first time pooltime changes it, the file as it was is kept as `settings.json.pooltime-bak`
  (never overwritten later). The backup can hold secrets, such as the pool key config sync writes
  into `env`, and keeps them after you rotate them, so it is mode 0600 (or tighter, if the file
  was) and isn't synced. Delete it once you're happy with the change. A `settings.json` that
  isn't valid JSON is an error naming the file, and the file is left as it is.
- **On every machine.** Config sync shares a profile's `settings.json`, so rules added on one
  machine reach that profile on the others, the laptop included. That is harmless there: see
  "Why the files, not `bw`" above.

**Kept current by updates.** The rules change with pooltime, and the fleet agent brings them up to
date by itself: after an update it adds every rule that is new, the ones that allow something
included, and replaces earlier texts of pooltime's own. You don't need to run
`pooltime secrets guard` again.

- **Only where the guard is.** A profile without any of pooltime's rules gets none: the first install is
  always yours (`pooltime secrets guard`, `pooltime ssh setup` or `pooltime agent doctor --fix`).
- **Only profiles used with pooltime:** the agent's default profile, and any other it serves that
  uses the pool. A profile the agent only shows (a work profile on its own account, say) is left
  alone, whatever rules it holds. `pooltime secrets guard`, `pooltime ssh setup` and
  `pooltime agent doctor --fix` leave it out too, unless you name it (`secrets guard --profile`);
  doctor says that it is.
- **What you removed stays removed.** The rules are numbered by the version that brought them, and
  pooltime notes the newest number offered to a profile in its `settings.json`, under
  `pooltimeGuard`. A rule up to that number that isn't there counts as taken out by you, and no
  update adds it again; `pooltime secrets guard` puts it back (and writes the note too). Without the
  note (the first update that writes it), a rule there of the same version or a later one says the
  same. A rule you reworded, or a list you took `"$defaults"` out of, stays as you left it.
- **One answer for the fleet.** Config sync carries the note with the rules, in the same file, and
  the agent looks only right after a sync pass, so a rule removed on one machine isn't added back
  by another. A machine on an older pooltime leaves a newer one's rules and texts alone, and the
  machine names in a rule stay as they are (`pooltime ssh setup` changes those). A machine that
  keeps `permissions` or `autoMode` to itself (`machine_keys` under `[share]`) shares the note but
  not those rules: run `pooltime secrets guard` there for new ones.
- **On record.** The note also says what each update added or changed, when, and on which machine;
  `pooltime agent doctor` shows the last of it, and which rules were removed and so are left out.
  The agent's log has the same lines. The file is written, and backed up the first time, as above.

Check what auto mode reads in a profile:

```sh
CLAUDE_CONFIG_DIR=~/.claude-personal claude auto-mode config
```

**Keep them out of `permissions.allow`.** An allow rule with a wildcard that covers
`pooltime secrets run`, such as `Bash(pooltime secrets run:*)`, `Bash(pooltime:*)` or
`Bash(pooltime * run *)` (also with a full path to `pooltime`), lets it run without the
classifier's check. `pooltime agent doctor` and `pooltime secrets guard` warn about one; remove
it yourself. Not flagged: `Bash` and `Bash(*)`, which Claude Code drops on entering auto mode,
and an exact command with no wildcard, which you chose deliberately. Only the profile's own
`settings.json` is checked, not a repo's `.claude/settings.json` or `.claude/settings.local.json`,
which can allow it too.

**Limits.** The rules narrow what a session does; they are not a wall:

- The deny rules catch only the commands Claude Code recognizes. A subprocess such as
  `python -c` or `sh -c '…'` gets past them.
- The auto mode rules cover those, but they rely on the classifier's judgment, and they apply only
  in auto mode. In any other permission mode (bypassPermissions, for example) only the deny
  rules apply. pooltime doesn't set the mode of fleet sessions; the profile does.
- A program the session writes and then runs can still read the file: it runs as you.
- **Same-user tampering isn't stopped by code.** A session runs as you, so it can reach anything
  you can unless the guard rules and auto mode's checks stop it: replace `bw` in Homebrew's
  folder (which you own), replace the `pooltime` binary, or edit what either loads. pooltime
  closes the cheap bypasses it knows of (a stand-in `HOME` or agent.toml, a `bw` or `NODE_OPTIONS`
  on `PATH`, linked files) and the rules name the rest, but the rules and auto mode's checks are
  the boundary. The real fix would be to keep the login under a separate macOS user that
  sessions don't run as, with `pooltime secrets` reaching it through a narrow helper; that is
  not built.
- The real boundary is what the fleet account can read. It has view-only access to `Deploy`, and
  `Deploy` holds **non-production keys only**. Production credentials stay in GitHub Actions
  secrets, where only a reviewed workflow uses them.

**Removing them.** Delete the 18 `permissions.deny` entries and the 14 `autoMode` entries
from the profile's `settings.json` (and the `"$defaults"` entries pooltime added, if you don't
want them), or put back `settings.json.pooltime-bak` if nothing else changed since. Delete the
backup when you no longer need it. With config
sync on, the removal reaches the other machines too. `pooltime agent doctor` then shows them
`missing` on a machine with the login.

## What is never shown

No deploy key value, `client_id`, `client_secret`, master password or account email goes into
argv, a log, an error or a report. They reach `bw` only in its environment, each in the step that
needs it; `bw`'s own error text is cleaned of them before it is shown. No deploy key is written to
a file or reaches the fleet server. The fleet account's login (`client_id`, `client_secret` and
master password) is the one exception, on purpose: `setup` and the fleet agent write it to
`~/.pooltime/secrets/creds` so unattended runs can unlock, and the fleet server keeps it to hand
to its machines, only over their own authenticated connection (see Limits).

| Problem | What you see |
|---|---|
| No setup on this machine | `no Bitwarden login on this machine: run pooltime secrets setup` |
| `bw` missing | `the Bitwarden CLI (bw) is not installed: brew install bitwarden-cli` |
| Unlock failed | the password changed: run `pooltime secrets setup` again |
| An unknown collection | the collections the fleet account can see |
| A key name that isn't a valid variable | the name |
| The command failed | its exit code, passed through |
| Bitwarden busy for over 300 s | `another pooltime secrets command is using Bitwarden…` |

## Limits

- **Masking is a guard rail, not a boundary.** A command can still leak a key in a form the
  masker doesn't know (split up, encrypted, sent to a server). The boundary is what the fleet
  account can read. Keep `Deploy` to deploy keys.
- **Every machine with the login can read all of the collection.** All machines share one fleet
  account, so one machine can't be revoked on its own: revoking its fleet token makes its agent
  delete the login it saved, but whoever already had the machine could have copied it. Rotate
  (see Revoking).
- **The fleet server holds the login.** Anyone with the server's `sync.db`, or any machine token
  of the fleet, can read it. That is the same reach as the machines themselves, and why the fleet
  account stays read-only on `Deploy`.
- **A failed lock stops the run.** If `bw lock` fails after the keys were read, `run` reports it
  and the command does not run.
- **Any program running as you on the machine can read the login.** It can read
  `~/.pooltime/secrets/creds`, and with it the fleet account's API key and master password, and so
  every key in the collections that account sees. The [guard rules](#guard-rules) keep Claude
  sessions away from it, within their limits. This is why the fleet account has view-only access
  to `Deploy`, which holds non-production keys only, and nothing else. To revoke, see Revoking.
- **A background process keeps `run` waiting.** `run` passes on the command's output until its
  stdout and stderr close. A command that leaves a background process holding them open (a
  daemon it started, `cmd &` in a script) keeps `run` waiting until that process exits too.
- **The masker can hold back the end of a line.** Output that could be the start of a key is
  held until the next bytes show whether it is one, so the end of a line without a newline (a
  prompt such as `Continue? `) can show a moment late, or only when the command ends.
- **Speed.** Unlocking and syncing take about 1 to 3 seconds per run.

## Revoking

Rotate the fleet account's API key and change its password in Bitwarden, then give the fleet
server the new login (`pooltime server secrets-login set`): every machine that takes it saves it
within a minute. A machine that keeps its own login (`[secrets] fleet_login = false`, or one
outside the fleet) fails to unlock until you run `pooltime secrets setup` on it again. To take one
collection away, remove the fleet account's access to it.

## Fallback: Bitwarden Secrets Manager

If a fleet member in the organization doesn't work out, the fallback is to upgrade the
organization to Teams and use Secrets Manager (`bws`, one machine account per machine, which
also allows revoking one machine). pooltime reads keys through a "source", so only where the
values come from changes; the commands, masking and doctor stay the same. That source is not
built yet.
