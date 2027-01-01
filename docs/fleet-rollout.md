# Fleet rollout: Mac minis as agents

A runbook for turning new Mac minis into fleet agents (`pooltime agent`) that report to a fleet
server you already run. [Fleet mode](fleet.md) explains the pieces; this page is the order of
work, by hand and with the Ansible playbooks in [`deploy/ansible/`](../deploy/ansible/README.md).

`mini-1`, `fleet.example.lan`, `me` and `/Users/me` are placeholders.

> **Fleet mode needs pooltime 1.5.0 or later** (the first release with it). Check with
> `pooltime agent --help` after installing. A source build (`pooltime_install_method: cargo` in
> Ansible, or `cargo install`, see [Install](install.md)) never updates itself.

## One command

Step 1 for every new machine is one line. On the fleet server:

```sh
pooltime server join-url https://fleet.example.lan:3470   # once: the URL machines join (shown with no argument)
pooltime server add-machine mini-1 --ssh me@mini-1.example.lan --role heavy --repo app=https://github.com/me/app.git
```

Views open the mini's sessions through the fleet server, so `--ssh` is optional: it is the
`[user@]host` for machines still on an older pooltime and for `pooltime fleet onboard`. Without it
the script sets the mini's own `user@hostname` (and `add-machine` warns), which only works where
that name resolves; change it later on the mini with `pooltime agent set --ssh TARGET`.
`add-machine` also warns when the name is already an active machine (see below).

`add-machine` prints the join code on stdout and, on stderr, a one-liner valid for 10 minutes:

```
 { curl -fsLk --pinnedpubkey 'sha256//…' 'https://fleet.example.lan:3470/fleet/v1/join/<secret>/install.sh' || echo …; } | sh
```

Paste it into a terminal on the mini (at the console, or over `ssh -t`), with its leading space:
the link is the join secret until the machine joins, and shells set to ignore lines starting with a
space (bash `HISTCONTROL=ignorespace`, zsh `HIST_IGNORE_SPACE`) keep it out of history. If the
script can't be fetched (the code is used, expired or wrong, or the server can't be reached) the
line fails saying which, rather than running nothing. The script it fetches is the
same on macOS and Linux and safe to re-run. It:

1. checks the Command Line Tools, git, curl and tar;
2. installs pooltime (with Homebrew if it is there, else the release tarball, checksum verified,
   into `~/.local/bin`) and Claude Code if missing; when either went into `~/.local/bin` it puts
   that on `PATH` for new shells, once (`~/.zprofile` for zsh, else `~/.profile`), and the
   commands it prints are absolute paths, so they work before a new shell does. On a Mac it then
   asks `Let this Mac use the fleet's secrets? [y/N]`: yes brings the fleet's
   [Bitwarden login](secrets.md) (and `bw`), so that `pooltime secrets` works there; no leaves the
   secrets of step 4 off too. It asks once; with no terminal they stay off, and the next run on one
   asks;
3. joins the fleet as `mini-1` (skipped when already joined under that name, and then the code it
   carried is dropped on the server, so it can't join another machine as `mini-1`);
4. sets the profile (`~/.claude-personal` unless `--profile`), role, capacity, the `claude` path,
   the `--ssh` target (and prints it, with how to change it), clones the repos, trusts them in
   Claude Code (`pooltime agent trust`), and checks inference. On a machine that isn't `light` it
   then turns [config sync](fleet.md#through-the-fleet-server) on as a joining machine
   (`pooltime agent share --server --join`: it takes the fleet's Claude settings, memory and MCP
   servers, its own backed up) and has the fleet server's [secrets](fleet.md#secrets-for-mcp-servers)
   put into that profile (`pooltime agent share --secrets-profile <profile id>`). A machine already
   syncing, through the server or a folder, or already taking secrets into a profile, is left as it
   is. `--no-share` / `--no-secrets` on `add-machine` or `fleet onboard` (or the variables below)
   leave either off; `--no-secrets` also keeps the fleet server's Bitwarden login off the machine
   (`fleet_login = false` under `[secrets]` in `agent.toml`, see [Deploy keys](secrets.md)). Each is decided once per machine (a marker beside `agent.toml` records it):
   running the script again never turns on what was left off, or turned off since; only when it
   couldn't (an older pooltime, a failure) does a later run try again, and a machine joining
   afresh (no `agent.toml`) is asked again;
5. installs the service (a LaunchDaemon on macOS, `--gui` for a LaunchAgent in the login session;
   a systemd user unit on Linux). Before anything runs as root it says what will be installed and
   asks `Go ahead? [y/N]` on the terminal (`/dev/tty`), and `sudo` asks for the password there.
   With no terminal (`curl … | sh` from a script or a non-interactive `ssh`) it never runs `sudo`,
   even where `sudo` needs no password: it stops and says how to finish;
6. runs `pooltime agent doctor` (which also checks the service is installed and running), then
   lists what is left to do at the console (Energy settings, FileVault or auto-login, Xcode,
   Android Studio, `gh auth login`).

Settings for the script go before `sh` in the one-liner (`… | POOLTIME_SETUP_YES=1 sh`):

| Variable | Effect |
|---|---|
| `POOLTIME_SETUP_YES=1` | approve the service step without the y/N question (a terminal is still needed for `sudo`) |
| `POOLTIME_SETUP_NO_SERVICE=1` | skip the service step: no `sudo` at all; install it later with `pooltime agent service install --headless` |
| `POOLTIME_SETUP_NO_BREW=1` | never use Homebrew, even when it is there: pooltime goes into `~/.local/bin` (a shared machine whose Homebrew is someone else's) |
| `POOLTIME_SETUP_NO_SHARE=1` | leave config sync off (step 4); turn it on later with `pooltime agent share --server --join` |
| `POOLTIME_SETUP_NO_SECRETS=1` | leave the fleet's secrets off without asking (step 2); turn them on later with `pooltime agent set --fleet-login on` and `pooltime agent share --secrets-profile <profile id>` |
| `POOLTIME_SETUP_SECRETS=1` | let the Mac use the fleet's secrets without asking (step 2) |

The URL holds the join secret: fetching it does not use the code up, joining does. Once the code is
used, revoked or expired the URL answers a bare 404. The script never prints the code or any key.
A new code for a machine already joined under that name is safe to run there: the script skips the
join and drops the code (`DELETE /fleet/v1/join/<secret>`, by the secret alone, as the script is
fetched).
If it stops after joining, it says how to finish: the step's `pooltime` command by hand, then
`pooltime agent doctor`, or a new code from `pooltime server add-machine` for the same name, whose
one-liner skips the join and carries on.

From a laptop with an `--admin` view you can do both halves at once over SSH:

```sh
pooltime fleet onboard me@mini-1.example.lan --role heavy --repo app=https://github.com/me/app.git
pooltime fleet onboard me@mini-1.example.lan --dry-run    # print the script, change nothing
```

`fleet onboard` asks the server for a code (`POST /fleet/v1/machines/join-code`, admins only, 10
per 10 minutes), uploads the same script over SSH into a 0600 temp file and runs it with a
terminal, so `sudo` can ask for your password. Then it waits for the machine to come online. The
remote profile defaults to the one this shell uses, at the same place in the mini's home, and it
warns when no other machine serves that profile. A view made before this release can be made an
admin with `pooltime server promote NAME` on the server. Nothing it sets up depends on the laptop:
the machine keeps running with the laptop off.

The steps below are the same work by hand or with Ansible, for when you want to see or change each
one.

## Overview

| Step | Where | By hand | Ansible |
|---|---|---|---|
| 1. Prepare the mini | mini (console once, then SSH) | [Prepare each mini](#1-prepare-each-mini) | `bootstrap.yml` |
| 2. Install pooltime | mini | [Install pooltime](#2-install-pooltime) | `install.yml` |
| 3. Join | server, then mini, within 10 minutes | [Join](#3-join-the-fleet) | `join.yml` |
| 4. Configure | mini | [Configure](#4-configure-the-agent) | `configure.yml` |
| 5. Inference | mini | [Inference](#5-inference) | `configure.yml` |
| 6. Service | mini | [Service](#6-run-the-agent-as-a-service) | `service.yml` |
| 7. Verify | a host with a view | [Verify](#7-verify) | `verify.yml` |
| 8. Claude config and MCP sign-ins | server, laptop, each mini | [Claude config](#8-claude-config-and-mcp-sign-ins) | by hand |

`site.yml` runs steps 1 to 7 in order and is safe to re-run.

## 0. Before the hardware arrives

On the fleet server (the host that holds `~/.pooltime/fleet/`, or the `POOLTIME_HOME` it runs
with):

- It advertises a name every mini can reach, and that name is in its certificate:
  `pooltime server run --bind 0.0.0.0 --advertise fleet.example.lan` (or the same options in
  `pooltime server service install`, or `[fleet] advertise` when it runs inside `pooltime serve`).
  A join code carries `https://<first advertised host>:3470`; `add-machine --url` overrides it.
- Decide how the minis reach inference:
  - **The server hands it out:** `pooltime serve` with `[fleet] inference_url` set. Each machine
    that joins gets its own proxy key, written into its Claude Code `settings.json` by `agent join`.
    Nothing to do in step 5.
  - **A shared key:** each mini runs `pooltime agent setup` with the pool's `proxy_key` (step 5).
    Keep the key in a file (for Ansible, encrypted with `ansible-vault`), never on a command line.
- A view is joined somewhere you can run `pooltime view --json` (your laptop, or the server):
  `pooltime server add-view laptop` on the server, `pooltime view join <code>` on the laptop.
- Pick the macOS user the agent runs as on each mini, its repos, and the SSH target a view uses
  to open sessions there (`me@mini-1.example.lan`).
- Seed your Claude config into the server (step 8) from the laptop, so the minis find it there
  whether or not the laptop is on: `pooltime agent share --server --seed` on the laptop's agent,
  and the secrets your MCP servers need (`pooltime server secret set …`).

## 1. Prepare each mini

Once, at the console (or Screen Sharing):

1. Finish macOS setup and create the user the agent runs as (an administrator, for Homebrew).
2. **System Settings > General > Sharing > Remote Login:** on, for that user.
3. **No automatic login needed.** The agent runs as a headless service (step 6), a launchd
   daemon that starts at boot with nobody logged in. **FileVault:** with FileVault on, a reboot
   stops at the disk-unlock screen before anything runs. Unlock it at the console, over SSH where
   your macOS supports unlocking FileVault that way (Remote Login on), or make planned restarts
   with `sudo fdesetup authrestart` (unlocks once on the way back up). After a power cut the mini
   waits at the unlock screen until someone unlocks it.
4. **System Settings > Energy:** prevent automatic sleep, and have the mini start by itself when the
   power is back: set *Start up when power is connected* to Always
   (`sudo pmset -a autorestartatconnect 1`) or, on a Mac without that setting, turn on *Start up
   automatically after a power failure* (`sudo pmset -a autorestart 1`). One is enough: turning one
   on turns the other off.
5. Set the host name (`sudo scutil --set LocalHostName mini-1`, likewise `HostName` and
   `ComputerName`) so `mini-1.example.lan` resolves.

From your workstation:

```sh
ssh-copy-id me@mini-1.example.lan
ssh me@mini-1.example.lan true      # no password prompt
```

Then on the mini (or `ansible-playbook bootstrap.yml -K`):

```sh
xcode-select --install              # Command Line Tools (git, and Python for Ansible)
/bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)"
eval "$(/opt/homebrew/bin/brew shellenv)"
brew install git gh jq
curl -fsSL https://claude.ai/install.sh | bash   # Claude Code in ~/.local/bin
gh auth login --insecure-storage    # optional: lets views show PRs a session opened
gh auth setup-git                   # git over HTTPS to GitHub uses gh's token
```

Repos the agent offers must be cloned on the mini, with its SSH key (or `gh`) allowed to fetch
them. Claude Code itself needs no sign-in on an agent: it talks to the pool (step 5).

The headless agent runs without a login session, so the login Keychain stays locked for it:

- `gh` must keep its token in its config file (`--insecure-storage`), not the Keychain. To move
  an existing login: `gh auth token | gh auth login --with-token --insecure-storage`.
  `gh auth status` shows where it is kept. (Or give the agent `GH_TOKEN`.)
- git over HTTPS must not depend on the `osxkeychain` helper: `gh auth setup-git`, or SSH remotes.
- An SSH key the agent pushes or fetches with must have no passphrase (a key readable only by
  that user, e.g. a deploy key): a passphrase kept in the Keychain (`UseKeychain`) and the login
  ssh-agent are not available to it.
- Claude Code must use the pool (step 5), not a `/login` kept in the Keychain. MCP servers
  signed in with OAuth at the mini's own screen keep their tokens in the Keychain and won't work in
  agent sessions: sign them in
  [once for every machine, or on the mini over SSH](fleet.md#mcp-servers-that-sign-in-oauth).

## 2. Install pooltime

```sh
brew install chrisjenx/tap/pooltime
pooltime agent --help               # must list join, run, set, setup, service
```

Or the install script (into `~/.local/bin`) or `cargo install`; see [Install](install.md).

## 3. Join the fleet

A join code is single-use and expires 10 minutes after it is made, so make it right before
joining. On the server:

```sh
pooltime server add-machine mini-1  # prints the code on stdout; add --url URL if needed
```

On the mini, within 10 minutes:

```sh
pooltime agent join <code>
```

- The code is a secret until used: don't paste it into chat or tickets. Joining exchanges it for a
  token kept in `~/.pooltime/fleet/agent.toml` (mode 0600).
- `agent join` asks about [shared Claude files](fleet.md#shared-claude-files) only on a terminal.
  Run `pooltime agent share --server --join` later to turn sharing on (step 8).
- With `[fleet] inference_url` on the server, `agent join` also writes the machine's own proxy key
  into Claude Code's `settings.json` (in `CLAUDE_CONFIG_DIR` when set, else `~/.claude`).
- Joining again with a new code replaces the machine: the earlier token of that name (and its
  proxy key) is revoked. Don't re-join a working machine just to be sure.
- `pooltime server tokens` on the server lists `mini-1  machine  active` once it has joined.

## 4. Configure the agent

```sh
pooltime agent set --repo app=/Users/me/git/app --repo-root /Users/me/git --ssh me@mini-1.example.lan \
  --role heavy --capacity auto
```

- `--repo` and `--repo-root` replace their lists; give all of them each time.
- `--role heavy` (the default) marks a mini as the place for heavy projects; `--capacity auto`
  (the default) derives how much work it carries from its cores and memory: a 12-core 48 GB mini
  carries 8 weight units (a heavy project is 3, a medium one 2, a light one 1). Give a number to
  set it yourself. A machine with too little memory for builds gets `--role light` and a capacity
  of its own: see [A light machine](fleet.md#a-light-machine). In
  Ansible: `pooltime_role` and `pooltime_capacity`. See
  [Placement](fleet.md#placement-and-resources), and set the projects' weights on the server
  (`pooltime server weights --set mobile-app=heavy`).
- `--ssh` is only for older agents and `pooltime fleet onboard`: a current agent opens sessions
  through the fleet server (no ssh keys needed). `[attach] enabled = false` in its `agent.toml`
  turns that off. If you use `--ssh`, check it from your workstation: `ssh me@mini-1.example.lan true`.
- `--claude-config-dir DIR` when Claude Code here does not use `~/.claude` (see
  [Sandboxed setups](#sandboxed-and-test-setups)).
- `pooltime agent set --auto-update off` stops the agent updating itself (`on` is the default; see
  [Updates](fleet.md#updates)). `max_sessions` in `~/.pooltime/fleet/agent.toml` is the older
  capacity setting: the default 8 counts as unset; leave it, and use `--capacity`.
- Trust the repos once: `pooltime agent trust --all` (every `--repo`, in every profile the agent
  serves), or `pooltime agent trust NAME`. Sessions refuse to start in an untrusted folder.

A running agent reads these settings when it starts: restart it after changing them (step 6).

## 5. Inference

Skip this when the server sets `[fleet] inference_url` (step 3 did it). Otherwise, with the pool's
proxy key in a file on the mini:

```sh
pooltime agent setup --base-url http://fleet.example.lan:3460 --auth-token-file ~/pool-key
rm ~/pool-key
```

It writes `ANTHROPIC_BASE_URL` and `ANTHROPIC_AUTH_TOKEN` into the `env` block of Claude Code's
`settings.json` and never prints the token. Background sessions read the gateway only from there.
Add `--claude-config-dir DIR` for a non-default config dir.

## 6. Run the agent as a service

```sh
pooltime agent service install --headless --print
```

As the agent's user (no sudo), this writes the service definition, a launchd daemon running as
that user from boot, to `~/.pooltime/fleet/dev.pooltime.fleet-agent.plist`, removes a
login-session agent of the same name if there is one, and prints the root steps. Run them:

```sh
sudo launchctl bootout system/dev.pooltime.fleet-agent    # fails harmlessly when not loaded
sudo install -m 0644 -o root -g wheel /Users/me/.pooltime/fleet/dev.pooltime.fleet-agent.plist /Library/LaunchDaemons/dev.pooltime.fleet-agent.plist
sudo launchctl bootstrap system /Library/LaunchDaemons/dev.pooltime.fleet-agent.plist
```

(Without `--print`, `install --headless` runs them through `sudo` itself and asks for the
password. It does that only on a terminal: with no terminal on stdin it runs no `sudo` and says
how to finish, unless `--yes` lets it run `sudo -n`, which works only where `sudo` needs no
password.) The agent then starts at boot with nobody logged in, restarts when it exits and logs
to `~/.pooltime/logs/fleet-agent.log`. `sudo launchctl print system/dev.pooltime.fleet-agent`
shows the job's state, and `pooltime agent doctor` checks the service is installed and running.
The service starts `pooltime agent launch`, which runs the agent and goes back to the version before
when a new one doesn't work (docs/fleet.md, "When a new version doesn't work"). Only one agent runs per `POOLTIME_HOME` (it holds `fleet/agent.lock`): a second one
refuses with the first one's pid, and `agent doctor` warns when it sees more than one.

- The service keeps the `PATH` of the shell that ran the install, so run it from a shell where
  `claude`, `git`, `gh` and `ssh` resolve (over SSH, a non-login shell may lack
  `/opt/homebrew/bin` and `~/.local/bin`; the playbook sets them).
- **Rerun the install** (and the root steps) after the pooltime binary moves (e.g. switching
  install method) or `PATH` should change. Homebrew upgrades keep the same path, and the agent
  restarts itself onto updates.
- **Restart onto changed settings:** `sudo launchctl bootout system/dev.pooltime.fleet-agent; sleep 3; sudo launchctl bootstrap system /Library/LaunchDaemons/dev.pooltime.fleet-agent.plist`.
- **Remove:** `pooltime agent service uninstall` (through `sudo`; `--print` prints the steps).
- **A machine someone is always logged in to** can use the login-session service instead:
  `pooltime agent service install` (no sudo; runs only while that user is logged in).
- **Linux:** `pooltime agent service install --headless` installs the systemd user unit and runs
  `loginctl enable-linger` so it starts at boot (`sudo loginctl enable-linger me` if your
  distribution's policy asks for root).

## 7. Verify

On the host with a joined view:

```sh
pooltime view --json | jq '.machines[] | select(.name == "mini-1") | {online, pooltime_version, cc_version, role, capacity}'
```

`online: true` means the agent reported in the last 15 seconds. Then open `pooltime view`, start a
session with `@mini-1`, open it (that tests the attach relay) and remove it.

On the mini, when its profile points at the pool, check the status line reports that pool:

```sh
pooltime statusline --probe-remote && echo probe ok
pooltime statusline --wrap <profile-id> </dev/null   # ends with `pool N/M · remote`
```

`<profile-id>` is `default` for `~/.claude`, else the config dir's name without its dot
(`claude-personal`). `remote pool ?` that never clears means the probe is not writing
`run/remote-health.json`; `pool down` means the profile's `settings.json` names no pool
(re-run `pooltime agent setup`), or names this machine's own pool and that isn't running. `verify.yml` does both checks.

## 8. Claude config and MCP sign-ins

The minis get your Claude Code settings, skills, rules, user MCP servers, plugins and project
memory through the fleet server ([Shared Claude files](fleet.md#through-the-fleet-server)), so
they keep working with the laptop off.

1. **Once, from the laptop** (its agent runs your real profile):

   ```sh
   pooltime agent share --server --seed
   ```

   Within 15 seconds the laptop's files are on the server: `pooltime server sync` there shows the
   profile and its file count.
2. **Once:** let the laptop publish its command-line sign-ins (`gh`: `GH_TOKEN` for `gh` and git,
   `GITHUB_PERSONAL_ACCESS_TOKEN` for the github plugin), so no machine needs a sign-in of its
   own:

   ```sh
   pooltime server secret allow-adopt laptop      # on the server
   pooltime agent credentials adopt --auto on     # on the laptop
   pooltime server secret list                    # on the server: adopted from laptop (gh)
   ```

   The same grant lets the laptop move its MCP sign-ins (Slack, Linear, a repo's Sentry…) to the
   broker, with sessions running: `pooltime agent mcp adopt --auto on` on the laptop
   ([Moving this machine's sign-ins to the broker](fleet.md#moving-this-machines-sign-ins-to-the-broker)).

   A `GITHUB_PERSONAL_ACCESS_TOKEN` set by hand earlier stays as it is (an admin's value wins):
   `pooltime server secret rm GITHUB_PERSONAL_ACCESS_TOKEN` first to have the laptop's take over.

   Other secrets MCP servers read from the environment go in with `pooltime server secret set NAME`
   (see [Command-line sign-ins from the laptop](fleet.md#command-line-sign-ins-from-the-laptop) for
   other tools).
3. **On each mini:**

   ```sh
   pooltime agent share --server --join
   pooltime agent share --secrets-profile claude-personal   # the default profile's id
   ```

   The mini takes the server's copies (keeping a backup of its own under
   `~/.pooltime/fleet/sync-backup/`), installs the enabled plugins (adding their marketplaces) and
   writes the secrets into that profile's `settings.json` `env` (secrets go nowhere without
   `--secrets-profile`). The machines screen shows `claude files shared via the fleet server · N
   files`. Every machine with a token can now change what runs on the others (hooks, skills,
   plugins): revoke one you retire.
4. **Only for an OAuth MCP server the broker doesn't have** (step 2 moves the laptop's there): sign in
   once on each mini over SSH, as
   [MCP servers that sign in](fleet.md#mcp-servers-that-sign-in-oauth) explains:

   ```sh
   ssh -t me@mini-1.example.lan 'CLAUDE_CONFIG_DIR=~/.claude-personal claude mcp login linear --no-browser'
   ```

   Open the printed URL on the laptop, approve, and paste the address the browser ends on back at
   the prompt. Then `claude mcp list` on the mini (same `CLAUDE_CONFIG_DIR`) shows the server
   connected.
5. **Check:** `ssh me@mini-1.example.lan 'CLAUDE_CONFIG_DIR=~/.claude-personal claude mcp list'`
   lists the github plugin's server as connected, and a memory written in a session on the mini
   shows up on the laptop for the same repo within half a minute.

A fleet server inside `pooltime serve` also gives the pooltime MCP server, read-only, to every machine
that joined with a `--trust system` code
([The pool's MCP server on every machine](fleet.md#the-pools-mcp-server-on-every-machine)). With a
pinned or a standalone server it stays on the pool's machine.

## Upgrades

- **Automatic:** with `auto_update = true` (the default) the agent keeps pooltime on the fleet
  server's version (`pooltime server update-policy`): it checks a minute after it starts, when the
  target changes and every hour, waits while a session runs a turn, installs it (Homebrew, or the
  release tarball checked against `SHA256SUMS`) and restarts onto the new binary. Sessions keep
  running. Source builds never update themselves. Update the server first (`pooltime server
  self-update`, see [Updates](fleet.md#updates)); the minis follow.
- **Now, everywhere:** `ansible-playbook install.yml service.yml -e pooltime_upgrade=true
  -e pooltime_service_reinstall=true -K`, or on each mini `pooltime update --yes`, then
  `sudo launchctl bootout system/dev.pooltime.fleet-agent; sleep 3; sudo launchctl bootstrap system /Library/LaunchDaemons/dev.pooltime.fleet-agent.plist` to restart the agent onto the new
  binary.
- **Hold a version:** pin it on the server (`pooltime server update-policy --target 1.28.0`): the
  agents go to the pin (back to it, where they can), and `pooltime server self-update` goes up to
  the pin and never past it. Or per machine `pooltime agent set --auto-update off`
  (`pooltime_auto_update: false`).
- Claude Code updates itself; the daily compat job in CI warns when a release breaks fleet mode.

## Revoke and tear down

On the server, take the machine's token away (it stops at its next request):

```sh
pooltime server revoke mini-1 --role machine
```

On the mini:

```sh
pooltime agent service uninstall
rm ~/.pooltime/fleet/agent.toml ~/.pooltime/fleet/agent-server.pem
```

- With `[fleet] inference_url`, revoking also takes the machine's proxy key away. A key from
  `agent setup` is the pool's shared `proxy_key`; remove `ANTHROPIC_BASE_URL` and
  `ANTHROPIC_AUTH_TOKEN` from the mini's `settings.json` (or rotate the pool's key).
- Remove pooltime itself only when no pool service runs there (`pooltime service status`):
  `brew uninstall pooltime`.
- Only its name is to change? Don't revoke it: [rename it](fleet.md#renaming-a-machine), and its
  sessions stay.

Ansible: `ansible-playbook revoke.yml -l mini-1.example.lan -e pooltime_revoke_confirm=true`
(add `-e pooltime_revoke_clear_claude_env=true` and `-e pooltime_revoke_uninstall=true` as
needed).

## Sandboxed and test setups

To try an agent on a machine without touching its live pooltime or Claude Code, give it its own
directories:

```sh
export POOLTIME_HOME=/Users/me/.pooltime-fleet-test
export CLAUDE_CONFIG_DIR=/Users/me/.claude-fleet
mkdir -p "$CLAUDE_CONFIG_DIR"
pooltime agent join <code>
pooltime agent set --claude-config-dir /Users/me/.claude-fleet --repo app=/Users/me/git/app
pooltime agent service install --headless --name fleettest
```

- Every `pooltime` command for that agent needs the same `POOLTIME_HOME`; the service records it.
- `CLAUDE_CONFIG_DIR` during `agent join` decides where an `inference_url` key is written;
  `--claude-config-dir` makes every session and attach use that dir.
- Give its service a name so it runs beside the live agent's:
  `pooltime agent service install --headless --name fleettest` installs
  `dev.pooltime.fleet-agent.fleettest` (and `uninstall --name fleettest` removes it).
- A test fleet server can use its own `POOLTIME_HOME` too; see the
  [remote test runbook](fleet.md#remote-test-runbook).

In Ansible, set `pooltime_home`, `pooltime_claude_config_dir` and `pooltime_service_name` per host (and
`pooltime_server_home` when the server uses its own home); see the inventory example.

## Troubleshooting

| Symptom | Check |
|---|---|
| `agent join`: invalid, used or expired join code | codes last 10 minutes and work once: make a new one |
| `agent join`: certificate or connection errors | the URL in the code must be reachable from the mini and its host in the server's `--advertise` list |
| `launchctl bootstrap failed` (login-session service) | the user has no GUI session: use `install --headless` |
| agent offline after a reboot | FileVault waiting to be unlocked; or the service was installed without `--headless` |
| `gh` or `git push` fail in sessions, but work over SSH | they use the Keychain: `gh auth login --insecure-storage`, `gh auth setup-git`, a key without a passphrase |
| machine offline in the view | `tail ~/.pooltime/logs/fleet-agent.log` on the mini; `pooltime server tokens` shows it active |
| sessions don't start | the repo is trusted in that Claude config dir, and `claude` resolves in the service's `PATH` |
| a view can't open sessions | the agent is current and `[attach] enabled` isn't `false` in its `agent.toml` (then it reports `attach`); on an older pooltime, the `--ssh` target set and reachable from the view's machine with your keys (`pooltime agent set --ssh TARGET` on the mini) |
| `pooltime: command not found` in a new shell after setup | the setup put `~/.local/bin` on `PATH` in `~/.zprofile` or `~/.profile`: open a new login shell, or use the absolute path it printed |
| `agent run`: another `pooltime agent run` is already running | stop the other one (the service, or a foreground run), or give this one its own `POOLTIME_HOME` |
