# Deploy secrets: keys for unattended machines, from the owner's Bitwarden

Status: design, agreed with the owner on 2026-12-19. This replaces phase 5 ("`fleet_secret`,
Bitwarden on the laptop") of `docs/specs/2026-12-19-cross-machine-actions.md`, and moves it up to
come right after `fleet_fetch`.

## Why

The owner's main use case is deploying. Today a session on a mini has to message a session on the
laptop to run a deployment, because the keys live in the owner's Bitwarden vault on the laptop.
The owner wants a session on a mini to run the deployment itself, including one started from
the phone while the owner is away and the laptop is off. Bitwarden on the laptop needs a
biometric unlock, so it can't serve an unattended machine. The owner doesn't want a second
Bitwarden product with its own logins to manage.

## Goals, non-goals, anti-goals

- **Goals:**
  - A session on any fleet machine can run a command (a deploy script) with the keys it needs,
    with no person present and the laptop off.
  - The owner manages the keys in the vault they already use, the Bitwarden Families plan, with
    no second login.
  - The minis can read only the keys meant for them.
- **Non-goals:**
  - A pooltime-made secret store.
  - Moving secrets between machines through the fleet server.
  - Syncing anything back into Bitwarden.
- **Anti-goals:**
  - A key shows up in a transcript, a log, the fleet server, a file the model can read, argv, or
    a process listing.
  - A prompt-injected or off-task session reads keys for something the owner didn't ask for.
  - A mini can read anything in the owner's vault beyond the Deploy collection.

## Owner decisions (2026-12-19)

- **First choice:** a **"fleet" member in the Families organization**, with read-only access to
  one **Deploy** collection, used through Bitwarden's `bw` CLI with an API key.
- **Fallback:** if that doesn't work in practice, upgrade the family organization to Teams and use
  Secrets Manager (`bws`, one machine account per machine). The pooltime side keeps a "source"
  seam so the fallback only changes where values come from.
- **Rejected:** the free Secrets Manager tier, because it is a separate organization with
  separate logins to manage.

- **Where the login is kept (2026-12-19, after review):** a private file,
  `~/.pooltime/secrets/creds`, not the login Keychain. Fleet sessions run under the agent's
  launchd daemon, and for those the login Keychain is locked ("User interaction is not allowed"),
  even while someone is logged in at the console (confirmed on a mini). `gh` on the minis keeps
  its token in a file for the same reason. The file is no weaker in practice: any process running
  as the user could already read the Keychain items silently through `/usr/bin/security` whenever
  the Keychain was unlocked.

## Approaches

| Approach | Verdict |
|---|---|
| **A fleet member of the Families organization, read-only on a Deploy collection, via `bw` + API key** | **Chosen.** No new product, organization or cost (it uses one of the 6 Families seats). Keys are managed in the owner's normal vault and apps. Downside: one shared account for all minis, so there is no per-mini revocation. Revoking means changing that account's password or rotating its API key. |
| Bitwarden Secrets Manager (free org, or Teams) | It is a second organization with its own logins. It is the fallback, through Teams on the existing organization. |
| An encrypted file in a private repo (sops/age) | Another tool, with keys edited in a terminal. |
| Each mini's Keychain, filled by hand | Keys drift and rotation is manual. |
| Fetch from the laptop (the old phase 5) | Fails when the laptop is off. |

## The design

### Owner setup (once)

1. In the Families organization, create a collection (Bitwarden now calls them "shared folders")
   named `Deploy`. Each key is a Login item whose **name** is the environment variable, e.g.
   `CLOUDFLARE_API_TOKEN`, and whose **password** is the value. An item may instead hold several
   keys as custom fields, each field name being a variable.
2. Create a Bitwarden account for the fleet, e.g. `fleet@<owner's domain>`, and invite it to the
   Families organization with **read-only** access to `Deploy` only.
3. Signed in as that account, create its personal **API key** (`client_id` and `client_secret`).

### On each machine: `pooltime secrets`

- **A private `bw` state.** pooltime runs `bw` with its own `BITWARDENCLI_APPDATA_DIR`,
  `~/.pooltime/secrets/bw` (mode 0700), so it never touches a `bw` login the owner may have.
- **`pooltime secrets setup`** reads three values from the terminal (not argv): the fleet
  account's `client_id`, `client_secret` and master password. It stores them in a private file,
  `~/.pooltime/secrets/creds` (JSON, mode 0600, in a 0700 folder, written atomically; refused when
  it is a symlink, someone else's, or readable by others), empties `bw`'s state folder so `bw`
  logs in afresh with this login, then logs in once (`bw login --apikey` with
  `BW_CLIENTID`/`BW_CLIENTSECRET` in the environment), unlocks, syncs, and shows the collections it
  can see, by name. It refuses to run without a terminal unless `--stdin` is given.
- **`pooltime secrets list [collection]`** shows collections and key **names** only.
- **`pooltime secrets run <collection> [--only NAME,…] -- <command…>`**:
  1. unlocks with `bw unlock --raw --passwordenv` and the password from the login file, passed only
     in that child's environment;
  2. runs `bw sync`, then `bw list items --collectionid <id>`, with `BW_SESSION` in the
     environment;
  3. maps the items to `NAME=value` (the login password, or each custom field) and holds them in
     memory as `Secret`. Invalid environment variable names, and names that clash, are refused
     and named;
  4. runs `bw lock` (on every path, a panic included; a failed lock fails the run);
  5. runs the command with the keys added to its environment, and pipes its stdout and stderr
     through a masker that replaces every value (and its base64 and URL-encoded forms) with
     `<redacted:NAME>`;
  6. exits with the command's code, or as `env` does when it can't: 125 for pooltime's own
     failure, 126 for a command that can't be run, 127 for one not found.
  - Steps 1–4 (and setup's reset of `bw`'s state) hold `~/.pooltime/secrets/bw.lock`, waiting up
    to 300 s (longer than one `bw` step's 120 s) for another `pooltime secrets` command; the
    doctor waits about 2 s and shows an Info line when Bitwarden is busy. A vault found unlocked
    is locked first, a safety net that rarely applies with the real `bw` (it reports `unlocked`
    only with `BW_SESSION` set, and pooltime removes it). The lock is not re-entrant.
  - No deploy key is written to disk by pooltime.
  - `bw`'s own `data.json` in the private folder holds the vault encrypted, as `bw` always does.
- **The source seam.** Values come from a `SecretSource` (`bw` collection now, `bws` project as the
  fallback), so switching to Secrets Manager later changes only that.
- **Doctor.** `pooltime agent doctor` says whether `bw` is installed, whether the login file is
  there and private, whether unlock works, and which collections it sees. It never shows values or the
  account.
- **Speed.** A run costs about 1–3 s for unlock and sync, which is fine for deploys.

### Guarding use: auto mode rules, not prompts

- **Why rules, not prompts:** a deploy started from the phone runs unattended, so a permission
  prompt would stall it.
- **Built (phase 2):** `src/secrets/guard.rs` adds these to each served profile's
  `settings.json` (user scope: the classifier reads `autoMode` only from there, with
  `CLAUDE_CONFIG_DIR` naming the profile; project and local settings are not read for it):
  - `permissions.deny`: `Read(~/.pooltime/secrets/**)`, `Edit(~/.pooltime/secrets/**)`. These
    resolve before the classifier and are absolute. The Read deny also stops the Bash file
    commands Claude Code recognizes (`cat`, `head`, `sed`, redirections) but not subprocesses
    (`python`, `sh -c`); the prose rules cover those.
  - No rule about running `bw` itself (an earlier draft denied `Bash(bw:*)`): without the creds
    file a session can't unlock the fleet vault, so blocking the file is what matters, and rules
    that only mention `~/.pooltime/secrets` do nothing on a machine with no such folder. Config
    sync carries the rules to every machine, the laptop included, whose sessions use `bw` to
    manage Deploy.
  - `autoMode.environment`: what `pooltime secrets run <collection> -- <cmd>` does.
  - `autoMode.allow`: `pooltime secrets run Deploy -- <the repo's own deploy, release or
    infra-apply command>` when the user asked for that deploy, release or infra update.
  - `autoMode.soft_deny`: `pooltime secrets run` for anything not asked for, or with a command
    that prints, copies, uploads, encodes or writes the environment or a key.
  - `autoMode.hard_deny`: reading or copying anything under `~/.pooltime/secrets` by any means
    other than pooltime's own commands (`pooltime secrets run/list/setup/guard`,
    `pooltime agent doctor`), or pointing `bw` at pooltime's private folder
    (`BITWARDENCLI_APPDATA_DIR=~/.pooltime/secrets/bw`). The exception is needed because
    nothing overrides a hard_deny, `allow` included. Earlier drafts' texts (one forbade running
    `bw`, one had no exception) are replaced in place.
  - Each `autoMode` list gets `"$defaults"` first when it lacks it (a list without it loses the
    built-ins). The owner's entries and order stay. A deny rule is recognized by its exact text;
    an auto mode rule by its exact text or a marker phrase (`pooltime secrets run`, or
    `.pooltime/secrets` for `hard_deny`), so a reworded rule is not added twice.
  - Written atomically through `claude_code::patch_json` (keeps unknown keys and key order,
    2-space indent, refuses a file that isn't a JSON object); a one-time backup
    `settings.json.pooltime-bak` (mode 0600, never overwritten).
  - Commands: `pooltime secrets guard [--profile DIR]... [--check]` (default: every profile the
    agent's service serves, resolved as the service does, never from the caller's
    `CLAUDE_CONFIG_DIR`; `--check` exits 1 when one lacks them), for the fleet's provisioning step;
    `pooltime agent doctor` reports `present / missing / partly` per served profile when the
    login file exists, and warns about a `permissions.allow` rule that lets
    `pooltime secrets run` skip the classifier; `pooltime agent doctor --fix` asks per
    profile (with no terminal it prints the `guard --profile` command); `pooltime secrets setup`
    ends with a one-line hint when a served profile lacks them.
  - Config sync shares `settings.json`, so the rules reach the profile on every machine.
- **Owner's policy:** `Deploy` holds non-production keys only; production credentials stay in
  GitHub Actions secrets.
- **Limits, stated plainly:**
  - **Masking is a guard rail, not a boundary.** The boundary is what the fleet account can read
    (only Deploy) plus the classifier's judgment.
  - **Any mini holding the fleet account can read all of Deploy.** Keep Deploy to deploy keys.
  - **Any program running as the user on a mini can read the login file**, and so the fleet
    account's API key and master password. That is why the account is view-only on Deploy. The
    guard rules keep Claude sessions away from the file, but a program a session writes and runs
    can still read it.
  - **Revocation** means rotating the fleet account's API key and password, then running
    `pooltime secrets setup` on the minis.

### Phone and fleet flow

The owner (or a listener session) asks for a deploy. A session on a mini runs
`pooltime secrets run Deploy -- ./deploy.sh` there. The laptop is not involved.

### Errors

- No setup: `no Bitwarden login on this machine: run pooltime secrets setup`.
- `bw` missing: install hint (`brew install bitwarden-cli`).
- Unlock failed: the password changed, so run setup again.
- An unknown collection: the visible ones are listed.
- A key name that isn't a valid variable: named.
- The command's own failure: its exit code is passed through.
- No error text ever includes a value or the account.

## Phases (each a PR)

1. `pooltime secrets setup | list | run` with the `bw` source, masking and doctor checks. Tests use
   a stub `bw` on PATH: no network, no real vault.
2. Auto mode rules (built): the open questions were checked on a scratch profile (user-scope
   `autoMode` is read, `"$defaults"` must be kept, deny resolves first); `pooltime secrets guard`
   writes the rules and `pooltime agent doctor --fix` offers them after asking.
3. (Only if needed) the `bws` source for Secrets Manager on Teams.

## Left to the builder

- How the masker buffers values split across output chunks (per line, like the plugin log masker,
  plus a carry-over for long lines).
- The login file's format.
- Parsing `bw`'s JSON (item types, custom field types; hidden fields count as values).
