# pooltime

**One local endpoint for all your Claude and ChatGPT subscriptions, and every Claude Code session
on every machine in one place.**

- **Pool.** pooltime pools several Claude Max/Pro and ChatGPT (Codex) accounts behind
  `http://127.0.0.1:3460`, an Anthropic-compatible API that Claude Code talks to as if it were
  Anthropic. Each request goes to a healthy account with headroom left, conversations stay on the
  account they started on, and when one account hits its limit the next one takes over. It
  refreshes sign-ins, tracks every account's 5-hour and 7-day limits, warns before a login expires,
  and points your Claude Code profiles at the pool (and restores them when you disconnect).
- **Fleet mode** (preview). Run Claude Code sessions on several Macs and Linux machines and see
  them all in one terminal, the way `claude agents` shows one machine: start, open, reply to, pin
  and stop any of them from anywhere, or move a running one to another machine with its work.
- **Phone app** (preview, Android and iOS). Your fleet's sessions, live, with their transcripts,
  questions you answer with a tap, and chat through your pool.
- **Plugins** (preview). Integrations as plugins in any language. Built in: **Claude Jobs**, which
  sends you a Slack DM when a session waits on you and lets you answer from Slack.

It runs on macOS and Linux, and replaces the pool in bro-cli.

![pooltime dashboard](docs/img/dashboard-overview.png)

> **Terms of service.** Pooling consumer subscription accounts may violate the providers' terms of
> service. Whether and how you use pooltime with your accounts is your responsibility.

## 60-second quickstart

```sh
brew install chrisjenx/tap/pooltime
# or: curl -fsSL https://raw.githubusercontent.com/chrisjenx/pooltime/main/install.sh | sh

pooltime setup
```

The wizard is safe to re-run. It imports from bro-cli if it finds it (or signs in your first Claude
account), installs the background service, connects the Claude Code profiles you pick, runs
`pooltime doctor` and prints the dashboard URL. Then just run `claude`.

Add more accounts any time:

```sh
pooltime accounts login work                               # Claude
pooltime accounts add codex-1 --provider openai --login    # ChatGPT / Codex
```

Already installed? `pooltime update` moves you to the latest release without dropping a request.

## Set it up with your coding agent

Paste this into Claude Code (or any coding agent):

```text
Set up pooltime for me by following https://raw.githubusercontent.com/chrisjenx/pooltime/main/llms.txt
Ask me which Claude Code profiles to connect and which accounts to add, and tell me when I need to
sign in in the browser. Never print tokens, key files or the dashboard URL.
```

[llms.txt](llms.txt) also walks an agent through fleet mode and
[remote access](docs/remote-access.md#for-coding-agents) (Tailscale or a reverse proxy).

## Fleet and phone in five commands

On the machine that will run the fleet server:

```sh
pooltime server service install --bind 0.0.0.0 --advertise mini-1.local   # the name other machines use
pooltime server add-machine mini-2                                        # prints a one-time join code
```

On each machine that runs sessions, and wherever you work:

```sh
pooltime agent join <code> && pooltime agent service install
pooltime view join <code from: pooltime server add-view laptop>
pooltime view
```

For the phone, `pooltime server add-view phone --admin --qr` draws a code to scan. Chat and pool
status in the app need the fleet server inside the pool's daemon (`[fleet] enabled = true`); see
[Fleet mode](docs/fleet.md) and [Phone app](docs/mobile.md).

<img src="docs/img/mobile/ios-sessions.png" width="260" alt="The phone app's session list"> <img src="docs/img/mobile/ios-session-detail.png" width="260" alt="A session in the phone app">

**Away from home:** put the machines and your phone on Tailscale (nothing opened to the internet,
the fleet's pinned certificate keeps working), or put the fleet behind Traefik, Caddy or nginx with
your own domain. [Remote access](docs/remote-access.md) has both, step by step.

## Everyday commands

```sh
pooltime                              # where the pool is, accounts ready, alerts, profiles, fleet
pooltime status                       # accounts, 7-day usage, weekly burn and runway, alerts
pooltime accounts list                # every account and its state
pooltime accounts relogin --dead      # re-sign-in every account that needs it, one after another
pooltime accounts export pool.age --transfer   # move the pool to a new machine (then: accounts import)
pooltime connect default --statusline --mcp   # status line segment + MCP tools in a profile
pooltime open                         # dashboard
pooltime unlock                       # one-time code to unlock an open dashboard tab
pooltime doctor                       # what is wrong and how to fix it
pooltime logs --request <id>          # why did this request fail
pooltime view                         # the fleet's sessions (after `pooltime view join`)
pooltime assistant                    # an assistant for this folder's repository: you say what you want, it runs the sessions
pooltime plugin list                  # plugins and their state
pooltime update                       # latest release, service moved onto it without a dropped request
```

`pooltime --help` lists everything.

## Docs

| | |
|---|---|
| [Install](docs/install.md) | Homebrew, script, source; the background service; data dir |
| [Accounts](docs/accounts.md) | add Claude and Codex accounts, states, priority and weight |
| [Re-login](docs/relogin.md) | expiring logins, batch re-login, headless/SSH sign-in, notifications |
| [Dashboard](docs/dashboard.md) | what each view shows |
| [Claude Code profiles](docs/profiles.md) | connect/disconnect, status line, MCP |
| [Debugging](docs/debugging.md) | find and explain a failed request, debug mode, doctor |
| [Configuration](docs/configuration.md) | every `config.toml` key and `POOLTIME_*` variable |
| [Fleet](docs/fleet.md) | preview: sessions on several machines in one terminal (server, agents, view) |
| [Deploy keys](docs/secrets.md) | run a deploy on any Mac of the fleet with keys from a Bitwarden collection (`pooltime secrets`) |
| [Fleet rollout](docs/fleet-rollout.md) | runbook and Ansible playbooks for adding Mac minis as fleet agents |
| [Phone app](docs/mobile.md) | preview: the Android and iOS app; join, chat, pool status, building it |
| [Remote access](docs/remote-access.md) | Tailscale or a reverse proxy (Traefik, Caddy, nginx); what is safe to expose |
| [Plugins](docs/plugins.md) | preview: integrations as plugins (any language, JSON-RPC over stdio); the built-in [Claude Jobs](docs/plugins-slack.md) Slack plugin |
| [Retention](docs/retention.md) | what is kept on disk and for how long |
| [Migrating from bro](docs/migrating-from-bro.md) | import and cutover |
| [Architecture](docs/architecture.md) · [Adding a provider](docs/adding-a-provider.md) · [AGENTS.md](AGENTS.md) | for contributors |
| [llms.txt](llms.txt) | non-interactive setup for agents |

## Privacy

No telemetry: on its own, pooltime talks only to the providers' APIs and, for `pooltime doctor` and
`pooltime update`, GitHub's releases. Features you turn on reach more, for example: fleet agents fetch their
updates from GitHub, phone push goes through your Firebase project, brokered MCP servers and their
sign-ins are reached through the fleet server, the Slack plugin talks to Slack, and
`pooltime secrets` to Bitwarden. It never logs prompts, responses, tokens or upstream error
messages, and stores none of them, with one exception that is off until you make one: an
[assistant's list](docs/fleet.md#assistants-lists) keeps what you wrote to it, and in that project's sessions, on your fleet server. The pool, dashboard, management API and MCP listen on 127.0.0.1, and
changes need a local key. Fleet mode and plugins are off until you turn them on; the fleet server
speaks only TLS and gives each machine and view its own revocable token. Chat on the phone stays on
the phone. For usage by project, pooltime keeps hashes of the working directories requests name and
each one's repository or directory name, locally, never the path itself.

## License

[MIT](LICENSE)
