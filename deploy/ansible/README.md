# Ansible: Mac minis as fleet agents

Playbooks that turn Macs into pooltime fleet agents reporting to an existing fleet server. The
runbook they automate, with the manual steps and the reasons: [docs/fleet-rollout.md](../../docs/fleet-rollout.md).

## Layout

| File | Does |
|---|---|
| `site.yml` | everything below in order; safe to re-run |
| `bootstrap.yml` | Command Line Tools, Homebrew, `git`/`gh`/`jq`, Claude Code; optional `gh` sign-in (needs sudo: `-K`) |
| `install.yml` | pooltime via Homebrew, the install script or cargo; `-e pooltime_upgrade=true` upgrades |
| `join.yml` | mints a join code on the server (`delegate_to`) and redeems it on the mini, only when not joined |
| `configure.yml` | `agent set` (repos, repo roots, SSH, Claude config dir), `max_sessions`/`auto_update`, `agent setup` for inference |
| `service.yml` | `agent service install` (launchd, GUI session) and a check that it runs |
| `verify.yml` | waits until the machine is online in `pooltime view --json` |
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
ansible-playbook configure.yml --ask-vault-pass               # changed repos/settings (restarts agents that changed)
ansible-playbook install.yml service.yml -e pooltime_upgrade=true -e pooltime_service_reinstall=true
ansible-playbook verify.yml
ansible-playbook revoke.yml -l mini-1.example.lan -e pooltime_revoke_confirm=true
```

`-K` (sudo password) is needed by `bootstrap.yml` only; `--ask-vault-pass` only when a vaulted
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
- **GUI session check.** `service.yml` fails early when the user has no GUI session (no automatic
  login), instead of a `launchctl bootstrap` error.

## Sandboxed and test agents

Per host in the inventory:

```yaml
mini-3-test:
  ansible_host: mini-3.example.lan
  ansible_user: fleettest            # its own macOS user: one agent service per user
  pooltime_machine_name: mini-3-test
  pooltime_home: /Users/fleettest/.pooltime-fleet-test
  pooltime_claude_config_dir: /Users/fleettest/.claude-fleet
```

`pooltime_server_home` points the delegated server commands at a server running with its own
`POOLTIME_HOME`; `pooltime_view_host`/`pooltime_view_home` say where `verify.yml` runs
`pooltime view --json`.

## Validation

```sh
ansible-playbook -i inventory.example.yml --syntax-check site.yml revoke.yml
ansible-lint
```
