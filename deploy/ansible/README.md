# Ansible: Mac minis as fleet agents

Playbooks that turn Macs into pooltime fleet agents reporting to an existing fleet server. The
runbook they automate, with the manual steps and the reasons: [docs/fleet-rollout.md](../../docs/fleet-rollout.md).

## Layout

| File | Does |
|---|---|
| `site.yml` | everything below in order; safe to re-run |
| `bootstrap.yml` | Command Line Tools, Homebrew, `git`/`gh`/`jq`, Claude Code; optional `gh` sign-in kept out of the Keychain, and `gh auth setup-git` (needs sudo: `-K`) |
| `install.yml` | pooltime via Homebrew, the install script or cargo; `-e pooltime_upgrade=true` upgrades |
| `join.yml` | mints a join code on the server (`delegate_to`) and redeems it on the mini, only when not joined |
| `configure.yml` | `agent set` (repos, repo roots, SSH, Claude config dir, role, capacity), `max_sessions`/`auto_update`, `agent setup` for inference |
| `service.yml` | `agent service install --headless --print` as the user, the printed root steps with become (only when the definition changed or the job isn't loaded), and a check that it runs |
| `verify.yml` | runs the remote pool probe and checks the status line reads `pool N/M · remote` (when a profile points at the pool), then waits until the machine is online in `pooltime view --json` |
| `revoke.yml` | revokes the token, removes the service and the agent's server files; optional cleanup |
| `roles/pooltime/defaults/main.yml` | every variable, with comments |

Hosts: group `fleet_server` (one host holding the fleet server's files; may be `localhost`) and
group `fleet_agents` (the minis).

## Setup

```sh
cd deploy/ansible
python3 -m venv .venv && . .venv/bin/activate && pip install ansible-core   # or use any Ansible
ansible-galaxy collection install -r requirements.yml
cp inventory.example.yml inventory.yml                          # gitignored
cp group_vars/fleet_agents.example.yml group_vars/fleet_agents.yml   # gitignored
$EDITOR inventory.yml group_vars/fleet_agents.yml
```

Secrets are files referenced by path, never values in YAML, and live in `secrets/` (gitignored):

```sh
mkdir -p secrets
pbpaste > secrets/pool-key && ansible-vault encrypt secrets/pool-key   # the pool's proxy_key
```

and in `group_vars/fleet_agents.yml`:

```yaml
pooltime_inference_base_url: http://fleet.example.lan:3460
pooltime_inference_token_file: "{{ playbook_dir }}/secrets/pool-key"
```

Skip the key when the server sets `[fleet] inference_url` (`agent join` then writes a per-machine
key). `pooltime_gh_token_file` works the same way for `gh`.

## Run

```sh
ansible-playbook site.yml -K --ask-vault-pass                 # new minis, end to end
ansible-playbook site.yml -K --ask-vault-pass -l mini-3.example.lan   # one new mini
ansible-playbook configure.yml -K --ask-vault-pass               # changed repos/settings (restarts agents that changed)
ansible-playbook install.yml service.yml -K -e pooltime_upgrade=true -e pooltime_service_reinstall=true
ansible-playbook verify.yml
ansible-playbook revoke.yml -K -l mini-1.example.lan -e pooltime_revoke_confirm=true
```

`-K` (sudo password) is needed by `bootstrap.yml`, and with the headless service (the default) by
`service.yml`, `revoke.yml` and any run that restarts agents (`configure.yml`, `join.yml`); `--ask-vault-pass` only when a vaulted
file is used. The playbooks are not written for `--check`: the join and service steps run
commands that check mode skips.

## How it stays safe and idempotent

- **Join once.** A mini counts as joined when its `agent.toml` names it and `pooltime server
  tokens` lists an active machine token of that name. Only then is the join skipped; otherwise a
  code is minted on the server and redeemed on the mini in the same run, one host at a time
  (codes are single-use and expire in 10 minutes). `-e pooltime_force_rejoin=true` re-joins,
  which revokes the machine's earlier token.
- **No secrets in output.** Tasks that carry the join code, the proxy key or the `gh` token run
  with `no_log: true`; the key reaches the mini as a temporary 0600 file that is removed after
  `agent setup`. `no_log` hides those tasks' results at any verbosity, errors included: a failed
  join says where to look without printing the code.
- **Changes restart the agent.** `configure.yml` reports a change only when `agent.toml` (or
  Claude Code's `settings.json`, through `agent setup`) changed. An `agent.toml` change reinstalls
  the service, which restarts the agent onto the new settings.
- **Headless service.** `pooltime_service_headless: true` (the default) runs the agent as a launchd
  daemon from boot with nobody logged in, so a rebooted mini comes back without a console login
  (once FileVault is unlocked; see the runbook). The service is reloaded only when the staged
  definition differs from the installed one (it changes with the binary path, `PATH` or
  `pooltime_home`), the job is not loaded, or `pooltime_service_reinstall` is true. Settings
  changes restart it with `launchctl kickstart -k`. On Linux hosts the user unit gets
  `loginctl enable-linger`.
- **Keychain-free credentials.** A headless agent can't read the login Keychain:
  `pooltime_gh_token_file` signs `gh` in with `--insecure-storage` (moving a Keychain login) and
  runs `gh auth setup-git`. SSH keys the agent uses must have no passphrase.
- **GUI session check.** With `pooltime_service_headless: false` (login-session service),
  `service.yml` fails early when the user has no GUI session, instead of a `launchctl bootstrap`
  error.

## Sandboxed and test agents

Per host in the inventory:

```yaml
mini-3-test:
  ansible_host: mini-3.example.lan
  ansible_user: me
  pooltime_machine_name: mini-3-test
  pooltime_service_name: fleettest   # dev.pooltime.fleet-agent.fleettest, beside the live agent
  pooltime_home: /Users/me/.pooltime-fleet-test
  pooltime_claude_config_dir: /Users/me/.claude-fleet
```

`pooltime_server_home` points the delegated server commands at a server running with its own
`POOLTIME_HOME`; `pooltime_view_host`/`pooltime_view_home` say where `verify.yml` runs
`pooltime view --json`.

## Validation

```sh
ansible-playbook -i inventory.example.yml --syntax-check site.yml revoke.yml
ansible-lint
```
