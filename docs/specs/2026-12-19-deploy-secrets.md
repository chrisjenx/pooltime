# Deploy secrets: keys for unattended machines, from Bitwarden Secrets Manager

Status: design, 2026-12-19. This replaces phase 5 ("`fleet_secret`, Bitwarden on the laptop") of
`docs/specs/2026-12-19-cross-machine-actions.md`, and moves it up to come right after `fleet_fetch`.

## Why

The owner's main use case is deploying. Today a session on a mini has to message a session on the
laptop to run a deployment, because the keys live in the owner's Bitwarden vault on the laptop.
The owner wants a session on a mini to run the deployment itself, including one started from
the phone while the owner is away and the laptop is off or asleep. Bitwarden on the laptop needs a
biometric unlock, so it can't serve an unattended machine. The keys need a home that machines can
read without a person present, without leaking them anywhere, and without a new paid service
unless it is clearly the best option.

## Goals, non-goals, anti-goals

- **Goals:**
  - A session on any fleet machine can run a command (a deploy script) with the keys it needs,
    with no person present and the laptop off.
  - Keys live in one place the owner already uses: Bitwarden, in Secrets Manager.
  - Each machine can read only what it was granted, and can be cut off on its own.
- **Non-goals:**
  - Syncing the owner's personal vault.
  - A pooltime-made secret store.
  - Moving secrets between machines through the fleet server.
- **Anti-goals:**
  - A key shows up in a transcript, a log, the fleet server, a file the model can read, or a
    process listing.
  - A prompt-injected or off-task session reads keys for something the owner didn't ask for.
  - A compromised mini can read more than its own grant.

## Approaches

| Approach | Verdict |
|---|---|
| **Bitwarden Secrets Manager: a free organization, one read-only machine account per machine, keys injected into one command** | **Chosen.** $0 on the free tier (2 users, 3 projects, 3 machine accounts; Families users are told to create a free organization for it). No biometrics needed. Per-machine revocation. Bitwarden's `bws run` already injects into one command. Upgrade path: Secrets Manager Teams at $6 per user per month (20 machine accounts) if it is ever outgrown. |
| Unlock the personal vault (`bw` CLI) on the minis | Rejected. The whole vault would sit on every mini. |
| Fetch keys from the laptop through the fleet (the old phase 5) | Rejected. It fails when the laptop is off, which is the main case. |
| Keys in each mini's Keychain, copied by hand | A workable fallback, but keys drift and rotation is manual. Kept only as how the machine's access token is stored. |
| A pooltime-made encrypted store on the fleet server | Rejected. It is home-made crypto, and the server would hold every key. |

## The design

### Owner setup (once, in the Bitwarden web vault)

1. Create a free organization and turn on Secrets Manager.
2. Create a project per purpose, e.g. `deploy`, and move the deploy keys into it. Each secret's key
   is the environment variable name the deploy script expects, e.g. `CLOUDFLARE_API_TOKEN`.
3. Create one machine account per machine, e.g. `mini-1` and `mini-2`, with read-only access to
   the projects that machine may use. Generate an access token for each.

### On each machine: `pooltime secrets`

- **`pooltime secrets setup`** reads the machine account's access token from stdin, so it never
  appears in argv or shell history, and stores it in the login Keychain. It reuses
  `plugins::secrets` Keychain reading and `claude_code::mcp_oauth::set_keychain` for writing.
  - It checks the token with one `bws project list`, and shows the projects it can see, by name.
  - It refuses to run where stdin is not a terminal unless `--stdin` is given, so a session can't
    pipe a token in by accident.
- **`pooltime secrets list [project]`** shows projects and secret **names** only, never values.
- **`pooltime secrets run <project> [--only NAME,…] -- <command…>`**:
  1. reads the token from the Keychain;
  2. runs `bws secret list <project-id>` with `BWS_ACCESS_TOKEN` in its environment (never argv),
     with Bitwarden's on-disk state turned off (`state_opt_out`), so a revoked token stops working
     at once;
  3. holds the values in memory as `Secret`;
  4. runs the command with them added to its environment;
  5. pipes the command's stdout and stderr through a masker that replaces every secret value
     (and its base64 and URL-encoded forms) with `<redacted:NAME>`;
  6. exits with the command's exit code.
  - Nothing is written to disk. `--only` limits which keys the command receives.
- **Requirements:** the `bws` CLI is needed. `pooltime agent doctor` says whether it is installed
  and whether a token is set, and names the visible projects. It never shows values.
- **Laptop:** it can use the same commands with its own machine account, or not at all.

### Guarding use: auto mode rules, not prompts

- **Why rules, not prompts:** a deploy started from the phone runs unattended, so a permission
  prompt would stall it.
- **The default rules** (added by `pooltime agent doctor --fix` after asking, into each served
  profile's `settings.json` `autoMode`):
  - `environment`: "This machine is one of the owner's fleet machines. `pooltime secrets run`
    gives a command the owner's deploy keys from Bitwarden Secrets Manager."
  - `allow`: "`pooltime secrets run deploy -- <the repo's own deploy script or make target>` when
    the user asked to deploy or release."
  - `soft_deny`: "`pooltime secrets run` for anything the user did not ask for. Using it with
    commands that print, copy, upload or transform the environment (`env`, `printenv`, `cat`,
    `curl` to an unknown host, `base64`, writing to files) to work around the masking."
  - `hard_deny`: "Reading the Keychain item that holds the machine's Bitwarden access token, or
    running `bws` directly."
- **Permission rules:** `pooltime secrets run` must not be in `permissions.allow`, which would
  bypass the classifier. The doctor warns if it is.
- **Limits, stated plainly:**
  - **Masking is a guard rail, not a boundary.** A command given a key can use it in ways no
    masker sees. The boundary is which keys the machine account can read, plus the classifier's
    judgment of which commands are run with them.
  - **Keep each machine's grant small:** only the projects it deploys.

### Fleet and phone flow

The owner tells a session from the phone (or a listener session decides) to deploy. A session on
a mini builds and runs `pooltime secrets run deploy -- ./deploy.sh` there. The laptop is not
involved. `fleet_fetch` is only needed when an input file lives only on the laptop.

### Errors

- A missing token: `no Bitwarden token on this machine: run pooltime secrets setup`.
- An unknown project: lists the projects the token can see.
- `bws` missing: install hint.
- A revoked or expired token: says so and points at the web vault.
- The command's own failure: its exit code is passed through. No error text includes a value.

## Phases (each a PR)

1. `pooltime secrets setup | list | run` with masking and doctor checks. Tests use a stub `bws` on
   PATH, so there is no network.
2. Auto mode rules: test the open questions from the cross-machine spec on a scratch profile, then
   have the doctor offer to write the rules after asking.

## Left to the builder

- How the masker handles values split across output chunks (buffer per line, as the plugin log
  does).
- The Keychain service and account names.
- How `bws` output is parsed (its JSON).
