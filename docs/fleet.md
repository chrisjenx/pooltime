# Fleet mode

Fleet mode runs Claude Code sessions on several machines (Macs, Linux VMs) and shows all of them in
one terminal, the way `claude agents` shows one machine's sessions.

> **Preview.** Fleet mode is new. Commands, files and the protocol may still change.

## What it is

Fleet mode adds four commands. Each is opt-in; nothing fleet-related runs, listens or writes files
until you run one of them.

| Command | Runs on | Does |
|---|---|---|
| `pooltime server` | one host | the fleet server: knows every machine and session, places new sessions, hands out join codes |
| `pooltime agent` | every machine that runs sessions | reports this machine's Claude Code sessions and load; runs the server's commands (start, stop, remove, pin, rename, reorder, reply, rewind, move) |
| `pooltime view` | wherever you work | a terminal screen that copies Claude Code's `claude agents` view, with every machine's sessions in it |
| `pooltime fleet` | wherever you joined as an admin view | manages the fleet: `onboard` sets up a machine over SSH, `update` updates every machine, `move` and `respawn` act on sessions |

One machine can be server, agent and view at once.

Single mode (`pooltime serve` and everything else in these docs) is unchanged unless `[fleet]
enabled = true` is set. The fleet server runs either inside `pooltime serve` (below) or as its own
process (`pooltime server run`).

Fleet files live in `~/.pooltime/fleet/` (or `$POOLTIME_HOME/fleet/`): `fleet.db` and `tls/` on the
server, `agent.toml` on agents, `view.toml` on views, plus each one's pinned server certificate
(none under `--trust system`).

## Setup

### 1. The server

On the host that will run the server:

```sh
pooltime server run --bind 0.0.0.0 --advertise fleet.example.lan
```

| Flag | Default | Meaning |
|---|---|---|
| `--port` | `3470` | port to listen on |
| `--bind` | `127.0.0.1` | IP address to bind; loopback only by default |
| `--advertise HOST` | (kept from the last run) | host or IP machines reach the server by; goes into the certificate (repeatable). Giving it replaces the earlier list; a changed list makes a new certificate, so every machine and view must join again |
| `--pool URL` | this host's pool, from `config.toml` | the pool machines' inference is relayed to (see [Inference over the fleet server's TLS](#inference-over-the-fleet-servers-tls)): `http://` only to this host (`127.0.0.1`, `localhost` or one of its own addresses), or any `https://` URL. Without it: the pool `config.toml` under the same pooltime home describes (`http://127.0.0.1:<port>`, or its own address when bound to one), else `[fleet] inference_url` when that is on this host or https; looked for again while it doesn't answer |

The first run creates a self-signed certificate and prints its SHA-256 fingerprint. `127.0.0.1` and
`localhost` are always in the certificate. The server runs in the foreground; to keep it running as a
background service that starts at login and restarts when it exits (a launchd user agent on macOS, a
systemd user unit on Linux):

```sh
pooltime server service install --bind 0.0.0.0 --advertise fleet.example.lan   # same options as `server run`
pooltime server service uninstall
```

The service logs to `logs/fleet-server.log` under the pooltime home.

#### Running the server inside `pooltime serve`

Instead of `pooltime server run`, the pool's daemon can run the fleet server. Add to `config.toml`:

```toml
[fleet]
enabled = true
bind = "0.0.0.0"
advertise = ["fleet.example.lan"]
inference_url = "http://fleet.example.lan:3460"   # this pool's own URL on the network
```

With `inference_url` set, each machine that joins gets its own proxy key, and `agent join` writes
it and the URL into that machine's Claude Code `settings.json` (no `agent setup` needed). The
machine's agent then carries that profile's inference to the pool through the fleet server, over
its TLS: see [Inference over the fleet server's TLS](#inference-over-the-fleet-servers-tls). The
journal records which machine sent each request (`client`), and `pooltime server revoke NAME`
takes the key away with the token. The fleet server's session list starts empty after a restart
or upgrade and fills from the next agent reports.

The pool itself can then stay on loopback (`host = "127.0.0.1"`, the default): only machines that
don't relay need its own port on the network (machines outside the fleet, and agents older than
the relay). For those, `host = "0.0.0.0"` (or the address `inference_url` names), which needs the
pool's `proxy_key`. Keep `inference_url` the pool's network URL either way: it is how machines
know which of their profiles use this pool.

#### Inference over the fleet server's TLS

Claude Code request bodies (code, diffs, SQL) crossing the network as plain HTTP can trip an
intrusion prevention system, which then resets the connection mid-session. So a machine's agent
serves a relay on its own loopback, `http://127.0.0.1:3466`, and points the profiles that use the
fleet's pool at it: plain text exists only on that machine's loopback (and the pool's own, on the
pool's host).

- **The path.** Claude Code → `http://127.0.0.1:3466/v1/messages` (the relay) →
  `https://<server>/fleet/v1/inference/v1/messages` over the agent's pinned TLS connection (or
  system trust, as the machine joined), HTTP/2, one kept-alive connection for every request →
  the pool: its own router, in the server's process, when the server runs inside `pooltime
  serve`; else, for a standalone `pooltime server run`, the pool on the same host over loopback
  (`--pool`, or found from `config.toml`; plain HTTP only to this host, any other pool only over
  https). Answers stream back chunk by chunk; a session
  that stops a request (Esc, or it goes away) cancels it on the pool too. Relayed paths: `/v1/*`,
  `/health` and Claude Code's `/api/hello` probe; never the dashboard, the management API or
  `/mcp`. Each path segment may hold only letters, digits, `-`, `.`, `_` and `~`, with no `.` or
  `..` segment: a percent-encoded path is refused, at the relay and again at the server, so no
  encoding can reach anything else. On loopback the relay adds well under a millisecond per
  request.
- **Who may use it.** The server route takes machine tokens only (views and admins are refused).
  The relay itself checks no key: it passes on the key Claude Code sends (`ANTHROPIC_AUTH_TOKEN`:
  the machine's own pool key from `agent join`, or the pool's `proxy_key` that `agent setup`
  wrote), and the pool checks it exactly as before, so a request without it is refused and the
  journal records the request as it did (a machine's own key names the machine; the shared
  `proxy_key` names none). `server revoke` still cuts a machine off. The relay answers only a loopback `Host` and refuses any `Origin`, so a web page can't use
  it.
- **When the server can't be reached** (the pool restarting, the network down), a refused
  connection is tried again for 15 seconds, then Claude Code gets a `502` `api_error`, which it
  retries. A refusal by the fleet server (a revoked token, an older server) is a `502` that says
  so. Never `529`: repeated overloaded answers make Claude Code switch to a fallback model. When
  the pool hands off to a newer generation, the old fleet server finishes the requests it is
  serving and takes no new ones, so the next request reaches the new generation; the old
  generation waits for those relayed answers as for its own (up to its 10-minute drain). A pool
  that stops (no handoff) has its fleet server refuse new relayed requests with a `503` from the
  moment the drain begins, so steady traffic can't hold the drain open; the machine's relay tries
  such a refusal again for 15 seconds, like a refused connection. A
  standalone server that stops (`SIGTERM`, an update) closes its port and gives the answers it
  is relaying up to a minute to finish: until it exits the next server can't start, so the
  whole fleet waits on it.
- **Which profiles.** Every profile the agent serves whose `env.ANTHROPIC_BASE_URL` is the pool
  URL the machine joined with (`gateway_url` in `agent.toml`), a URL the server names for its pool
  (its advertised names and bind address with the pool's port, and `[fleet] inference_url`), or
  the server's own host with the pool's port: the URL `pooltime agent setup --base-url` wrote for
  a pool beside the server. Only that key changes, to the relay's URL, and nothing else of the
  file; the old URL is remembered in `~/.pooltime/fleet/inference-relay.json`. A profile pointed
  anywhere else (a pool on its own machine, Anthropic, another pool, a work profile on its own
  login) is never touched. The switch happens once the server says it relays (in its answer to the
  agent's reports): a server inside a pool always does; a standalone one once its pool has
  answered `/health`, and from then on while it runs. A pool restarting or down for a while is a
  `502` through the relay, no worse than going direct, so profiles don't move back and forth
  with it. A standalone server checks its pool every 15 seconds; one it found on its host (no
  `--pool`) that stops answering for a minute is looked for again in `config.toml`, so a pool
  set up, moved to another port or bound to loopback after the server started is followed
  without a restart. An older server, or one with no pool to relay to, doesn't relay, and its
  machines' profiles get their own URL back.
  The agent looks again every minute, so a profile `agent join` points at the pool's own URL again
  moves back to the relay. Running sessions keep the URL they started with until they restart.
- **Settings** in `agent.toml` (restart the agent after changing them):

  ```toml
  [inference]
  relay = true    # false: profiles use the pool's own URL (inference_url) directly
  port = 3466     # the relay's port on 127.0.0.1; not 3460, so a pool on this machine keeps it
  ```

  If the port is taken (another agent under another `POOLTIME_HOME`, say), the agent keeps
  trying it for 10 seconds (the agent it replaces may hold it that long while it exits), then
  logs it, leaves its profiles on the pool's own URL (or moves them back) and tries the port
  again every 30 seconds; profiles are on the relay only while it listens. Sessions started on the relay
  while it listened keep its URL, and if another program takes the port meanwhile, they send it
  their pool key: give one of the agents another `port`.
- **The agent is now on the inference path.** Before it restarts for an update, it lets the
  answers it is relaying finish, for up to 5 minutes (its log says how many it then cut off);
  new requests wait in the relay meanwhile. While it restarts (a few seconds)
  Claude Code's requests fail to connect and Claude Code retries them. `pooltime agent service
  uninstall` points the profiles on the relay back at the pool's own URL, and so does an agent
  about to restart onto an older pooltime (a fleet pinned to an older version), which may not
  know the relay: such machines need the pool's own port reachable again. Sessions already
  running on the relay keep its URL, so their requests fail once the downgraded agent no longer
  serves it, until they restart.
- **Across versions.** The inference route and its headers are outside the fleet's protocol
  version check, so a server and agents a protocol version apart (a rolling update) keep
  relaying.
- **Rolling it out** on a fleet whose machines reach the pool's own port today: `pooltime fleet
  update`. The pool's host updates first and starts relaying. With the pool and a standalone
  fleet server as two services on one host (`pooltime serve` on 3460, `pooltime server run` on
  3470), the server finds the pool from the `config.toml` they share, or takes `--pool
  http://127.0.0.1:3460` (`pooltime server service install --pool …`); it relays once the pool
  answers `/health`. Check its log for "relaying machines' inference to the pool at …" (or "no
  pool found on this host yet"). Each
  agent, once updated, listens on its relay and moves its pooled profiles to it after its next
  report. Sessions started
  before keep the pool's own URL until they restart, so keep the pool's port open until they
  have (`pooltime view` lists them); then bind the pool to loopback again (`host =
  "127.0.0.1"`, `pooltime service install`) and close the port in the firewall, keeping
  `inference_url`.

Then make a join code for each machine and each view. These commands work on the server's files
directly, so the server need not be running:

```sh
pooltime server add-machine mini-1
pooltime server add-view laptop
pooltime server add-view me-admin --admin
pooltime server tokens            # live tokens and pending join codes (--all: revoked too)
pooltime server revoke mini-1     # takes its tokens away at once; --role machine|view|admin for one
pooltime server push-test phone   # a test push to the view's phones (see Push notifications)
pooltime server weights           # project weights, what projects cost, suggestions (see Placement)
pooltime server secret list       # secrets handed to machines, names only (see Shared Claude files)
pooltime server sync              # Claude config the machines sync through the server, and conflicts
pooltime server sync restore P F  # a synced file's earlier copies; --version N brings one back
pooltime server update-policy     # the version machines follow, and what each one runs (see Updates)
```

A join code is one string. It carries the server URL, the certificate fingerprint and a secret. It
works once and expires after 10 minutes. The URL defaults to `https://<first advertised host>:3470`;
`--url URL` sets it, `--port` changes the port in the default.
`pooltime server join-url URL [--trust system]` saves a default URL (and trust) for every later
code; with no argument it shows the current one, `--clear` goes back to the advertised host.
`add-machine` warns when the URL is a loopback address or a host no machine has joined through yet.

`add-machine` also prints (on stderr) a one-liner that sets the whole machine up:
`{ curl -fsL https://<server>/fleet/v1/join/<secret>/install.sh || echo …; } | sh` (pinned codes
add `-k --pinnedpubkey sha256//…`, the server key's hash; the `|| echo` makes a failed fetch fail
with a reason instead of running nothing). The link is the secret, so it is printed with a leading
space that keeps it out of shell history where the shell ignores such lines. The options `--role`, `--capacity`,
`--repo NAME=GIT_URL`, `--profile DIR`, `--gui` and `--ssh` go into the script (`--ssh` is only for
[opening sessions](#opening-a-session) on machines running an older pooltime; without it the script
sets the machine's own `user@hostname`, and `add-machine` warns). On a machine that
isn't `--role light` the script also turns [config sync through the fleet server](#through-the-fleet-server)
on as a joining machine and has the server's [secrets](#secrets-for-mcp-servers) put into the
profile it set up. On a Mac, a light one too, it first asks whether the machine may use the fleet's
secrets, which also brings the fleet's [Bitwarden login](secrets.md); a no leaves both off.
`--no-share` and `--no-secrets` leave either off without asking (`--no-secrets` also writes
`fleet_login = false`), and `add-machine` says which
the script will do. Each is decided once per machine: running the script again never turns on
what was left off then or turned off since (`agent share --off`). Only an unused,
unexpired machine code opens that URL; fetching does not use it up, and anything else gets a bare 404.
`DELETE` on `/fleet/v1/join/<secret>` drops an unused machine code by its secret (the script does
that when its machine has joined already under that name).
[Fleet rollout](fleet-rollout.md#one-command) lists what the script does. From a laptop with an
`--admin` view, `pooltime fleet onboard [user@]host` asks the server for such a code
(`POST /fleet/v1/machines/join-code`, admins only, at most 10 per admin per 10 minutes, logged
without the code) and runs the same script over SSH. `pooltime server promote NAME` makes an
existing view an admin.

**Behind a reverse proxy with a public certificate.** A proxy that terminates TLS presents its own
certificate, not the server's, so a pinned code can't verify it. For that setup make the code with
`--trust system` and the public URL:

```sh
pooltime server add-machine mini-1 --trust system --url https://fleet.example.com
pooltime server add-view phone --admin --qr --trust system --url https://fleet.example.com
```

Such a code (it starts `ptj2.` instead of `ptj1.`) carries no fingerprint: the agent, view or
phone checks the server like any HTTPS client, against the system's certificate authorities and
the URL's host name, and saves `trust = "system"` in `agent.toml` / `view.toml`. `--url` must be
`https://` with a host name. Older pooltime versions and app builds refuse `ptj2.` codes ("not a
pooltime join code" / "update the app"); pinned codes are unchanged. System trust is only as strong as
the device's trust store: it also honours locally installed root certificates (such as a corporate
TLS-inspection proxy's), which could then read the token, so prefer pinned codes where you can. A proxy that passes TLS through
unchanged (SNI routing) needs none of this: the default pinned code keeps working. The proxy's
read (response) timeout must be at least 10 minutes: a rewind (`POST …/sessions/{id}/rewind`) answers
only when it is done, after up to about 9 minutes (nginx: `proxy_read_timeout`, see
[remote-access.md](remote-access.md)).

**Phone app.** The pooltime phone app joins as a view: `pooltime server add-view phone --qr` also
draws the code as a QR code (on stderr, so `$(pooltime server add-view …)` still captures only the
code) for the app to scan, or paste the code. Sessions work with any view. Chat and pool status in
the app need an `--admin` view and a server that runs inside `pooltime serve` with
`[fleet] enabled = true` (above): they go through the server's pool passthrough
(`/fleet/v1/pool/v1/messages`, `/fleet/v1/pool/v1/models`, `/fleet/v1/pool/api/v1/status`), which a
standalone `pooltime server run` does not have. The journal records chat requests with the client
`view:NAME`.

### 2. Each agent

On each machine that runs sessions (for many Macs at once, see [Fleet rollout](fleet-rollout.md),
with Ansible playbooks):

```sh
pooltime agent join <code from add-machine>
pooltime agent set --repo app=/Users/me/git/app --repo-root ~/git --ssh me@mini-1 --trust
pooltime agent doctor
pooltime agent run
```

`agent join` checks the server certificate against the fingerprint in the code and saves it; after
that the agent trusts only that certificate. On a terminal it also asks whether to share Claude Code
files (see [Shared Claude files](#shared-claude-files)); the one-line setup script turns sharing
through the server on by itself. `--code-file FILE` reads the code from a
file instead, and `--code-file -` from stdin, so it stays out of the process list and shell history. A machine
already in a fleet refuses a code for another server (it would hand that server its logins)
unless you add `--force`, and so does one whose agent.toml is there but can't be read (or is a
link, or can't even be looked at); rejoining the same server needs nothing. The agent reads
`agent.toml` only as a plain file: the file itself is never read through a symlink, and one with
other hard links is refused. The folder it is in is resolved once, when the file is read, and
the agent goes by that folder from then on, so a link on the way that is repointed later changes
nothing.

`pooltime agent set` changes `agent.toml`. A running agent picks the changes up when it restarts, except `--fleet-login` (within a minute), `--own-worktrees` and `--prompt-answers` (see [Entering a worktree without asking](#entering-a-worktree-without-asking) and [Allow and Deny from a view](#allow-and-deny-from-a-view)).

`pooltime secrets setup` is optional on a fleet Mac: once the fleet server has the Bitwarden
login for [deploy keys](secrets.md) (`pooltime server secrets-login set`, or
`pooltime secrets share` from a machine that has it), the agent of
every Mac that may use the fleet's secrets saves it within a minute. Setup asks you that, and
installs `bw` on a yes. See
[Deploying from any machine](#deploying-from-any-machine-pooltime-secrets).

| Flag | Meaning |
|---|---|
| `--repo NAME=PATH` | a repo sessions can start in (repeatable; replaces the list). Only these repos' worktrees are removed automatically |
| `--repo-root DIR` | a folder whose subfolders are offered too, git repos or not (so a new project can get its first session before `git init`); hidden ones aren't (repeatable; replaces the list). Only `--repo` repos' worktrees are removed automatically |
| `--ssh [USER@]HOST` | how a view on another machine reaches this one over ssh. Only needed when this machine runs a pooltime older than the attach relay (see [Opening a session](#opening-a-session)) and for `pooltime fleet onboard`; a current agent opens sessions through the fleet server with no ssh |
| `--claude-config-dir DIR` | Claude Code's config dir when it isn't `~/.claude`. Set as `CLAUDE_CONFIG_DIR` for every `claude` the agent runs and every attach a view runs here. `""` clears it. No spaces |
| `--claude "CMD"` | the command that runs Claude Code here, split on whitespace, e.g. a wrapper script (name the folder it uses with `--claude-config-dir` too) |
| `--probe "CMD"` | a command that prints one number (lower = more room); added to the placement score |
| `--role heavy\|light` | what the machine is for: `heavy` (the default: a desktop or Mac mini) or `light` (one with too little memory for builds). [Light sessions](#a-light-machine) go to a light machine while it has room; sessions that build stay off it. See [Placement](#placement-and-resources) |
| `--location local\|remote` | where the machine sits relative to you: `local` is the one you work at (set it on your laptop yourself), `remote` one you reach over the network. Unset counts as `remote`; `agent service install --headless` sets `remote` when it is unset. Sessions can be targeted by it with `@local` / `@remote` |
| `--capacity N\|auto` | how much work the machine carries, in project weight units (heavy project 3, medium 2, light 1). `auto` (the default) derives it from the hardware: `min(cores / 1.5, memory GB / 5)`, halved for `--role light`; an 18-core 64 GB mini gets 12, a 16-core 128 GB laptop 10, or 5 as `light`. A number is used as is, never halved |
| `--profile DIR` | a Claude Code profile the agent serves, e.g. `~/.claude-work` (repeatable; replaces the list; the first is the default). `""` clears it. See [Profiles](#profiles) |
| `--fleet-login on\|off\|auto` | take the fleet server's Bitwarden login, which `pooltime secrets` needs (`on`), or keep whatever login is here (`off`). `auto` (the default): every Mac but a `light` one and one set up without secrets. See [Deploy keys](secrets.md) |
| `--trust` | also mark the `--repo` repos trusted in Claude Code (as `agent trust`). Without it, `agent set` names the repos still untrusted |
| `--share-hidden DIR` | a hidden folder directly in your home, e.g. `~/.mytool`, whose files a session's references open as if it weren't hidden (repeatable; replaces the list; `""` clears it). See [Files a session names](#files-from-remote-sessions). Credentials and settings folders are refused |
| `--project-color PROJECT=COLOR` | the colour new sessions in a repo (its folder, or its remote like `github.com/acme/app`) or in any other folder get: red, blue, green, yellow, purple, orange, pink or cyan (repeatable; replaces the list; `""` clears it). See [Default colours by project](#default-colours-by-project) |
| `--own-worktrees off\|all\|OWNER/REPO[,...]` | answer yes when a session enters a worktree of its own project: `off`, `all` (every project on the machine) or a list of GitHub projects (replaces the list). Counts from the next prompt on, with no restart. See [Entering a worktree without asking](#entering-a-worktree-without-asking) |
| `--prompt-answers on\|off` | let a view allow or deny a permission prompt. Off counts from the next prompt on; on counts at once if the agent was started with it on, otherwise after a restart. See [Allow and Deny from a view](#allow-and-deny-from-a-view) |

A session refuses to start in a folder whose Claude Code trust prompt nobody accepted.
`pooltime agent trust NAME ...` (or `--all` for every `--repo`) accepts it for each repo in every
profile the agent serves: it sets `projects[<path>].hasTrustDialogAccepted` in the profile's
`.claude.json` and leaves the rest of the file as it was. With config sharing through the fleet
server on, the running agent also does this by itself, every minute, in its default profile, for
its `--repo` repos (those added later too). It never trusts a repo just because it is cloned in a
repo root: trust is what lets a repo's hooks, rules and plugins run. A repo you trusted yourself
on one machine (Claude Code's trust prompt, or `pooltime agent trust`) is trusted on the others
that sync, see [Shared Claude files](#through-the-fleet-server). The agent records the trusts it
grants (`~/.pooltime/fleet/trust-granted-<profile>.json`) so they are never passed on as yours, and
it never takes a trust back. A fleet dir with no record yet (a first pass, or a wiped or re-joined
fleet dir) starts it with every repo trusted at that moment, since the agent's earlier grants
can't be told from yours; run `pooltime agent trust NAME` to claim one as yours, and it syncs.

A session the agent starts, or resumes after a move, also uses the MCP servers of the repo's
`.mcp.json` without asking (`--settings={"enableAllProjectMcpServers":true}`): Claude Code's "New
MCP server found in this project" would hold it before it reads its prompt, with nobody there to
answer. A session started any other way gets the same when the agent restarts it, unless it was
started with a `--settings` of its own. To keep a server off, name it in `disabledMcpjsonServers` in the repo's
`.claude/settings.local.json` or your user settings.

`pooltime agent doctor` checks the machine: `agent.toml`, the fleet server and the agent's token,
that `claude` resolves (a bare `claude` gets a `!`: a service's `PATH` may lack `~/.local/bin`, so
pin it with `pooltime agent set --claude "$(command -v claude)"`), each repo's folder and trust,
inference from the default profile's `settings.json`, and that the default profile's id is one the
other machines serve. It warns when [waiting shells](#sessions-that-need-you-while-they-work) can't be checked in a
profile because of its settings or the `claude` command. On a machine that isn't `light` it warns when config sync is off or secrets
go nowhere (or into another profile than the default); it says whether the
[pool's MCP](#the-pools-mcp-server-on-every-machine) is set up here or why not, and names (never the
values) the MCP servers [kept on this machine](#mcp-servers-kept-on-one-machine) because they hold a
credential. It also lists Claude memory folders whose project folder is gone (a moved or renamed
repo) by name and file count; merge one into its repo with
`pooltime agent share --adopt-memory SLUG REPO` (see [Shared Claude files](#through-the-fleet-server)).
It exits 1 on any `✗`. On a machine that runs only an agent, `pooltime doctor` skips the pool's
checks.

`pooltime agent run` runs in the foreground. It reports every 2 seconds when something changed,
takes commands from the server, and never exits on server errors (it retries with backoff). To run it
as a background service instead (starts at login, restarts when it exits, logs to
`logs/fleet-agent.log`):

```sh
pooltime agent service install
pooltime agent service uninstall
```

The service runs with the `PATH` of the shell that installed it, so `claude`, `git` and `ssh` resolve
the same way. If `CLAUDE_CONFIG_DIR` is set and the agent has no `--claude-config-dir`, install saves
it to the agent's config, since a service doesn't see your shell's environment.

On macOS the service is an `Interactive` launchd job. launchd runs a job without that at a lower
priority, and so does every `claude` it starts, which on a Mac busy with builds made replies from
the phone take seconds. A service installed by an earlier release keeps its old definition until
you run `pooltime agent service install` again.

`--name NAME` gives the service its own name (`dev.pooltime.fleet-agent.NAME` on macOS,
`pooltime-fleet-agent-NAME.service` on Linux), so a second agent with its own `POOLTIME_HOME`, e.g.
a sandbox, can run beside the default one. Pass the same `--name` to `uninstall`.

#### Profiles

Many people run more than one Claude Code profile on a machine: a personal one and a work one,
each a settings folder (`~/.claude-personal`, `~/.claude-work`) that `CLAUDE_CONFIG_DIR` picks. One
agent can serve several, and every session it reports carries its profile:

```toml
# agent.toml
claude_profiles = ["~/.claude-personal", "~/.claude-work"]   # the first is the default
[profile_labels]          # optional; otherwise "claude-work" shows as "Work"
claude-work = "Office"
```

Set the list with `pooltime agent set --profile ~/.claude-personal --profile ~/.claude-work`, or
pick from the profiles found when `agent join` asks on a terminal. Without `claude_profiles` the
agent serves one profile, as before: `--claude-config-dir`, else the `CLAUDE_CONFIG_DIR` it was
started with, else `~/.claude`. A profile's id is its folder's name without the leading dot
(`claude-work`), `default` for `~/.claude`; the same id on two machines is the same profile.

- Starting a session takes a profile (the default when none is named; one the agent doesn't serve
  is an error). A view offers the choice only when the machine lists the `profiles` capability and
  the server lists `profiles` in its snapshot's `server_capabilities` (an older server would drop
  the profile and start the session in the default one). Every other command (reply, stop, pin, rename, rewind, transcript, files) acts in
  the profile of the session it names.
- The report lists each profile with its label, whether it is missing, whether it is pooled (its
  `settings.json` `env.ANTHROPIC_BASE_URL` is this machine's pool, the fleet's inference gateway
  recorded at join, or a pool `pooltime agent setup` pointed a profile at; only that key is read), its Claude Code version and its commands and skills.
- A configured folder that isn't there is reported missing; its sessions leave the list and the
  other profiles carry on.
- `--claude "CMD"`: an `env CLAUDE_CONFIG_DIR=… claude` prefix is rewritten per profile. A wrapper
  script that picks its own folder can serve only one profile; with more the agent refuses to start
  (and `agent set` says why). Point `--claude` at the `claude` binary itself instead.

**Isolation.** Profiles don't bleed into each other:

- Every `claude` the agent runs gets `CLAUDE_CONFIG_DIR` set explicitly to its profile's folder,
  never inherited from the agent's environment.
- Commands route by session and fail closed: a session id is looked up in the latest listing (one
  fresh listing on a miss); an unknown one is an error, never "try the default", and a session id
  listed by two profiles is logged and refused.
- Nothing is shared between profiles: each has its own Claude Code service socket, jobs watcher,
  transcript scan and caches. A file read for a session uses only that session's folders, its
  profile's job folders and its profile's transcript; every profile's settings folder is
  protected.
- Writes go to the default profile only: shared Claude files (`[share]`), plugin installs and the
  pool settings `agent join` writes. The others are only read and driven through their own Claude
  Code. The exceptions: a profile that uses the pool and has the [guard rules](secrets.md#guard-rules)
  has them kept current, and a profile already using the fleet's pool has its base URL moved to the
  agent's inference relay and back (see
  [Inference over the fleet server's TLS](#inference-over-the-fleet-servers-tls)).

#### Headless machines

The default service is a launchd *user agent* (macOS) or systemd *user unit* (Linux). It runs only
while you are logged in: a Mac that reboots and sits at the login window runs no agent. On a
machine nobody logs in to, such as a Mac mini in a cupboard, install it headless:

```sh
pooltime agent service install --headless
```

- **macOS:** the service becomes a launchd daemon in `/Library/LaunchDaemons`, running as you
  (`UserName`, with your `HOME`, `USER` and `PATH`) from boot, with no login. Writing there needs
  root, so install runs three steps through `sudo` (it asks for your password) and prints them
  first. It also removes the login-session agent of the same name, so only one copy runs. With
  `--print` it does everything that needs no root (it writes the plist to
  `~/.pooltime/fleet/dev.pooltime.fleet-agent.plist`) and prints the root steps for you or your
  provisioning to run:

  ```sh
  sudo launchctl bootout system/dev.pooltime.fleet-agent    # fails harmlessly when not loaded
  sudo install -m 0644 -o root -g wheel /Users/me/.pooltime/fleet/dev.pooltime.fleet-agent.plist /Library/LaunchDaemons/dev.pooltime.fleet-agent.plist
  sudo launchctl bootstrap system /Library/LaunchDaemons/dev.pooltime.fleet-agent.plist
  ```

  `pooltime agent service uninstall` removes it again (through `sudo`; `--print` prints the steps).
  Run `install --headless` again after moving the pooltime binary or changing `PATH`.
- **Linux:** the unit is the usual user unit, and install runs `loginctl enable-linger` for you
  (through `sudo` when your distribution's policy asks for it; `--print` prints the command), so
  your systemd user manager, and the agent, start at boot without a login.

**FileVault.** A Mac with FileVault on stops at the unlock screen after every reboot, before any
daemon runs. Unlock it at the screen, over SSH where your macOS supports unlocking FileVault that
way (Remote Login on), or schedule planned restarts with `sudo fdesetup authrestart`. Once the disk
is unlocked the headless agent starts even though nobody logs in.

**What a headless agent can't use.** With no login session your login Keychain stays locked, so
anything the agent runs that keeps its secret there fails:

- **Claude Code** itself is fine when it uses a pool: `pooltime agent setup` puts
  `ANTHROPIC_AUTH_TOKEN` in `settings.json`, which Claude Code prefers over a Keychain login.
  A machine signed in with `/login` instead has its login in the Keychain and can't use it; set up
  the pool, or sign in over SSH (with the Keychain locked, Claude Code stores the login in
  `.credentials.json` in its config dir). MCP servers that signed in with OAuth keep their tokens
  in the Keychain too and fail the same way.
- **gh** keeps its token in the Keychain by default. Store it in gh's config file instead (once,
  over SSH): `gh auth login --insecure-storage`, or `gh auth token | gh auth login --with-token
  --insecure-storage` to move an existing login. `gh auth status` shows where it is kept.
- **git over HTTPS** usually asks the `osxkeychain` credential helper. Use `gh auth setup-git` so
  git asks gh (above), or SSH remotes.
- **ssh / git over SSH** can't use a key whose passphrase is in the Keychain (`UseKeychain`), and
  there is no login ssh-agent. Use a key without a passphrase (a deploy key, readable only by you)
  for the remotes the agent pushes to.

Check from an SSH session after a reboot, without logging in at the console:
`sudo launchctl print system/dev.pooltime.fleet-agent` (macOS) or
`systemctl --user status pooltime-fleet-agent` (Linux), and `logs/fleet-agent.log`.

Point the machine's Claude Code at a pooltime for inference:

```sh
pooltime agent setup --base-url http://127.0.0.1:3460 --auth-token-file ~/pool-key
```

This writes `ANTHROPIC_BASE_URL` and `ANTHROPIC_AUTH_TOKEN` into the `env` block of Claude Code's
`settings.json` (the config dir from `--claude-config-dir`, else `CLAUDE_CONFIG_DIR`, else
`~/.claude`). The token file holds the pool's proxy key (`proxy_key` in `config.toml`); it is never
printed. Background sessions read the gateway only from this `env` block, not from your shell.
The base URL (never the token) is also remembered in `~/.pooltime/fleet/setup-endpoints.json`, so
the agent reports a profile using it as pooled; restart a running agent to pick it up.

Other `agent.toml` settings have no flag yet; edit the file:

```toml
auto_update = true                # agent set --auto-update: keep pooltime on the fleet's version
# role = "light"                  # agent set --role
# capacity = 10                   # agent set --capacity; unset: from the hardware
# max_sessions = 8                # older setting: 8 (the default) counts as unset, any other
                                  # value is the capacity

[cleanup]
enabled = true                    # automatic cleanup on or off
mode = "on"                       # on | report (plan and log only, delete nothing) | off
off = []                          # cleaners turned off here: worktrees, build-output, caches,
                                  # session-folders, temp-folders, processes, conversations
report_only = []                  # cleaners that only plan and log here
every_repo = true                 # worktrees of every project here, not only the --repo ones
unclaimed_hours = 3               # how long a worktree that no session has sits untouched before removal
worktree_idle_hours = 24          # ... a merged one that a session still has
on_remote_days = 30               # ... one whose HEAD is on a remote branch, not merged (backup ref first)
local_days = 30                   # ... one with commits only on its local branch (backup ref first)
stale_days = 3                    # ... but one in a .claude/worktrees/ never longer than this
subagent_days = 2                 # ... a subagent's never-pushed worktree (backup ref first)
merged_settle_minutes = 30        # a finished session whose PR merged loses its worktree after this
gh = true                         # ask gh whether a PR merged at exactly the worktree's HEAD
interval_minutes = 30             # how often the cleanup runs
build_output = true               # delete target/ and build/ of merged, clean, idle worktrees
build_output_hours = 0            # ... of the others too, once nothing wrote to them this long (0: off)
builtin_caches = true             # trim Xcode, Gradle and cargo caches (see Safe worktree auto-clean)
keep_free_percent = 50            # with less of the disk free, old builds and caches go (0: off)
old_days = 3                      # ... once nothing wrote to them this long (at least 1)
sessions_root = "~/pooltime-sessions"  # folders of sessions with no project (@home)
folder_finished_days = 7          # a no-project folder goes to the trash this long after its session finished
folder_trash_days = 2             # and is deleted from the trash this much later
temp_folders = "on"               # delete old leftovers in $TMPDIR and /tmp; "report" (log only), "off"
temp_days = 7                     # a leftover there is old once nothing in it changed this long
temp_repo_days = 30               # ... one that holds a git repository with no remote (0: keep them)
conversation_extras_days = 1      # a session on no list any more, untouched this long: its subagents'
                                  # conversations and tool output in files go (0: keep them)
conversation_days = 7             # ... and its conversation after this long (0: keep it); its text is kept
conversation_text_days = 365      # ... for this long (0: for good)

[rewind]                          # see "Rewinding a session"
enabled = true                    # false: refuse rewinds on this machine
any_claude_version = false        # true: try on Claude Code versions outside the tested range

[respawn]                         # see "Sessions on an older Claude Code"
enabled = true                    # false: respawn sessions only when asked
idle_minutes = 10                 # how long a session must have done nothing

[uploads]                         # see "Uploads from the phone app"
enabled = true                    # false: take no uploads (the app offers no File for this machine)

[attach]                          # see "Opening a session"
enabled = true                    # false: not offered here; views then use ssh if the machine has a target

[dialogs]                         # see "Each question of a dialog its own answer"
answers = true                    # false: an answer from a view goes as one text, for all questions

[prompts]                         # see "Entering a worktree without asking"
own_worktrees = false             # true: entering a worktree of the same project needs no yes, in
                                  # any project; ["owner/repo"]: in these GitHub projects
                                  # (`pooltime agent set --own-worktrees off|all|OWNER/REPO,...`)
answers = false                   # true: a view can allow or deny a prompt, see "Allow and Deny from a view"
                                  # (`pooltime agent set --prompt-answers on|off`)

[shell]                           # see "SSH to any fleet machine"
enabled = true                    # false: take no shells here and open none from here
allow_from = []                   # who may open one here ("NAME", "view:NAME"); empty: every fleet machine
max_sessions = 8                  # SSH connections at once
idle_minutes = 60                 # close one with no data for this long; 0: never

[secrets]                         # see "Deploying from any machine"
# fleet_login = false             # keep whatever Bitwarden login is here; unset: every Mac but a
                                  # light one (or one set up with --no-secrets) takes the fleet
                                  # server's (true: a light one too)

[inference]                       # see "Inference over the fleet server's TLS"
relay = true                      # false: profiles use the pool's own URL directly
port = 3466                       # the relay's port on 127.0.0.1

[[cleanup.caches]]                # optional: a cache folder kept under a size cap
path = "~/Library/Caches/some-tool"
max_gb = 20
```

#### Renaming a machine

From an admin view, while the machine goes on working:

```sh
pooltime fleet rename-machine mini-1 studio-1
```

- **What stays:** its sessions with their conversations, pins, order, tags, flags and schedules, its
  token and pool key, and the settings in its `agent.toml`, the [secrets](#secrets-for-mcp-servers) meant for it and what it may adopt,
  and the [cleanup times the server sets for it](#cleanup-times-from-the-fleet-server)
  (if it has none, any already set for the new name count).
- **What happens:** the server uses the new name at once. The agent reads it in the answer to its next
  report, writes it into `agent.toml` and restarts when no command, move or SSH connection would be
  cut off (6 hours later at the latest). Until then it goes by the old name, which the server still
  takes, and so does an agent too old to know of renaming, or one that is offline now.
- **Refused** while a session moves to or from it, and for a name another machine has.
- **By hand:** the command names the machines whose [`[shell] allow_from`](#ssh-to-any-fleet-machine)
  has the old name; change it there. `pooltime ssh` and `NAME.pooltime` take only the new name from then
  on, also in scripts and `~/.ssh/config` entries of your own; the host key stays. A session open in a
  view may have to be opened again. The phone app asks again whether the machine's HTML pages may run
  scripts.
- The machine's own hostname is not pooltime's: it neither reads nor changes it.
- **With the [Ansible role](fleet-rollout.md)**, rename first. Change the inventory once `pooltime agent
  doctor` on the machine says `agent.toml: machine` with the new name, and don't run the playbook on it in
  between: with a name `agent.toml` doesn't have it joins the machine anew.

### 3. A view

```sh
pooltime view join <code from add-view>
cd ~/git/app
pooltime view
```

`pooltime view --json` prints the fleet snapshot (machines and sessions) as JSON and exits. It
shows the same profile's sessions as the view would (below).

An open view starts itself again when pooltime is upgraded under it (by a release; not a
build of your own): in the same terminal, with the same cursor, folds and find, and only while you are at the
list with nothing typed, open or being sent, and no file of a session read in the browser for 10 minutes. The box of a
[permission prompt](#allow-and-deny-from-a-view) holds it back while you are in it, or an answer isn't confirmed; after
the change you read the prompt anew. A session you have open stays open; the view follows once you leave
it. When the new version can't take over, the header says that it is installed: reopen the view.

A view follows the fleet over `GET /fleet/v1/events`: Server-Sent Events, each a `snapshot` with the
whole list, sent on every change (at most every 250 ms). `?encoding=zstd` asks for the stream
compressed (`Content-Encoding: zstd`): one zstd frame for the whole stream, flushed after each event,
so a list costs little more than what changed since the one before (about 3 KB instead of 325 KB on
a busy fleet). Without it, or with an encoding the server doesn't know, the stream is plain, as from
an older server, so look at the answer's `Content-Encoding`. `Accept-Encoding` alone changes nothing:
phones and proxies send it on their own. The phone app reads the plain stream. A view that can't read
the compressed one, because a proxy changed it, asks for the plain one instead. A compressed stream
takes about 8 MB of memory at each end.

Scripts (smoke tests, an Ansible verify step) can drive sessions without the TUI, through the
same fleet API:

```sh
pooltime view start app "run the test suite" --machine mini-1 --json   # prints the new session's id
pooltime view reply SESSION-ID "yes, go ahead"
pooltime view peek SESSION-ID --json        # open question, latest text, recent tool calls
pooltime view stop SESSION-ID
pooltime view remove SESSION-ID             # take it off the fleet's list, as the view's remove does
```

`start` takes a repo name or GitHub project, and `--machine M`, `--profile P`, `--name` and
`--subdir` as needed; without `--machine` the server places the session. `--profile` is refused
when the server or the machine is too old to pass a profile on, rather than starting the session
in the machine's default profile. `reply`, `peek`,
`stop` and `remove` take a session id or a unique start of one. Each prints a line, or with `--json` the
server's answer (`ok`, `machine`, `session_id`, `error`, and `peek` for peek). The exit code is 1
when the machine refuses.

The view follows the Claude Code profile it is started in, like `claude` does: with
`CLAUDE_CONFIG_DIR=~/.claude-work` (set by direnv, say) it shows the work profile's sessions and
starts new ones there. With `CLAUDE_CONFIG_DIR` unset it shows every profile. `--profile ID`
(`claude-work`, `default`) picks one, and `--all-profiles` shows all whatever the environment
says. The folder is matched as the agent names it: `~`, a relative path, a trailing `/` or a
symlink all give the same profile. See [Profiles in the view](#profiles-in-the-view).

Start the view from inside a project folder: new sessions go to that project unless you say
otherwise (see [Targeting](#targeting-and-grouping)).

## Using the view

The screen copies Claude Code's agent view: a header, the session list, a
`❯ describe a task for a new session` input and a hint line. Sessions from other machines carry a dim
machine tag. The right of the hint line says where the next new session runs
(`on @remote → mini-1 in app · ctrl+o`: the place, the machine the server would most likely pick
there, and the project).

Beside "New sessions: …" the header shows the pool: accounts by state, the time to empty from
the runway forecast, this week's usage beside the rolling headroom, and the mean 5-hour usage, for
example `pool 6 subs: 1 billing · 5 ok · runway ok · week 3.7 subs used (on pace 3.7) · 5.0 left
now · 5h 12%`. "week" is what the pool consumed since the week began (it never drops within a
week); "left now" is the accounts' rolling 7-day windows summed, which jumps up when an account's
window resets. Without the burn report the line shows the rolling share instead (`7d 16% used ·
5.0 left now`). These are the same numbers as `pooltime status` and the MCP `pool_health` and
`pool_usage` tools. The accounts turn rose when one needs signing in again. A part turns amber
when capacity is low: the rolling 7-day windows 90% used, no account ready, or the pool running
out before its reset. On a narrow terminal the 5-hour usage goes first, then the usage, runway
and accounts shorten in that order (`pool 5/6 ok · runway ok · wk 3.7 used · 5.0 left`), then
the usage and the runway go; the line never wraps.
The pool is the fleet server's when the view's token is an admin's and the server runs inside a
pool (`/fleet/v1/pool/…`). Otherwise it is the daemon on this machine, read with the management
key in its pooltime home. With neither, the line is left out. The view asks again every 30 s in
the background and keeps the last value when a read fails. `pool_status = false` in the view's
`view.toml` (in the fleet folder) turns the line off.

### Profiles in the view

When agents serve several Claude Code profiles ([Profiles](#profiles)), the header names the one
shown beside "Claude Code fleet" ("Work ▾", or "All profiles"). `p` on an empty prompt switches:
all profiles, then each profile the fleet knows, then all again.

- Sessions from agents that report no profile (older ones) show under every profile. In "All
  profiles", with more than one profile in the fleet, each row names its profile beside its
  machine, `?` for those.
- The counts follow the profile shown.
- A new session starts in the profile shown, on machines whose agent serves profiles and only
  through a fleet server that forwards it (an older server would start it in the default
  profile, so the view sends no profile there). In "All profiles", or on other machines, it
  starts in the machine's default profile.
- Opening a session runs the attach command the session carries, pinned to its own profile;
  sessions from older agents use their machine's command.
- The pool line shows in "All profiles", and for a profile some machine reports as pooled. When no
  machine reports the profile at all (an older agent or server), it shows as before.
- The Claude Code version in the header is the profile's, when this machine's agent reports it.

### List modes

`Ctrl+S` cycles through three screens:

- **State**: Pinned, Needs input, Working, Completed, Idle, Scheduled (see
  [What a session is doing](#what-a-session-is-doing)), then Automated.
- **Folder**: sessions grouped by project across machines, oldest first, as `claude agents` groups
  by folder.
- **Machines**: each machine's load, available memory (cached files count as free), "memory pressure"
  in amber while the machine is short of memory, free disk, Claude Code and pooltime versions, session
  counts, worktrees (how many are safe to remove, how many hold unsaved work), recent cleanups and
  the state of its shared Claude files. With less than half of the disk free it also says what takes
  the space: what pooltime clears by itself, and what it keeps and only you can delete. `Esc` goes back to the list. You can still type a task here.

Sessions tagged [automated](#automated-sessions-fleet_tag) list in one Automated group, after the
others and folded at first, in the State and Folder screens. They stay there while they wait for an
answer, since it comes from elsewhere. The folded header says what is inside (`Automated 9 · 2 waiting ·
5 working · 2 completed`), the counts at the top leave them out (`9 automated`), and a search shows
matches inside it. `Alt+A` tags the selected session, or makes a tagged one yours again. Pinned ones
stay under Pinned, and those on an offline machine under Offline. The header offers no "remove all".

### What a session is doing

Claude Code keeps calling a session *working* while it only waits: for subagents or background
shells it started, for a scheduled wake-up (`CronCreate`, `/loop`), or for nothing at all. The
agent reads more than that state and reports an `activity` with each session:

| Activity | When | Listed under |
|---|---|---|
| active | a turn runs (`status` busy or `tempo` active), the transcript was written in the last 90 s, or the session started under 90 s ago and has no transcript yet | Working, spinner |
| background | no turn, but `inFlight` names work: `local_agent` (subagents), `local_bash` (background shells), `mcp_task`, monitors, or a kind this build does not know | Working, spinner; the text says what it waits on (`waiting on 2 subagents`) |
| scheduled | nothing runs; the only pending task is a wake-up (`session_cron`) | Scheduled, `↻`, below Completed; the text names the schedule of the session's latest cron that was created and not cancelled (`next wake-up daily 08:17`) |
| idle | Claude Code says working, nothing runs or is scheduled and the transcript has been quiet 90 s, or the process exited (`not running`) | Idle, dim `◦`, below Completed |
| stalled | a turn runs but keeps failing to reach the model API: two or more retry entries (`system` `api_error`, or an `isApiErrorMessage` reply) and no model output for 60 s, the latest under 5 minutes old. Clears when output resumes | Working; the text says `can't reach the model API, retrying` (or `model API rate limited, retrying`) |

A session waiting for an answer (blocked, or working with Claude Code's status `waiting` or
tempo `blocked`) lists under Needs input whatever else is pending, the same rule as the "needs
input" push. So does one with a flag up, also while it works
([Sessions that need you while they work](#sessions-that-need-you-while-they-work)). Failed and stopped keep their state. A done session whose live process still has a
wake-up pending lists under Scheduled too, and its finishing sends no "finished" push, so each
cron cycle stays quiet. Wake-up times are the agent machine's local time. Idle and scheduled
rows show how long ago the session last wrote to its transcript, and placement does not count
them as load. Agents that report no activity (older ones) are grouped by state as before.
`s:idle` and `s:scheduled` in the find box filter on the new groups; `s:working` matches only
the Working group. The phone app groups and counts sessions the same way.

### Sessions that need you while they work

A session can need something only you can do while it carries on with other work: plug in a phone, add
a key, approve a sign-in, look at a mock. It then has a **flag** up, and lists under Needs input with
what you have to do in place of its summary:

```
  Needs input
❯ ✶ device tests   Plug in your iPhone · still working                                    laptop   2m
  ✻ push setup     Add the APNs key to Bitwarden                                          laptop   7s
```

`still working` and a moving glyph mean that it has other work; without them it waits for you. The age is
the flag's. The header counts flagged sessions as awaiting input. A pinned session stays under
Pinned and says `needs you: …` in amber there. The peek (`Space`) has the whole line, then
the session's own summary, and says `read from a waiting script` when the flag comes from the shell check
(below).

**What you do.** Do what it asks. The session settles the flag, or the waiting script ends, and the row
goes back to its group by itself. If it stays, or was wrong, press `Opt+D`. The row reads `dismissed · opt+d to
take it back` for 5 seconds, then the dismissal is sent. Quitting or opening the session sends it
at once. The session isn't told: reply to it for that. Dismissing doesn't answer a question the session also
asks, and works while its machine is offline. The
[phone app](mobile.md#sessions-that-need-you) has the same flags.

The phone gets one push for a new flag, and up to three reminders, only while the session has nothing else to do
([push.md](push.md#flags-and-news)).

### What a session last told you

An agent tells you something with Claude Code's `PushNotification` tool ([push.md](push.md#flags-and-news)). That
is then the text of its session's row, bright, on up to two lines, until you have seen it:

```
  Working
  ✻ search index   waiting on 2 subagents · Half of the index is rebuilt                  mini-2   1h
  ✻ photo upload   The test build is on your phone, you can try it now                    mini-1  50m
```

A question, a flag or anything else the row has to say keeps its first line, and the news goes under it. The header
counts the sessions with news you have not seen (`2 news`), offline ones too, but no automated ones. The peek (`Space`)
has all of it. While a session is open, the news of another shows on its bottom row, after that session's name, and its
own without one; one at a time.

It counts as seen when you open its session, or when all of it was on screen, in the window you use, and you press a
key there 5 seconds or more after it came up. Another session's text that is cut (`…`) never counts: after such a
key, there or in the list, it is off the bottom row, and it stays bright in the list. Once seen it is grey, on one line, in every view and the app, and no phone gets
it. It makes way for something newer: a question, a flag, other news, the session's result, or your next prompt.

A session shows one flag at a time: its agent's first, then a waiting shell's. An agent can raise a
dismissed flag again. A shell's stays away for that shell. When the agent's is settled, replaced or dismissed,
that of a shell running behind it shows once no other covers it. The two often say the same in other words, so it is
pushed only if the shell runs 2 minutes later. One whose shell has just ended shows if it is started again, unless
you dismissed the agent's: then it goes with that. So does one in the same words as the flag you dismissed. An agent's flag follows a
session that moves. The fleet server
keeps the agents' flags, which shells you dismissed and which flags you were told of in `fleet.db`, so a restart
loses none of them and pushes each flag once.

**Raised by the agent.** Sessions have a tool for it, on the `pooltime-fleet` MCP server
([the others](#starting-and-ending-sessions-fleet_start-fleet_machines-fleet_stop-fleet_remove)):
`fleet_needs_you { session, what, blocked, settled }`. The fleet rule tells them to call it before they
wait for you.

- `session`: its id (`$CLAUDE_CODE_SESSION_ID`), job id or exact name.
- `what`: what you have to do, on one line that starts with a verb. Up to 120 characters are kept.
- `blocked: true`: it can do nothing else until then.
- `settled: true`: it is done, or no longer needed. Takes the agent's flag down.

A new `what` replaces the one before. A session tagged [automated](#automated-sessions-fleet_tag) can't
raise a flag, and its shells aren't checked. Nor can one the fleet doesn't list: `claude` in a terminal, or a
`claude -p` run.

**Raised by a waiting shell.** An agent may start a script that waits for you and never say so. The agent
on the machine looks at each background shell that has run for 10 minutes and asks a small model (Haiku), once,
whether it waits for something only you can do. Only a sure yes raises a flag. A wait on CI, a build, a
deploy, a server, a tunnel, a timer or another session is a no.

- **It runs** as `claude -p` in the session's own profile, with no tools, one check at a time. It counts in the pool's
  usage. A check that fails is tried twice more, 5 minutes apart.
- **The model reads** the shell's command and its description, the start of the script it runs (8 KB), and what the
  session said last (4 KB).
- **Masked** first: in the command and the script, values given to names like `API_KEY` or `password`, `Authorization` and
  other key headers, and sign-ins in URLs; in all of them, what looks like a key or token. Masking goes by form, so
  an unusual one can get through. The text goes where the session's own requests go.
- **Never read:** any file that isn't a script, a script outside the session's folders, hidden files, `.env`
  and other settings files, files the command only sources (`. ./env.sh`), and files named after keys, tokens or passwords. One
  named after waiting for such a thing (`wait-for-key.sh`) is read. Nothing is read in Desktop, Documents
  or Downloads.
- **Logs** say only that a check ran and what came of it. The answers are kept in `~/.pooltime/fleet/shell-waits.json`,
  without the commands.
- **When the shell ends**, a flag of its that showed stays up to 2 minutes, and pushes nothing. The same command
  started again in that time is the same wait: no second check, no second push, and no flag if you dismissed it.

**API:** each session in the snapshot has `needs_you`: `{what, blocked, source, shell_id, since}`, with `source`
`agent` or `shell` and `since` in Unix milliseconds. `POST /fleet/v1/sessions/{id}/needs-you` with
`{"dismiss": true}` (view token) dismisses the flag that shows. Add `"since": <the flag's>` to name it: when
another flag shows by then, or none, nothing changes and the answer is still 200.

### Entering a worktree without asking

Claude Code asks before a session or its subagent enters a worktree that it "can't confirm as its own", such as one
in another worktree's `.claude/worktrees/`. The session stands still until you answer. To have that question
answered with yes on a machine, set this in its `agent.toml`:

```toml
[prompts]
own_worktrees = ["acme/shop"]     # in these GitHub projects; true: in every project on the machine
```

A project is the one that `origin` of its main checkout names. A session can change that in its own repository, so the
list is a convenience and no guard against a session that does. A repository whose name starts with a dot, such as
`.github`, can't be listed. It is off until you set it, and a change counts from the
next prompt on, without a restart. `pooltime agent doctor` says what it covers, and names what is no project.
`pooltime agent set --own-worktrees off|all|OWNER/REPO[,OWNER/REPO...]` sets it (a list replaces the one there; it
refuses what is no project). With no other setting beside it, the rest of the file stays as it is, its comments too,
but for two things: a comment inside a multi-line list, and CRLF line ends, which become LF.

**What you give up.** Entering a worktree gives the session write access there and loads that folder's `CLAUDE.md`,
settings and hooks. A stranger's pull request that somebody checked out is a worktree of your project, too: with this
on, a session enters it, and takes its files for the project's own, without a word to you. So name only projects whose
worktrees hold code you trust.

The pooltime plugin's hook gives the answer, for that one time, and only when all of this holds:

- The call names an existing folder by its full path, and nothing else. (A call without a path makes a new worktree.)
  A path through a link doesn't count, nor one with `..` or with characters that don't show.
- The folder lies in `.claude/worktrees/` of the project's main checkout, or in another worktree there.
- Git lists it as a worktree of the repository that the session works in and was started in, and the folder still
  belongs to that repository.
- The folder the session is in belongs to the main checkout, or to a worktree that the repository itself lists in
  `.claude/worktrees/` of the main checkout or of another such worktree.
- The folder the session was started in is the top of one of these. A session started in a subfolder, or in a worktree
  somewhere else, keeps its prompt, and so does one started in another project that is checked out inside this one.
  One exception is a clone right in this project's `.claude/worktrees/` that has git list it as a worktree here (a
  session in it can do that): it can't be told from one. Another is a session that moves this project's whole checkout
  to where it was started itself, and repairs git's list.

In any other case the prompt stays as it is, for you: also when git is missing, fails or takes over 5 s, when the
settings can't be read, and in the `dontAsk` mode, where Claude Code refuses instead of asking.

It is no guard against a project you trusted: the settings of one can set `POOLTIME_HOME` or `PATH` for the hook, and so
turn this on, as they could bring a hook of their own that says yes.

It needs the pooltime plugin in the profile. A session that runs already gets the hook once it is restarted or you type
`/reload-plugins` there.

### Allow and Deny from a view

A session that asks for a permission stands still until somebody answers. With this in the `agent.toml` of its
machine, and the agent restarted, the owner's views can answer without opening the session:

```toml
[prompts]
answers = true
```

`pooltime agent set --prompt-answers on|off` sets it (the same way as `--own-worktrees` above), and
`pooltime agent doctor` says where it stands. It is off until you turn it on, and the agent has to run with it on:
turned on in the file, it counts once the agent restarts, but at once if the agent was started with it on (and
turned off since). Turned off again, it counts at once, without a restart: the hook looks here first, and
once more before it says yes or no. One that waits already goes within 3 s, and its prompt is the session's again. The
phone app [has them](mobile.md#allow-and-deny), too.

**In `pooltime view`.** Rest the cursor on a session that stands at such a prompt, and a box over the new-session line
shows who asks and the call:

```
╭───────────────────────────────────────────────╮
│ Cards wants to run a command           1 of 3 │
│ same as you allowed 4m ago                    │
│                                               │
│ git push                                      │
│ It says: Push the branch                      │
│                                               │
│   Allow once                                  │
│   Deny                                        │
╰───────────────────────────────────────────────╯
  tab to answer · enter opens the session
```

It takes at most a third of the window, and no key but `Tab`: the list, the new-session line, `Enter` and `→` work as ever.
It goes when the cursor or the prompt does. `Tab`, with nothing typed, steps in:

- If all of the call was on the screen for half a second, Allow is picked, and `Enter` allows it. So a short call is
  `Tab`, `Enter`.
- If not, the box grows and you read on, from the first line that wasn't there yet.

`Space`, or a click on Allow or Deny, steps in with nothing picked. In the box:

| Key | |
|---|---|
| `↓` or `Tab`, `↑` | read on or back a line, and past the last line go through the choices; `↑` at the top goes to Deny |
| `Space`, `PgDn`, `PgUp` | a page; on Deny a space is a part of your words |
| typing, on Deny | a few words for the session, sent with the Deny (`Shift+Enter` for a new line); while there are any, there is no Allow |
| `Enter` | do what is picked: the line under the box says what that is |
| `→` | open the session |
| `Esc` | back to the list, with nothing sent |

There is no undo, so nothing is quick by accident:

- Only `Tab` picks an Allow by itself, and only after that half second, which starts again with every other prompt and
  after a session was open. No letter or number answers. In the box a click on a choice is that choice and `Enter`.
  `Enter` twice doesn't answer the next prompt as well.
- A letter, a paste, or any other key that does nothing there takes a picked Allow away. So `no, not that` and
  `Enter` sends nothing. From then on `↓` goes to Deny at once, where you can type it, and `Tab` picks nothing: Allow is
  one `↑` up from Deny. A paste that comes as keys, from a terminal that doesn't mark it, allows nothing either.
- An `Enter` that comes too soon, or in one go with another key, sends nothing and says `not sent: enter again`.
- Allow can't be picked before the last line was on the screen. A window too small for that has no choices.
- A call that can't be shown whole has no Allow. There are its first lines, how many it has (`lines 1-8 of 60`, with a
  `+` where it was cut), the names of the fields that come after, the way to the session, and Deny.
- The folder is said (`in ~/shop`) unless it is the usual one: the session's worktree, or the folder it was started in
  when it isn't known to have a worktree. A call that seems to delete always says it. `~` is the home folder of the session's own user, no other's.
- Lines that seem to delete something for good are red and counted, and Allow names them (`Allow once, with the 2
  deletes`). It is a help for the eye: a line that isn't marked may still delete. Letters that may only look like others
  are marked in amber (after the first 200 it says `and more, not marked`), and so are blanks at the end of a line.
  Characters that don't show, or have no width, are spelled out, as in `<U+200B>`.
- When a prompt is answered somewhere else while you are in its box, the box says `It was answered already.` in place of
  the call. The next one comes with `Enter`, never by itself.

What came of your answer is one line over the next prompt, and no more than is known: `✓ Cards allowed, it runs` only
when the session went on with it, and `– Cards: sent, not confirmed, look there` when that isn't sure. Where
the machine or the fleet server is too old for this, or the setting is off, no box shows by itself, the peek box is what
it always was, and `Enter` opens the session.

**When the agent restarts**, as for every update, a prompt that is open stays answerable: its hook goes to the next
agent, which lists it again under the same id, usually within 2 s. Until then an answer is refused, and nothing was sent.

- The agent gives the hook what it knows of the prompt: its id, when it came, and which results of the same call are
  older. The next agent takes it up only where nothing says that it is over: the session stands at a permission prompt
  right then, and the call has no result since. Else the hook is let go.
- The hook of a prompt that the session shows looks for an agent for up to an hour, and ends when the session went on
  meanwhile. One beside a subagent's prompt in the background hides that prompt: it goes 10 s after the last word of an
  agent, and the prompt comes up in the session. So it does when the next agent stops within 30 s, too.
- An agent says so when it lets a hook go. A hook of an older pooltime, or beside an older agent, ends with its agent:
  the prompt is then answered in the session.
- When the agent stops right after it handed over an answer, the sender is told that it isn't sure, and the prompt may
  be left for the session.
- A prompt that comes up while no agent runs, or in the moment before the agent has taken it up, has no hook: answer it
  in the session.

**For other views.** As for [question dialogs](#each-question-of-a-dialog-its-own-answer), the pooltime plugin's hook waits beside the
prompt. (An older pooltime's is let go at once: it couldn't say whether it used an answer.) A session has
`prompt_hooks` while one does: the ids of its prompts, the oldest first, and nothing of what they
ask. That a view gets when it asks. Do so, and show Allow and Deny, only with `prompt_answers_2` in both the
`server_capabilities` and the `capabilities` of the session's machine. Without it, offer the way to the session as ever.
(1.77 has `prompt_answers`, an earlier form that lacks part of this. Take no notice of it.)

```
GET /fleet/v1/sessions/{id}/prompt
{"prompts": [{"id": "p3f…", "digest": "9c1…", "tool": "Bash",
              "input": [{"name": "command", "type": "string", "text": "git push", "length": 8, "lines": 1},
                        {"name": "timeout", "type": "number", "text": "5", "length": 1, "lines": 1}],
              "cwd": "/home/me/shop", "agent": "general-purpose", "asked_at": 1798421486885, "allowable": true,
              "asked_before": {"times": 2, "allowed_at": 1798421246885}}]}
```

What isn't there is left out: `agent`, `gap`, `hints`, `odd`, `odd_more`, `odd_name`, `odd_in`, `deletes` and
`asked_before`. Leave alone what you don't know.

- `input` is the whole call, field by field: a text as it is, anything else as JSON. Show all of it, line ends and runs
  of spaces too. `type` tells a text `5` from the number, and a text with JSON in it from an object: `string`, `number`,
  `boolean`, `null`, `array` or `object`. `length` (in characters) and `lines` are those of the `text`, so that a view
  can say how much there is to read. `agent` is the kind of subagent that asks, left out for the session itself.
- Claude Code's reason for asking isn't there: it tells the hook none.
- `allowable: false` means that this is not all of it, and `gap` says why: `hidden` (something looks like a credential
  and is masked), `unseen` (it has characters that don't show, or not as what they are, or a
  name in it has a line end, a tab, or a blank at its edge) or `cut` (over 32 KB), which
  counts before the other two. Then it can only be denied, or answered in the session. Of one that is cut, `lines` and
  `deletes` are only about the part that is there: say `At least`.
- `hints`, left out when there are none, names what is easily overlooked in a call that is all there: `blank_run` (three
  blank lines or 40 columns of blanks in a row, so the rest may be out of sight) and `odd_characters` (one that isn't
  ASCII in a word, path or option with ones that are). Say so beside the prompt, also for one you don't know.
- `odd`, in a field that has such characters, names the first 200, for a view to mark: `{"at": 5, "char": "а"}`, where
  `at` counts the characters (Unicode scalar values, not UTF-16 units) before it in `text`. `odd_more: true` says that
  there are more than those, further on or in what is masked or cut off: say `and more, not marked`.
  One with no width, or that is drawn on the one before it, is named too when that is ASCII, a blank or nothing, in a
  word or not: an accent of its own (U+0301), say, or a Hangul vowel. A view may show it on something else, or not at all.
- Such a character may stand outside the texts, and then it is said which part has one: `odd_name: true` in a field for
  its `name`, and `odd_in` in the prompt, a list of `tool`, `cwd` and `agent`. Mark that part as a whole.
- Many odd characters are harmless, as the `ü` in `für` is. And it is no proof that the rest is what it looks like: a
  word all in look-alike letters isn't named, nor is a look-alike within ASCII, such as `l` for `1`.
- `deletes`, in the `command` of a shell, has the numbers of the lines (from 1) that seem to delete
  something for good: `rm`, `git clean`, `git reset --hard`, a forced push and the like. It is a help for the eye and no
  judgement: a line that isn't named may still delete, by a script it starts, say. Never call a command safe because
  it has none.
- `asked_before` says that the session asked for the very same call (tool, input and folder) in the last 10 minutes:
  how many `times` before this one, and when it was last allowed from a view (`allowed_at`, left out if it wasn't).
  With more than one of them a no may have come after that, so say `same as you allowed 4m ago` only for one.
  The agent keeps only a checksum of the call for it, in memory, and starts over when it restarts.
- A call that not everybody reads the same, with a key twice in an object, say, isn't offered here at all.

The answer names the prompt and its digest, both as they were shown:

```
POST /fleet/v1/sessions/{id}/prompt
{"id": "p3f…", "digest": "9c1…", "decision": "allow"}
{"id": "p3f…", "digest": "9c1…", "decision": "deny", "words": "line 23 deletes today's build too"}
```

`words` may only go with a Deny, are at most 2000 characters, and can be left out. Nothing else is taken.

Allow is for this one call: no rule is kept and no mode changes. Deny tells Claude `The user denied this in pooltime.`,
followed by your words if there are any, and it goes on without. The first answer counts, here or in the session.

`200` with `{"ok": true}` means that the hook gave Claude Code the answer and the session went on with it. For a denied
call, Claude was told so. For an allowed one, it has a result, or the session has worked on for 2 s, at no permission
prompt and with no refusal in its transcript, in case somebody said no there at the same moment. It doesn't mean that the
call is done, or that it worked.

| Refused with | When |
|---|---|
| `400` | the body has something else than those, `words` with an Allow, or too many of them |
| `403` | it isn't a view's own token: a machine's, or a plugin's |
| `409`, `code: "moved_on"` | no such prompt waits there now, or it is another one than you were shown |
| `409`, `code: "answered_first"` | another answer came before it, in the session or from a view; this one was not used |
| `409`, `code: "not_whole"` | Allow for one with `allowable: false` |
| `409`, `code: "no_hook"` | the hook ended, or threw the answer away (this was turned off meanwhile); it was not used, and the prompt may still stand in the session |
| `409`, `code: "moving"` or `"unsupported"` | the session is moving, or its machine doesn't take answers |
| `409`, `code: "offline"` | the session's machine can't be reached; nothing was sent |
| `404` | no machine has that session; with `code: "offline"` it is on one that is away |
| `504`, `code: "unsure"` | it was sent, and nothing showed that the session took it: look there first |

`unsure` is also what a good Allow gets when the session stands at a second prompt while the allowed call still runs after
10 s: nothing tells that apart from an Allow that wasn't taken.

No answer to the `POST` at all, because the connection broke, is as `unsure`: the session may have taken it. Don't send it
again, ask what stands there now. Sent twice, the second one is `answered_first` or `moved_on` though the first was yours.

**A subagent's prompt.** Claude Code shows the prompt of a subagent in the background only once the hooks beside it are
done, so a hook that waits hides it in the session. The hook therefore waits only while the owner sees the prompt
elsewhere: the fleet server lists it (the agent asks every 3 s), and nobody has the session open. Meanwhile the session
is reported as one at a permission prompt, with push and reminders as for any other. The hook lets go, and the prompt
comes up in the session, when somebody opens it, from a view or on the machine, when the server is gone, or the agent for 10 s,
when the agent hangs (it has to say every 3 s that it is there, and the hook goes after 10 s without), on any error, and
when the session is stopped, restarted or moved. `claude agents` on the machine itself lists such a
session as working until you open it.

**Who can answer.** Only the owner's own views and apps. There is no tool for sessions, a machine's token is refused,
and so are the plugins'. So pooltime gives no session a way to allow what another one asks. It is no wall between
programs of one user: on a machine where you use `pooltime view`, a program that runs as you can read the view's token,
which the [guard rules](secrets.md) keep sessions from; one can take the place of the agent's socket
(`~/.pooltime/fleet/hook.sock`) and say yes there; and a project whose settings you trusted can bring a hook of its own
that says yes.

**Where it goes.** What a prompt says is only in memory, on its machine and on the way to a view, and pooltime logs none
of it. The exception is a subagent's prompt: the tool and up to 200 characters of the call, credentials masked, are what
its session `needs`, as Claude Code says it itself of a prompt it shows. That is in the agent's report, so every view gets
it in its list.

The other exception is what is [counted](#which-prompts-come-up) of it, which has no value.

**Not answered from here:** question dialogs (they have their own way), plans (they come with a choice of mode), and
sessions in the `dontAsk` mode, where nothing is asked.

### Which prompts come up

The fleet server counts which kinds of permission prompts come up in each project, and how often you allowed or denied
them from a view. Nothing is offered or answered by it. Any joined view reads the counts:

```sh
pooltime fleet prompts                        # every project, the most asked first
pooltime fleet prompts --project acme/shop
pooltime fleet prompts --json                 # with the first and last time of each, and the reasons by name
```

```
acme/shop
  asked  allowed  denied
     12        9       0  Bash ./gradlew :app:testDebugUnitTest --tests [value]
      4        1       0  Bash cd; git status; for
                          no kind: more than one command, the shell fills something in ($ or `)
```

- **Kept** are the tool, the program, bare words and option names, the counts, and when it first came up and last came up or was answered:
  in `fleet.db`, until it hasn't come up for 90 days, 1000 kinds a project at most.
- **Never kept** is a value: `[value]` stands for what follows an option or `--`, is quoted, or has a digit, a dot or a `/`
  in it, and for the arguments of programs like `echo`, `cat` or `grep`. After a program one bare word is kept (`cargo test`, `git
  commit`), two for `npm run test:unit` and its like, up to four for `make` or gradle. Of `-la` only
  `-l[value]` is kept, as `-psecret` looks the same. A program of the worktree is kept from its top on: `./gradlew`.
  An unquoted word that reads like a name is taken for one, so a command of such words and option names alone
  (`cargo fmt --check`) is there as you typed it.
- `no kind` says why a prompt could never be answered by a rule. Then only words from pooltime's own lists are kept,
  `[program]` for any other program (or for one that isn't known and has a digit in its name), and of several
  commands only the known programs they start.
- `allowed` and `denied` are the answers from a view that the session took. The rest was answered in the session, or not
  at all, or the answer wasn't confirmed.
- Only prompts that a view could answer are counted: with `[prompts] answers` on, and no plans or question dialogs. An
  agent sends each count on. One that the server doesn't take, or that waits when the agent restarts, may be lost, so a
  count can be a little low.

### Keys

`?` shows the shortcut grid. Everything in it, plus the keys the hint line names:

| Key | Does |
|---|---|
| `↑`/`↓`, `PgUp`/`PgDn`, `Home`/`End` | move (in a prompt or quick reply of more than one row, `↑`/`↓` move the cursor between rows first, see below) |
| `Enter`, `→` | open the session (on a group header, `Enter` folds or unfolds it) |
| `←` on an empty prompt, inside a session | back to the list, or to the session whose [link](#links-to-other-sessions) you clicked |
| `Ctrl+]` | leave a session at once, from anywhere, to the same place |
| `Opt+1`…`Opt+9` | open the nth session |
| `Opt+↑`/`↓` (or `Ctrl+↑`/`↓`) | jump between groups |
| `Shift+↑`/`↓` | reorder: swap with the neighbour in the same group |
| `Space` | peek: summary, the question a waiting session asks, PRs, and a reply box |
| type, then `Enter` | start a new session with that prompt |
| type, then `Opt+Enter` | start it and open it |
| `Shift+Enter`, `Ctrl+J`, or `\` then `Enter` | new line in the prompt or a quick reply (Shift+Enter needs a terminal that reports it, as in Claude Code) |
| `Ctrl+V` | paste the clipboard's image into the prompt or a quick reply as `[Image #1]`, as in Claude Code (pasting or dropping an image file does the same); it goes to the machine the session runs on |
| `@` | mention a repo, folder or machine (completions appear); in a quick reply, a file in the session's folder |
| `/` | slash command or skill (completions appear); in a quick reply, the session's machine and repo's own |
| `Tab` (or `Enter`), `↑`/`↓`, `Esc` with completions open | take the highlighted one, move between them, hide them |
| `Ctrl+O` | choose where new sessions start: `@remote`, `@local` or a machine (the fleet's default is marked); remembered for the next run ([Where new sessions start](#where-new-sessions-start)) |
| `p` on an empty prompt | switch profile: all, then each profile, then all again ([Profiles in the view](#profiles-in-the-view)) |
| `Ctrl+G` | move the session to another machine: `@remote`, `@local` or a machine; on a moving session, abort the move ([Moving a session](#moving-a-session)) |
| `Ctrl+X` | stop the session; again within 1.5 s to remove it. On a state group header, twice: remove the whole group |
| `Ctrl+R` | rename |
| `Ctrl+T` | pin or unpin |
| `Alt+A` | mark the session automated, or yours again |
| `Opt+D` | dismiss what a session [needs you for](#sessions-that-need-you-while-they-work); again within 5 s to take that back |
| `Ctrl+L` | respawn the session on its machine's installed Claude Code ([Sessions on an older Claude Code](#sessions-on-an-older-claude-code)) |
| `Ctrl+F` | find: words match name or summary; `s:<state>` and `n:<name>` narrow it |
| `Esc` | close what is open; on typed text press it twice to clear (`Ctrl+Y` brings it back); with nothing open, quit |
| `Ctrl+C` | clear typed text; on an empty prompt press it twice to quit |
| `Ctrl+Z`, `/exit`, `/quit` | quit |

Readline editing works in the input (`Ctrl+A`, `Ctrl+E`, `Ctrl+W`, `Ctrl+U`, `Ctrl+K`, `Opt+B`,
`Opt+F`). When the prompt or a quick reply spans more than one row on screen, whether from new lines
or wrapping, `↑`/`↓` move the cursor up or down a row, keeping its column where the row is long
enough. This matches Claude Code's prompt, which also moves by visual row. On the first row `↑`, and on the last row `↓`, move in the list
instead, where Claude Code would step through its prompt history. Text on one row leaves `↑`/`↓`
to the list, and open completions keep them. While renaming (`Ctrl+R`), the name you type
stays as it is even if the session renames itself meanwhile: `Enter` saves your name, `Esc`
shows the session's current one, and `Enter` on a name left unchanged renames nothing. The mouse wheel moves the cursor; the row under the pointer is shaded; click a row to
open it (or fold its group); click a PR number to open it in the
browser. While the view has the mouse, select text with Shift-drag (Option-drag in iTerm2).

A session's PRs are the ones its transcript links (Claude Code notes each PR it sees opened or
pushed), plus any PR whose head is the session's own worktree branch, found with `gh pr list` on
the agent's machine (so a PR opened by a tool or another session still shows). That lookup
needs `gh` signed in there, or the sign-in the fleet delivers (below); without either, only linked
PRs show.

Titles and states come from Claude Code's PR status cache (`gh-pr-status-cache.json`) when it
has them. That cache only holds PRs Claude Code looked up itself, and it can go days without
being written, so the agent also asks GitHub: one `gh api graphql` query per repository covers
up to 50 PRs, and up to 4 queries run per background round. PRs not covered wait for the next
round. Answers are asked again every 2 minutes for an open PR, every 10 minutes for a closed one
and every hour for a merged one. GitHub's answer wins over the cache. While a PR's title and state
are unknown the view shows a dim `…`. When the lookup fails it adds why: `gh not signed in`,
`gh not installed`, `rate limited`, `not found` or `PR lookup failed`. A failed round pauses the
lookups for 1 to 10 minutes, depending on the reason.

These lookups use the machine's own `gh` sign-in. Where it has none, or GitHub refuses it, they use
the `GH_TOKEN` in the settings `env` of the session's own profile, which is where
[fleet secrets](#command-line-sign-ins-from-the-laptop) put it, and never another profile's. It is read anew each time and
handed to `gh` in its environment only: a changed or removed one counts at once, and a new one ends the
pause after a failure.

### Sessions of a machine that is offline

When a machine goes offline (it restarts, sleeps or loses the network), its sessions stay in the
list, under **Offline** at the bottom, as it last reported them: `mini-1 offline for 12m ·
reconnects when it is back`. They don't count toward the header's totals. Opening one waits:
the status line says so until the session opens by itself once its machine lists it again.
`Esc`, opening or starting another session, or 10 minutes without the machine stop the wait. Replies, stop, pin, rename and moves are refused with the machine's name
rather than sent. Remove takes the session off the list at once, and the status line says that it
is removed on its machine once that is back ([below](#removing-a-session-that-cant-be-reached)). In the view running on that machine itself, which is plainly on, only
its agent is away: the top of the list says `this machine's agent is not connected · run pooltime agent
doctor`, its rows `agent not connected for 12m`, and refusals name the agent. The phone app lists them the same way and marks the session's own screen.

When the machine is back, the sessions it lists again are live under their own ids. Those it
does not list yet show `mini-1 is back: reconnecting…` for up to 2 minutes while its agent
restores them, then go. The server keeps a machine's last known sessions for 7 days and saves
them in `sessions.json` beside `fleet.db`, so a machine still offline after the fleet server
restarts is listed with them too. Only what those rows need is saved (sessions, profiles,
capabilities, when it was last heard from), when a machine's sessions change or it goes offline or
comes back, and at least every 10 minutes. After a restart such a machine stays offline, with its
saved sessions, until its agent sends a full report (within about 10 seconds of reconnecting),
and nothing is sent to it before then. In the snapshot they are `offline_sessions`, each with
`offline_since` (Unix ms), apart from `sessions`, so older views and apps simply don't show them.

#### Removing a session that can't be reached

`POST /fleet/v1/sessions/{id}/remove` (Remove in the view, `pooltime view remove`) also takes a session
whose machine is offline, or one that a move has not started on its new machine yet; the snapshot's
`server_capabilities` then has `remove_away`. The session leaves the list at once, and the answer's
`note` says why it waits. The server keeps it in `removals.json` beside `fleet.db` and removes the
session (`claude rm`) as soon as its machine lists it again. It is listed again instead when it
went on in the meantime (its state is another, or it finished anew), when `claude rm` refuses
(its worktree has commits on no remote; removing it again then says so), or when its machine only
comes back after 30 days. `fleet_remove` does not do this: it only
removes sessions on machines that are online.

### Opening a session

Opening runs `claude attach` in the session's own folder: locally on this machine, or on another
machine through the fleet server, using that machine's own Claude Code command and config dir.
"This machine" is the one named in the view's own `agent.toml`; a view without one opens every
session through the server. You get the real Claude Code screen. `←` on an empty prompt returns to
the list; `Ctrl+]` leaves from anywhere. Neither stops the session.

For a machine whose agent reports the `attach` capability, the view needs only its own token: no ssh
keys, `authorized_keys` or `~/.ssh/config`. The agent runs `claude attach <job>` in a PTY and the
server relays the terminal between the two (one small frame per keystroke, no batching). The view
names only the session; the agent picks the command, profile and folder from its own state, and
nothing the view sends reaches a shell. Of the view's environment only its terminal goes along:
`TERM`, `COLORTERM=truecolor` when it says so, and `TERM_PROGRAM` with its version (Claude Code
turns on the keys that tell Shift+Enter from Enter only in a terminal it knows by that name, such
as iTerm2). `[attach] enabled = false` in the machine's `agent.toml`
turns it off there (the machine stops reporting `attach` and the view then uses ssh if it has a
target, else cannot open sessions on it). A machine on an older pooltime, or any machine behind a
fleet server older than the relay (it doesn't list `attach` in its capabilities), is opened over
`ssh -t <ssh target>` as before, so `--ssh` is only needed for those machines and for
`pooltime fleet onboard`.

If the link drops (a laptop asleep, a network change, the fleet server restarting onto an update,
an agent restart, or the machine failing to reach the server for a moment), you stay in the
session. Its screen stays up with a `reconnecting to <machine>…` line at the bottom, and the view
reconnects by itself. Once the server and the machine are back, the session is opened again and
redrawn from scratch, as when you open it. Keys typed while the link is down are dropped, never
sent later: a key queued in the meantime could answer a question the session has asked since.
`Ctrl+]`, and `←` on an empty prompt, still leave.

The view returns to the list only when you leave, when the session ends (or its machine says
why it can't go on, such as an unknown session or a move), or after 2 minutes without getting
the link back, enough for a server update and a pool handover. The list then says why. A
machine that refuses a session you are opening (at its limit of attach streams, say) ends it at
once with its reason; one you already had open is asked again until the 2 minutes run out.

A lost link ends only the attach client, never the session. An agent that hangs up its
`claude attach` processes before it restarts onto an update doesn't report that as the
session's end, and the view opens the session again on the new agent. A `claude attach` that
ends by a hangup or kill signal (as one hung up by an older agent reports it) is opened again
too, up to 3 times. At most 64 attach streams are open per view token (shared by every view window
on that computer, each keeping a waiting connection per machine) and 32 per machine. The ssh
details below apply to machines opened over ssh: a dropped ssh connection still ends the attach
(the fleet server restarting doesn't affect it). Sessions on this machine run `claude attach`
directly and have no link to lose.

Opening and leaving are meant to feel like `claude agents`:

- The view keeps one shared ssh connection per machine (`ControlMaster`, sockets in
  `/tmp/pooltime-ssh-<uid>`) and, on it, a shell that waits to become `claude attach` for the
  session you open next. Opening a session on another machine then costs about as much as
  Claude Code's own start-up there (around 0.15 s on a LAN). The waiting shell uses
  `BatchMode=yes`: a machine that needs a password or a host key answered is opened the plain
  way, where ssh can ask you, and gets no more waiting shells until the view restarts. One that
  keeps failing is retried less and less often (30 s, doubling, up to 30 min). The shared
  connection sends keepalives (`ServerAliveInterval=10`, `ServerAliveCountMax=2`), so a
  connection lost to a network change ends in about 20 s rather than hanging. After this
  machine sleeps, the view closes its shared connections and starts them again.
- The list stays on screen until the session has drawn its prompt box (or, with no prompt box,
  a settled screen such as a permission question), then the session replaces it in one frame.
  Nothing half-drawn shows in between. A session that is not ready within 0.1 s gets an opening
  screen meanwhile: its name, machine and folder, state, last summary and PRs, and whether
  the view is still connecting, attaching or fitting the session to your window (with the
  time taken after a second). `Esc` there goes back as `←` does, and an `Esc` just after the
  session replaced it (0.3 s) still does, instead of reaching the session. Other keys typed at
  the opening screen are dropped, so nothing acts on a screen you can't see. The session's
  terminal queries that do not depend on the screen (colours, device attributes, keyboard
  protocol) reach your terminal at once, so its start-up gets its answers. A screen without a
  prompt box (a dialog) is shown once it settles, or after 3 s if it keeps changing; a session
  that has drawn nothing usable after 8 s is shown as it is.
- `Ctrl+V` in a session on another machine pastes the image on *your* clipboard, though Claude
  Code there reads that machine's: the view copies the image into a private folder of that
  machine's temp dir (`pooltime-pasted`) and pastes its path, which Claude Code takes as
  `[Image #n]`. The copy goes through the fleet server (`pooltime ssh`), so it works from any
  network the view does; if that fails, straight to the machine's own ssh target. The bottom line
  says while it is on its way, and why if it fails. Keys typed meanwhile reach the session after
  the image; if it fails, up to the first `Enter`, so the prompt isn't sent without it. `Esc` or
  `Ctrl+C` cancels it, and `Ctrl+]` still leaves at once. With no image on your clipboard the key goes to the
  session as it is.
- The list comes back as soon as you press `←` or `Ctrl+]`. `claude attach` is then told to
  leave with its own `Ctrl+Z` in the background (`Esc` if agent view is up), keeping anything
  typed in the prompt.

Leaving never stops what the session is doing. `claude attach` is only ever left with its own
keys, and no key that could interrupt a turn is sent to the session:

- The key fits the screen: `Ctrl+Z` on the session's screen (permission questions, question
  dialogs and vim mode included), `Esc` only when agent view is up. Agent view is recognised by
  its layout (its footer as the last line, its header beside the logo), never by words a
  session's transcript could contain.
- The key waits until `claude attach` has drawn a screen (a key sent while it is still starting
  is lost), then goes again every 2 s while it stays, for 30 s, then every 30 s for 10 minutes.
- It is never signalled or killed. One exception: an attach that is still there after 30 s is
  hung up (its terminal closed) if you open the same session again, so stuck attaches do not
  pile up.
- Each open session has a small keeper process (`sh`, in a session of its own) holding its
  terminal. If the view quits, crashes or loses its terminal while a session is open or still
  leaving, the keeper sends the right key itself and waits for `claude attach` to go.

`POOLTIME_VIEW_LOG=<file>` logs each phase with its time (first output, prompt box, shown,
list back, child gone), for tracking down a slow open. The file is created readable by you only.

### New sessions

Type a task and press `Enter`. The name is the prompt's first few words. In the prompt:

- `@repo` picks the repo, by folder name, GitHub `owner/repo`, or just the repo part of it.
- `@repo/sub/folder` starts the session in that folder inside the repo (when it exists there).
- `@machine` runs it on that machine. It must be online. A machine without the repo clones it
  first (agents of this version on): from GitHub, the project another machine's copy comes from,
  over SSH (the machine's own GitHub key), then HTTPS. The hint line says `mini will clone
  owner/repo first`. When no machine has a GitHub copy, it asks for one: add `@owner/repo` (an
  owner some machine already has projects from) or `@github.com/owner/repo` (any owner). The
  clone goes into the agent's `clone_root` (default: its first `repo_roots` folder, else
  `~/git`), and is trusted in Claude Code for the profile the session starts in (the agent's own
  grant, never synced as yours: nobody is at the machine to accept the trust prompt). An older agent can't clone: the hint line names the machines that have the repo,
  and `Enter` keeps the prompt.
- `@remote` / `@local` lets the server pick among the online machines at that location (the
  agent's `location`; a machine that never set one is `remote`), by the rules below; it clones the
  repo first when it has no copy. Completions offer both while the online machines are
  at both. The hint line shows the machine it would most likely pick (`@remote → mini-1`),
  or `no remote machine online`. A machine named `remote`
  or `local` is meant by the word only while no machine is tagged with that location.
  `pooltime view start --machine @remote` does the same, and so does the phone app (`@remote` in the
  prompt, or "Any remote machine" in its Machine picker; see [mobile.md](mobile.md#where-a-session-goes)).
  Sessions are `remote` until the agent says otherwise, so on the laptop run
  `pooltime agent set --location local`.
- `/command` starts the session with a slash command or skill. Completions list the target repo's
  commands and skills first, then the target machine's own (for the profile new sessions start
  in), then Claude Code's built-in ones. The agent lists what Claude Code's own `/` menu would:
  plugins only while `enabledPlugins` turns them on (the user's settings, or the repo's
  `.claude/settings.json` and `settings.local.json`), with the paths a plugin's manifest names;
  commands in nested folders (`a/b/c.md` is `/a:b:c`); and no skill marked
  `user-invocable: false` or turned `off` in `skillOverrides`. MCP server prompts are not listed
  (they are known only to a running session).
- Any other `@word` stays in the prompt.

If the fleet refuses the start, the prompt and its pasted images come back to the input.

### Where new sessions start

A session that names no machine starts on a **remote** machine, one whose agent's `location` is
`remote`, whoever starts it: you from the view, the phone app, Slack or `pooltime view start`, or an
agent with `fleet_start`. Change that for the whole fleet, from an admin view:

```sh
pooltime view start-on          # show it
pooltime view start-on local    # remote, local, or any (whichever has the most headroom)
```

It is `[fleet] start_on` in the server's `config.toml`. It is a preference: when no machine at that
location can take the session (none is online, none has the repo or can clone it, or none serves the profile), it starts on
another, and the hint line says so in amber before you press `Enter`
(`no remote machine is online: this starts on laptop`). Busy machines don't count as unable. In a
fleet with all its machines at one location it changes nothing, so tag the laptop with
`pooltime agent set --location local`. Moves don't use it.

To start one session elsewhere, put `@local`, `@remote` or `@machine` in the prompt. For several,
`Ctrl+O` lists `@remote`, `@local` (the fleet's default first, marked) and each machine that can start sessions, with
where it would land and the load; `↑`/`↓` (or `Ctrl+O` again) choose, `Enter` sets, `Esc` cancels.
The choice is this view's own, remembered for its next run: it never changes the fleet's default, which
agents, the phone app and other views keep following. The header shows it beside the default
(`New sessions: @local (default @remote)`). An `@word` in the prompt wins over it. When it can't take
a session (offline, or without the repo and unable to clone it), that session goes to the default
instead, said in amber. An `@word` is never swapped for another place: the start is refused. When the machine a
session would go to doesn't serve the profile the view shows, the hint line says so in amber
before you press `Enter`. The session is selected in the list once its machine reports it.

### Default colours by project

Claude Code colours a session with `/color NAME`, and agent view tints its name with it. The agent can
give every session in a project a colour of its own, without anyone typing `/color`:

```sh
pooltime agent set --project-color ~/git/example-app=green --project-color ~/git/example-tool=blue
```

That is `[colors]` in `agent.toml`. A repo is kept by its git remote, so it is the same project on
every machine, wherever each keeps it; a folder that isn't a repo's top folder is kept by its path
(`~`-expanded and resolved). A remote works on the command line too
(`--project-color github.com/acme/example-app=green`):

```toml
[colors]
"github.com/acme/example-app" = "green"
"/Users/me/notes" = "blue"
```

- A session matches a repo when its working folder or project folder is in a checkout of it, git
  worktrees included, and a folder when it is that folder or anywhere under it (compared whole:
  `example-app-2` is not under `example-app`). The deepest match wins, so a folder inside a repo can
  have a colour of its own, and so can a submodule or a clone inside it.
- A repo with no `origin`, or one whose remote has no full host name (an ssh alias like
  `github-work:acme/app`), is kept by its folder like any other.
- Folders set before repos were kept by remote stay as they are; run the command again to store
  them by repo. Machines on an older pooltime ignore the repo entries until they update.
- The colour is set once, the first time the agent sees a session without one, in every profile the
  agent serves (each in its own settings folder). It is stored where `/color` stores it (`color` in
  the session's `jobs/<id>/state.json`), so agent view, the session's prompt bar and pooltime's own
  views all show it.
- A colour a session already has is never replaced, and a session whose colour you reset
  (`/color default`) is not coloured again: the agent remembers which sessions it has handled in
  `fleet/session-colors.json` (the newest 5,000).
- A running agent picks up a change within seconds, no restart needed.
- With [config sync through the fleet server](#through-the-fleet-server) on, the colours are the same
  on every machine: set them on any machine and the others follow, so a session gets its colour
  wherever it starts. Folders under home are fitted to each machine's own home, but a machine that
  keeps such a folder somewhere else doesn't match it (a repo it does). Projects set on different
  machines merge, and a machine that first syncs keeps its own too (the fleet's colour wins where
  both name one).

### Quick reply, pins, order, removal

- **Allow and Deny:** on a session at a permission prompt a box shows what it asks, and `Tab` answers it, if its
  machine has [that turned on](#allow-and-deny-from-a-view).
- **Reply:** `Space` opens the peek box. Type and press `Enter` to send the text to the session,
  the way Claude Code's peek box does. With nothing typed, `Enter` or `→` opens the session.
  A reply you began stays with its session: go to another one and it is there again when you come
  back (`Esc` takes it away, `Ctrl+Y` brings it back). It is never sent to a session at a permission
  prompt, where it could count as the answer: `Enter` then says so, and keeps it.
  If the list changes under you and the cursor lands on another session, the box closes and what you
  go on typing still goes in the reply you began, until you pause.
  The reply completes as that session's own prompt would: `/` as its first word lists the slash
  commands and skills of the session's profile and repo (a worktree counts as its repo), and `@`
  lists files in the session's
  folder (only from machines whose agent lists files; a path with a space goes in as `@"a b.md"`).
  The list shows in the box under the reply. `Esc` hides it; a second `Esc` closes the box.
- **Reply to a question:** while a dialog with one question waits, a reply is its answer (see
  [A reply reaches its session, once](#a-reply-reaches-its-session-once)).
- **Pin:** `Ctrl+T` pins in Claude Code's own pin list on the session's machine, so `claude agents`
  there shows the pin too. Pinned sessions list first.
- **Reorder:** `Shift+↑`/`↓` swaps a session with its neighbour, on any machine. No view keeps an
  order of its own, so every view and the phone app show the same one. The order inside a group is
  stored in Claude Code's own files on each machine. The order of pinned sessions is the fleet
  server's (in `fleet.db`), as each machine's pin list knows only its own; a session keeps its place
  when it moves or its machine is offline, and one pinned anew goes last (one unpinned
  and pinned again in `claude agents` gets its old place back). The server keeps each
  machine's own list in step, but a reorder made in `claude agents` there doesn't change the
  fleet's order. With an older fleet server, pins on different machines can't swap.
- **Remove:** `Ctrl+X` stops a running session; a second `Ctrl+X` within 1.5 s removes it
  (`claude stop`, then `claude rm`).

## Files from remote sessions

A session on another machine shows paths on that machine, which don't exist where you sit. While
you have it open in the view, the view points them at a small server it runs on `127.0.0.1`,
on a port of that session's own:

- `file://` links, and links to a path (Claude Code links a markdown link `[x](docs/x.md)` to
  `docs/x.md` when it thinks your terminal shows links);
- absolute file paths in the text (`/Users/…`, `/home/…`, `/tmp/…`, `/private/…`, `/var/…`,
  `/opt/…` with an extension) and `~/…` ones (that machine's home);
- relative names Claude Code prints (`Write(profile-compare.html)`, `docs/notes.md:12`), joined
  to the session's folder (its worktree, when it runs in one). A relative name counts only with
  a usual file extension (`html`, `md`, `rs`, `png`, `json`, …), so `e.g.` or `example.com` stay
  text.

A trailing `:LINE` (`:12`, `:12:5`, `:12-20`) is kept: a text file then opens as numbered lines
at that line. The peek box links the files it names the same way (as `file://` for a session on
the view's own machine). In an open session a plain click opens the link in your browser, a web address
in the text too (one that ends at the edge, and so may go on in the next row, only as your
terminal's own Cmd-click has it); a drag still selects, and every other click goes to the session.
Your browser opens the file:
images, HTML mocks, PDFs and text show in place.

A path too long for its line, which Claude Code breaks over two or more, is one link to the whole
file on each of them, in answers, lists, quotes, tables, tool calls and their output, and the
prompt. The view takes the end of one line and the start of the next for one path only when the
first ends exactly where a full line of that kind of text does (Claude Code leaves 1 column free in
your messages and in tables, 2 in the prompt, 5 in a tool's output, none elsewhere), the next
starts where that text wraps to, and the two together would not have fit on a line (Claude Code
breaks no word that does). Where it can't tell (a whole file name that ends right at the edge over
a line that starts with another, or text whose first line is scrolled away), it links neither
rather than the wrong file. The same goes for the rest of a path whose first line is scrolled off
the top: it keeps its link if you scrolled there from the whole path a few lines at a time, else it
stays text. One case can't be told apart and links wrongly: a folder's path that happens to fill
its line exactly, with nothing after it, over a line that starts with a file name of its own
(`/Users/you/docs/onboarding` over `README.md is new` then links to `…/onboardingREADME.md`). A web
address broken over lines is linked only when Claude Code links it itself, which it does in
terminals it knows to show links.

To add a link the view draws those characters again in place, so it does that only where it is
sure what your terminal shows. After a resize links are back once Claude Code has redrawn the
screen, and text on the same line after a character that terminals disagree on the width of (some
emoji) may stay unlinked.

Every file opens in your default browser, pictures (animated GIFs play), recordings and videos
included; what it can't show (HEIC or TIFF in Chrome, say) it downloads.

An HTML page works as it would opened from disk: its scripts run, and it loads its scripts,
styles, images and data by relative URL (`app.js`, `style.css`, `fetch('data.json')`), which
resolve beside it in its session's folder, and it can keep things in `localStorage`. An absolute
URL a page uses (`<img src="/Users/me/app/shot.png">`, which the browser asks of the port alone)
is sent on to the same path under the page's token, but only when one of that port's own pages
asks for it (its referrer, which a browser never lets a page set, is a page under the token); any
other request outside the token is a 404 that never reaches the machine. A `file://` URL in a page
still can't load: browsers block those on any web page.

Audio and video play, and seek, as they would from disk: the browser asks for the part it needs
(`Range`), and the view asks the machine for that part only (206 with `Content-Range`); a file
played from the start comes a part at a time (4 MiB each, the next asked for while one is read)
as the player reads it, never held whole. Pictures come in parts too. Every file answers `Accept-Ranges: bytes`, and a range
past the end is a 416. A file sent whole is at most 25 MiB; audio, video and pictures may be up to 8 GiB in
parts (any other file stays at 25 MiB, in parts too). A
machine on a pooltime older than this sends the whole file (up to 25 MiB) and the view cuts the
part from it. Each remote
session (each machine and session pair, and each machine's links outside a session) gets its own
port and its own token (`http://127.0.0.1:<port>/<token>/<machine>/<session>/<path>`), so its
pages are an origin of their own. A port is picked at random between 20000 and 60000, the first
time the view links that session's files; another is picked if a program listens on it on
`127.0.0.1` or on every IPv4 address (a program listening only on `::1`, or on an IPv6-only
`[::]`, can share the port number with it). It closes 10 minutes after its session left the
fleet's list and its pages stopped asking it for anything (its links then stop working), when 128 others were used since (the least recently used, by clicks and page requests, closes
first), and when
the view exits; a port that could not start is tried again after a wait that doubles up to a
minute. A port answers only under its token, only for its own machine and session (anything else
is a 404 that never reaches the machine), and only requests naming `127.0.0.1:<its port>` as
their host (a web page under another name rebound to the loopback address, `localhost` included,
gets 403). It refuses to install a service worker (403), which would outlive it. The first page
it serves clears the browser's storage for `127.0.0.1:<that port>` (`Clear-Site-Data:
"storage"`): what an earlier listener on the same port left, and also what any other local
program served on that port left there. Files are served with `X-Content-Type-Options: nosniff`,
`Cross-Origin-Resource-Policy: same-origin` (another origin can't load them as a script, image or
style), `Referrer-Policy: same-origin` (the link's token goes only to its own port, never to a
page a mock links to) and `Cache-Control: no-store`. A `:LINE` link to source (text, Markdown, JS, CSS, JSON, XML)
opens pooltime's own numbered-lines page, which runs nothing (`Content-Security-Policy:
default-src 'none'; style-src 'unsafe-inline'; sandbox`).

What a page can and can't do:

- It can't read another machine's files, or files another session named outside that machine's
  repos and temp folders: those are other origins, and it never sees their tokens.
- It can read anything the agent sends for its own session (below): everything under that
  machine's repos, repo roots, temp folders and running sessions' work trees, not only its own
  session's files. Opening an HTML page runs it with that access, and with network access, so
  open pages from sessions you trust.
- Cookies are per host, not per port: a page on `127.0.0.1` shares cookies with other services on
  `127.0.0.1` on your machine, can read those that aren't `HttpOnly`, and same-site rules don't
  separate them. The view never clears cookies.
- A file a script fetches opens only if the agent would send it anyway: outside the folders
  below, the agent finds a page's assets in its markup and in the quoted paths of its scripts,
  not in what a script puts together (`` `shots/${name}.png` ``).

A possible follow-up is strict per-session file rules on the agent (a session's pages read only
the files that session wrote or named).

The view fetches each file through the fleet server from that machine's
agent, which only sends files under its repos, repo roots and temp folders, under the job folder
(`<Claude config dir>/jobs/<id>/`, where a background session keeps its scratch files) of each
session it reports right now, and under the git work tree (its top level, per `git rev-parse
--show-toplevel`) of each session still running (working or blocked; finished ones count only
through a configured repo), up to 25 MiB. Such a work tree must be strictly inside your home
under a first folder that is neither hidden (`.ssh`, `.config`, `.claude*`, …) nor `Library`, or
in a shared hidden folder (`share_hidden`, below), or inside a configured repo or repo root; it is never your home (a home that is itself a git repo
makes no root), `/`, a folder above home, `/dev`, `/proc` or `/sys`, or in or holding the Claude
config dir, `~/.pooltime` (and `POOLTIME_HOME`), `~/.codex` or the agent's own folder. A folder
outside a git work tree makes no root. A path starting `~/` means that machine's home. Symlinks
are resolved first, the file is opened once without following a last link or waiting on a pipe,
and the checks run again on where the open file really is, so nothing leaves those folders, only
regular files are sent, and nothing else in the Claude config dir (credentials, settings,
`projects/`, other or finished-and-removed jobs, `jobs/` itself) is ever sent. Under any root,
credentials are never sent or listed: anything in `.ssh`, `.gnupg`, `.aws`, `.azure`, `.kube`,
`.docker`, `Keychains`, `*.agilekeychain` or `*.opvault`, `.netrc`, `.git-credentials`, `.npmrc`,
`.pypirc`, `.pgpass`, `.env`, `.env.*`, `.envrc` and `.dev.vars` (but `*.example`, `*.sample` and
`*.template` are fine), `*.env`, `*.tfstate*`, `*.tfvars`, `credentials*.json`,
`*service-account*.json`, `*firebase-adminsdk*.json`, shell histories (`*_history`), `*.pem`,
`*.key`, `*.p12`, `*.pfx`, `*.p8`, `*.ppk`, `*.asc`, `*.gpg`, `*.kdbx`, `*.1pux`, `*.ovpn`,
`id_rsa*`, `id_ed25519*`, `id_ecdsa*`, `*.keychain*`, browsers' `logins.json`, `key4.db`,
`Login Data`, `Cookies` and `cookies.sqlite`, password managers' exports (`*bitwarden*export*`,
`*passwords*.csv`, `*lastpass*.csv`, `*1password*.csv`, `*keepass*.csv` and `.xml`), and a repo's
`.git/config` (case ignored); they answer
`refused: sensitive file PATH`. Any other refused file answers `PATH is not under this machine's
repos, temp folders or session job folders`. Each
session's port in a view run is picked at random and has a new random token. Sessions on the view's own machine keep their
paths as they are.

**Files a session names.** A view that says which session it opens a file from
(`GET /fleet/v1/files/{machine}?path=PATH&session=ID`; the phone app does, and so does
`pooltime view` for the links in a session it shows) may also open the files that session's
transcript, or one of its subagents' transcripts, names, wherever the session put them:

- the `file_path`, `notebook_path` or `path` of a tool call (Write, Edit, MultiEdit, Read,
  NotebookEdit, …) and the file a tool answered with;
- a path in the input of a tool call the app shows as text with links, read as free text: an
  `AskUserQuestion`'s questions, headers and options (labels, descriptions, previews), an
  `ExitPlanMode` plan, a subagent's prompt, a Bash command, an MCP or other tool's arguments
  (every tool but Write, Edit, MultiEdit, NotebookEdit, Read, TodoWrite, WebFetch and WebSearch,
  whose content is not linked; at most 256 strings per call);
- a path in the text of a user or assistant message or of a tool result: absolute, `~/…`,
  `file://…`, or relative (resolved against the folder the session was in when it wrote it, and
  against the session's folder, as the app resolves it).

An HTML page the session names also opens the files it loads itself: the agent reads the page
(up to 2 MiB) and allows only the local URLs its markup names (`src`, `href`, `poster`, `srcset`,
and `url(…)` in inline styles) and the quoted paths of such files in its inline scripts
(`["shots/a.png", 'b.webp']`; a quoted value with a space or a template's `${` is not taken),
plus the `url(…)`s of a stylesheet the page names and the quoted paths in a script it names
(relative to the page, as the browser takes them; one level: what those files name opens nothing
more). URLs are percent-decoded as the browser asks for them (`caf%C3%A9.png`). URLs longer than 2 KiB are skipped, at most 2,000 are taken
from a page or stylesheet, at most 128 named pages (those in the asset's folders above it, then those
in its work tree, nearest first) and 64 stylesheets and scripts are looked into per request, and each page, stylesheet and script is parsed once per version (it is parsed again when its
size, modification or change time, or inode changes; at most 256 files and 64 MB of paths are
kept). Such an asset must be of a type a page loads (`css`, `js`,
images, fonts, audio, video, subtitles (`vtt`), `html`), checked on the name asked for and on the
file it really is (a `logo.png` that links to `notes.txt` is refused), and really inside the
page's folder, at most six folders down, or, when the page is in a git work tree (the nearest
folder above it with a `.git`, itself a place named files may be, as below), anywhere in that
work tree at most twelve folders down, so a mock in `design/` shows `../assets/logo.svg`. `../`
out of that work tree (or, outside one, out of the page's folder) is refused, and so is a file
the page doesn't name, even right beside it. The page itself must be there and be one that may be sent. A named file (and a
page's folder) must be strictly inside your home, under a first folder that is not `Library`,
through no hidden folder or hidden file at any depth (`~/.config/…`, `~/src/app/.cache/…`,
`~/notes/.secret.md`), and not in the Claude config dir, `~/.pooltime` (or `POOLTIME_HOME`) or the
agent's own folder; a page directly in your home opens no assets, and an agent whose home is `/`
opens nothing this way. A request path with `..` counts as named only when it lands on the file
it names after links are followed. Files outside your home open only through the folders above. Every other check still holds, and
wins: credentials are refused wherever they are, links are resolved first (a named link into
`~/.ssh` or `~/.config` is refused), the file is opened once without following a last link, the
open file is checked again where it really is, only regular files up to 25 MiB are sent (audio,
video and pictures up to 8 GiB in parts), and nothing is ever written. The agent reads a transcript once and then only what is appended, so a
request doesn't rescan a large transcript; it keeps at most 4 MiB of paths per transcript (2 MiB
from free text), looks at a session's 32 newest subagent transcripts, and reads files for a
session a few at a time with transcript pages. Claude Code only appends to a transcript, so a file
a rewound turn named still opens. A file the session never named answers `PATH is not
referenced by this session and not under this machine's repos, temp folders or session job
folders`; a named one in a place that is never sent answers `PATH is referenced by this session
but not under …`, with the reason. Without `session` (older apps and servers) nothing changes.

The pictures and pages on the session's [board](#a-sessions-board) count as named by a tool call,
under these same rules and no others.

**A name the session wrote elsewhere.** The app links a bare file name in a message
(`profile-compare.html` in a code span) by joining it to the session's folder, but the session may
have written the file somewhere else (a tool's own folder, say). When a request with `session`
asks for a path in the session's folder (or a relative one) and nothing is there, the agent looks
for where the session meant:

1. the newest absolute or `~/…` path in the last 4 MiB of the session's transcript that ends with
   the asked-for path (whole names: `compare/p.html` matches `~/x/compare/p.html`, not
   `~/x/mycompare/p.html`) and is a file, opened under every rule above (roots, the files a session
   names, `share_hidden`, credentials). If such a file exists but is refused, that refusal is the
   answer (with how to share its hidden folder, when that's why);
2. otherwise, when the session's folder is in a git repo, the one tracked file (`git ls-files`)
   whose path ends with it;
3. with none, or two or more, the newest such path anywhere in the transcript, under the same rules
   as 1 (a long session often names a file in full once and only by its name hours later). If that
   opens nothing either, two or more tracked files answer `no file named NAME in FOLDER or
   mentioned in this session; N files in its repo end with NAME, which is ambiguous (a/NAME, b/NAME)`.

A file in the session's folder always wins. The answer names the file really read: the agent's
result carries it in `path`, the server sends it in an `x-pooltime-path` header (percent-encoded),
the app's file viewer shows it in its title and subtitle and resolves the page's relative links
from it, and `pooltime view` redirects its link there. With nothing found the agent answers `no file
named NAME in FOLDER or mentioned in this session`, and the server looks further:

**A file of a session on another machine.** Sessions repeat each other's paths: an assistant shows
you another session's question with its links, while the picture lies on the machine that session
runs on. When the machine asked has no such file, the server looks for that exact path on the other
machines where a session's folder (or its job folder) holds it, the closest folder first, under
each machine's own rules above. It does not when a session of the machine asked works in that folder
as closely: the same checkout has the same path on many machines, and an old file in another one is
not the one meant. The answer names the machine it came from in an `x-pooltime-machine` header,
which the app shows in the file's subtitle, and the session it was read for in `x-pooltime-session`
(both percent-encoded), with which the app gets the files a page loads. A file that is nowhere answers `no file on MACHINE or MACHINE at PATH`, with every machine it was looked
for on, and names one that may have it but is offline or did not answer.

**Shared hidden folders.** Some tools keep their work files (mocks, compare pages, reports) in a
hidden folder in your home, such as `~/.mytool`. List it in `share_hidden` (`agent.toml`:
`share_hidden = ["~/.mytool"]`, or `pooltime agent set --share-hidden ~/.mytool`, repeatable,
`""` clears it) and that folder counts as not hidden for both rules above: the files a session
names in it open, and a session's work tree in it is a root. Only a folder directly in your home
can be listed, checked after links are resolved (home itself, anything above or outside it, and a
link pointing elsewhere are refused). `.ssh`, `.gnupg`, `.aws`, `.azure`, `.kube`, `.docker`,
`.config`, `.local`, `.pooltime`, `.codex` and every `.claude*` are never shared: `agent set`
refuses them and an agent ignores them, with a warning when it starts. Inside a shared folder
every other rule holds: credentials are still refused, and a named file in a hidden folder below
it (`~/.mytool/.cache/…`, `~/.mytool/.git/config`) still is. A named file refused because it is in
a hidden folder that could be shared says how, ending ``…; to open files in ~/.mytool, run
`pooltime agent set --share-hidden ~/.mytool` on MACHINE``. A running agent picks the list up when it restarts.

### A reply reaches its session, once

`POST /fleet/v1/sessions/{id}/reply` sends a session its user's next message, for every view and the
phone app:

```json
{"text": "Blue", "send_id": "6f1c2a90-reply", "tried_ms_ago": 4200,
 "dialog": "toolu_…", "answers": [{"question": "Which color?", "picked": ["Blue"]}]}
```

Only `text` is needed (and `images` when it has any).

**Into the open question.** While a dialog with one question is open, and the pooltime plugin's hook
[waits beside it](#each-question-of-a-dialog-its-own-answer), the machine hands the reply to that hook.
Claude Code's background service would answer the dialog with it too, but not while something else is
open in front of it, such as a subagent's permission prompt: Claude Code then queues the message
behind the question, which goes on waiting. Slash commands, replies to a dialog of several questions
and those with no hook to take them go through the background service, as before.

- `dialog` is the id of the dialog the reply is for: a question's, or a plan's that waits to be
  approved. When another one is open by now, or none, nothing is sent: `409`, `code: "moved_on"`. No hook
  waits beside a plan, so a reply to one goes through the background service.
- `answers` has [an answer to each question](#each-question-of-a-dialog-its-own-answer) of that
  dialog. `text` says the same and goes in their place where no hook waits, the machine is too old
  for them, or they don't fit the dialog as the machine has it. `409`, `code: "answered_first"`: the
  dialog had another answer already. `409`, `code: "hidden_label"`: a picked label has a hidden part, so
  a text can't say which it is.

**Once.** `send_id` is the sender's own id for the reply: 1 to 64 letters, digits or dashes, the same
each time it is sent. `tried_ms_ago` says that it was sent before, and how long ago the first time was.
Where both the server (`server_capabilities`) and the session's machine (`capabilities`) list
`reply_once`, sending it again is always safe, whatever became of the last try:

- The machine keeps what became of each reply for two weeks in `~/.pooltime/fleet/replies.json`: ids,
  times and a fingerprint of the words, never the words. One that the session has is answered `ok` and
  not sent again. Where that file can't be written, no reply with a `send_id` goes.
- One that may have arrived (the agent stopped while it sent it, Claude Code never answered, the
  session has moved here since) is looked for in the session's transcript and its queued prompt, by the
  same words from then on. It is sent when it isn't there, 15 s after the last try ended: until then it
  could still show. When the same words were sent more than once, each reply has a row of its own; for
  one that names a dialog, those from before that dialog don't count.
- After a try that Claude Code's background service never answered it isn't sent before the session has
  written something since, the service was restarted, or 10 minutes are over: each copy that a stuck one
  takes would reach the session later. Nor is it while the service answers nothing at all.
- An answered dialog counts as having the reply only when the reply names that dialog, or when its answer
  (or what you told Claude in place of approving a plan) is the whole reply, word for word. A plan's
  approval says nothing of the words that gave it: it counts for a reply that names the plan and says yes
  and nothing else (`Yes, go ahead`). For any other reply to it, but a no, the answer is `504` for up to 10
  minutes, unless this machine knows that the session was never given it, and then `moved_on`. A bare yes
  that names no plan is `504` for those 10 minutes too when a plan was approved since, unless another
  reply was for that plan: sent again, it could approve something else.
- **What it can't tell apart:** a reply that this machine has no note of (the first request never got
  here, or the session was on another machine) is looked for from 2 minutes before its first try. The
  same words are taken for it when they were typed in the session since then, or sent through a view
  while the session was on the other machine, whose notes stay there. It is then answered `ok` and not sent.

| Answer | What it means for a reply with a `send_id` |
|---|---|
| `409`, `code: "try_again"` (`404` while its machine is offline) | not delivered, for a reason that passes: a move, a rewind, a machine that is away |
| `409`, `code: "refused"` (`413` for a request over 64 MB) | not delivered, and the same again would be refused again: an image of a kind that isn't taken, broken or too large |
| `409`, any other | not delivered, and it won't be |
| `504` | nobody knows yet whether the session has it: send it again with the same id. Also in place of `try_again` for one with `tried_ms_ago` that its machine can't look for now |
| `200`, with `ok: false` in the result | not delivered, for the reason in `error`, which may pass or not |

With a `send_id`, a reply that the machine has queued for a session it could not start is `ok`, with
that as a note in the result's `error`: it goes when the session next starts.

#### Each question of a dialog its own answer

The pooltime plugin has a hook that Claude Code runs beside an open `AskUserQuestion` dialog. It
waits for an answer from a view, or one that another session passes on
([`fleet_answer`](#answering-another-sessions-question-fleet_answer)), while you can still answer the dialog in
the session. The first answer counts. A view sends such an answer as a reply (above), with `dialog` and
`answers`:

```json
{"text": "Color: dark green\nFruits: Apple, Plum", "dialog": "toolu_…", "answers": [
  {"question": "Which color?", "words": "dark green"},
  {"question": "Which fruits?", "picked": ["Apple", "Plum"], "note": "ripe ones"}
]}
```

- `question` is the question's text and `picked` the labels, both as the dialog has them.
  `words` is an answer in your own words, `note` a remark on the answer. A question takes one label
  or your words; one with `multi_select` takes several labels, and words too. Leave a skipped
  question out: the session is told only what you answered.
- A session has `dialog_hook`, the dialog's id, while a hook waits beside its dialog.
- Where the answers can't go in one by one (no hook waits, the machine is too old, or they don't fit
  the dialog), `text` is sent as any reply. The first question of an open dialog gets all of it, and the
  dialog closes with the others unanswered. So for several questions make it one text with a line to each
  (`Header: answer`).
- The refusals are those of any reply ([above](#a-reply-reaches-its-session-once)). `answers` without
  `dialog` is a `400`. A `504` can also come for a reply without a `send_id`: the session did not
  confirm that it took the answers.

**Pictures** (`images`) can't be handed over as pictures, as a dialog's answers are text. The
machine saves each and puts its path in the words or the note that name it (`[Image #1]`), so the
session can open it. An answer of labels alone has no place for one: add a note. A picture that no
`words` or `note` names makes the answers not fit: `text` is then sent as one reply, as above.

**What it needs.** The pooltime plugin in the session's Claude Code profile, an agent that serves
that profile, and a session in the fleet (a background one). In any other case the hook ends at
once and says nothing, and the dialog is as without it. So it does when two questions, or two
options of one, look the same because what differs is hidden. An agent brings the plugin up to date when
it starts and once a day (see [Through the fleet server](#through-the-fleet-server)); a session
that runs already keeps the hooks it started with until it is restarted or you type
`/reload-plugins` there.

**When the agent restarts**, as it does for every update, the waiting hooks stay and go to the next agent,
which has them within seconds. So does the hook of a dialog that opened while no agent was there. A hook
looks for an agent every second for up to an hour, and ends when the dialog is answered meanwhile,
`[dialogs]` is turned off or Claude Code is gone, also when that crashed or was killed. It is for its own dialog only, also when another one
asks in the same words by then.

- An agent that lets a hook go says so. A connection that ends without that word was cut off, and the hook comes
  back.
- An agent of an older pooltime (after a rollback, say) never says it. The hook then goes by the dialog, which is over
  or not, and by the agent: one that is still the same and ends the connection a second time let it go.
- A hook of an older pooltime ends when its agent does. Its dialog takes one text from then on.
- When the agent stops right after it handed over an answer, nobody hears whether the session took it: the sender
  is told that it isn't sure.
- The hook beside a [permission prompt](#allow-and-deny-from-a-view) comes back too, within narrower bounds
  ([below](#allow-and-deny-from-a-view), "When the agent restarts").

**When its process ends.** Claude Code ends the process of a session that did nothing for an hour. It means to leave
one that waits for you, but now and then ends that too (`docs/spikes.md`), and with it the dialog and its hook.

- So the agent pins a session that has shown a dialog or a permission prompt for 20 minutes, which keeps its process, and
  unpins it when it waits no more. Only `claude agents` on the machine shows that pin. The file `pooltime-kept` in the
  job's folder marks it; an agent older than this one doesn't know it, and shows the pin as yours until it is updated again.
- A pin of yours stays, from before the wait or from a view. In `claude agents` there you have to unpin the session first,
  and give the agent a few seconds before you pin it: it can't tell a quick change from none. Only unpinned, it
  isn't pinned again for that wait.
- A dialog can still lose its process (a restart of the machine, a crash). The session then has `dialog_ended: true`
  beside its `dialog`, where the transcript shows that one dialog open (not with several, nor with one that isn't there): nothing takes an answer into that one any more. The fleet server tells the session to ask again,
  5 to 10 minutes later: once for each dialog and at most once a day, never one you stopped or one that failed. It says that
  you haven't answered.

The plugin also has a `PreToolUse` hook for the tool that does nothing. Claude Code (2.1.358)
writes an open dialog to the transcript only where such a hook matches; otherwise it does so once
the dialog is answered.

**A dialog that is not in the transcript.** Now and then an open one is missing there all the same, until it is
answered; when that happens is not known. The agent then takes it from the job's `state.json`, once it has been open
for 20 seconds:

- It has an id of pooltime's own, `unwritten:…`, in place of `toolu_…`. Should the call be written while the dialog is
  open, it goes by that one's id from then on, and an answer sent to the old id still reaches it (`fleet_answer`
  asks for the new one). The same questions asked again are another dialog, with another id.
- The session has it in full as `question` (`{"tool_use_id", "questions", "at"}`), with `dialog` as its id. Only such a
  dialog is there: any other is in the transcript.
- The hook waits beside it as beside any other, so it takes [an answer to each question](#each-question-of-a-dialog-its-own-answer).
- Without a hook, one question takes its answer as text, as any dialog does. Several questions take none, as a text would
  close them with only the first answered: that dialog is answered in the session, and the phone app says so.
- `state.json` has no headers and doesn't say which question takes several labels. The hook knows both. Without one,
  `header` is missing and `multi_select` is `false`.

**Who can answer.** The hook reaches the agent over a socket in its fleet folder,
`~/.pooltime/fleet/hook.sock`. Only your user can open the folder and the socket, and the agent
turns away a caller of any other user. A path too long for a socket (over 103 bytes on a Mac) turns
the feature off, with a warning in the agent's log.

**Turning it off** on a machine: `[dialogs]` `answers = false` in its `agent.toml`, then restart
the agent.

### Links to other sessions

A session's own link (OSC 8) to `pooltime://session/<session id>` opens that session in the view
instead of your browser: a plain click leaves the one you are in, which keeps running, and leaving
the other (`←`, `Ctrl+]`, or `Esc` on its opening screen) brings you back to it, through up to 10
such clicks. The id may be any that session goes by. It opens only a session in the view's list, in
the profiles shown; otherwise you are in the list, which says why, as it does when the session's
machine is offline or it is moving. A link to the session you are in, and any other `pooltime:`
link, does nothing. In a session on the view's own machine clicks are Claude Code's, these links'
too.

### A session's board

A session can keep a list of questions for its owner, its **board**, by writing `board.json` in its
job folder's `tmp` (`$CLAUDE_JOB_DIR/tmp/board.json`). To change it, write a new file beside it and
rename that over it, so nobody reads half of one. To take it back, delete it. `pooltime view` lists
a session with open questions on its board under Needs input (`7 questions`), but does not show the
questions yet.

```json
{
  "v": 1,
  "title": "shop",
  "at": 1798400000,
  "questions": [
    {
      "id": "Q29",
      "text": "Build the card like this?",
      "detail": "markdown, may be empty",
      "why": "Less to read, as you asked.",
      "at": 1798396000,
      "from": {"name": "Shop: cards", "session": "<session id>"},
      "prepared": true,
      "state": "open",
      "options": [{"label": "Yes", "send": "Q29: 1", "pick": true, "description": ""}],
      "own_words": "Q29: ",
      "pictures": [{"path": "/path/to/1.png", "caption": "After", "said": "bigger please"}],
      "said": [{"text": "bigger please", "where": "Shop: cards"}],
      "page": "/path/to/index.html"
    }
  ]
}
```

- Only `v` (always 1), and a question's `id` and `text`, must be there; any other field may be missing
  or `null`. Unknown fields are ignored.
- `state` is `open` (also when it is missing) or `kept`: answered, but not yet with the session that
  asked; `answer` then holds the words.
- An answer is a plain reply to the session: an option's `send`, or `own_words` followed by what
  you typed.
- The file is at most 256 KiB, a regular file, and neither it, its `tmp` nor the job folder is a
  link: no file in a repository is a board. Code the session runs from a repository can still write
  one, as it can do anything else the session can.
- Anything else is no board, without an error in a view. That includes a file that is not valid JSON,
  such as one with half an emoji (`"\ud83d"`) where a text was cut: cut texts between whole
  characters. The agent logs such a file at `debug`, once per content, with the job and the place but
  no text.

The agent reports only this on the session, and leaves `board` out when there is none:

```json
"board": {
  "title": "shop",
  "waiting": 1,
  "asks": "Build the card like this?",
  "version": "5f0c2a9be1d34c77",
  "path": "/path/to/profile/jobs/<id>/tmp/board.json",
  "live": true
}
```

`title` is one line of at most 120 characters without invisible or direction-changing ones (empty when
nothing is left), `waiting` counts the open questions, `asks` is the first of them (at most 1000 characters, for a
[push](push.md#what-a-push-says)), and `version` is
made from the content, so it changes exactly when that does, not when the file is only touched.
`live` says that the file was written in the last 10 minutes (left out otherwise): whoever keeps a
board touches it now and then, also when nothing changed. A changed board is reported as soon as a renamed session is (the agent watches the job folders;
without a watch, at its next look, every 2 s), and read again only when its file changed. A view
gets the file itself, and the pictures and pages it names, with
`GET /fleet/v1/files/{machine}?path=PATH&session=ID`: the board lies in the session's job folder, and
what it names opens [as a file the session names](#files-from-remote-sessions) does. So a picture in
a hidden folder (`.scratch/show/1.png` in a worktree) opens while any session of the profile that is
working or blocked has its folder in that worktree, and after that only when its repo is one of the
machine's repos or under a repo root. A picture in the job's own `tmp` opens for as long as the
session is listed.

**While its board is live, that says what the session asks you.** Claude Code calls a session
`blocked` too when it only reads a question into its last message, and then it stays so until its
next turn. With a live board such a guess doesn't count: the session is under Needs input for open
questions on its board, for a dialog or a permission prompt of its own, and for a
[flag](#sessions-that-need-you-while-they-work). Otherwise it goes by what it does (its `activity`).
The server says so with `"guessed": true` on the session, whose `state` stays `blocked`. What names
a sign-in, a limit, credit or billing always counts, as a session stopped by one can't tell of it on
its board. Without a live board the guess counts, so also once it is stale or its machine's agent
has sent no report for 2 minutes.

**The board pushes once.** When its open questions go from none to some, that is one needs-input
push for the session, whatever it does: held while you are at a view, reminded of as set, and taken
off the phone when no question is open any more. More questions on a board that already waits, or
others in their place, don't push, but once a reminder went out they bring new ones. The end of a
turn meanwhile doesn't push either, finished or not. A dialog or permission prompt of the session
itself does, and so does a flag its agent raises. Only a flag raised within 2 minutes of the board's
first question, before or after it, is the same news: whichever comes first tells of both, and that
stays on the phone while either stands.

A board that is stale or gone asks nothing, and the session pushes as one without a board. For the
first 5 minutes (it is being written, the session moved, or its machine just woke) its push stays on
the phone, and whatever is on the board when it is live again goes on with that. After that the push
goes from the phone, and the board pushes when it is back only if it is another one than you were
told of. What is there when the server starts counts as known. A question that Claude Code read in
the session's last message pushes once until the session's next turn, however often its board goes
stale.

**Questions of other sessions.** A session that looks after others may put their questions on its own
board. It names them there, so that they don't ask for you a second time:

```json
"manages": ["<session id>"],
"covers": [
  {"session": "<session id>", "dialog": "<id of the dialog's tool call>"},
  {"session": "<session id>", "needs": "<the line it waits with>"},
  {"session": "<session id>", "flag": "<what its flag asks for>"}
]
```

- A question dialog is covered by the id of its call, a question in a session's text by the line
  Claude Code gives as what it needs, and a [flag](#sessions-that-need-you-while-they-work) its agent
  raised by its text. Of the two texts the first 300 characters count, white space squashed. An
  entry names one wait, in one way. The next question of the same session is another wait.
- **Always shown:** a permission prompt, or anything that can't be told from one, whatever a board
  says; the flag of a waiting shell; and a dialog whose id nobody knows (its transcript doesn't show it yet).
- A board covers nothing once it isn't `live`, its session is gone, its machine is offline or that
  machine's agent has sent no report for 2 minutes. What it covered then shows again at once.
- Nor does it cover anything without a question that is `open` or `kept`, as nobody would show it then.
- An automated session's board covers nothing and looks after nobody: it isn't shown to you either.
- It speaks only for sessions of its own profile, on any machine, and never for its own.
- `manages`: a new dialog of these sessions has 3 minutes to get on the board. Until then it doesn't
  show under Needs input and pushes nothing. After that it does both.

The fleet server decides this, once for every view. A session whose question is covered has `"with":
{"name": "shop lead", "session": "<session id>"}`, with `"pending": true` during those 3 minutes,
and a covered flag is left out of `needs_you`. Such a session isn't under Needs input, isn't
counted, pushes nothing and isn't reminded of. In `pooltime view` it is under Idle when it waits for
an answer, with `→ shop lead` before its question (`shop lead first` while pending); one whose flag
alone is covered stays where its work puts it, with the same arrow. A question that comes back
pushes, unless a push had already reached a phone with it before it was covered: then only the
reminders go on. A push that was still held back (you were at a view) is dropped when the question
is covered, and made anew when it comes back. A restart of the server forgets who was told, so a
covered question that comes back after one may push once more. A view that doesn't know `with` shows
a covered question as before.

A move does not carry the board (it is in the job's `tmp`), nor counts it among the files the session
should save first (another file of that name does count): the session writes it again on the new machine. The text of a board is never logged.

## Uploads from the phone app

The phone app can send a file (a screen recording, a log, any file up to 100 MiB) to the folder
of the session you have open, for Claude to use with its tools (`ffmpeg`, a script): Claude models
take images but not video, so a video has to land on the machine as a file. Images pasted into a
prompt still travel inline with it.

The file lands in `<session folder>/.pooltime-uploads/<name>`, where the session folder is where
the session runs now (its worktree, say), in whatever profile it belongs to. In the composer the
file is one tag in line with your text, `[File #2: clip.mp4]` (`[Image #1]` for an image); sent,
the tag names the file where it landed, `[File #2: .pooltime-uploads/clip.mp4 (video/mp4, 42.1 MB)]`
or `[Image #1: .pooltime-uploads/shot.png]` (it is not an `@` mention: Claude Code would try to
attach the file itself).

How it travels, so a reverse proxy that cuts requests at 60 s and a slow phone uplink both work:

1. The app hashes the file (SHA-256, read as a stream) and asks the server for an upload:
   `POST /fleet/v1/sessions/{id}/uploads` with `{name, size, sha256, mime}`. The server answers
   the upload's id and chunk size (4 MiB), or refuses: `413` over 100 MiB, `409` when the
   session's machine can't take uploads, `507` when the server's upload space is full, `404` for
   a session no online machine has.
2. It sends each chunk, `PUT /fleet/v1/uploads/{id}/chunks/{index}`, raw. Sending one again is
   fine. After a dropped connection or a while in the background it asks
   `GET /fleet/v1/uploads/{id}` which chunks the server has and sends the rest.
3. `POST /fleet/v1/uploads/{id}/finish`: once every chunk is in and the whole file's SHA-256
   matches (`422` and the upload is deleted when it doesn't), the server asks the session's
   machine to fetch it and waits up to 20 s for the answer: `200` with the path, or `202` while
   the machine is still at it (the app asks again). A machine that could not save it answers
   `502` with its reason, once; finishing again tries again. `DELETE /fleet/v1/uploads/{id}`
   cancels.
4. The agent fetches `GET /fleet/v1/uploads/{id}/content` with its own token, picking a cut
   fetch up with `Range: bytes=N-`, into a hidden temporary file in `.pooltime-uploads/`, checks
   the size and SHA-256, then gives it its name. A file that fails the check is not kept.

The name is the file's own, made safe: only its last path component, control characters and
leading dots removed (`../x` is `x`, `.env` is `env`), at most 200 bytes, `upload` if nothing is
left; when the name is taken the new file is `clip (2).mp4`, `clip (3).mp4`, …, never replacing
one. In a git checkout the agent adds `.pooltime-uploads/` to the repo's own `.git/info/exclude`
(once, local to that clone, never committed), so uploads don't show as untracked files. Files in
`.pooltime-uploads/` older than 7 days are deleted when the next upload arrives there.

The server keeps uploads under its data dir (`fleet/uploads/`), at most 1 GiB of them at once
(their announced sizes); one untouched for an hour is deleted, and each is deleted as soon as its
machine has fetched it. They are not kept across a server restart. The server and the agent each
refuse more than 100 MiB too.

Machines list the capability `uploads` and the server lists `uploads` in the snapshot's
`server_capabilities`; the app offers File only when both do. `[uploads] enabled = false` in a
machine's `agent.toml` turns uploads off there (it then refuses any it is sent).

## Session transcripts

A view can read a session's whole conversation, live (the phone app does; see `docs/mobile.md`).
`GET /fleet/v1/sessions/{id}/transcript` (view token) is a Server-Sent Events stream: a `history`
event with the newest page of messages, then an `entries` event each time the session writes more,
and a `: keepalive` comment every 15 s. While at least one view streams a session, the server holds
a 60-second lease on its agent (renewed every 20 s); the agent checks the session's transcript
file (and its subagents' files) every 250 ms on its own disk and posts what is new. When the
last view closes, the lease runs out and the agent stops reading. Pass `?after=` (the `after` of
the last page or batch) to resume after a reconnect without gaps.

`GET /fleet/v1/sessions/{id}/transcript_page?before=` pages back through older messages
(`?agent=ID` reads a subagent's transcript, `?machine=` prefers the session's row on that machine
while a move shows it on two). `?at=` (Unix ms) starts the page at the first message of that time or
later instead: page on from its `after`, and back from its `before` (`transcript_at` in both the
server's and the machine's capabilities; an older agent is not asked). And `GET /fleet/v1/sessions/{id}/files?q=` lists
files in the session's folder for `@` mentions (git's files, 200 at most; outside a git repo a
walk at most 12 folders deep that skips hidden, build and dependency folders; credentials files
are left out and a credentials folder is refused).

Only the live conversation is sent. Claude Code's transcript is a tree: a rewind (Esc Esc in
Claude Code, or [pooltime's](#rewinding-a-session)) continues from the row before the chosen
prompt and leaves the old turns in the file. The agent follows the conversation back from its
newest row, keeps the side branches parallel tool calls make, and leaves the dead branches out of
pages, the live stream and peek. When a session is rewound while a view streams it, the view gets
a `history` event with `reset: true` and the newest page, and starts over from it; a view
resuming with `?after=` from before a rewind gets the same. The agent indexes each transcript
once (a few hundred milliseconds for a 300 MB file) and then reads only what is appended.

Messages arrive in a small fixed shape (text, thinking, tool calls with their input, tool results;
pasted images as placeholders, never their data), with the same credential masking as peek and
each string capped at 16 KiB. Agents older than this answer 409 and views fall back to peek.
Limits keep a busy machine responsive: an agent's live post is at most about 512 KiB (the server
refuses more than 1 MiB), paging back reads at most the last 16 MiB of a transcript, and an agent
runs at most four page or file-list reads at a time.

## Model and effort

Each session row carries `model_info`: the model and effort of its last answer (read from the end of
its transcript) and how many tokens the conversation had with it, the `--model`/`--effort` it
restarts with (its job's `respawnFlags`, where Claude Code also keeps a `/model` or `/effort` picked
in a terminal), an effort fixed by `CLAUDE_CODE_EFFORT_LEVEL`, a change still waiting for its turn to
end, and what `fleet_tune` set (`tuned`, [below](#changing-it-while-the-session-works-fleet_tune)).
Agents and servers with the `session_model` capability serve:

- `POST /fleet/v1/sessions/{id}/model` `{"model": "sonnet", "effort": "low"}` (either may be left
  out; `"default"` goes back to the profile's): the agent sets the job's restart flags and restarts
  an idle session on them (`model_change: "applied"`), only sets them on a stopped one, which starts
  on them with its next message (`"next_start"`), and keeps the change for a busy session (a turn
  running or just starting, or subagents, background shells or MCP tasks it started still
  running) until that ends (`"after_turn"`; a failure, or a day of waiting, then shows in
  `model_info.pending.error`). A session whose only pending work is a scheduled wake-up (`/loop`,
  a session cron) is refused: a restart would lose the cron. It never writes the profile's
  `settings.json`.
- `effort` on `POST /fleet/v1/dispatch` (`claude --bg --effort=`), placed only on agents that list
  `session_model`.

A model of `"default"` is written out as the profile's `model` setting, else as `--model default`,
which `claude respawn` resolves: without a `--model`, a session starts on the model of its last answer.

It does not send `/model` through the reply path: with a warm prompt cache that opens Claude Code's
"Switch model?" dialog, which nothing outside a terminal can answer, and it saves the profile's
default. A restart costs the session's MCP connections and monitors, like a rewind's.

### Changing it while the session works: `fleet_tune`

A session can change another one's model and effort (or its own) with the fleet's MCP tool
`fleet_tune {session, model?, effort?}`, such as down to a smaller model once the hard part is done
and only CI is left to watch. Nothing restarts and the session's own flags stay: the pooltime plugin
has a hook in the session that sends its requests on the model and effort its agent wrote to the
job's folder
([the spike](spikes.md#changing-a-running-sessions-model-and-effort-claude-code-21358-2026-12-27)).

- The model changes with the next request, also in the middle of a turn. The effort changes with the
  next turn: Claude Code keeps a turn on the effort it began with. A sleeping session takes both with
  its next message.
- Its subagents and background commands go on as they are. A subagent started later without a
  model of its own gets the session's own model, not the tuned one.
- It holds after a respawn, a wake-up, `/clear` and a move, and never changes the profile's defaults.
  A move to a machine whose agent lacks the `tune` capability ends it: `fleet_move` and the move's
  check say so.
- A session that has no `--model` stays on the tuned model if the plugin is off when it wakes up:
  Claude Code takes the model of its last answer.
- What you pick later wins, in the session (`/model`, `/effort`) and in a view, and stays: for 10
  minutes after it took effect, `fleet_tune` refuses to change that session's model or effort, says
  what you picked and how long ago, and tells its caller to leave it unless you ask. The same while a
  choice made in a view still waits for the session's work to end. After that it works, and its answer
  says that it replaced your pick. A pick made while the plugin's hook was off shows only in the
  session's flags, with no time: that one doesn't hold it back.
- A request that goes unanswered goes out again on the session's own model and effort. After two in a
  row the session stays on its own, and the next `fleet_tune` says so.
- Claude Code's own fallback model stands. Compaction goes by the window of the model Claude Code
  takes for the session's own, so a conversation can outgrow a smaller tuned model.
- The answer says what the session last ran on, when the change applies and how many tokens its
  conversation has: another model reads all of them anew once, so for a long conversation with little
  left to do, a small new session may be cheaper.

It is refused, with the reason:

- for a session whose process runs without the hook: started before the plugin had it, on a Claude Code
  without function hooks, or with the plugin off. Start a new session on the model you want instead;
- on a machine whose agent lacks the `tune` capability;
- for a model that is neither an alias (`opus`, `sonnet`, `haiku`, `fable`) nor an id the pool lists,
  one whose window has less than a fifth to spare for the conversation, and an effort the model
  doesn't have, where the pool lists its levels (`supported_efforts`);
- for a session on `opusplan`, which changes models by itself.

Loading a hooks module costs each Claude Code process of the profile some 15 MB to 40 MB of memory,
and in fleet sessions Claude Code spends about 0.1 ms of CPU on each streamed piece of an answer to
hand it through the hook, tuned or not
([measured](spikes.md#changing-a-running-sessions-model-and-effort-claude-code-21358-2026-12-27)).

`model_info.tuned` says what was set (`model`, `effort`), what the session ran on before (`from`), who
set it (`by`: a session's name, or its machine), when (`at`), and since when it is off because it went
unanswered (`failed`). The agent and the server log each change.

## Rewinding a session

A session can be rewound to one of its earlier prompts, as Claude Code's own rewind (Esc Esc or
`/rewind`) does, through its machine's agent: put back the **conversation**, the **code**, or
**both** to just before that prompt, and continue from there with the prompt to edit. In
`pooltime view`, open the session and press Esc twice, which is Claude Code's own rewind; the
phone app has its own ([mobile.md](mobile.md#rewinding-a-session); design:
`docs/superpowers/specs/2026-12-13-session-rewind-design.md`).

**Routes** (view or admin token):

- `GET /fleet/v1/sessions/{id}/rewind-points`: the prompts of the live conversation, oldest
  first, each with its time, a redacted preview (300 characters), the files a code restore to it
  would overwrite or delete (and `uncovered`: those a safety ref would not hold, being outside
  the git checkout or with no checkout), and whether the conversation (`conversation`, else
  `conversation_unavailable` says why) and the code (`code`, else `code_unavailable`) can be
  rewound there. `supported` is
  false, with the reason in `unsupported`, on a Claude Code version outside the tested range;
  `busy` says a turn is running.
- `POST /fleet/v1/sessions/{id}/rewind` `{"message_uuid": "...", "mode": "conversation" |
  "code" | "both", "force": false, "dry_run": false}`: answers like the other session actions,
  with `result.rewind`: `prompt` (the prompt's text, to edit and send), `restore` and `delete`
  (the files changed, at most 200 each), `uncovered`, `safety_ref`/`safety_commit`, and
  `restarted`. `dry_run` only says what would change, and works on a busy session without
  `force`. The server waits up to 9 minutes for the answer: the agent's steps are each limited
  so that all of them fit in 8.

**What the agent does**, on the session's machine and in its folder:

1. Checks the Claude Code version (tested: 2.1.346 up to, not including, 2.2.0), takes the
   session's lock (a reply, stop or removal of that session waits for the rewind, up to 30
   seconds, then fails with "the session is being rewound"; a second rewind is refused) and
   checks that the message is a prompt of the live conversation. For the code it finds the git
   checkout: any git failure other than "not a git repository" stops the rewind here.
2. Refuses a running turn (working, waiting on a question, subagents or background shells)
   unless `force` is set, since the rewind stops it. Nothing has changed up to here.
3. `claude stop`. If a later step fails, the error says what was done already, names the safety
   ref, and the session is started again if it was running.
4. For the code, works out the files again (a forced turn may have edited some until the stop)
   and, when the folder is a git checkout with changes or one of those files is in it, keeps the
   whole work tree in a commit at `refs/pooltime/rewind/<session>/<UTC time>.<ms>Z`: tracked and
   untracked files, and every file the restore overwrites or deletes even when git ignores it
   (`.env.local`). The commit is built in a temporary index, so the checkout's own index and
   files are untouched, and the ref is only ever created. `git for-each-ref
   refs/pooltime/rewind` lists them; `git restore --source <ref> -- <path>` takes a file back.
   pooltime never deletes them. Files outside the checkout are not in it (`uncovered`).
5. For the code,
   `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=1 claude -p --resume <id> --rewind-files <prompt>`,
   and for the conversation `claude -p --resume <id> --resume-session-at <row before the prompt>
   "/status"`. Both are Claude Code's own (no model call); the local command makes the cut stick
   with two system rows and nothing a view shows. The agent then checks that the conversation
   ends at the cut.
6. Starts the session again with `claude respawn` if it was running: it comes back idle at the
   cut, and the next reply continues from there. The lock is held until Claude Code's background
   service has the restarted session (a reply before that would restart it a second time); a
   reply after that goes to it and waits while it loads.

**Limits.** Claude Code only snapshots files its edit tools change: changes made through Bash,
by subagents or outside Claude Code are not put back. It keeps the last 100 snapshots of a
session and removes old backups with its other session files (about 30 days by default). A code
restore overwrites changes made since the prompt without asking; the files list and the safety
ref are there for that. The first prompt cannot be rewound for the conversation (there is nothing
before it to continue from); its code can. Prompts from before the session was last compacted
cannot be rewound to at all: Claude Code refuses them for both. Images pasted with a prompt are
not part of `prompt`.

## Moving a session

A session can move to another machine with its conversation, its code and its schedules, and carry
on there as the same session: same id, name, pin, colour and place in its group. The common case is a long job that
should outlive the laptop (it sleeps, goes offline, travels) and moves to a mini; the other way
works too, and so does mini to mini. Design:
`docs/superpowers/specs/2026-12-19-session-move-design.md`, and its check before the session is
told anything in `docs/superpowers/specs/2026-12-20-session-move-v2-design.md`.

```sh
pooltime fleet move fix-login             # the machine the fleet picks by load
pooltime fleet move fix-login mini-1      # a machine by name
pooltime fleet move fix-login @remote     # the server picks among the machines tagged remote
pooltime fleet move fix-login @local      # ... or tagged local
pooltime fleet move fix-login mini-1 --force
pooltime fleet move fix-login mini-1 --check   # only check it can go ahead; nothing moves
pooltime fleet move --abort fix-login     # give the move up, until it is committed
pooltime fleet move --abort m0123456789abcdef   # ... by the move's id (its source is offline)
```

The session is its id (or another id it goes by: [below](#a-session-with-more-than-one-id)), the
start of its id, or its name. `--abort` also takes the move's id (`m`
and 16 hex digits, printed when the move starts): a session's row is gone while its machine is
offline. With no target, the server picks the machine by the placement rules
([Targeting and grouping](#targeting-and-grouping)) among all online machines that can move
sessions and serve its profile, never the session's own, as it does for a new session. `@remote` / `@local` pick a machine by the same rules among the online machines at that location. Tag a machine with `pooltime agent set --location
local|remote` (see [New sessions](#new-sessions)): the laptop is `local` once you say so, a
headless install is `remote`. In `pooltime view`, `Ctrl+G` on a session opens a picker with
`@remote`, `@local` and each machine that can take it, with its load; `Enter` moves. While the
session is moving, `Ctrl+G` offers **abort move** instead. The phone app has **Move to…** in a
session's menu ([mobile.md](mobile.md#moving-a-session)). From inside a session, type
`/pooltime:move @remote` (or a machine, or `@local`; with the pooltime plugin), or just ask it to
move; it uses the `fleet_move` tool ([below](#moving-a-session-from-inside-it-fleet_move-and-pooltimemove)). The action is hidden when the fleet
server is too old to move sessions.

**What the owner sees.** The session's row says `moving → mini-1 · packing`, and the step changes as
it goes: checking, winding down, stopping, packing, uploading, downloading, cloning (when the target lacks the
repo), unpacking, prepared, resuming, running, cleaning up, done. Uploads and downloads show how far
they are (`uploading 37% (74/200 MiB)`, `downloading 37% (…)`, every few seconds), a copy with
rsync how long it has run (`copying 1234 files (2.1 GiB) to mini-1 with rsync over ssh (3 min so
far)`, during the uploading step), and a clone how
long it has run (`cloning owner/repo (2m)`, every 30 seconds). `pooltime fleet move` prints each
step and follows it. It exits 0 once the target has run the session for 30 seconds, even when the
source's cleanup is still pending (the laptop may be asleep); it then prints the cleanup's state.
It exits 1 when the move fails or is aborted. A failed or aborted move keeps its error on the row
for 30 minutes, and so does a warning on a finished one (`schedule not restored`). The app sends a
push, "Moved to mini-1" or "Move failed". When the session can't start on the target after the
commit, it pushes "Move stuck" ("could not start on mini-1", with the error when pushes include
names) at once, then again every 30 minutes while it keeps failing.

In `pooltime view`, the machine column of a moving session shows both ends (`laptop → mini-1`) until
it runs on the target. The view does not open a moving session, on any machine, the local one
included: typing into it while it winds down, or restarting it once stopped, would split it.
Enter on it waits instead. The status line says where the move is (`api refactor is moving to
mini-1 · downloading · 37%: opens there once it is running · esc stops waiting`), and the session
opens on the target once it runs there. When the move is aborted or fails, it opens where it was
if it still runs; otherwise the status line shows the error. Esc stops waiting. A move that closes
a session you have open puts you back on the list in the same wait, so the session reopens on the
target by itself.

**What happens.** The server coordinates; each agent step is a command that is allowed to take
minutes, and progress comes back in the agents' reports. Move state is kept on the server and in a
record on each agent, so a restart of either carries on or aborts cleanly.

1. **Request.** `POST /fleet/v1/sessions/{id}/move` answers `202` with a move id. It is refused
   (`409`, with the reason) when the target is the session's own machine, is offline, doesn't serve
   the session's Claude profile, or has an agent without the `move` capability; when either
   machine's agent is too old to move with (it lacks `move_check`, `move_tree` or
   `move_git_ssh`), or the source's lacks `move_resumed`
   ([why](#a-session-with-more-than-one-id)): "<machine> needs a newer pooltime (update the fleet)", which is also the
   answer when no machine can take it (no target, `@remote` or `@local`) but such older ones
   could; when either machine's
   Claude Code is outside rewind's tested range (2.1.346 up to, not including, 2.2.0), or the
   target's is older than the source's; when the session's folder is in no repo; and when the
   target has no copy of the repo and can't clone it (the repo needs a GitHub remote). A move back
   to a machine the session left is refused until that machine has cleaned up after the last move
   (its stopped job is still there; it may be asleep). A Claude Code update on either machine
   while a move runs doesn't stop that move: an agent keeps taking its commands until it ends.
2. **Check.** The move starts at **checking**, and nothing is said to the session or stopped
   yet. The source checks its side first: the checkout's refusals (see **What is refused** below), the
   session's folder and transcript, where the repo comes from, and an estimate of what the move
   writes (the conversation, the work tree's git-ignored files, its changes, and the repo's size
   for a clone). Then the target checks, changing nothing: that the
   repo is there or can be cloned (and the folder a clone goes in can be written); where the
   session would go (back to its old checkout, the main checkout when it is on the session's
   branch and clean, or a new worktree `.claude/worktrees/<name>`: named after the branch when
   the main checkout is on it, else the name it had on the source unless that is taken here) and,
   for a new worktree, that `.claude/worktrees` can be written;
   that the volumes have room: the checkout's for the files and a clone, the home folder's for
   the conversation, each with 512 MiB to spare (one volume counts them together); git 2.31 or newer;
   `claude --version` in the range moving is tested on; that the session's profile is served
   there; and the move's size against the pack's 200 MiB limit when its files would go as a pack
   (no rsync, or over rsync's 10 GiB): over it blocks (the whole work tree is measured, so the
   estimate is close). Each finding is a line with a kind; a blocking one ends the move as
   **failed** with the findings as its error, the session untouched (no wind-down, no stop, no
   abort to undo), and the failure is pushed as any other. The others are kept with the move
   (`GET /fleet/v1/moves/{id}`'s `findings`). Each machine has 45 seconds from when it is
   first asked (the question is asked again every 20 seconds meanwhile; an agent asked again
   while its check still runs answers with that one, never starting a second), and each part of
   an agent's check is limited (20 seconds, 15 for finding the session, 10 for `claude
   --version` and `git --version`), so a slow part is said as such before the server's deadline.
   A machine that doesn't answer, or a part that takes too long, is **not checked**: a note,
   never blocking, and a real move goes on (the record's `not_checked` names the machines). An
   agent that refuses the check (it can't find the session's profile, say) blocks the move like
   a finding; its words go to the fleet server's log, not the record. An agent too old to check
   blocks it too: "<machine> needs a newer pooltime (update the fleet)". The fleet server ticks a move that is checking
   every second, so these deadlines hold whether or not anyone waits on it. `pooltime fleet
   move` prints the findings before it says the move started, and stops there when the check
   blocks it. If it gives up waiting (after 95 seconds), it aborts the move only if it is still
   checking (`POST /fleet/v1/moves/{id}/cancel-check`, which leaves any other move as it is and
   answers its record): it then says it "aborted it while checking (nothing was moved)", or, when
   the check passed just then, that the move is going, and follows it. An older fleet server
   doesn't have that route: it then says the move was not cancelled and may still start, and to
   abort it with `pooltime fleet move --abort <id>`.

   `pooltime fleet move <session> <to> --check` (or `fleet_move` with `check: true`) runs only
   this step and prints the findings, one per line (`ok` or `blocks`), then whether the move
   could go ahead; it exits 1 when it couldn't. Nothing is moved, the session's row never shows
   it, and no push is sent. A machine that didn't answer is said ("not fully checked") and
   exits 1 too. Against a fleet server or machine too old to move with, it says "<machine> needs
   a newer pooltime (update the fleet)" and exits 1; it never passes without checking.
   Over HTTP it is `POST /fleet/v1/sessions/{id}/move` with `"check": true`, answered `200` with
   the record once the check has ended (`state` `done` or `failed`).
3. **Wind down.** The source checks the checkout again (the check may be a while ago): one that can't move fails the move at once, before the session is told anything. Then
   it marks the session as moving: stop, remove and rewind of it are refused ("the session is
   being moved to mini-1"), and so is opening it (attach) from a view or the app ("the session is
   moving"); a view or app that has it open already is closed with "the session is moving to
   mini-1". Replies still go through. First the source notes what the session has running and
   scheduled (also with `--force`), so the resume can say so even after the session stops it.
   Then pooltime tells the session it is about to move and asks it to finish or stop the current
   step, stop the background shells, dev servers and subagents it started, leave its schedules and
   loops (`CronCreate`, `/loop`) alone since they move with it, and answer with a short handover:
   what was running and what it needs to start again. The move waits for that answer (a reply
   after the message, not before it) and for the session to be idle, up to 10 minutes (schedules
   waiting to fire don't count as busy; nor does Claude Code calling it blocked when its handover
   reads as waiting on you, as long as it sits idle, not at a question or permission prompt). On a
   timeout the move fails and the session is left
   running, and told the move was cancelled. A session with nothing running and no schedule is not
   asked. An agent restarted while it waits doesn't ask again.
4. **Stop and pack.** `claude stop`, then one pack file: the conversation the session runs now (its transcript and what
   Claude Code keeps with it in the profile), the code, the schedules, the
   git-ignored files, and the session's pin, colour and place in its group. From here a failure restarts the
   session on the source. From the stop until the session runs on the target, replies to it are
   refused ("the session is stopped while it moves to mini-1"): one would start it again on the
   source. The stop waits for a reply already under way to finish, and a reply that was waiting
   behind it is refused. If anything starts the session again on the source before the upload
   ends, the move fails and leaves it running there ("the session started again during the
   move"); if it runs there after the commit, the cleanup stops that copy and says so.

   A move that fails or is aborted after the session was told to wind down tells it: "The move to
   mini-1 was cancelled (<why>). You are still on laptop in the same folder. Start again what you
   stopped and carry on."
5. **Send.** When both machines can (the `move_rsync` capability: `[shell]` on, `rsync` and `ssh`
   installed) and the target takes shells from the source (its `[shell] allow_from`), the files
   go **straight to the target with rsync over [fleet SSH](#ssh-to-any-fleet-machine)**, through
   the fleet server's relay as `pooltime ssh` goes (never a direct connection on the LAN), with
   the target's host key pinned from the server. The source runs
   `ssh <target> "$POOLTIME_BIN" agent move-inbox <move id>` to make the target's inbox
   (`<agent folder>/moves/<move id>.in/`, private to you, emptied of what an earlier try left),
   then rsync into it. rsync copies only the files the move gathered, listed one by one
   (`--files-from`, never recursing into a folder), following their links, with modes and times
   kept (`--partial`, `--timeout=300`). Each is checked to be a plain file still, not a link,
   just before; one that changed into a folder or a link, or went, sends the pack instead (and
   the pack never reads a file through a link either). A connection that breaks is tried
   again, three times in all, picking up where it stopped. Then only the manifest goes through
   the server, as a small pack. The step's detail says `copying 1234 files (2.1 GiB) to mini-1 with
   rsync over ssh` while it runs, and `files copied with rsync over ssh` after.

   Otherwise, and **whenever rsync can't be used** (the target takes no shells from the source,
   an older agent on either end, rsync or ssh missing, the files over rsync's limit below, or
   rsync still failing after its tries), the source makes the whole pack instead and uploads it
   to the fleet server in resumable chunks, with nothing for anyone to do; the detail says
   `sent as a pack: <why>`, with no paths or file names in the why (the agent's log has the
   rest). A dropped connection (a VPN reconnecting, a change of network) is
   tried again, with pauses growing to 30 seconds; the upload, and the target's download, give
   up only after 10 minutes in which nothing got through, or at once when the server refuses for
   good. After this the source isn't needed: the laptop can sleep. Its cleanup waits until it is
   back.
6. **Unpack** (the target). Files that came with rsync are checked first against the manifest
   (the number of files, every one a plain file at one of the pack's places, never a link or a
   path outside them, at most 20 GiB), given the modes a pack gives them, and taken whole as the
   unpack folder; an agent restart in the middle puts them back and takes them again. Then, as
   with a pack: it finds the repo, or clones it first as a new session on a machine
   without the repo does, and gets the commits ([How the commits travel](#moving-a-session):
   fetched from the source over ssh, pushed there already, from the pack's bundle, or, only when
   the fleet can't carry them, from the git remote). The code goes into **a new linked worktree**
   under `<repo>/.claude/worktrees/` (with the folder name the session's worktree had on the
   source when it came from one and the name is free there), on the session's branch, with the work in progress put back
   as uncommitted changes. If that branch exists on the target behind the session's commit and is
   checked out nowhere (a session moved there and back, say), it is fast-forwarded and used, so the
   branch keeps its name, upstream and PR; an abort moves it back. If it has commits of its own, or
   is checked out there, the worktree gets `<branch>-moved-<n>` instead. The target's main checkout
   and its other worktrees are never touched, with one exception: **back home**. A session moving
   back to a machine it left from a main checkout (or a worktree Claude Code did not make) goes back
   into that checkout when it is exactly as the session left it: same commit and branch, its files
   equal to the work kept in `refs/pooltime/moved/…` when it left, nothing in progress there (another
   session may be running in it: having changed nothing, it sees the files update as after a
   pull), and the session's branch is that one (or its `-moved-<n>` copy) at
   that commit or ahead of it. The branch is fast-forwarded and the session's work put there as
   uncommitted changes; an abort before the start puts the checkout back as it was. Anything else,
   even one changed file, gets a new worktree as above. **Into the main checkout:** with no home
   to go back to, a session on a branch goes into the target's main checkout the same way when
   that is on the same branch (or one with its upstream), clean, with nothing staged or in
   progress, and at or behind the session's commit; so a session on `main` stays on `main`
   instead of getting `main-moved-1`. Nothing is ever merged into it: when the checkout is ahead
   of the session's commit (it pulled since), went another way, or has changes of its own, it is
   left exactly as it is and the session gets a worktree named after the branch,
   `.claude/worktrees/main` (`main-moved-<n>` when that folder is taken), on a new branch
   `main-moved-<n>` at the session's commit with the same upstream, its work put back as
   uncommitted changes. The session's first message there says where it is and why. An abort
   before the start puts the main checkout back as it was found. The transcript goes into the target
   profile, the ignored files into the new worktree with their own modes, less group/other write
   (back home, an ignored file the session took along that nobody changed since is replaced by its
   newer copy; any other file already there stays), and the folder is trusted for the profile.

   **Verify.** Before anything else is written in the checkout and before it reports `prepared`,
   the target checks the checkout holds exactly what the source captured: its work tree (tracked
   and untracked files, hashed as git hashes them) must be the tree of the WIP commit (else of
   the session's commit when it had no uncommitted work), and every ignored file received must be in the checkout at the
   size it arrived at (one of the target's own that was there already and kept only has to be
   there). The pack is checked against its SHA-256 and rsync checks what it copies, so what
   arrived is what was sent. The paths
   compared are the source's plus what git sees in the checkout, so a local exclude on the target
   can't hide one, and an ignored file the source sent doesn't count as extra. On a mismatch the
   move fails before the switch, the target undoes everything it made, and the session carries on
   where it was; the error counts what differs ("1 file differs from the session's") and the
   target's agent log names the files.
7. **Prepare, commit, go.** The target reports `prepared`. Nothing runs there yet. The server then
   records the move as committed: **that is the only moment ownership changes**, so there is never a
   second copy running. Before it, an abort is always safe and the session carries on at the source.
   After it, the source only cleans up. The target then resumes the session
   (`claude --bg --resume`, same session and job id, with the `--model` and `--effort` it was
   started with, else the model of its last answer) with a first
   message saying it moved, where its folder is now, that all changes are unstaged, what was
   running before the wind-down, the schedules that should re-arm (to check with `CronList`,
   re-creating only what is missing), any it cancelled while winding down (to re-create), a
   self-paced loop's wake-up that did not move (to schedule again with `ScheduleWakeup`), stashes
   left on the source, and its handover. Its pin, colour and place in its group are set again.
   The server's row follows the session to the target. A failed start is tried again (every 2
   minutes) on the target, never on the source. Once the server has seen it run there, it tells
   the target (the `move_close` capability) to close its record of the move (`running` to
   `done`), and again every 2 minutes while the target still says `running`; an older agent
   leaves it at `running`.
8. **Check the schedules.** After the resume the agent checks that Claude Code armed them again.
   When it can't tell that they are, it asks the session once to check `CronList` and create only
   the missing ones; still missing, the row warns `schedule not restored`. It is never silent.
9. **Clean up the source.** Whenever the source is next online (its record closes here, since it
   may be asleep long after the target took over): `claude rm` of its job, and the
   moved work is kept in a ref `refs/pooltime/moved/<session>/<UTC time>` in the source repo, which
   pooltime never deletes (`git for-each-ref refs/pooltime/moved` lists them). A worktree that
   Claude Code made for the session is removed only while everything in it is in that ref. Otherwise
   it stays, and only the job goes, so the session is listed on its new machine alone. That is so
   when it changed after the move (new commits, say), holds another checkout (a nested clone or
   worktree, which nothing carries), or holds files the move did not carry and the target can't
   get back (secrets other than env files, whose keys come back from Deploy, notes in build
   output, and what a `-` line of `.pooltime/move` leaves), and for a move an older pooltime made
   (what that left there is not known). The row then says "the session's old worktree stays on
   <machine>: <why>" and how to remove it. pooltime locks it (`git worktree lock`), so neither
   its own cleanup nor Claude Code's deletes it, and makes the stopped job forget its worktree
   before `claude rm`, which would delete the folder with every git-ignored file in it. A main
   checkout or another worktree is left exactly as it was, uncommitted changes included, so the
   same changes may sit in two places. The rest of the build output and git-ignored links go
   with a worktree that goes. The source remembers a checkout that stays as the session's home
   (for 30 days), so a move back can return there, which unlocks it (not a worktree that changed
   after the move, nor an older pooltime's).

   A cleanup that fails (a busy background service, a file in use) is tried three times, about a
   minute in all (after 20 seconds, then 40), each try checking again that the worktree still
   holds only what the move carried. Meanwhile the row says `cleaning up on <machine> failed (try 1
   of 3; trying again in 20 s): <why>`. Then the move is done, the old copy (its stopped job, its
   worktree) stays, and the row says "old copy kept on <machine>: <why>; remove it by
   hand (claude rm <job> on <machine>)". Its work is in the moved ref either way. The lock Claude
   Code leaves on a stopped session's worktree (it names a process that is gone) is lifted; one for
   a process that still runs, or set by hand, fails the cleanup. The session
   stays marked as moved on the source, so nothing there restarts the old copy (a reply, a stop,
   pooltime's remove) or claims its row back; the owner gets one "Old copy kept" push (held like
   the others while you are at a view); and the server keeps the move's record for as long as the
   copy is there, with the session's newest move (which names the machine holding it, so a later
   move on keeps its place). The old copy never shows as the session: once that has run on its new
   machine, it leaves the list when it is removed there. A move back to that machine is refused
   until it is gone. Once the job is removed by hand, the source's next report says so ("old copy
   removed from <machine>"), the marker goes, and the record is forgotten a week later like any
   other. The server
   also lets go of the copy when the source reports without that move any more (its agent's state
   was wiped) or leaves the fleet (its token revoked).

#### A session with more than one id

A session keeps the id it started with, and the fleet, its job, the refs and a move's records all go
by that one. The conversation it runs can get another id: after a `/clear`, a resume or, in some
Claude Code versions, a compaction. (In its job's `state.json` they are `sessionId` and
`resumeSessionId`; `$CLAUDE_CODE_SESSION_ID` in the session is the second.)

- `pooltime fleet move`, the fleet tools (`fleet_move`, `fleet_stop`, `fleet_remove`, `fleet_tag`)
  and the session actions of the HTTP API find the session by either.
- The move takes the conversation the session runs when it stops, with its rewind copies, tasks and
  tool results, and the rewind copies and tool results kept under the first id (its tasks only when
  the current conversation has none). On the target it is all filed under the first id, so the
  session resumes there with the same id and job, whatever it had been cleared or resumed to. The
  durable schedules made under either id go too.
- The conversation from before a `/clear` is another one: its transcript stays in the source's
  profile. When a session comes back to a machine that has it under the same file name, it is kept
  there under a new id with its tasks and rewind copies, never written over (the agent's log says
  the id; `claude --resume <id>` opens it, until the cleanup takes it as a session that is gone:
  after a week untouched).
- The ids it had before the move keep finding it on the target (kept in the job's folder, in
  `pooltime-former-ids.json`), also after the next move.
- When the current conversation's transcript isn't on the source, or the job's file can't be read,
  the check blocks the move and says so. The first conversation never goes in its place.

Mixed versions: an older source would send the first conversation, not the current one, without
knowing, so a move from one is refused ("<machine> needs a newer pooltime (update the fleet)"), by
the fleet server before anything starts (`move_resumed`), or by a newer target before the commit,
and the session carries on at the source. An older target takes the move as usual; the session is
then found there by its first id only, and a conversation that machine has under the same file name
is written over (the machine the session comes from normally has it too).

**Failure notes.** Every failure says what failed and why, with the words of the command that
failed (its first `fatal:` or `error:` line, else the first line that isn't a `hint:`, on its
error output or else its output, trimmed). What the fleet server, the views and pushes see names
no one's folders: the home folder is said `~` (as in `~/.infra.env`) and any other absolute path
`<path>`, every one wherever it starts in a word (after `=`, `:` or `file://` too, as in
`PATH=/a:/b`, and the path of an `ssh://host/…` URL) and including the words after it when it
has spaces in it; the note is one line of at most 600 characters. The session's own note ("The move to mini-1 was cancelled
(…)") and the agent's log have it whole.

**Packing and the pack's size.** The code goes as git objects: a WIP commit of the whole work tree
(tracked and untracked files that git doesn't ignore, built in a temporary index, so the checkout's
own index and files are untouched), and the commits: with git (below), with a `git bundle` of
the commits the target can't fetch from the remote as the safety net. A branch that is
already pushed makes a tiny bundle. Uncommitted work never goes to the git remote. The pack is
limited to 200 MiB on the server; a pack over it fails the move at the packing step, and the error
names its biggest parts (often untracked build output missing from `.gitignore`).

**How the commits travel.** The commits go with git over ssh first. The fleet carries them itself whenever
it can, and the git remote is the fallback only when it can't: nothing the session hasn't pushed
is published to a shared remote while ssh or the pack can carry it. The work in progress always
goes in the pack (or with rsync), as a bundle of the WIP commit alone, never through the git
remote. The source pins the session's commit, its WIP commit or else HEAD, in
`refs/pooltime/moving/<session>/<move id>` (removed at its cleanup or when the move is given
up). Unless `git ls-remote` shows the session's commit on the git remote (under one of its
branches, as the remote says now, not as the last fetch saw it), the pack also carries a bundle
of the commits the target can't fetch from the remote, unless it would make the pack too big. Then, first way
that works:

1. **The target fetches from the source over [fleet SSH](#ssh-to-any-fleet-machine).** It
   fetches only the pinned ref and the session's branch, with `--no-tags` and explicit refspecs,
   into `refs/pooltime/incoming/<move id>/`, through the fleet server's relay with the source's
   host key pinned, as rsync does. On the source, `"$POOLTIME_BIN" agent move-git upload-pack
   <move id>` serves the fetch: only for a move it is the source of whose pack is made and that
   hasn't ended, only those two refs (every other ref hidden, nothing asked for by id).
2. **The source pushes into the target's repo over fleet SSH**, when the check found the target
   can't reach the source but the source can reach the target, which has the repo: the pinned
   ref goes to `refs/pooltime/incoming/<move id>/head` in the repo the target has by that name.
   The target's `"$POOLTIME_BIN" agent move-git receive-pack` takes it only for a move it hasn't
   heard of yet, and a hook of the move's own refuses any ref outside that prefix (the repo's
   own hooks don't run). If the move never reaches the target, those refs go a day later.
3. **The pack's bundle**, when it applies on the target. When the commits it is cut at are
   missing there, the target fetches them from the git remote first (a fetch publishes nothing).
4. **The git remote**, only when the fleet can't carry the commits: the pack has no bundle of
   them (it would have made the pack too big), or it doesn't apply. The target fetches only
   through a remote of its own repo whose URL is the same repo as the source's
   (`git@host:owner/app.git`, `ssh://git@host/owner/app` and `https://host/owner/app` are the
   same); it never passes git a URL it was sent. When the session's commit isn't there, the
   target says so through the fleet server, and the source pushes the commits, never the work in
   progress, to a temporary branch `pooltime/move/<move id>` (named after the move, never the
   session, since the repo may be public), with `--no-verify`, forced only onto that branch. It
   never touches the session's own branches on the remote. The target waits for the answer up
   to 9 minutes, longer than the source may take to push, fetches the branch, checks the
   session's commit is there and deletes the branch.
   A source whose pack couldn't carry the commits and that has no ssh way pushes the branch at
   once. The source notes every temporary branch it pushes, with its repo, and deletes any that
   is left before it removes the session's worktree, when the move is given up, and each time
   its agent starts, until it is gone; one it can't delete is named in the move's note. A push
   still under way when the move ends or is given up keeps its note, and deletes the branch
   itself once it lands.

The step's detail says how the commits went: `mini-1 fetches the commits from here over ssh`,
`commits pushed to mini-1 over ssh`, `the commits go in the pack`, `the commits are on the git
remote already` or `commits pushed to a temporary branch on the git remote (deleted after the
move; they did not fit the pack)`, followed by `they are in the pack too` when the bundle goes as
well. The target's log says which way they came. When they came by no way (the commit was on the
remote when packed and is gone from it since, say), the move fails before the switch ("the
session's commits did not come", with why) and the session carries on at the source.

The check (step 2) says which way the move will take, as a `git_path` finding: the target tries
ssh to the source, the source ssh to the target, whether its commit is on the remote (`git
ls-remote`), and else `git push --dry-run` of the temporary branch (which pushes nothing). It
never blocks the move: when no way works, it says the commits will go in the pack. Without the
check's answer the move tries ssh, then the bundle in the pack, then the git remote.

**With rsync, the limit is 10 GiB in all** (the code bundle, the conversation, the git-ignored
files, before compression); over it, the move sends the pack instead.

**What is refused.** Before the session is told to wind down, and again when it packs, the source
checks its checkout and refuses when the folder is in no git checkout, when the checkout is in the
middle of a rebase, merge, cherry-pick or revert (finish or abort it first), when a submodule has
commits on none of its remotes, or when files Git LFS tracks have changes or unpushed commits (LFS
isn't carried: push them first), when what is staged or edited in it adds a secret, or when Deploy
lacks an env file's key (both below). The move fails at once and the session is left as it was.

**The whole work tree.** The move takes the whole work tree: git carries what it sees (tracked
and untracked files, in the bundle and the WIP commit), and every git-ignored file goes beside it
(plans, design notes, QA output and local config are often git-ignored), with no size caps. Left
out of the git-ignored files:

- build output: a folder git ignores as a whole whose name is a build, dependency or cache
  folder's, at any depth: `node_modules`, `.next`, `.nuxt`, `.svelte-kit`, `.turbo`,
  `.parcel-cache`, `.vite`, `.angular`, `.expo`, `.cache`, `target`, `.gradle`, `.kotlin`,
  `.cxx`, `.externalNativeBuild`, `DerivedData`, `Pods`, `Carthage`, `.build`, `.swiftpm`,
  `__pycache__`, `.venv`, `venv`, `.pytest_cache`, `.mypy_cache`, `.ruff_cache`, `.tox`, `.nox`,
  `.eggs`, `.ipynb_checkpoints`, `htmlcov`, `_build`, `.dart_tool`, `.terraform`, `.stack-work`,
  `dist-newstyle`, `zig-cache`, `.zig-cache`, `zig-out`, `CMakeFiles`, and folders named
  `bazel-*`, `cmake-build-*` or `*.egg-info`. The generic names count only beside their
  ecosystem's file: `deps` beside `mix.exs` or `rebar.config`, `vendor` beside `go.mod`,
  `composer.json` or `Gemfile`, `dist`, `out` and `coverage` beside `package.json`, `build`
  beside `build.gradle`, `build.gradle.kts`, `CMakeLists.txt` or `package.json`. (The list is in
  `src/fleet/agent/moves/tree.rs`.) A folder with tracked files in it, or one git ignores only
  file by file, is not build output: its ignored files go. Build output is not carried: the
  target rebuilds it. Notes and secrets in it (`*.md`, a `*.txt` directly in the build folder
  other than `CMakeCache.txt`, `.env*`, a name like a key's or a token's, such as `release.jks` or
  `api_token`, unless it is code or compiled output) are listed and keep the source's worktree when it cleans up, so they are never lost with it; dependency
  folders (`node_modules`, `Pods`, `vendor`, `.venv` and the like) and folders of generated files
  (`CMakeFiles`, `*.egg-info`, cargo's `.fingerprint` and `incremental`, Android's
  `intermediates`) are not looked into for them, and the rest of the build output goes with the worktree;
- what a `-` line of `.pooltime/move` (below) leaves, git-ignored or not (it keeps the source's
  worktree when it cleans up; an untracked file it leaves stays out of the WIP commit too);
- `.DS_Store`;
- secrets (**Secrets a move holds back**, below): listed, never sent, and they keep the source's
  worktree when it cleans up. An untracked one is left out of the WIP commit, and out of the
  commit kept for a move back, so a return home leaves it where it is;
- a folder that can't be read: listed, and it keeps the source's worktree;
- symlinks git ignores, listed and not sent.

To leave more out for one repo, add `.pooltime/move` at the checkout's top: one pattern per line
with a `-` (never carry). The last line that matches wins. Blank lines and `#` comments are
ignored, and so is any other line: a `+` line (from older pooltime, which carried ignored files
by rule) is ignored, never an error, and the check says so.

```
# .pooltime/move
-notes/scratch/
-**/*.sqlite
```

Patterns are a subset of gitignore's: `*` and `?` stop at `/`, `**` as a whole segment matches any
number of folders, a trailing `/` matches folders only, a pattern with a `/` at its start or middle
is anchored at the checkout's top, and one without matches that name at any depth. A pattern that
matches a folder matches everything in it. There is no `!`, no character class and no escape.

**Secrets a move holds back.** Everything that differs from the session's commit is looked at before it goes: git-ignored and
untracked files, staged ones, and local edits to tracked files. What is committed already moves
with the commits, whatever it holds.

- **An untracked or git-ignored secret** stays on the source and is listed.
- **A staged secret, or an edit that adds one to a tracked file,** refuses the move before the
  session is told anything (and in `--check`), naming the files, never what they hold. Left out
  quietly, the target would work on without the edit. Take the value out, or unstage a new file
  (it then stays, listed). Commit it only if the value is made up or for tests: commits move as
  they are. A credential the file has in the session's commit already doesn't count, wherever the
  edit moves it, nor in a file git sees as a rename of one that has it. A rename to a secret's name
  (`notes.md` to `passwords.md`) with any line added is refused as a new file of that name would be;
  code, pictures and a JSON, YAML, TOML or XML file (`auth.yml`) are checked by what they hold. In a tracked file that is a
  secret by its name (a committed `.env.test` or `db_password.txt`; not code, pictures, documents
  or test snapshots, nor a JSON, YAML, TOML or XML file such as `locales/en/auth.json`, whose values
  are checked instead), any changed line does, but blank ones and comments.
- **A staged env file** is treated like an unstaged one: it stays, and its keys must be in Deploy
  with the same values (below). So is a staged file a `-` line of `.pooltime/move` names: it stays.
- **A secret that is only staged,** its file deleted or changed on disk since, is listed, and the
  source's worktree stays, since only its index has it. That checkout is then no home for the
  session: a move back gets a new worktree and leaves the index alone. The same goes for any
  checkout with a staged version of a file, secret or not, that neither its commit nor the disk
  has: a return would drop it. When the file is marked `skip-worktree` or
  `assume-unchanged`, git would send the staged version, so a secret in that refuses the move.
- After the WIP commit is built, the source checks each file in it: it must be unchanged since it was
  looked at (if not, the source looks again, and gives up after three tries), and where git stored
  other bytes than the disk's (a clean filter, line endings), those are checked too.
- The other files (git-ignored ones, earlier copies, tool output) are compared again right before
  rsync sends them, after it did, and after they are packed. One written to since is checked again: a log that grew
  goes, one that holds a secret now doesn't.

What counts as a secret:

- **By name:** `.env*`, `secrets.yml`, `*.pem`, `*.jks`, a name with `token`, `secret`, `password`,
  `key`, `session` and the like as a word. Not a file of public keys or certificates only (`release.pub.pem`), nor
  source code git doesn't ignore (a new `auth.ts`), and
  in a document (`*.md`, `*.rst`, `*.html`) `session`, `auth`, `oauth`, `cookie`, `jwt` and `pass`
  don't count alone: `2026-session-move.md` goes, `passwords.md` stays.
- **By what it holds,** in a file of any size, as UTF-8, another ASCII-based encoding or UTF-16:
  - what [config sync](#shared-claude-files) looks for: known token prefixes (`ghp_…`, `sk_test_…`, a Slack webhook's URL),
    JWTs, passwords in URLs, and a value that looks random beside a credential's name;
  - a private key, in base64 too (a kubeconfig's `client-key-data`), `Bearer` and a real token (not `Bearer <token>`), a password in a database
    connection string;
  - in a config file, a line whose key names a credential (`storePassword`, `api_token`; not
    `max_tokens` or `secretName`) set to a real value: for a password, secret or PIN any value,
    numbers of 4 digits or more too, but an empty one, a boolean, a whole placeholder such as
    `${VAR}`, `$VAR`, `$(command)` (one with a value written out in it, as in `$(echo …)`, counts),
    `{{ var }}` or `${{ secrets.VAR }}` (one with a default,
    `${VAR:-dev}`, counts as real), a YAML tag or alias (`!vault x`, `!Ref DBPassword2`, `*default`), the name of a
    secret kept elsewhere (`my-tls-secret`, an `arn:aws:…`, or in YAML `db-password` where the key's name ends in
    `secret`), or exactly a stand-in word or well-known development
    default such as `changeme`, `xxxx`, `postgres`, `app` or `admin`; for a token or key, a non-number of
    12 characters or more. A command that only joins references (`$(echo -n "$USER:$PASS" | base64)`) or
    names a 1Password item (`$(op read op://…)`) is a placeholder. A value goes on past a `;`
    (`Password=abc;one`), and a word like a value in the comment beside it counts too. The first line
    of a YAML block (`api_key: |`) counts as its value. JSON pairs (`"db_password": "…"`) and XML (`<password>…</password>`,
    `<add key="DbPassword" value="…"/>`) are read the same way, but in a translation (in a folder such as
    `locales`, or named by its language, `de.json`) one word with a capital at its start is the label of a
    `password` or `new_password` field;
  - in a Kubernetes `kind: Secret` manifest, any value under `data:` or `stringData:`, whatever its key.
    Not a certificate, a stand-in, what a template fills in (`{{ .Values.x }}`, a URL without a password of
    its own) or a value SOPS encrypted. In a manifest over 1 MiB one can be missed;
  - in a `.txt`, a line that is only such a name and one word (`password: hunter2`; not `PASS: test_login` or
    `password: required`);
  - in code, a notebook's (`.ipynb`) too, quoted text set to such a name (`dbPassword = "…"`,
    `define('DB_PASSWORD', '…')`, `os.Setenv("DB_PASSWORD", "…")`) with letters and digits. Code and
    documents often name a marker such as `-----BEGIN`, so there it counts only with a key after it.
- **As nothing but a key,** whatever its name or mode: one random-looking word of 32 characters or
  more, or exactly 16, 24, 32, 48 or 64 bytes that are not text. Checksums and ids look the same, so
  not a file named like one (`app.sha256`, `BUILD_ID`, `REVISION`), a UUID, or 40 hex digits (a git
  commit). A private file (no access for others) that looks like a raw key counts at any size up to
  64 KiB.

A file that can't be read, or a config file that isn't text, counts as one. A secret inside a
compressed file or a database's own format can be missed.

**The conversation.** The transcript, its subagents' transcripts and its task list move as they are,
**with any secret the conversation showed**: one you pasted, or a file or output the session read.
Earlier copies of files (`file-history`, which rewinds use) and saved tool output are checked as
above, by what they hold and, for a copy, by the file it was; an env file's always stays. They are
listed, and a rewind on the target whose code needs a copy that stayed says so (the conversation
can still be rewound). What the session's hooks exported (`session-env`) doesn't move: its start
hooks run again.

**What stayed** is in `--check`'s findings, in what `pooltime fleet move` prints when the move is
done, and in the session's first message on the target (its first five).

**Env files and Deploy.** An env file's keys are restored on the target from Bitwarden's Deploy collection, into the same
file in the checkout. Deploy's keys are shared by name, so before the session is told anything
the source reads Deploy itself: every key of every such env file must be there with the same
value as here (spaces and line endings at its ends count). A key that is missing or different refuses the move up front, naming the files
and keys (never a value): save the missing ones in Deploy (`pooltime secrets add Deploy
--env <file>:<keys>` in the session's checkout; it exits 1 naming those Deploy holds with a
different value), change a different one in Bitwarden or in the env file, or add a line `-<file>` to `.pooltime/move`
at the checkout's top to move without it (it stays on the source, listed). `--check` lists those env files and keys.

The check measures what would go against the target's free disk and the transport's limit; when
the files must go as a pack, a tree over the pack's limit is refused before the session is asked
to clean. A checkout holding another checkout (a nested repo or a submodule's own `.git`, other
than other sessions' worktrees under `.claude/worktrees/` and checkouts inside build output) or a
file name that isn't UTF-8 is refused before anything happens. The files go with rsync, or in
the pack when rsync can't, from the same list.

Before a move, the wind-down message also asks the session to clean its build output if
that is quick and safe, with its own build tool's clean command (`cargo clean`, `./gradlew
clean`, `swift package clean`). Any other clean script it must read first and run only if it
removes build output and nothing else. Never `git clean -x`, never deleting `.env` files, notes,
local settings or untracked project files; it skips the cleaning when it would take more than
about 2 minutes, needs downloads, or it is unsure. When the move is then cancelled, its note says
the build output may be gone.

The manifest declares each git-ignored file's size. The target writes git's part first, then the
files over it (nothing is deleted), and checks before the switch that its work tree is the WIP
commit's tree (as for any move) and that every git-ignored file is there at its size (a `*.log`
only has to be there). Into a checkout that was there already (back home, or a main checkout), a
file it overwrites is kept in the move's folder first, so an abort puts it back. At cleanup the
source keeps the worktree, without its job, while it holds files the move did not carry and the
target can't get back (above); otherwise it checks the worktree against the captured tree again
(its untracked secrets aside) and removes it with `git worktree remove --force` (a main checkout stays as it is), then the job with
`claude rm`. A worktree holding another checkout is kept instead, and the move
says so: any checkout outside build output (another session's worktree under
`.claude/worktrees/`, a nested clone), and one in build output that holds work (changes,
untracked files, a commit on no remote under any branch, tag or the stash, any commit when it
has no remote, or linked worktrees of its repo elsewhere). A clean
dependency checkout on its remote (SwiftPM's `.build/checkouts/…`) goes with the worktree. When
the check fails, the worktree stays.

**Schedules.** Crons and loops made with `CronCreate` or `/loop` live in the session's transcript,
so Claude Code arms them again by itself on the resume; slots missed while the session was moving
are not caught up. A project's durable schedules in `.claude/scheduled_tasks.json` that the session
created are carried with their ids, so each slot fires once. They are looked for in the session's
folder, its checkout's top and the main checkout's root, and written into the session's folder on
the target (at the checkout's top when that is where the source had them), then removed from the
source's file at cleanup. For a session in a main checkout (which stays after the move) they leave
its file at the stop, so no other session there runs them meanwhile, and go back if the move
fails or is aborted. A self-paced loop's pending wake-up (`ScheduleWakeup`) is not carried: the
session is told to schedule it again.

**Nothing outside the work tree moves.** A move carries the session's work tree and commits, its
conversation (Claude Code's own files for the session) and its schedules, and nothing else. It
never copies, restores or renames anything outside the work tree: not `/tmp`, the job's tmp
folder, folders or env files in the home folder, tools or toolchains. Such files are often one
machine's own (a Mac's are no use on a Linux machine), so they are installed or rebuilt where they
are needed. The wind-down message says so, and asks the session to copy what it still needs of its
own from outside into `.scratch/` at the checkout's top (with a `.gitignore` containing `*`), which
moves with it. Never secrets, which it names in its handover, nor git clones, which it pushes. What
must last it saves to git, the issue or PR, or the project's storage. The resume note says again
that files outside the work tree did not come.

- **The job's tmp folder is deleted on the source.** Claude Code tells a session to put temporary
  files in `jobs/<id>/tmp` in its profile, and the cleanup's `claude rm` deletes the whole job
  folder, that one included. So the check notes
  how many files are there and their size (never their names, never blocking), and an idle session
  with a file there is wound down like a busy one. A folder that can't be read counts as holding
  files; links in it are not followed.
- **Other files outside the work tree stay on the source** as they are.
- **Moved without the message:** a session that is idle with nothing scheduled and nothing in its
  job's tmp folder, one that is stopped, and any with `--force`. Save such files first.
- **Project memory and the profile's `rules/`** are [config sync](#shared-claude-files)'s. With
  it off on either machine, or for a profile other than the agent's default one, project memory
  does not come along: the check says so and the move goes on.
- **Secrets never travel over the fleet.** Only the keys of env files in the checkout are
  restored, from Deploy (above); every key in those files counts. When one is missing on the
  target, the move fails before its commit, naming it (never its value) and the command that adds
  it. The target writes each change to a journal (`<agent folder>/moves/<move id>.deps.journal`)
  first, so an abort, or an agent restart in the middle, takes exactly that back out.
- **Older agents.** Agents from before this carried home folders, memory and rules when both ends
  could. None is asked to any more. When a machine is updated while a move to it starts, an older
  source may still send them. With home folders among them the target refuses before the commit
  ("<machine> was updated while this move was starting; move the session again"), as that source
  would rename its folders after the move and later delete them; the session runs on at the source.
  Memory and rules alone are ignored: the move succeeds, and nothing of them is written outside
  the move's own folder, which goes when the session is ready. An older source also renamed the home folders it had carried to
  `<name>.moved-<date>`, with a `.pooltime-moved` file, and removed them after 14 days. pooltime
  no longer touches those: delete them, or rename them back, by hand.

**Abort.** `pooltime fleet move --abort SESSION`, `Ctrl+G` in the view, or **Abort move** in the
app, until the move is committed. The target stops and deletes what it made (files sent with
rsync too, even before it heard of the move), the source respawns the session, and the pack is
deleted. An inbox no move claims (its source failed after sending) goes after a day, and the
files sent to a move that then went as a pack go once the target is prepared. A move older than
15 minutes since its upload without the
target reporting `prepared` aborts by itself, unless the target is still downloading, cloning or
unpacking and has reported in the last 5 minutes. Even then, an unpack whose step hasn't changed
for 15 minutes counts as hung, and no move waits more than 2 hours after its upload. Aborting while the source has been offline for
over 10 minutes ends the move at once; the source is told when it returns. After the commit an abort is refused (`409`); the
session is the target's.

**`--force`** skips the wind-down: whatever is running stops now, with no handover. It also lets a
machine with an older Claude Code take the session (the tested range still applies). It is only in
the CLI; the app doesn't offer it.

**Routes** (view or admin token, unless noted):

- `POST /fleet/v1/sessions/{id}/move` `{"to": "mini-1" | "@remote" | "@local", "force": false}`:
  `202 {"move_id", "to"}`. `to` left out (or empty): the machine placement picks.
- `GET /fleet/v1/moves/{id}`: the move's record: step, detail, error, the files skipped, whether
  the target runs it.
- `POST /fleet/v1/moves/{id}/abort`: the record, or `409` once it is committed or over.
- `POST /fleet/v1/moves/{id}/cancel-check`: for the one waiting on a move's check: aborts the
  move only while it is still checking, else leaves it as it is; the record as it then is
  (`aborted`, or where the move went). An older server answers `404`.
- `POST /fleet/v1/moves/{id}/pack` and `.../pack/{upload_id}/finish`: the source machine's own
  upload of the pack (a machine token, only for its own move). Chunks and their status go through
  `/fleet/v1/uploads`.

Session rows carry a `moving` field (`from`, `to`, step, started time and move id) while a move
runs and after a failure or warning, for 30 minutes. A move's record is kept a week after it ends (and
for as long as its source keeps an old copy); one aborted while its source was away is kept until the source confirms, up to 30 days, so the
source is told when it returns.

**When something is left over.**

- **The session's old worktree stays** ("the session's old worktree stays on …"): the session itself
  is gone from that machine. Keep what you need from the folder, then remove it in the repo there
  with the command the row gives, `git worktree remove -f -f .claude/worktrees/<name>` (twice
  `-f`: it is locked). `git worktree list` shows it as locked.
- **The source kept the session** ("remove it by hand"): its cleanup failed. When the row also says
  "the session's old worktree stays", that folder is still there after `claude rm` (see above);
  when it says to keep what you need of the worktree first, `claude rm` deletes the folder. Its job and worktree stay and the session
  stays marked as moving there, so pooltime's own remove of it is refused. On that machine, run
  `claude rm <job id>` (Claude Code asks for `--discard-unpushed` when the worktree has commits on
  no remote; the moved work is in the `refs/pooltime/moved/…` ref either way). The source's next
  report says the copy is gone, and the session is no longer marked there.
- **The target keeps failing to start it** after the commit: the row shows the error, a "Move
  stuck" push says so (again every 30 minutes while it lasts), and the server sends the start
  again every 2 minutes. There is no supported way to run it on the source
  again: the target owns it from the commit, and a second copy would follow. Fix what the error
  names on the target (often its Claude Code or its profile), or start it there by hand:
  `claude --bg --resume <session id>` in the session's own folder on the target. That is the new
  worktree (the name the session's worktree had on the source, else
  `<repo>/.claude/worktrees/moved-<job>`, or `moved-<job>-2` and so on when that name was taken),
  or the main checkout it went into, plus the folder the session had inside its checkout; the resume's first message names
  it. The next try sees it running and doesn't start it twice.

**Limits.**

- A code rewind to a prompt from before the move doesn't work: Claude Code's file snapshots stay on
  the source. A conversation rewind does.
- Processes aren't moved. Background shells, subagents, dev servers, tunnels and running builds stop
  on the source. The session is told what was running and starts again what it needs from its
  handover. MCP tasks are bound to the old client's session, so a task is restarted (a fresh watch
  of the same CI run), not continued.
- Everything comes back unstaged, and stashes aren't carried (the session is told how many stayed).
  Other unpushed local branches (stacked PRs, say) aren't carried either: the move warns with their
  names, and the session is told.
- Only fleet background sessions move, and only while the source is online to pack. The folder must
  be in a git repo, and the target must have the repo or be able to clone it from GitHub; a repo it
  can't reach is refused.
- Build output and caches are rebuilt on the target.
- MCP servers, plugins and settings are the target's own (kept in step by
  [Shared Claude files](#shared-claude-files)).
- Claude Code's per-session state is carried where it is keyed by session id (todo lists, tool
  results, subagent transcripts, file history). Anything else starts fresh.

**End-to-end tests.** `tests/it/move_e2e.rs` moves real sessions between two real agents on one
machine: a real fleet server, agents `laptop` and `mini-1`, real Claude Code in a temporary
profile for each (`CLAUDE_CONFIG_DIR` under a temporary folder, answered by a fake model upstream
on localhost, so no model or account is used), and real git (a bare remote and a checkout per
machine). Each test starts a `--bg` session, gives it work in progress (a changed file, a new
file, an ignored note, build output and a schedule), moves it through the server as `pooltime
fleet move` does, and checks where it runs, what came along and what the source kept. The cases:
a linked worktree, the main checkout, a detached HEAD, a branch with no upstream, a dirty main
checkout on the target, a target main checkout ahead, a repo the target lacks, a round trip home,
and a handover asking to wait for instructions. Run them before a release, and when moving or
Claude Code changes:

```sh
POOLTIME_MOVE_E2E=1 cargo test --test it move_e2e -- --nocapture
```

They need `claude` on `PATH`, run four at a time (add `--test-threads 4` on a machine with fewer
cores) and take about 8 minutes. They start Claude Code's background service for each temporary
profile and stop it at the end. Each agent also has a
temporary home folder for everything pooltime derives from it (Deploy's login, for
one), and each move is checked to have restored no env keys and written
nothing there; only the `claude` and `git` processes see your real `HOME` (Claude Code's own files
go to the temporary profile). Your own profiles and `~/.pooltime` are never used. The files go as a pack through the server: the
agents run without `[shell]`, since rsync over fleet SSH needs a real SSH server. A failure prints
the server's moves and, for both machines, `claude agents`, the move records and the agent's log.
The Claude Code compat CI job runs them too, against the latest Claude Code.

## Push notifications

The fleet server can send a push notification to the phone app when a session starts needing
input, says it needs you or finishes, even while the app is closed. It is off by default. Pushes go through Firebase
Cloud Messaging (FCM): each owner uses their own Firebase project and service account, so no
pooltime relay sees anything. [docs/push.md](push.md) walks through creating the project and the
app side.

```toml
[fleet.push]
enabled = true
service_account = "~/.pooltime/firebase-service-account.json"   # path only, mode 0600
events = ["needs_input", "finished"]
include_names = false
min_interval = "60s"
idle_after = "5m"

# Optional: the Firebase app's public client identifiers, so a prebuilt app can start Firebase
# without its own google-services.json.
[fleet.push.android]
app_id = "1:123456789012:android:0123456789abcdef"
api_key = "your-firebase-web-api-key"
project_id = "my-project"
sender_id = "123456789012"
```

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `false` | send pushes |
| `service_account` | (none) | path of the Firebase service account JSON. Its contents are never logged; the project id and token URL come from it |
| `events` | `["needs_input", "finished"]` | `needs_input`: a session became blocked (or Claude Code says it is waiting), put a [flag](#sessions-that-need-you-while-they-work) up, or has news for you (`PushNotification`). `finished`: a working session ended done or failed. `held`: the same as `needs_input` (it was the removed [Assistant](#assistant-fleetassistant)'s) |
| `include_names` | `false` | off: lock-screen-safe wording ("A session needs your input", "A session finished"). On: the session name as the title and what it needs, or came to, as the text: its question, what a permission prompt is for, a flag's or news' words, a finish's result ([what a push says](push.md#what-a-push-says)). These can then be on the lock screen; credentials are masked, and a command's arguments never show. With the session's profile label as subtitle and group when the fleet's sessions span more than one profile |
| `min_interval` | `60s` | at most one push per device, session and event this often. A repeated question or finish within it is dropped; a flag or news waits until it has passed |
| `idle_after` | `5m` | pushes wait while you are at a pooltime view (a key or mouse input less than this long ago) and go, what still matters, once you have been away this long. `"0s"`: never held ([push.md](push.md)) |
| `android` | (none) | `app_id`, `api_key`, `project_id`, `sender_id` of the Firebase Android app, served to views |

The daemon's fleet server (`pooltime serve` with `[fleet]`), `pooltime server run` and
`pooltime server push-test` all read `[fleet.push]` from `config.toml`. A missing or broken service account logs one warning and the
fleet server runs on without pushes.

**Behaviour.** The server watches the same snapshots `/fleet/v1/events` streams. The first one
of each machine after the server starts (or after the machine was gone for an hour) only sets
that machine's baseline, so a restart, an upgrade or a machine coming back never announces old
waits. Each transition is
one push to every registered device of every view. Each device gets at most one push per session
and event per `min_interval`, and at most 20 in any 10 minutes. A push tapped on the phone opens
`pooltime://session/<id>`; a newer push for the same session replaces the older one. When FCM
says a device token is unregistered or invalid, the server forgets it. Any other 404 is taken as
a configuration error (wrong `project_id` or endpoint): it is logged once and no token is dropped.
A 429 or 5xx answer pauses sending (for `Retry-After`, else an exponential backoff up to 10
minutes); transitions that happen during the pause are dropped, not queued, but for flags and news, which wait
([push.md](push.md#flags-and-news)). The server warns when
the service account file is readable by group or others. Logs show only counts
and outcomes, never device tokens.

**Categories.** Each push has a category, which the app turns into its own notification channel
(Android) or interruption level (iOS), so priority and sound can be changed per kind in the
system settings:

| Category | `data.event` | Android channel, FCM priority | iOS |
|---|---|---|---|
| Needs you | `needs_input` (a question or a flag), `held`, `news` | `waiting`, high | `active`, sound |
| Reminders | `reminder` | `reminders`, high | `active`, sound |
| Finished | `finished` | `finished` (low, silent), normal | `passive`, silent |
| System | `test` | `system`, normal | `active`, sound |

One notification per session: whatever its category, a push replaces the session's previous one
(collapse key, tag and `apns-collapse-id` are the session id). Session pushes stack together
(`data.group` and APNs `thread-id`: the profile label with `include_names` in a fleet of more
than one profile, else `pooltime`); tests and errors stack under `system`. An app that registers
`draws` (Android) gets data-only messages (`data`: `event`, `session`, `url`, `title`, `body`,
`profile`, `category`, `channel`, `group`, `silent`) and draws them itself; one that registers
`clears` gets silent `{event: "clear", session}` messages when a session stops needing input, its flag goes, or it
is gone, and `{event: "clear", scope: "finished"}` when you come to a view (outside the rate
limits). Pushes wait while you are at a pooltime view and catch up once you are away
`idle_after`: [push.md](push.md#while-you-are-at-a-view-quiet). A device whose
app registered without notification settings (one from before categories) keeps the old
behaviour: everything on the `waiting` channel at high priority, threaded by session, and no
reminders.

**Notification settings and reminders.** The app sends its settings with its registration and
whenever they change (Settings > Notifications): Needs you, Finished and Reminders on or off, and
the reminder interval (5, 10, 15, 30 or 60 minutes; other values move up to the next one, at most
60). Each device gets only the categories it asked for. While a session still needs input, a
device with Needs you and Reminders on gets a reminder ("Still waiting: " and the question, or "A session still
needs your input") at `interval`, `2 × interval` and `3 × interval` after the wait started, then
no more; answering stops them, and a new wait starts over. A flag gets none while its session has other work; once
it has none they start ("Still needs you: Plug in your iPhone", or "A session still needs you"), and work now and then
doesn't start them over ([push.md](push.md#flags-and-news)). A changed interval applies from the
next check (about every second); when it makes several reminders due at once, one is sent.
Reminders follow `needs_input` in `events`. What has been sent is kept in memory: a session
already waiting when the server (re)starts gets at most one reminder, never a burst. Reminders
wait out a backoff and a device's full cap (20 in ten minutes) but do not count toward that cap,
so they never use up what new questions need; one held back is sent on a later check, not
dropped, and only reminders sent count toward the three.

**Routes** (view or admin token; machine tokens get 403; errors are `{"error": "..."}`):

- `GET /fleet/v1/push`: `{"enabled": true, "events": ["needs_input", "finished"], "android":
  {...} or null, "registered": 1, "devices": 2}`. `enabled` is true only when pushes are on and
  the service account loaded; `registered` counts this view's devices, `devices` those of every
  view together (how many devices a push reaches; the Slack plugin reads it to leave
  notifications to the app). Counts only, never tokens.
- `POST /fleet/v1/push/register` `{"token": "<FCM registration token>", "platform": "android",
  "prefs": {...}}` (or `"ios"`): stores the device token, also while pushes are off (turning them
  on later needs nothing from the phone). `prefs` is optional: `{"needs_input": true, "finished":
  true, "reminders": true, "reminder_minutes": 15}` (missing fields take these defaults); without
  it the device is a legacy one (see Categories). Answers `{"enabled": bool, "prefs": {...} or
  null}`, `prefs` as stored (the app marks its settings as sent only when they come back: an
  older server answers without them and ignores them). Tokens are 1 to 4096 printable ASCII
  characters; a view keeps its 10 newest.
- `POST /fleet/v1/push/prefs` `{"token": "...", "prefs": {...}}`: replaces the notification
  settings of one of this view's devices. Answers `{"prefs": {...}}` as stored (the interval
  moved to an offered one); 404 when this view registered no such token.
- `POST /fleet/v1/push/unregister` `{"token": "..."}`: forgets it. Answers `{"ok": true}`, also
  when it was not registered.

Device tokens are kept in `fleet.db` (mode 0600) next to the fleet's other tokens and survive
restarts. `pooltime server revoke NAME` (and a view re-joining under the same name) drops that
view's device tokens.

`pooltime server push-test VIEW` sends "pooltime test notification" to every device VIEW
registered, with the same configuration, and prints what happened (`sent 2, dropped 1
unregistered token`). It says so when pushes are disabled, the service account is missing, or
VIEW has no registered devices (register in the app under Settings > Notifications).

## Assistant (`[fleet.assistant]`)

> **Removed** ([#482](https://github.com/chrisjenx/pooltime/issues/482)). Nothing described in this part runs any
> more, whatever the config says: no levels, no answers, no held-back pushes, no `ctrl+n` screen; the `view assistant`
> command only says so. The text below goes together with the code.
>
> - A question in the text of a finished or still working session is no longer listed or pushed.
> - A push that a server held back at `safe` or above at the moment of the upgrade is not sent. Its session is
>   under Needs input.
> - A `[fleet.assistant]` table still loads and is kept when the config is saved; the fleet server logs once at start
>   that `enabled` does nothing. What the Assistant stored is still deleted after `retention`.

The fleet server can supervise background sessions that stall: notice them, judge what to do, and (only
where you allow it) answer. It is off by default. With `enabled = false` the server, agents, pushes, views and
the status line behave exactly as before.

```toml
[fleet.assistant]
enabled = true
default_level = "watch"
default_care = "normal"

# One table per Claude Code profile that needs its own policy.
[fleet.assistant.profiles.claude-work]
max_level = "shadow"
default_care = "strict"
store_text = false
daily_judge_cap = 30
daily_summary_cap = 20
```

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `false` | run the assistant |
| `default_level` | `"watch"` | level of every project and session that has no setting of its own |
| `default_care` | `"normal"` | care of every project and session that has no setting of its own |
| `grace` | `"90s"` | how long a stall lasts before the assistant looks at it |
| `owner_quiet` | `"10m"` | how long you must have been quiet in a session before the assistant replies in it (its own replies are not you typing). While you type in the session itself nothing in it is read or listed either; after an answer from a view, what it asks next is listed, read and pushed at once, and only held where the assistant would have replied ("you just answered there") |
| `allowance` | `0.15` | share of the pool's 7-day usage the assistant may spend (pooled profile), over all its runs on every machine. This is the real limit; the daily caps below only stop a runaway. A profile on its own account has no allowance, only the caps: set lower ones there if they matter |
| `daily_judge_cap` | `500` | judge and compare runs per profile per day (UTC; the count survives a server restart). A stall that comes while the budget is used up is held for you with "couldn't judge", and judged as soon as the budget returns |
| `daily_summary_cap` | `200` | project summaries per profile per day (UTC; the count survives a server restart), apart from `daily_judge_cap` and inside the same `allowance`. When it is used up, a project keeps its last lines, grey and dated for up to a day, then shows without them. `0`: none |
| `routine_model` | `"sonnet"` | model for routine stalls and project summaries; care `strict` uses the profile's default model instead |
| `judge_timeout` | `"10m"` | longest a judge run may take |
| `buried_scan_every` | `"5m"` | how often it rescans for stalls buried under later output |
| `retention` | `"30d"` | how long decisions and stored session text are kept |
| `profiles.NAME` | (none) | per-profile policy, below |

### Turning it on

Add the `[fleet.assistant]` table with `enabled = true` to the fleet server's `config.toml` and restart
the fleet server (`pooltime server run`, its service, or `pooltime serve` when that runs it); the
config is read at start. Nothing changes for your sessions yet: every project and session of the
pooled profile starts at `watch`, which lists stalls with the session's own question and runs no
model (other profiles stay `off`; see [Automating a work profile](#automating-a-work-profile)). Then,
one project at a time (a project is a GitHub repo, `owner/repo`: its worktrees, branches and folders
share its level, care, figures and suggestions; a folder outside GitHub is its own project):

1. Raise a project to `shadow` to gather figures: the assistant judges each stall and shows what it
   would have said beside the item, and sends nothing.
2. When those suggestions look right, raise it to `safe`: low-risk steps go out on their own, the rest
   is held for you with its suggested answer ready.
3. Projects with a good track record go to `autopilot` (the Assistant mode suggests "move to
   autopilot?" when the figures argue for it; see [Figures and suggestions](#figures-and-suggestions)).

Give a customer-facing project care `strict`, infrastructure and hobby projects `relaxed`. Agents
need no change beyond being up to date: an agent that answers the assistant's judge runs reports the
capability `judge`; an older one keeps working, and its sessions are not judged. The same goes for
project summaries and the capability `summarise`.

### Levels

A level is how much the assistant may do. Order: `off < watch < shadow < safe < autopilot`.

| Level | Notices stalls | Judges them | Sends | Use |
|---|---|---|---|---|
| `off` | no (fleet state only; no transcript text read or stored) | no | no | other people's or work profiles |
| `watch` | yes, lists them with the session's own question | no | no | the default: free, no model runs |
| `shadow` | yes | yes, and shows "I'd say ..." beside each item | no | gathering data before trusting it |
| `safe` | yes | yes | only low-risk steps; the rest is held with its suggested answer ready | first real use |
| `autopilot` | yes | yes | everything the acting rules allow | trusted projects |

**Only high confidence is ever sent, and it has to be earned.** The judge must quote what its reply rests on,
whole, and code looks the quote up:

- a **standing rule** from the profile's rules file, whole and word for word: one under `## Never ask`, or under
  a project's `### owner/repo` heading for that project alone. The fleet server checks it against the file as it
  is right before sending;
- **your own last words** in this session, when you typed them in the session itself. The session's machine looks
  them up, and the fleet server checks that it didn't deliver them.

What counts as your words is narrow on purpose. Only the last message of the session counts, and only when the
quote is **all of it**: the rest of a message may turn a sentence around ("Use region B. No wait, C."), and so may
whatever came after it, an answer to a dialog and a tool use you turned down too. It must be plain sentences: one
with a tag, a code block, a quoted line, quotation marks, a list, a lead-in (`:`) or a question backs nothing. The
session's first message never counts (another session may have written it), nor a suggested reply you accepted.

**Nothing pooltime delivered counts**: a new session's prompt, an answer from the Assistant or its card,
`pooltime view reply`, a reply from any view or the phone. Claude Code shows those as typed, and the server can't
tell who is behind a view. It keeps a hash of each line it delivers, and the time, for as long as `retention`;
without that record (the assistant was off, a delivery could not be recorded, or the message is older) your words
back nothing either. A server older than this feature records nothing and leaves no sign of it: after going back
to one for a while, treat what was delivered meanwhile as able to count. What is typed into the session's own
terminal counts as you typing, whoever does it: also through an attached terminal (a view that opened the session,
`ssh`), which another session with your sign-in could do.

Something in the project's **memory** is a reason, never enough to answer: sessions write those notes.

A rule the judge names under a **suggestion** is looked up in the same way: one that isn't in the file makes it a
guess, so nothing is suggested on it for an act that can't be taken back, and it isn't shown as your rule.

Whether the quote names this very decision is the judge's reading. A quote that isn't found, or none, makes the
reply `medium` at most: it is held for you. The session's own recommendation is never a reason to answer (it may
be shown as a guess), and the assistant never tells a session not to ask again.

Low-risk steps (what `safe` may send, with those grounds): a reversible, private answer to an offered next step,
loose ends, a silent end or a wait; to a question only when a standing rule answers it. Never at `safe`: merges
to a shared branch, releases, deploys, anything that leaves the machine or the repo.

A guess shown beside a held item is not a reply the assistant may send at any level.

On top of the judge's own answer, a fixed **keyword screen** reads the session's question, the
judge's question and the reply. If any of them has one of these words (whole words, any case,
simple endings such as "merged", "keys", "deployment", "migration" or "publication"), the reply
is held with the reason "keyword screen: WORD": merge, release, tag, deploy, publish, public,
force-push, push --force, push -f, delete, drop, rm -rf, rm -fr, rm -r, purge, migrate, pay,
paid, purchase, invoice, price, email, message, slack, tweet, post, secret, token, password,
credential, key. The same goes for an act that can't be taken back in other words, whatever its form and with
words between: remove, squash, truncate, charge or discard something, close an account, empty a bucket, notify
your customers. What does such a thing is [never guessed at](#the-decision-as-a-dialog) either; a word that only names it
is held here alone. At `safe` it always holds, whatever the rules say. At `autopilot` it holds too,
unless the care is `relaxed` and the reply rests on one of your standing rules that is in the
profile's file (a new profile's starting file has none, so nothing gets past the screen there until
you add one). Merge, release, tag, deploy and publish hold even then: those are yours.
`shadow` files what autopilot would have done. It over-holds on purpose (a
"commit message" is held): a held item only means you are asked. Like the hard limits it is code,
not rules.

### Asking the session first

A question should reach you with what you need to decide it: a picture of anything visible, why it asks, what
happens today and what it checked, and proof that finished work was really tested. When the judge finds one of
those missing from a stall it holds for you, the assistant can ask the session for it instead of answering.

- The message is fixed text in code that names which of the three are missing. Nothing the judge or the session
  wrote goes into it. It starts with `[pooltime Assistant]`, says it isn't from you, and that it is no answer and
  no approval.
- **At `shadow` nothing is sent**: the Assistant's screens suggest it (below), `view assistant` says what
  it would ask for, and `view assistant ask ID` has it sent. From `safe` up it is sent by itself, for what the latest look at the
  question named; what only an earlier look found missing still holds the item, and is yours to ask for.
- Once per question: not again until you have written in that session yourself, by the command neither.
- Never into an open question dialog or a permission prompt (it would count as the answer). One exception, only when
  you ask for it: a dialog with one question whose [hook](#each-question-of-a-dialog-its-own-answer) waits takes
  the message as words of its own, which say that they are no answer. Never in a session you
  are driving or have open in a terminal, and never when the session has moved on or is working again. The command is
  refused there too. An item refused for a dialog, or because the session was asked before, is no longer offered; after
  any other refusal it still is.

The item stays under Needs you meanwhile. When the session asks again, in words or with nothing but a
new dialog, its new question takes the item's place. A dialog about something else doesn't: nobody has answered the
first question then, so both are listed, and an answer to one from a view closes only that one, also
once the session stops on other words. The others close as ever: when the session settles them itself or asks something new, when it
fails, is stopped or is gone, when you write there yourself, or on `x`. What the
session asks in its text beside that dialog is listed too, in the first question's place if it is about that. At
`safe` and `autopilot` your phone hears of it then, not when it was first held; or after 15 minutes without an
answer, or when the session stops without asking anything more, or on the same words.

**In the Assistant mode** it is the one suggestion of its decision, on the page and on the card:

```
❯ Header colour                                                                       header · 40m
    Pick blue or green for the header
    Now        The buttons don't stand out on the white header

    I'd do     Ask the session for a picture first                                       tab agree
               1  Blue
               2  Green
```

It goes as an answer does: `tab` ticks it and sends nothing, `enter` holds it for 5 seconds (`asking for a picture ·
sends in 4s · u take it back`), and `u` puts the tick back. A number ticks
that answer in its place, `esc` or `ctrl+c` unticks it, and words you write go before it. Where you have an answer
already `tab` changes nothing and says how to clear it. A decision with several questions has one ask for all of them. A held
ask does not go once the question changed, was answered or was asked about elsewhere.

The assistant's guess is not shown while asking is offered, held or waited for. After that the first line of the answers says how
it stands, and you can answer at any time:

| Line | Closed row | Means |
|---|---|---|
| `I'd do  Ask the session for a picture first` | `I'd ask for a picture` | it can be asked |
| `Asked  for a picture, 3m ago` | `asked for a picture`, all in grey | it is at work on that: no decision for now, counted `· 1 asked` and listed last when the page is opened again |
| `Asked  for a picture: the session answered, look first` | `the session answered` | in amber; `o` opens it. The guess is back, but it was made before that: its `Why` starts with `Before it answered:` |
| `Asked  for a picture 22m ago: no answer` | `asked, no answer` | 15 minutes went by. The guess is back |
| `Missing  a picture` | `missing a picture` | it can't be asked: it can't take a message now (a dialog is open there), or it was asked once already; the card's Notes say which where that is known (`Not asked`). The guess is there |

A decision you ticked it for and left says `ask for a picture: enter not pressed yet` (`no enter yet` in a narrow window).
When the server refuses, the decision's title says why in amber until you leave the page:

| `not asked: …` | Can be asked again |
|---|---|
| `header has a dialog open`, `header was asked once already` | no: it reads `Missing` from then on |
| `header is working again` | yes, once it has stopped |
| `you have header open`, `the assistant is off for header`, `can't reach header`, `can't reach the fleet server`, `something else is on its way to header`, `header can't be asked now` | yes, once that is over |
| `header has moved on` | yes, if its question still lacks something |

One nobody confirmed reads as asked until the server says
otherwise. What a decision tells you to look at first goes before all this. A fleet server too old to ask shows `Missing`.

A session's level is its own setting, else its project's, else `default_level`; then capped by its profile's
`max_level`. The global Pause caps everything at `shadow`.

### Care

Care is how careful the assistant is with what it may send. Nothing below earned high confidence goes at any care.

| Care | At `autopilot`, sends |
|---|---|
| `strict` | a reversible, private step, or what a rule scoped to this project (or to all personal repos) allows |
| `normal` | any reply with grounds |
| `relaxed` | the same, and a standing rule also gets a reply past the keyword screen, but never a merge, release or deploy |

Learning rules from your answers and checking a session for drift from its plan come in a later
phase.

Care also picks the judge model: `strict` uses the profile's default (strongest) model, `normal` and
`relaxed` use `routine_model`. Hard limits (money, going public, contacting people, secrets, destructive
actions, physical or console steps, risky deploys) are held at every level and care.

### Needs you and To check

**Needs you** counts sessions, not items: a session waiting on you is one, however many times
it was looked at. Each session has at most one open item about its stall, the newest; a new
stall replaces what was held or would have been said for the earlier one. A shadow "I would
have said ..." item needs you while the session still stands at that stall, whether fleet state
shows it stalled or it finished on a question or an offer.

An open item closes by itself ("resolved without you") when its stall is over: you wrote in the
session, or it stopped again on something else, or it went back to work or finished with nothing
left of that stall. A question the session wrote in its own text is not over because the session
works on, sleeps until a wake-up, finishes, or only repeats that it is still waiting for you: it
stays listed as one item, read by the judge once and pushed once (also when the first read failed or
had to wait). A question is the message that asks it: the same closing words in another message
("Can I merge it for you?" about the next pull request) are another question, with an item, a read
and a push of its own. What ends one:

| What happens | When its item closes |
|---|---|
| you write in the session, from anywhere | at the next look (from a view: at once), also when an answer from a view to another question went there right after |
| you answer a dialog that asks the same | when the dialog goes. Turned down, cancelled or left until it timed out, that is no answer: the question in the text is listed again, without a second push |
| the session puts a newer question to you in its text | at the next look, which lists that one |
| it stops on other words (finished, or asleep until a wake-up) | after one more read, which is told the question, and only when the judge says that it is settled. When nobody can say (that read fails twice, the judge doesn't say, or the machine's pooltime is too old to be asked) it stays, marked `unread`. At `watch` nothing is read and it stays |
| the session fails, is stopped or is removed | at the next look |
| it only talks on while it works | not; it is looked at again when it stops |
| a dialog about something else opens | not; it waits beside the dialog's item |

After three such reads of one question that keeps standing, it is read again once an hour at most, and
only when the session has stopped on something new since.

A dialog is known by its call, so the next one is another item, also in the very same words. The item
of a question in the text becomes the dialog's (its words, options and ready-made answers) only when
the dialog asks that one question and nothing else: in the same words but for case, spaces,
punctuation and markdown, or with the whole of the shorter question in the longer one, where that has
at least four telling words. In doubt they are two items. A dialog goes as soon as it is over, and
answering one does not hold back what the session asks next. Only the questions of a dialog that got an
answer count as answered: one you skipped stays open where the text asks it too, and so does an older
question in the text that the dialog didn't ask (where the machine's agent says when each message was written).

A message that leads straight into a dialog, with nothing between, is taken for that dialog's
question when each question in it is the same by the rule above, or asks only which, what, who, where,
when or how without a word of what it is about ("Which one do you prefer?", "What do you think?"), and
the message says nothing else, or the sentence right before it shares a telling word with the dialog's
question ("Two layouts are drawn. Which one do you prefer?" before "Which layout should I use?").
The same goes for a request with no word of what it is about ("I need your input on two points."),
and for one to pick just what the dialog asks about ("Please pick a layout.").
While the dialog is open, and once all of it was answered, such a message is not listed by
itself; an item that is listed already stays. Any other question in the text is an item of its own,
while the dialog is open and after it: only its own answer, your writing in the session or a look at
it closes it. So one question can be there twice, in two wordings. The dialog's item comes first, and
the assistant sends no answer to the other while a dialog is open there. Both found in one look are
one push, unless the dialog's item is closed by the time the other is listed.

Stopped (a crash, a restart) while an answer of the assistant's goes out, it can't tell whether that
arrived: it reads the question again after the start and holds it for you, and sends nothing for it.

An answer from an item goes only to the question it is for: when the session has said something else
since it was last looked at, or asks something newer, the answer is refused ("moved on") unless you
force it. With a dialog open, that is any answer but one to that dialog's own item. The session's
machine looks once more right before it hands the words over, each time it tries, and refuses the same
way when another dialog or a permission prompt is open by then; one with an older pooltime does not.

**A finished session that asks you something** is a question like any other, whatever its form: a
question in the last paragraph of its last message, also with a sentence after it ("Are these screens
good, so I can merge #12? If not, tell me what to change."), or a request to reply, choose, confirm,
approve, look or tell ("Reply "build it" for pictures 1 to 5."), or a plain statement that it needs
you ("I need a decision from you on the price.", "Your approval is needed before I merge.",
"Blocked: I can't continue without the staging URL."). A short paragraph or two may follow it. At
`shadow` and above the judge decides whether it needs you, once per question; at `watch` it is listed as it
is. `safe` answers one only on a standing rule. When the judge itself names no question in those words, nothing
goes into the session by itself at any level: no answer, and no request for what is missing. Not taken for a
question: one the session answers itself in the next sentence ("Is the build green? All 40 checks
passed."), one that is quoted or in a code block, a report that only sounds like a request ("The
change is live, ready for you to use."), and courtesies such as "let me know if you have
any questions". An offer at the very end ("Want me to ...?") stays an offer.

**What a view gets with an item** (`GET /fleet/v1/assistant` and `…/items/{id}`; the server says
`assistant_looks` in its `server_capabilities`), taken by code and not written by the judge, so it is
there before anything was read:

- `asked_at`: when the session wrote the message that asks (Unix ms). Left out when its machine does
  not say (an older agent); `created_at` is when it was listed.
- `looks`: what there is to look at, up to 24 `{"label", "target"}`: what the dialog (each question, its
  options, their descriptions and previews) and the message link to, in their order: `https://` addresses, a server of the session's own (`http://localhost:…`, or any other name of its machine for itself, read as a browser reads it: `0.0.0.0`, `[::1]`, `127.1`, `….localhost`),
  any file a link names, and the pictures, pages, `md` and `pdf` files written out as a path; then the
  issues and pull requests that the question, the brief, the answers and the message name: `owner/repo#12`,
  and `#12` where the text calls it an issue or a pull request, or the session worked with that number
  itself, and names no other project beside it ("infra #36" is nobody's). An issue of another tracker
  that the dialog names (`ABC-1710`; without a dialog, the text around the question) opens at the address that the
  session's messages or dialogs gave, or that you typed (not what you quote). Where two of those are of different workspaces
  (`https://linear.app/<workspace>/issue/`, `https://<host>/browse/`) both are there as far as there is room, the session's first, each a `maybe`, and
  the row says whose each is (`ABC-1710 (linear.app/acme)`). Where you [set the address of the project's tracker](#the-item-card),
  the issue opens there, and no other tracker page of it is listed. No address is ever guessed: without one an issue is only named,
  with `wont: "no address"`, where the judge names it. A label that looks like a file on
  a link to a web page says where that is (`notes.md (example.com)`). A relative path is from the folder the session worked in when it wrote it, its
  worktree for one that has its own; where the file isn't there but is in the checkout of that worktree, it is that one. It is one
  look, and `gone` where it is in neither, or where the session looked from another folder and nobody checked this one. The view's links
  go by the same folder (`asked.folder`); for an item without it, from an older agent, by the session's own and what was found. The same path in another repository is another look. One in the session's home starts with `~/`. A label that is or names an address
  gives way to the name of the host it opens, and a host in another alphabet is shown as it is looked up (`xn--…`). Kept as the other text is, so not for a profile without `store_text`
  once the server has restarted.

  Where the judge names something to look at first, or the question asks about something shown ("Are the
  seven drawings good?"), and none of these is that, code looks further, in the last 48 MB of the
  transcript, and takes only what the question says of it: a link of an earlier message where its label, file
  name or line shares a telling word with the question (two of them beyond an hour, up to a day), or the
  links of the last message within the hour that has any of the kind the question names; else files that the
  session's tools wrote or sent. Nothing else is taken: no link is better than another one. `maybe: true`
  says that the match is weak: only the kind fits and the question doesn't name it, one word of several
  fits, it is more than an hour old, or there are fewer than the question counts. Where nothing sure is found, what the
  question and its message link to is a `maybe` too, whatever it is called; the `ask` for the `link` is then offered,
  not suggested. What was found in an earlier message, or made before, has `at`, when
  it was written (Unix ms), and `from: "made"` for a file: one that `Write` or `Edit` wrote or a command's
  output names (`-o`, `>`, the target of `cp` and `mv`) and that is newer than that command, never one that
  was only read. A folder a message names stands for its `index.html`, or for the files in it. The judge
  never gives a target.

  The session's machine looks whether each file opens, by the rules it [opens files by](#files-from-remote-sessions),
  when the item is made: `wont` says why one doesn't (`gone`, `folder`, `big`, `refused`). It never
  goes into a folder that macOS guards (Desktop, Documents, Downloads, …), as that may ask someone who isn't
  there: such a file has `unchecked: true`, and is opened only when you do. An older agent says
  none of this; the messages since you last wrote are then all that is searched. With nothing to
  open of what the judge says to look at, the item's `ask` offers to ask the session for the `link` (a pull
  request counts only where it may be meant: it is not "the drawings"). A document that is
  not in the session's folder but on the repository's default branch is linked to on GitHub.
- `brief.job` and `brief.todo`: the question wants you to do something yourself (not only to tell something: "What is in the way?" is no job), and what exactly:
  up to 24 `{"do", "value", "open", "note", "from", "link"}`, `from` being `message` (the one that
  asks), `an earlier message`, `a later message` or what the message names (`issue #163`, `docs/ops/shop.md`), and `link` where that opens. `do` is the source's own line; where that is a name and a value (a row of a table, `Retention: 30 days`), code cuts `value` out of it
  (`do` ends in it). `open` says that it is not settled: that part is then its `note`, and `do` begins with
  "Not settled yet: ", for a view that doesn't know `open`. `brief.job_what` is
  the job in one clause, and left out where it has a value that the texts don't; `brief.job_where` the place
  (`label`, and a web `target`), both only as the texts have them.
  Only lines that the judge
  quoted are steps, in the order they stand in, each by its place: the same words may be there twice.
  `brief.passages` has where they stand, as written: `{"from", "link", "at", "of", "rest", "lines"}`, `at` being
  when another message than the asking one was written, `of` how many lines the passage has and `rest` how many
  more its text has. Each of `lines` is `{"n", "text", "deep", "step", "extra", "over", "after", "joined", "code"}`: `n` its place
  from 1 to `of` (one that isn't there was left out: 60 lines and 8 KB at most, the steps first), `text` with its
  markdown, `step` which of `todo` it is, `extra: true` a step for which `todo` has no room, `over: true` what says what the steps under it are (the line that leads
  the list in, a table's head, the item they are in), `after: true` the line right after the last step (the ones right before and after each step are there before any other), whatever it
  says (shown, dimmed, wherever that step is: it may turn the steps around), `joined: true` a further sentence of one paragraph, `code: true`
  no markdown. A line without `step` or `extra` is only there to read: a client never shows it as something to do, and
  one that shows fewer lines than `of` and `rest` together says so. `brief.also` names every other place that may have steps, whether it
  does or not: `{"label", "link", "at", "why", "other", "more"}`, `why` having what the judge didn't get of it
  (`unread`, `skipped`, `cut`, `section`, `comments`, `stranger`). In this order: what the message that asks names,
  what the passages name, what was not read or not all, and then, with `other: true`, earlier messages with a list.
  Issues, pull requests and documents that only the session's other messages name are one last entry (`7 named in its
  other messages`); `more` is how many an entry only counts. A job without steps only means that none were found: `ask` then offers
  to ask for the `steps`, and that is the suggestion only where there are no `passages` and `also` has nothing but those with `other`. Only you ask for a
  `link` or `steps`: the assistant doesn't by itself, at any level.
- `asked`: what was asked, as it was when the item was filed. It stays through newer messages and
  restarts, and in `handled`, as long as the question is the item's. `at` (Unix ms); `text`: the message
  that asks, or what the session wrote just before a dialog, as markdown (8 KB at most: a longer one is
  cut at its start, never the question); `dialog`: each question of an `AskUserQuestion` call with
  `header`, `question`, `multi_select` and `options` (`label`, `description`, `preview`), 2 KB at most
  each, 8 questions and 8 options at most (`more`: how many are left out). The lists have
  only the short parts (`short: true`: no `text`, descriptions or previews, and 200 characters of each
  question, header and label); `…/items/{id}` has it all. A label is sent as it stands: one with
  `cut: true` goes on, so never send that (a dialog with a label over 200 characters has no
  ready-made answers either, and a label with a masked part, `•••`, is none of them). For a question in
  text, `quote` is the question as it stands in `text`; when it was asked more than once, `first_at` and
  `times` say since when and how often, and `earlier` (`at`, `text`; 3 at most) what else it asked before.
- `since`: what the session did after it asked, where it went on: `messages` (with `at_least` when older ones
  are no longer read), `newest` (the first sentence of the last one) and `stopped_at`. `brief.since` is the
  judge's one line on it. Counted anew at each look at the session.
- `unread`: `{"why", "next_at", "final"}` while no judge has read it (and nothing at `watch`, where
  none does). On an item with a verdict it says that nobody could tell whether its question still
  stands after the session stopped on other words; the item keeps its own `reason` and brief. `next_at` (Unix ms) is left out where the time is not known; `final` means it is not
  tried again. `failures` counts failed reads, when there were any.

| `why` | What it is | Read again |
|---|---|---|
| `limit` | the day's `daily_judge_cap` is used up | when the day turns (00:00 UTC) |
| `allowance` | the assistant's share of the pool is used up | every 10 minutes, and as soon as it is back |
| `capacity` | the pool itself is nearly full | the same |
| `no_machine` | the session's machine is offline | when it is back |
| `timed_out` | the run took longer than `judge_timeout` | once, 5 minutes later |
| `failed` | the run failed or gave no verdict | once, 5 minutes later |
| `rules` | the profile's rules file can't be read | once, 5 minutes later |
| `agent` | the machine's pooltime is too old to judge | no |

Only what was seen before a machine went away is listed: a session that stops while its machine is
offline shows once that is back. The item's `reason` says the same in words ("couldn't judge: daily run cap reached").

#### The decision as a dialog

With `assistant_dialog` in `server_capabilities`, `brief.dialog` has the decision in the shape of Claude
Code's own question dialog, a question each:

```json
{"header": "Empty page", "question": "Which of these should the empty page open with?", "whose": "its_list",
 "options": [{"label": "A) the last five searches", "description": "It keeps them in the browser."},
             {"label": "B) the best sellers"}],
 "pick": [1], "basis": "answer", "why": "You wanted the best sellers first on the home page too."}
```

| `whose` | The question | Its options |
|---|---|---|
| `its` | the session's open dialog, word for word | the same |
| `its_list` | a whole sentence of the session's, word for word | its list: every item, whole and in its order; what an item goes on with is in `description` |
| `my_options` | a sentence of the session's, word for word | the assistant's |
| `my_wording` | the assistant's: the session's can't be read alone | the assistant's |
| `nothing_asked` | the assistant's: the session asked nothing, not even for something to be done | the assistant's |

The server compares the words with what the session wrote and goes by that, not by what the judge claims. An open dialog is never the judge's to word: only the picks are, and those only while the options
are the ones it read.

- `pick`: the options (from 0) the assistant would take, several only with `multi_select`; `basis`: what that
  rests on, `rule`, `answer` (of yours, or your own words) or `guess`; `why`: one sentence, also on why there is
  no pick. A pick that names no option is dropped. What the session itself recommends is no basis
  ("It recommends 1; I have nothing of yours on this.").
- `lasting`: an answer does something that can't simply be taken back. It has a pick only from a rule, or from
  your own words on this very thing (a merge also from your answer to a like one), and a view shows that without
  choosing it for you. The words of the question, the options and their descriptions decide, by what they do, as well as
  the judge: "Post it to the channel" or "Drop the old column" lasts, a word that is only the topic ("What colour
  for the price?", "Shows an error message") doesn't. What the assistant would send is held on either. No option of such a question is ever a guess, not even the harmless one; where the judge says it can't be undone and not of which question, all
  of them last. `why` names an act only where the sentence that asks, the header or an option does: where only
  what leads up to the question names one ("nothing is deployed yet"), there is no pick either, and the judge's reason stays. A sentence that says nothing by
  itself ("Shall I go ahead?") is about what stands before it, and `why` is, too. Your own words count only where code found them in the session, typed by you.
- With `look_first`, a question that asks for a sign-off has no pick. Others keep theirs; a view chooses none
  before you opened something.
- On a job, an option `means` `done` or `later`, and `done` is never picked. Where nothing says the steps and
  the session can be asked, the last option is the assistant's own (`means: "ask"`): it is no answer (the
  answer route refuses it) but the `ask` route.
- It is left out where no judge read a question in text, for a permission prompt, and by an older server or agent.
  A dialog the session opened is never taken for a permission prompt, whatever its options are called ("Approve",
  "Reject"): it is read and shown like any other. The assistant still never answers one that asks for approval.
  `needs`, `parts`, `suggested_answers` and `recommend_*` still say the same as far as they can; `needs` and the
  `ask` of a part are the sentence that asks, where a question is longer than 160 characters. Several
  picks to one question are only in `dialog`.
- It stays on an answered item, with `answers` (also for what the assistant sent) saying what was answered.

`POST …/items/{id}/looked` says that you opened something of what there is to look at (`looked_at`), or with
`{"job": true}` that you saw what a job asks of you (`job_seen_at`). The first time counts, for every view.

**A job you put off.** An answer to a job that says it is not done yet (an option that `means` `later`, or words
such as "Later" and "Not yet") goes to the session and closes the item, which is then listed under `jobs` with
`later` (`at`, `text`) and waits on nobody. The `answer` route takes another answer to it: a bare "later" again,
with nothing else said, is only noted (`sent_as: "kept"`). Anything else goes to the session, with
`You asked: "…"` in front where those are its words, else with what the job is, and takes the job off unless it
puts it off once more. That is refused with `409` while a dialog or permission prompt is open there
(`code: "dialog"`), and where nothing says any more what the job was. `dismiss` takes it off too, and so does
the session when it asks for the same job again: the same `job_what`, the same question about it in other words ("Set the data form", "Fill in the
store's data form"), or, where one of the two has no `job_what`, the same question in the same message. In doubt
both stay ("Is it done?" fits any job).

**Answered in the session.** When an item closed because you wrote to its session yourself, or answered its dialog
there, it is listed under `answered` with `answered` (`at`, and the start of your `text`); never with what
pooltime or the assistant sent there. It needs an agent that says `judge_dialog`. The server knows its own by the
lines it delivered: the agent gives those of your message as hashes under a salt that the server makes for that one
question, so no view, log or file has a hash that a short line could be guessed from.

`POST /fleet/v1/assistant/items/{id}/answer` takes `images` beside `text`, as
`POST /fleet/v1/sessions/{id}/reply` does and within the same limits (`assistant_images` in
`server_capabilities`). An item is answered once: a repeated request is refused with `409` and sends
nothing. A `409` with `code: "moved_on"` sent nothing either and leaves the item open; `"force": true` sends it
anyway. It is not refused where all that happened since the question is what pooltime sent there for the session's other
items, and what it said on that; it is when you wrote there yourself, the session asks something new, or a dialog or
permission prompt is open.

Unless the question is still the last the session said, your words go with it in front, forced or not:
`You asked: "…"`, or `About what you asked of me before (…):` where those aren't its own words. The response then has
that line as `in_front`; `owner_text` stays your words alone. The assistant's own replies are never sent to a session
that went on.

A `502` with
`code: "queued"` ("the reply is queued ...") means that the session's machine has the words and could
not start the session: they go when it next starts, and the item is answered (`queued: true`), so do not
send them again. Moving such a session does not take the waiting words along unless it is asked to wrap up
first. With a dialog open, `text` becomes the answer to its first question, whatever it says, and the
dialog closes with the others unanswered. So for one question send the option's label, several labels
with `, ` between them, your own words, or both in one text; for several questions send one text with a
line to each (`Header: answer`), or [answer each question by itself](#each-question-of-a-dialog-its-own-answer).

**To check** lists what is for when you have a minute: loose ends that ask nothing (a finished
session with a PR up for review), guesses an earlier version sent that you have not kept yet, and any
other open item of a session that has more than one (the one in Needs you is a held item before
a would-hold before a would-reply, the newest of its kind). Loose ends whose text does ask you something
still need you. Nothing in To check pushes a notification.

### Figures and suggestions

Each project's track record is counted per profile, over the last 14 days but only since the
project's level was last set (figures from another level never argue for this one; changing only
the care keeps them):

- **Shadow**: whether each "I'd say ..." matched what you then said. It is compared
  when you answer from the item (`enter`/`r` in the view) and also when you reply to the
  session any other way through the fleet (the session view's reply, the phone app) while the
  session still stands at that stall: the same compare, on the session's own machine and
  profile, within the budget; for a profile that keeps no text, the text is used in memory
  only. You can also mark a shadow reply right or wrong yourself with `k` / `w` (no model
  run); a compare never overrides your own mark. A compare also says what kind of decision
  your answer made; a newer agent always says it.
- **Sent** (at `safe` and `autopilot`): **kept** only when you confirm it (`k`), **undone**
  (`u`), **marked wrong** (`w`), or else **unreviewed**. Leaving a reply alone no longer counts
  as keeping it.

What the Assistant mode suggests:

| From | To | When |
|---|---|---|
| `shadow` | `safe` | at least 15 shadow replies that `safe` itself would have sent (at the project's care, keyword screen included), at least 90 % of them matched by an answer known not to be an always-ask type (money, going public, contacting people, ...), none at all (matched or not) where your answer was of an always-ask type, and nothing undone or marked wrong |
| `safe` | `autopilot` | at least 15 sent replies you kept, and nothing undone or marked wrong; unreviewed replies never count |
| `safe` / `autopilot` | one level down | any reply undone or marked wrong |

A suggestion is logged in the activity feed once. `x` on its project dismisses it (or `POST
/fleet/v1/assistant/projects/suggestion/dismiss`): it is shown and logged again only when its
figures change materially (15 more decisions for a raise, one more undo or wrong reply for a
lowering).

### Profiles are separate tenants

Each Claude Code profile is treated on its own. Judge runs happen in the session's own profile, with only that
profile's memory and rules; rules, budget, items, activity and figures are kept per profile, and a decision
never reads another profile's data. A project's summary is of one profile too: a project of the same name in
two profiles has two, each written in its own profile. A work profile runs on its own account, not the pool.

| Key (`[fleet.assistant.profiles.NAME]`) | Default | Meaning |
|---|---|---|
| `max_level` | `"autopilot"` for the pooled profile (and an older agent that reports none), `"off"` for every other profile | the highest level any project or session of the profile may have |
| `default_level` | the top-level `default_level` | level of the profile's projects and sessions without a setting |
| `default_care` | the top-level `default_care` | likewise for care |
| `store_text` | `true` for the pooled profile, `false` for every other profile | keep session-derived text in `fleet.db`. Off: it holds none for the profile |
| `daily_judge_cap` | the top-level `daily_judge_cap` | judge and compare runs per day for the profile |
| `daily_summary_cap` | the top-level `daily_summary_cap` | project summaries per day for the profile |
| `routine_model` | the top-level `routine_model` | model for routine stalls in the profile |

So a profile that does not use the pool stays at `off` until its `max_level` is raised here, and keeps no
session text unless `store_text = true`.

**What a run may read.** A judge run can only read: files in its own work folder, the session's folder, and
that session's project folder in the profile (its transcript and memory). Compare and summary runs have no
tools at all. Every run starts Claude Code with `--restricted`, which refuses a path outside those folders
even when your settings allow `Read` everywhere, and loads neither your nor the project's settings files,
and not your own `CLAUDE.md`. No hook of yours runs. From the profile's `settings.json` the agent passes on
only `env`, what picks the model and the sign-in, `cleanupPeriodDays`, and your `permissions.deny` and `permissions.ask` rules, so what you deny
stays denied inside those folders too. With a `settings.json` it can't make sense of, or a Claude Code too old
for `--restricted` (tested with 2.1.355), the run fails and the stall is held for you with "couldn't judge".
A profile folder whose path has a `..`, a `[` or a backslash fails it too when a rule starts with a single `/`
(`Read(/x)`, a path beside the settings file): name the folder by a plain path. What is passed on, other than
`env` without its `PATH`, is in the run's arguments, which other users of the machine can see in its process
list: the rules, and commands such as `apiKeyHelper`, so keep keys out of those commands themselves.
An organization's managed settings are not yours to leave out: they, their hooks included, may still apply.

When the agent's `claude` command is a wrapper (a program by another name, or `env` with options such as
`-u NAME`), runs work only with its folder named by `pooltime agent set --claude-config-dir DIR`, and only when
the script keeps the `CLAUDE_CONFIG_DIR` it is given (each run checks this for any script, one named `claude`
too): otherwise a run could sign in as one profile with the rules of another. The rest of the agent needs
neither. `pooltime agent doctor` names each profile where no run can work for such a reason, or for its
`settings.json`.

### What the config does not hold

The config only sets defaults and per-profile policy. The level and care of an individual project or session
are set from the view (`l` on a project, `L` on a session, `c` for care) or the `pooltime view` command
line, stored on the fleet server and logged in the activity feed (`GET /fleet/v1/assistant/activity`).

### In `pooltime view`

With the assistant on, the session list gains a few quiet touches: the header's counts end with
"· 3 need you · 7 handled since 23:40 · ctrl+n" (each part only when there is something; the count in
amber, "· paused" in amber while paused), a session the assistant is judging says "answering…" ("answered
2m ago · …" before its summary for ten minutes after it replied), a session with an item waiting on you
that the list doesn't show under Needs input says "needs you: …" in amber, and a session at `shadow` or
above shows its level at the right edge (left out for the frame when it would cut what a session needing
input asks). With it off, the view looks and behaves as before.

`ctrl+n` opens the **Assistant** mode from any list mode (only when the server runs the assistant), and
`ctrl+n`, `esc` or `ctrl+s` there goes back to the list mode it was opened from; `ctrl+s` cycles only the
list modes. It goes one step in at a time: the projects, a project's page, an item's card, the session.
`→` goes in, `←` comes back.

**The first screen lists projects**, one line each. Under "Needs you" are the ones with something for
you to decide or to do: how many decisions (in amber), how many sessions have a flag up (`3 to do`), how many have an answer ready to agree with, how many
only a guess (`· 2 guesses`, never counted as ready; several questions of which one has an answer ready count
as one, and their own line says `2 questions · 1 ready`), how many need nothing (`· 1 to leave`, not counted as decisions), how many wait for a session that was [asked first](#asking-the-session-first) (`· 1 asked`, neither), how many open pull requests fail their checks (`1 PR failing`, in red; drafts don't count), what is to check, its sessions, its level (with the care when it isn't `normal`, and "move to autopilot?" when
the figures argue for it) and the longest wait. A project with one decision names its always-ask risk
in red instead ("deletes data", "spends money", "goes public", "contacts someone", "physical step",
"secrets", "risky deploy"; a [job](#the-question-dialog) that is only physical has none). Under "Nothing needs you" are the rest, with what they are doing. Under
the cursor's project are its first three decisions, one to a line, each with what the assistant would
say to it (in amber `your words, not sent` where an answer of yours waits), and how many more there are. On a
screen of under 30 rows it is one line: the first
decision and what the assistant would do, then the topics of the next ones while they fit.
Sessions started with no project (`@home`) are listed together as `No project`, last
among their like. Each has a level of its own (`per session`): `l` does nothing there; on its page
`L` sets the level and `c` the care of the session under the cursor, and `Other sessions` lists
those that ask nothing. From 158 columns the right side lists the decisions instead:

```
 Assistant · 5 decisions in 2 projects                                  budget 4% of 15% this week

 Needs you                                                       sessions          level      wait
❯ acme/shop-app             4 decisions · 2 answers ready        12, 5 working     safe         3h
    Two texts need your pick, the flag rollout a start and the refunds a rule.
    Empty-cart copy               I'd say "Keep the short one"
    Flag rollout                  I'd say "Start at 5%"
    Coupon stacking               guess "One coupon per order"
    1 more

  acme/homelab              1 decision · physical step           1, none working   shadow       9h
    The new switch is in place. It needs a restart at the console.

 Nothing needs you
  acme/analytics            4 working                            4, 4 working      safe

 Since 13:46 I answered 3 for you
```

The last line is there when I answered any.

The order is most decisions first, then the longest wait. It is worked out when you come to the
screen and holds while you are on it. When there are more projects than rows it scrolls (`↓ 3 more
need you`). With several profiles shown, each has its own block with its own counts and budget: a
project of the same name in two profiles is two lines, and nothing is added up across them. Under 100
columns only the name, the count and the wait show.

| Key | Does |
|---|---|
| `enter`, `→`, a click | open the project's page |
| `l` / `c` | set the project's level / care, from a picker in the footer: `shop-app level: off · watch · [shadow] · safe · autopilot`, `←`/`→` choose, `enter` sets, `esc` cancels; nothing is sent before `enter`. A second footer line says what the level under the cursor does, what is set now and the project's figures so far. It opens on the level you stored, and levels above the profile's cap show dim with "(capped)" and can't be picked. While it is being stored the project's line shows `watch → shadow…`, and once stored the footer says what changed until the next key: "homelab is now at shadow (was watch). I'll look again at the 2 already listed, unless one is busy or yours." when the level went up to one that judges (counting items filed below `safe`, in sessions that are online and have no level of their own), else "It applies to what comes next"; outside the mode the status line says it, and a newer status line replaces it. The items keep the old level until the server stored the new one |
| `x` | dismiss the project's level suggestion |
| `p` / `P` | switch the profile / pause or resume the assistant (nothing is sent while paused, and everything runs at `shadow`) |
| `?` | the keys |
| `/` | nothing to write on here: the footer says where it works, and what you type on is no command until `enter`, `esc` or an arrow |
| `esc` | close the help, else leave the mode |

**A project's page** has every decision of every session in it, so you can settle them all without
opening a session:

```
 acme/shop-app · 4 decisions · 2 answers ready          12 sessions, 5 working · safe · oldest 3h
 ────────────────────────────────────────────────────────────────────────────────────────────────
 Overall   Empty-cart copy and flag rollout wait on you, and 2 more. Checkout is built.
 Moving    The address step merged. The payment step (#91) is on CI.

 Decisions                                                   enter sends · u undoes it within 5s
❯ Empty-cart copy                                                              checkout-copy · 2h
    It asks    Both drafts passed review and are in PR #88.

    Ask · Copy · its question, my options

    Which line should the empty cart show?
    ❯ ✦ 1. Keep the short one
           "Your cart is empty." It fits every language.
        2. Use the friendly one
           Two lines on a phone.
        3. Type something else
    ✦ I'd say · You chose the short one on the wishlist page too.

    enter to submit · 1-3 to pick · space to add a note

  Coupon stacking                                                                    coupons · 1h
    Decide whether two coupons stack.                              guess "One coupon per order"

 ────────────────────────────────────────────────────────────────────────────────────────────────
❯ / to start new work in acme/shop-app
```

At the top is [where the project stands](#where-each-project-stands), or without that its sessions and open
pull requests (`Sessions  12: 4 wait on you · 5 working · 3 done`, `Open  #88 open, checks passed`).

A decision is called by its topic when the judge wrote one, else by the first clause of what it needs
of you (all of it up to 48 characters). It has the same name open or not; on a line that is not open the rest of
that sentence follows in grey, where all of it fits. A topic has up to 60 characters and is cut only where its row is
full: the name of the session goes first.

The decision under the cursor is open: what the session said, and [the question dialog](#the-question-dialog); one that has
no dialog (a permission prompt, a nudge, anything from an older fleet server) shows the card's brief (below) and its answers, each in full. Once `enter` would send, a line under its answers says
[what that does](#what-sending-does) (`enter merges #12`). On an answered line the cursor shows
the whole reply, an answer to a line. The others are two
lines each, or one where the judge wrote no topic: the second would say the first again. When not all of them fit, room goes in this order: the blank lines between the closed
decisions, those around the open one, the one inside it, the closed ones' second line, then of the
open one the facts after the second (`+2 more`), why, and the other facts (`+4 facts, 1 blocked`). What a decision is called,
what it needs and its answers never go. Under 100 columns closed decisions are one line from the start
and the project's own two lines go first. After that the page scrolls (`Decisions · 3 of 12`). An
answer ready to agree with comes first, then those with a guess, then the rest, and last what is to be
left alone, each by the longest wait; the order holds while the page is
open, and what arrives meanwhile goes last (`· 1 new`). Above them, under `To do`, is a line for each
session of the project that has a flag up, with what it needs you to do. They take half of the screen at most, and one
line in all on a very short one while the cursor is on something else. Below them are the project's other sections:
Your jobs (what you put off), Working, Other sessions, To check and Answered for you. They are folded, and open on a page with nothing
to decide. The [sessions](#the-sessions-of-a-project) of a folded one are named on its line. From 158 columns the right side shows
what the open decision's session said and its recent lines (and, on the first screen, the decisions of
the project under the cursor).

| Key | Does |
|---|---|
| `↑` `↓`, the wheel, a click | move between the to-dos, the decisions and the sections; a click never agrees, picks or sends |
| `tab` | agree: the suggested answer, or [asking the session first](#asking-the-session-first), is picked; any other suggested action is done at once. It never sends |
| `1`-`9` | pick that answer; of several questions, answer the marked one |
| `backspace` | of several questions, back to the one before |
| `space`, `r` | write your own words at what the cursor is on: a question (a note, where an option is picked), an answered decision (more for its session), a to-do (to its session) or a session |
| `ctrl+v` | put the image on the clipboard in what you write |
| `/` | write on the line at the bottom: new work in this project (below) |
| `enter` | send what is given (see below). With nothing given it does nothing; with nothing left to decide, and once no answer is held, it opens the next project of the profile (a dismissed to-do goes then) |
| `u` | take back the newest of what is held, an answer or a dismissed to-do; else bring back what `x` took off the list, the latest first; else undo a reply the assistant sent |
| `→` | the item's card; on a session's row or a to-do, the session; on a section, open or close it; on `14 older ▸`, show them |
| `o` | open the session |
| `b` | open the pull request the footer names in the browser: the one the brief mentions, else the newest open one, else the newest draft; only a plain web link (`https://` or `http://`, the session list's rule) is opened |
| `v` | open what the decision has to look at (its `Look at` row), else its pull request |
| `x` | take the decision off the list (`u` brings it back, unless the session has an open stall item, held or a shadow reply waiting, or a newer item by then). On a to-do: dismiss it, held for 5 seconds like an answer (`dismissed · sends in 3s · u take it back`) |
| `t` | take the session over, or hand it back |
| `k` / `w` | a reply it sent, or would have sent, was right / was wrong (with an optional note). Only kept replies count toward `autopilot` |
| `l` / `L` / `c` | the project's level / this session's own level / the project's care |
| `ctrl+c` | clear the answer to one question: the words being typed, else the marked question's, else the last one given (`ctrl+y` while writing puts the words back); with nothing given, press twice to quit |
| `←`, `esc` | back to the projects (`esc` first stops writing, then takes the ticks off: `esc clear ticks` where words stay) |

#### The question dialog

A decision looks and works like Claude Code's own question dialog, filled in by the assistant. `✦`, on a colour of
its own with the option in bold, marks what the assistant would answer. It stays there when you pick something else,
and is never on what only the session recommends (`(Recommended)`). The title says whose words you read: `its question,
my options`, `my wording of its question`, `it asked nothing; my question and options`. The row under the options says
why: `✦ I'd say`, `✦ My guess`, `No pick` or `Not read`.

- **A question is shown as it was written**, in its order: what leads up to it under `It asks`, the sentence that asks
  in white, and what follows it (a condition, a command) in grey straight below. Over 160 characters, or on several
  lines, that is the last sentence that ends in a question mark; not one in quotes or in code, and one of a list only
  where no other asks. Where none does, or two sentences or more follow it, all of it is the question. Of a message in
  prose what stands around the question is shown the same way.
- **What has no room gives way** in this order: the options' own words to a row each, then what leads up to the question,
  from its start (its last two rows stay), then the options' own words, and last what follows the question. What is
  missing is said where it stood: `… 8 lines before this`, `… goes on: 3 more lines`.
- **What was not all on screen is read before it goes.** Where something of the question itself, or of what follows it,
  is missing, `enter` sends nothing: it opens the card there (`enter for all of its question`), and each further one goes
  on by a screen, whose first row was the last one before (`enter to read on`). At the end it goes to the options, and
  from there it sends. With several questions that holds for each: `enter` goes from `Submit` to the first one that was
  not read, on through it, and back. The window is too small only where a row of the question, what is picked and what
  `enter` does have no room together.
- What a session wrote before it opened a dialog is mostly where it stands, so only the card has that (`→ all 8 lines`).
- **An address always shows whole.** A path does where its row has the room; else its middle gives way
  (`config/…/settings.toml`), never its first folder or its name, and its link opens the whole. Two that would read
  the same are both whole, and so is one that changed since you looked. What is sent is the text as the session wrote it.
- **`enter` sends what the pointer (`❯`) is on**, and the row above the footer says so. The pointer starts on the
  assistant's pick when that rests on a rule or an answer of yours. A guess and an answer that does something lasting
  are only marked: `tab` or the number picks it, then `enter` sends. With something to look at first, a job, or a
  question that was not read, there is no pick.
- `↑` `↓` move the pointer and at the ends leave the decision; `1`-`9` pick; none of them ever sends. `tab` goes back to the
  assistant's pick, `esc` to how the decision opened. The words you wrote stay.
- **An answer goes only as the last screen showed it.** Every key that sends one (`enter`, `y` at `Send anyway?`) passes
  the same check: the question, what is picked, your words, note and images, and the row that says what lasts were all on
  the last screen drawn. Else nothing goes, what was missing comes in sight, and it says `look again`. A window too small
  for all of it says so while it is.
- The session's message comes a moment after the decision (`reading its message…`): no answer goes before it is here, or
  before it says `couldn't read its message`.
- When the session's message, the question, an option or what it says, their order, the pick, or whether an answer lasts
  changed since the decision was in front of you, the first `enter` says `what it asks changed: look again` and sends
  nothing. Another reason for a pick is no change.
- **Your own words** go on the last row, `Type something else`: its number, or `space` with nothing picked, writes there.
  `space` on an option adds a note to it (`Note: …`), and `backspace` at its start makes it your own answer. Picking an
  option after you wrote your own words makes them its note, as in Claude Code. `r` is `space`. On an option other letters
  are commands, never an answer.
- **On the text field you just type.** Where the pointer is on that last row, and a question without options opens there,
  the first key is the first of the answer, whatever it does elsewhere (`o`, `x`, `u`, `?`), and so is a digit: `30 days`
  picks nothing. The hint says `type your answer · ↑ for the options`, and numbers pick there; without options it says
  `esc for other keys`: after `esc` letters are commands again, digits never are. In an empty field the arrows and `tab` do
  what they do elsewhere.
- **A letter meant for what is gone does nothing.** When a question closes by itself, or changes so that the text field is
  not where you are any more, while you are about to type, letters, digits, `space` and `enter` do nothing until you pause for
  700 ms, and for 1.5 seconds at the least (`it changed: letters wait until you pause`, `that question closed: …`). A paste, an
  arrow, `tab` or `esc` ends that. Once you write no letter is dropped: a change shows, and the next `enter` is only a look. After `Send anyway?` the `y` or `n` that answered it does nothing while it is held. Where the
  terminal doesn't tell a held key from another press, the same letter waits for 0.6 seconds.
- **Words are never lost, nor sent with something else.** When the question they were for is another now, a row says
  `1 kept, not sent: "…"`: `space`, then `ctrl+y`, puts them in, `ctrl+c` clears them. Asking the session first takes no
  words: yours stay here. Those of a decision that closed stay on its row, beside an answer that came back, and are in its
  dialog again when it is asked again. Such a decision still has what it asked and its options, without numbers, with
  `✔` at what you gave.
- **Pick any**: `space` or a number ticks a box. The row under them says what you changed (`You left out 1 and added 3.`).
- **Several questions** are tabs, `Ask  Guests ✔   Extras   Submit`: `←` `→` switch, and an answer goes on to the next
  question without one. `tab` fills in the assistant's answers where you gave none. `Submit` lists every question, whole
  where it has up to 3 rows with what follows it and there is room for them, and its answer with why, and which are yours, and is
  the only tab `enter` sends from: elsewhere it goes there once each question has one. A question that is cut there (`…`)
  and was not read on its own tab is read first: `enter` goes to it, on the card. Without [a hook that waits](#each-question-of-a-dialog-its-own-answer) they go as
  one message, and `Submit` says so.
- `enter` does nothing for 600 ms after the cursor came to a decision by itself (`enter in a moment`).

**A job for you** has its steps above the question: what to set, where, each value as the session or its issue has it,
and `not settled` for what is still open.

```
    Your job   Set these 3 values, from #52
    Where      Store console › Data safety
                 Field           Answer
               ▸ Email address   Collected
               ▸ Payment card    Not collected
               ▸ Advertising ID  not settled · #52 waits for marketing's answer
                 The rest of the form stays as it is.
               → 13 of 19 lines as written · Also see: #57 (not looked at)
```

- `▸` marks a step, and nothing else has it. Dimmed around them are the line that leads them in and, wherever the steps
  are from, the one right before and the one right after each step, which may turn it around; more between two steps is
  `… 3 lines left out here`, which also stands in the place of a line that had no room in what was kept. Where a list is cut
  for room, the last steps go before such a line does. `→ 13 of 19 lines as written`: the card has that much of the text, its other
  lines dimmed, and says what is left out (`… 2 lines left out here`, `+6 lines around this, not shown`). There an
  unsettled step says `not settled` before its own words.
- Steps that stand in the message that asks are marked in it on the card, and `Your job` says `as marked above`. Lines are
  counted as written, each sentence as one, without blank ones, the marks around code and the rule under a table's head.
- A job says `a job for you`; that a step is physical is no other mark on it.
- A message that asks and has the steps in it is there once: the steps, with up to three more lines before what leads them
  in. Else what it asks stays above the job, one line at least, unless fewer than three steps would fit under it. A
  table's head goes first where it only names its columns (`Do not set` stays).
- `Also see` names the other places that may have steps, as in the `Steps` row of [the card](#the-item-card).
- Steps that don't fit beside the question are a tab of their own (`Ask  Job   Data form`), shown first: there `→` is the
  question, and again `→` the card. A list longer than the screen scrolls and says what is under it (`↓ 14 more
  steps`), with `Also see` in sight. Steps over the 24th are on the card alone (`+2 more steps on the card`). A card too small for all of it opens on the job: the session's message is above.
- When a step changes, what the job is, where it is, what leads the steps in, a heading over them, or a line between or
  right beside them, the first `enter` says `look again`.
- `I found no steps` only means that: there may be some. To ask the session is then an option, and the pick only where
  the question points to no other place; `enter` sends that and the job stays here.

"Done" is never picked for you. "Later" puts the job under `Your jobs`, where only `Is it done now?` is left to answer.

**A question nobody read** (at `watch`, or while a read waits) is a dialog too, with the session's own list, "Yes, go ahead" and "No,
leave it" for an offer, or only your own words, and says why there is no pick.

**Answered for you** lists what the assistant sent by itself: each question with its answer, and what that rests on.

**Images.** `ctrl+v`, or an image file dropped on the terminal, puts `[Image #1]` in what you write: your own words, a
note, words to a session, the line of a project. With nothing being written it starts that. A picked option alone
carries none. The image goes with the words that name it: 25 MB at most, and for an answer the server needs
`assistant_images`. One that can't be read stops the answer, and your words are back (`not sent: image 1 can't be
read`). Quitting prints where the images of words that were not sent are.

**Completions.** `@` lists the files of the session you write to and a leading `/` its skills and commands; on a project's
line they are machines, and the skills and commands there. The list opens under the row you write on (over the line) and moves nothing. `tab` or
`enter` takes the pick, `esc` closes the list. A second `enter` within 150 ms sends nothing. On the line a task that starts
with just the name of a skill offers that skill: `ship` becomes `/ship`.

#### Answers without a dialog

**Answering in place.** What you give shows at its question, and only there. A tick (`✓`) takes the place of the
number of the answer you picked. `space` opens a line under the question, and what you type on it is the answer:

```
    I'd say    1  Keep the short one                                                    tab agree
               2  Use the friendly one
    You say    short, but with a full stop
```

While you write, every key is text: the arrows, `shift+enter` for a new line, a paste with its lines, and the
completions of the session list's reply (`@file`, a leading `/command`). `esc` stops writing and keeps the words as the
answer, `ctrl+c` clears them. `enter` on an empty line only closes it, and the footer says so: an answer you
had ticked shows again, and the next `enter` sends it. Your words go out as you
typed them, and while a question has them none of its answers is
ticked. More than 8 rows of them scroll (`↑ 3 lines`).

The line you write on is yours: nothing that arrives closes it, moves the cursor off it or makes a key mean something
else. When its question goes, it stays open on the same words, marked `that question is gone, not sent`, and `enter`
sends nothing. When what is asked changes while you answer, the decision's title says `what it asks changed`, and
`enter` does nothing for 400 ms.

What you gave and did not send stays with its decision when you move on, leave the page or the mode, or when the
lists change (`2 answers, not sent`, `your words, not sent`; one that was sent and did not arrive says `2 answers came
back`, or why). Ticks go when the decision closes or its question reads otherwise, your words never do;
quitting prints them. `esc` on words that are not sent says so, and a second one leaves the page with the words kept.

**New work.** The line at the bottom of a project's page (and of its cards) belongs to that project. `/` writes on it, and
`enter` starts a new session there with the words as its task, in the page's profile, on the machine an
`@machine` names, `ctrl+o` chose or the fleet picks. The footer says so before (`enter start a new session in
acme/shop-app, on any machine`; in less room `enter start in acme/shop-app, any machine`, then without the machine, and
`esc back` always stays), and `started in acme/shop-app, on mini-1 · under Working` after; with several profiles
on screen both name the page's (`acme/shop-app (Personal)`). Any other `@word` is part of
the task, so the line never starts work in another project, and where the profile can't be honoured it starts nothing. The words
stay on their project's line until they are started, and come back to it when the start fails. A page of sessions with no
project has no line.

**Sending.** `enter`, on the page or on the card, closes the decision to one line and moves on to the next, and the
answer is held for 5 seconds: `you said "Keep the short one" · sends in 4s · u take it back`. `u` in that time
(`u undo` under 100 columns) sends nothing and puts every answer back at its question. Then the line reads `sending…`,
and `sent 13:53`
only once the server has confirmed it.

An answer to a session that went on since it asked goes with its question in front (`You asked: "…"`). As only the server
knows, the held line of one that did something since, or that goes past a refusal, says `with its question`. Once it went, the
line has what was in front of your words, in grey (`you said "You asked: "Turn it off?" No, leave it"`). Where that doesn't fit it has
only your words, and the rest is under it while the cursor is there.

#### What sending does

`enter` sends without asking. What the answer does is said before, on a line under the answers (in a dialog in place of the keys: `enter merges
#12 · 5 seconds to take it back with u`), from the moment `enter` would send it, and again on its held line for the 5 seconds in which `u` takes it back:

```
    I'd say    ✓  Merge it
               2  Not yet
    enter      merges #12

  Merge #12               you said "Merge it" · merges #12 · sends in 5s · u take it back
```

The line is there for the suggested reply (`tab`), an answer picked by its number and a reply built from several
questions, when what is asked or the answer names an act that can't be taken back, a sign-off or a word of the keyword
screen, or the judge said that it can't be undone. It is amber for what the answer does for sure (`merges #12`,
`signs off "Mock v2"`, `can't be undone: deletes "Old backups"`) and grey where an act is only named: `mentions a
merge` by the answer or your own words, `its question mentions a merge` by what is asked. The same act counts once, by its
more exact name (`dropping a table`, not also `a drop`); the two weightiest are named, then how many more (`+1`). A number is
named only when it is one of the session's open pull requests or is written `PR #12`: any other may be an issue's, and the
line just says `merges`.
Where the judge marked the decision with a risk (deletes data, spends money, goes public, contacts someone, a risky
deploy, secrets, a physical step), the line always says so, whatever you ticked: `this decision is marked "deletes
data"`, or beside other acts `merges #12 · marked "deletes data"`. It goes without only where the decision asks one
thing, and the answer is named as doing that same act and no more (`deletes "Old backups"`). "Keep them" has it too: the line never says that something will not happen, as a
"No" may be what lets it. Where a question has an answer that lasts and the act has no name here, it says `does something
that lasts` for the assistant's pick and `may do something that lasts` for another. An act that is only told on the
way to a long question ("none of them is deployed yet, … Which goes first?") is no more than mentioned; `can't be undone` takes
one that is named in the sentence that asks, in the question's header or in the answer. A decision that can't be undone, with no act named, is `marked "can't be undone"` the same way.
Where there is little room a mark is `deletes data?`. Words you type yourself have none. With nothing ticked, nothing marks
a decision that would have one. The line never gives way to make room (why does, first) and stays in sight when the
answers are longer than the screen, on the page and on the card.

A held line always has the act, how long is left and `u`. In less room your words go first, then the act's name is cut.
The footer says it too, in amber and with the time left, since the line may be out of sight in a long list: `u take back:
merges #12 · 5s`, your answer where it does nothing of note (`u take back: "West" · 5s`), or the to-do you dismissed
(`u take back: dismisses "Plug in your iPhone" · 5s`). While you write, or a picker
is open, `u` is a letter or does something else: the held line says `esc, then u takes it back` where it has the room.

`Send anyway?` is the only question left, for an answer the server refused since the session has moved on or could not be
checked. It is the last line of the decision, right under the answers as they go out, and no other key acts while it
asks. It doesn't come where only your answers to the session's other items went there in between. Answers longer than the screen show from their first line under the decision's title, `↑` `↓` scroll them, and the
question stays in sight. The rows around them say how much is cut (`↑ 9 lines`, `↓ 6 more lines`). Only lines you typed
are ever cut when it comes: what is ticked further on, and a question that goes without an answer, stay above it.
It is asked on the page, also when `enter` was pressed on the card. `n` or `esc`
goes back to the answers as they were (`nothing sent`).

**No key sends more than one answer**, and none agrees to more than one. After the cursor moved on by
itself, a key meant for the decision before never acts on the next. After your own answer or `x`,
the keys that act at once (`t` `l` `L` `c` `x` `k` `b`, and `u` on a reply the
assistant sent) are ignored for 600 ms, and `tab` and `enter` for 150 ms: `tab` and
`enter` in turn answer one decision after another without a wait, and `enter` alone does nothing there. What you gave earlier at a decision the
cursor comes to by itself is grey (`Not sent`) until `tab` takes it up
(`tab your answers again`). While an answer is held, `enter` never opens the next project, so it can't cut the 5
seconds short. When the page changed under you instead (the row was answered
elsewhere), `tab` and `enter` are ignored for 400 ms and the others for 1.5 seconds. Moving the cursor
ends the wait of the keys that act at once. What the footer says of a key goes at the next one or a click, or after 6 seconds;
an error stays for those. An ignored key says so in the footer and is ignored for
150 ms more, so a key held down does nothing until it is let go, and one pressed again soon works.

An answer is never dropped quietly:

- Leaving the page (`←`, `esc`, `o`, `ctrl+n`, `ctrl+s`) sends what is held at once; opening a card (`→`) does not, and
  `u` takes it back there too. So does
  quitting, closing the terminal window or stopping the view (`SIGTERM`), which wait up to 3 seconds
  for the server. Then a line is printed for each answer that didn't go (`pooltime: not sent to
  checkout-copy: "Keep the short one" (checkout-copy has moved on). It is still in Needs you.`) or
  that the server never confirmed (`pooltime: not confirmed: "Keep the short one" to checkout-copy (no
  answer from the fleet server). It may have arrived: check the session before answering again.`).
- An answer that did not go through opens its decision again with your words and why, in amber: `not
  sent: checkout-copy has moved on`, `not sent: can't reach the fleet server`, `not sent: already
  answered`. Its answers are at their questions again when you move to it; when the cursor lands there by itself they
  show in grey (`You said`) and wait for `tab` (`tab your answers again`). On a row the cursor is not on they read `2 answers kept`:
  `enter` acts on the open decision only. The project's line on the first screen
  counts them (`1 not sent`). When the session has
  moved on or could not be checked, `enter` there asks `Send anyway? y send · n cancel`; only `y`
  sends it. Sent that way the words answer whatever is open there when you press it. If the session asks something
  else while they are held, they come back (`the session asks something else now`); if another dialog opens there on
  their way, its machine refuses them. So the line above says what they answer: `y`
  `answers "Drop the old table?" with "Merge it"`, with the act that question names (`its question mentions a drop`), or
  `sends "Merge it" to whatever it asks now` where the view doesn't know it. Only where the same question is
  still open does it say what the answer does (`merges #12`), and `It asks now: "Merge #12 now?"` under it.
- One the server took but never answered for reads `not confirmed: no answer from the fleet server`,
  and the view asks the server what became of it. Its dialog says `it may have arrived: o opens the session`: look there before you send it again. A profile that keeps no text has no words to compare,
  so there it stays "not confirmed", and the view stops asking.
- A held answer whose item was resolved or changed meanwhile is not sent: it comes back the same way.
- An answer to a session that is moving to another machine waits for the move, or goes at once when
  you leave the page.

An item you always decide is tagged in red with the hard limit it was held for; a permission prompt,
or a kind the server doesn't name, reads "always asked" in grey on its card. A loose end is named by
what is open: `Left open: #412 open · checks passed` (or `2 checks failed`, `checks running`, `3 PRs ·
1 with failed checks`, `Still running: 1 monitor`, `Left something open` when nothing open can be
named).

#### The sessions of a project

Every session the page's header counts is on the page once: as a to-do, as a decision, under Your jobs, under To check, under **Working**, or under
**Other sessions**, which has the rest: done, failed, stopped, idle, scheduled, and one that asks with no decision held.
Automated sessions and those on a machine that is offline are not counted and have no row. None of the rows under
Working and Other sessions adds to what needs you. A session has two lines only where each is about something else: a to-do
beside its decision or its job, or beside its row under Other sessions while it asks something no decision has yet. A dismissed to-do
keeps its line until the page closes, and you can write to its session there. When a flag goes up while the cursor is on
the session's row, that row stays until the cursor leaves it.

```
 Working  2 ▸  payment-step · address-form

 Other sessions  22 ▾
❯   search-index                      Reindexed 1,204 products. The report is in docs/search.md.   18m
    flaky-test-hunt                   failed · Gave up after 3 reruns                               1d
    old-spike                         stopped                                                       5d
    14 older ▸
```

One that asks is first (`asks · Which port does staging use?`, in amber), then the one that stopped last. The first 8
show, and `→` on `14 older ▸` shows the others until the page closes; one that asks, one with your words and the row under
the cursor are never among those. Under the cursor a long last line goes on under the row, up to three lines. A folded
section names its sessions in the same order, and counts those that have no room (`· +3`). A row stays where it is while
the cursor or words of yours that are not sent are on it: a session that starts work after your reply moves to Working once
the cursor leaves.

`space` on a session's row writes to that session: the footer names it, and the words are held like an answer, on its row.
Where they don't fit there they are whole under it (`you said`). They go the way `pooltime view reply` sends them: a session that
runs gets them, and one that is done, idle, failed or stopped is started again with them. Where that can't be done the words are back
on the row with why: the machine is offline, the session is being moved, or it is gone.

When the machine has the words and could not wake the session, they stay on the row as a **note** with that machine:
`queued on mini-1 · goes when it next starts`. No key sends them again, and nothing you write, send or take back after
them changes them. The note goes once the session is seen to start there. While the session is missing from the list it
says `queued on mini-1, which doesn't list the session now`. `x` only takes the note off the row, as the words can't be
stopped: `hidden here; mini-1 may still send it`.

A move leaves the queue behind. Once the session is seen on another machine the words don't go any more, also if it comes
back: the note reads `queued on mini-1, but the session moved: not sent`, and it counts as something that needs you, on
the first screen and on the page. `space` moves its words into what you write, before what there is, and from then on they
are a draft like any other. `x` clears the note, the oldest first, and says its words once more.

A decision's queued answer is on its row the same way, and once that is lost the decision has its place on the page and
the note again. The server has it down as answered and takes no second answer, so the words you send then go to the
session as a message. What you have not cleared, and is not known to have arrived, is listed when you quit.

#### The item card

The **item card** leads with a short **brief** and what the assistant would answer, so the common
case takes one look and one key. Its header line names the project and session on the left and, in
grey, the kind of stall ("still running", "left open", "question", "offer", "waiting", "wants your
OK", "stopped partway", "asked earlier"), the level, the care and how long it has waited ("waiting 2h"
when it needs you, "open 25m" when it is to check, "answered 3m ago" once answered). Then, in a label
column:

- **What it is called**, in bold, with an always-ask risk at the right edge.
- **What it needs of you**, on the line under it without a label: amber when something is needed (the
  question itself, "Yes or no: …" for an offer, "Allow or deny: npm publish" for a permission prompt,
  "A nudge: the checks passed and it doesn't know."), grey when nothing is ("I found no question. #412
  is ready and not merged.") or the assistant would leave it. Two lines at most on the page, all of
  it on the card, and none when the title as it is drawn says all of it. For several
  questions, their labels (`Photo · Size · Caption`).
- **What is going on**, a fact to a line, four at most, with its state in the label column, said once
  for a run of them: `Blocked`, then `Now`, then `Done`, so what holds it up is the last to go. A brief from before facts has a summary instead:
  its sentences, one to a line, three at most, under `Going on`. Without a model that is the first
  sentence of the session's last message and its closing sentence; for a waiting session, the
  sentence it said it waits in and that nothing will tell it.
- **The answers**, numbered, one to a line and each in full: they are what the number sends. The one
  the assistant would give has **I'd say** in the label column, is in bold, and has the key that agrees
  at the right edge. It is printed there only. What all the answers open with is grey from the second
  on. An action has a line above them instead: **I'd do** ("Open the session and answer there.",
  "Leave it until they end.", "Keep it."), and so does no suggestion: **No pick** ("This one is
  yours to pick.", with `b look at #412` at the right), one line on the page and all of it on the
  card. Where it would leave it, an answer that only says to wait is not listed: `tab` is that.
- **Why**, one grey sentence on a line of its own. A recommendation the assistant made without reading
  the session is a rule of thumb, and says so ("All 6 checks on #88 passed. A rule of thumb: at watch
  I haven't read it.").

The page draws an open decision with the same code. Under it the card has the session's **PRs**
(number, title, state and checks, in the session list's colours) and what is still **Running** ("2
background shells, 3h after its last word"), when there are any. Where the decision doesn't fit the
screen, the card gives up what the page does, in the same order, before it scrolls, and what had no
room is under `more` as "More on this"; an answer is never broken off at the end of the screen.

The rules of thumb, at `watch` or whenever the assistant has no reply of its own: a question the
session marked "(Recommended)" leans to that option ("the session's own pick"), else to Claude
Code's own suggested reply, else no suggestion; an offer to "Yes, go ahead"; a stop after an error to
"Carry on"; a session waiting on CI to "CI is done, carry on" once the checks passed, "The checks
failed. Fix them." when they failed, and to leave it while they run; a loose end with failed checks
to fixing them, with checks running to leaving it, with work still running to leaving it for its
first hour ("It stopped 20m ago and its shells are still working.") and then to "Stop what you
left running, unless something still needs it.", and with a PR ready to no suggestion: a merge is
never a rule of thumb.

What may be suggested for a risky reply comes in two tiers. **Acts that can't
be taken back** (a merge, a release, a deploy, publishing, deleting, a purge, a migration, a
force-push, paying, `rm -rf`, dropping a table or a database): where what was asked or the reply names one, a rule of thumb or your habit gives
no suggestion (`No pick  A deploy is yours to decide.`), with nothing for `tab`
to do. **Anything else the keyword screen names** (a message out, a post, a tag, a key or token, a
price, going public): the suggestion stays. For both, [the line under the answers](#what-sending-does) says what sending
does. Its words are the view's own, never the judge's. An act is named as done only when it is sure: for a plain yes
to a question that asks to do it, or an answer that says only that ("Merge it", "Yes, merge #12", not "Merge later").
Everything else that names one only `mentions a merge`, or `its question mentions a merge`. A price that the question only
places or styles ("Which side is the price on?") is no money. An answer `sends a message` when it
is to email, notify, tell or reply to people, or to send or post a message (a mail, a newsletter, an invite, an
announcement) to them, and it `goes to a client` when those are customers or clients; "Publish the post" only
`mentions a message`. What the line says is settled when `tab` ticks
the answer, so a brief that changes before `enter` doesn't drop it. Only what
was asked and the reply count,
never the rest of what the session said, nor, in a dialog, the options that are not picked. A reply the judge read itself may be suggested even for an act that
can't be taken back. A permission prompt always leads
to opening the session, and an item you always decide gets no suggestion from a rule of thumb. At `shadow` and above the judge writes the brief in the
same run that judges the item (no extra cost): what is going on (two to four separate facts, each done,
open or blocked; an open one is shown as `Now`), what the owner has to decide, what
it would do in their place (a reply, take it off the list, open the session, wait, or no suggestion) and
why, and what that rests on (a standing rule, your past answers, a precedent in memory, the repo or
the transcript, the session's own recommendation, or a guess; Notes says so, with how sure it was).
For an act that can't be taken back or a sign-off, only a rule of yours or your own words on that very thing give a
suggestion, never an answer to a like question; a merge may rest on one, whatever else the question names. Where the judge says that the
answer can't be undone, the same goes for every answer that names no merge.
It also names the decision in a few words (its topic), writes it as [a dialog](#the-decision-as-a-dialog) with a pick
and a reason for each question, and says what you should look at first. A fact that the session's message says already is
left out (four of five of its words, in order).
The server tidies it before keeping it (one line each, cut to length at a word; a reply or an answer
is never cut, one that is too long is left out; on a held item a reply to
agree to must be one of its suggested answers, and on a shadow reply it is that reply, word for
word) and keeps it like the item's other text: not at all
for a profile that keeps no text, where it lives in memory only. A permission prompt is still
opened, whatever the judge says. An older server or agent writes no
brief, and the card shows the rule of thumb; a shadow reply from one is still the recommendation.
Sending a shadow reply as it was (`tab` then `enter`) counts as "I'd have been right", as `k` does,
and runs no compare.

**A guess** is a suggestion that rests on no rule, past answer or precedent of yours: the judge's own
best guess, or the session's recommendation. It is for taste and product calls and ordinary questions,
and it is marked wherever it shows, by its words and not by a colour: `My guess` in normal weight
instead of a bold `I'd say`, `← my guess` beside the answer to one of several questions,
and `guess "…"` on a closed decision and the
first screen. `tab` agrees to it like to any suggestion. A design call is one about something seen (a layout, a colour, a screen); taste alone
is a product call.

There is never a guess for an act that can't be taken back, a permission prompt, secrets, money, going
public, contacting someone, deleting, a physical step, a risky deploy, or a sign-off of something you
haven't opened. The judge is told so, and the server checks what it can itself: by the kind of decision
the judge named and whether it can be undone, and by the words of the question, of what it needs and of
the answer (for a bare "yes", of everything said around it too: every fact, the summary, why, the
judge's reason and the other answers, before any of it is cut): an act that can't be taken back, an
approval, a step only you can take. In a decision with a `dialog` more acts in ordinary words bar it, too ("get rid of the old rows"). A word
of the keyword screen that is only the topic ("message", "key") bars nothing, and a question about direction may name a payment ("Who pays the late
fee?"), but not ask to make one ("Pay the invoice now?"). A
guess that hits one becomes `No pick`, with why; the view checks the same again, for a server from
before this. A guess changes nothing the assistant does by itself: the judge settles its verdict, reply
and confidence first, and what is sent is decided from those.

**Look first.** When a decision is about something you have to see (a mock, a screenshot) and nothing
shows that you opened it, the closed decision says `look first · 3 options`, the open one names it
(`Look first the new layout in PR #88 · no suggestion until you've seen it`, with `b look at #88`; of
several questions, once, beside the one that waits for it), and
there is no guess. With several questions only the sign-off waits; the others keep their guesses.

Whatever a question links to is on its own row, on the page and on the card, each thing by its name:

```
    Look first The page on a phone · The page on a desktop · #163                        v look at all 3
```

(`Look at` where nothing says it has to be seen first.) A name is a link; `v` opens them all, one as it is,
several on one page with each under its name. It works from any machine: each file is asked for on the
session's machine first and then comes [as the links in a session do](#files-from-remote-sessions). The row
says `opening…`, then `opened 15:01`, or under it why one did not: `couldn't open "The page on a phone": the
file is gone` (or too big, a folder, not shared, or the machine is offline). What was linked to in an earlier
message says so (`from 14:08`), and so does a file that was only made (`made 14:08`). Where the match is weak
the row reads `Maybe` in place of `Look first`, and so it does where nothing is called what you are to look at but
the question or its message has links: `Maybe      the log · ABC-1710 (no address)`, with asking for the link as `Or`. What else the message links to comes after `also`. Something
that is gone is no link, and says `(gone)`; one in a folder that macOS guards says `(not checked)`. A session
on this machine opens the kinds that are only shown: never a script, a program or a file without an ending. The
closed row says `look first · 3 to see`. Where the session gave nothing to
open that may be it, the row says `I found no link`, and `tab` asks it for one. `→` has all of the message that asks, with its
links.

**Steps.** Where a question wants you to do something outside the session, or asks whether you did, the steps
stand above the answers, each with where it says so (a link):

```
    Steps      In the Data form:
               - Set Retention to 30 days
               - Set Shared with to nobody  issue #163
               The rest stays as it is.
               → all 7 lines as written · Also see: #170 · an earlier message, 14:02
```

They come from the session's message and what it names. The agent reads up to 3 issues or pull requests, of
the session's own repository and of others you can write to (with `gh`, kept in memory for 30 minutes for
that profile, a failure for one; of the text and the last 5 comments only what people with write access to
that repository wrote), and up to 3 `md` or `txt` documents of the session's repository, from the worktree it was in when it asked, else from
its checkout (the section that is named, else the start), 8 KB of each at most, and gives them to the judge as data. The judge quotes, and code
finds the whole sentence, item, row or line of code that has the quote word for word. One that isn't there is
dropped, and so is one that is ticked off or struck out. A "Don't do this yet." beside it drops nothing: you read it right there. A "not" in what leads
it in, in a heading over it or in the remark over its code is put before it. Markdown's marks go only where they stand in pairs around words:
`*.example.com` and `__init__` stay as they are. For a profile without `store_text` nothing it names is read: only
the message counts.

Only the quoted lines are steps, and never an answer that an open dialog offers. What the lines around them mean is yours to read: `→` has the passage as
written, from its heading and the line that leads it in to the sentence after it and any short paragraphs right beside it, with the steps marked (`▸`) and
the rest dimmed. So "Already done:" over a list, or "Skip the second one for now." under it, is there, and no code
decides what it does to the list. A comment in HTML is hidden in an issue or a document, as GitHub does; in a message of the session it is there to read, as code always is. The row has up to 4 steps (`+10 more`) with the line that leads them in and, dimmed, the one right before and the one right after each, whatever they say (a picture or a mark alone says nothing: the next line with words is it); where such a line had no
room in what was kept, `… 1 line left out here` stands in its place. It says
`→ all 7 lines as written` whenever the message has more than that, also outside the passage.

A line over the steps that says not to do them stands before each step too (`Never do these: Delete the bucket`); one
that tells to do them and then how not to (`Run these in your own terminal, not in a container:`) stands over them once.

`Also see` names every other place that may have steps, without a guess whether it does (the message that asks only
where none of its steps are shown, or it was cut): the issues and
documents that the message or its sources name, the web pages they link to (`http://` ones too, but no server the session runs itself), the session's other messages since you last wrote that have a
list or an instruction, and what was not read (`couldn't read #163`, `docs/ops/shop.md (cut)`, `more comments`,
`others' words not read`). What the question itself names comes first. What only the session's other messages name
is counted at the end (`7 named in its other messages`). Without steps the row says `I found no steps`, never that there are none, and names
those places; to ask the session is then offered beside them (`Or`), and is the suggestion (`I'd do`) only where
the question points to no such place: an earlier message with a list is none. With an older server or agent, an item that offers "Done" says that `the steps are not listed here`.

A new look at a question that is still open keeps the steps that were marked, and only adds to them, as long as the
message that asks, what it names and every source with a step read the same and neither the session nor you said
anything since. Else the steps are found anew.

**Several questions** at once are tabs of [the dialog](#the-question-dialog). Without one (an older fleet server) they are answered one by one, on the page and on the card:

```
❯ Kettle page                                                                         kettles · 1h
    Photo · Size · Caption
    Done       Both photos are cropped

    ✓ 1 of 3   Photo: the red kettle.  ← my guess
    ▸ 2 of 3   How large is it?                                                          tab agree
                 1  Half the width      2  All of it  ← my guess
      3 of 3   Does it have a caption?
                 1  Yes      2  No
    Why        They follow the other pages.
```

A number answers the marked question (`▸`) and marks the next; `tab` agrees to the marked question only,
and does nothing where there is no suggestion. An answered question folds to the line that is sent for it, with a tick;
once all are answered, the block is the reply. A question without a suggestion has no `Why`, and says `no pick: can't be undone` where it names such an act (not
for a merge, which can be reverted): what was said for a
suggestion that was dropped goes with it. A question may
have a suggestion for something that is always yours, a merge say, when a rule or a past answer of
yours backs it. Why names the question it is about ("Merge #88: you
OK'd one like it today."). The key is on the question's row, or by its
answers where the question needs all of it.

`space` writes your own answer to the marked question, and the answers at the others stay. `enter` there goes on to the
next question without an answer (the footer says `enter next question`) and sends nothing; the next `enter` is dropped for
600 ms, so a double one sends nothing either. A number on a question that has your words says so and changes nothing.
In the reply they follow the question's label word for word (`Size: as wide as the text`).
When the questions change while you answer (a new look at the item), an answer stays only where the question and its
answers are the same. Words to one that is no longer asked are kept beside it (`Kept "…" for "Size", no longer
asked · space then ctrl+y puts it in`), also after the rest was sent (`1 kept, not sent`): they go only when you put them
in what you write, clear them (`ctrl+c`, which leaves an answer that came back alone), or it is asked again.
A `Send anyway?` that was open is called off.
The same key counts again after 250 ms. After a press that came too fast, every key that answers is
ignored until you pause for as long, and the footer says so: what you typed on was meant for a later
question. A key held down answers two at most and never sends. `backspace` goes back one and keeps the
other answers. An answer too long
to list is counted under its question (`1 longer answer not listed: o opens the session`). The reply is one message, an answer to a line ("Photo: the red kettle.", "Size: all of it."), since a
session whose dialog asks several things gets all of it as the answer to the first and the dialog closes.
A label that is empty, only punctuation or used twice gives way to the question's own words. `enter` sends it once every question has an answer. With words of your own among them it also sends what there is, on a question without an answer: `enter
send without question 3`. `esc` takes the ticks off and leaves your words. The
questions come from the judge, or from the session's own dialog when that asks several (then without
suggestions, also at `watch`).

The question on an item is the open dialog's own, without Claude Code's `answer:` and its list of
options, which are the numbered answers instead. A path in a home folder is cut to the file's name.
"(Recommended)" is no part of an answer, and no answer carries a
standing instruction ("don't ask again"): the server takes both off. A loose end that turns out to ask
you something is under Needs you, not To check. An item that was judged before briefs existed is looked
at again once after the fleet server starts, within the budget and only at `shadow`. So is an open one
whose brief has no facts, one every 5 minutes, when an agent that writes them serves the session, and
not while the assistant is paused. One that waits for it says `reading again` before its age, or the line over the decisions says `reading these again` when all do. Such a look takes nothing away: when it fails the item stays as it
was, and when it finds no suggestion one that rests on a rule or a past answer of yours stays, beside
the new facts; but not when the new look says that it is always yours, can't be undone or has something
to look at first: then the item is filed anew, as that look has it, also when that look would leave it, and
so it is when that look has a reply with grounds. What the session still owes you (a picture, say) stays as long as
its question does, unless the new look names something else, and an item whose session was asked for it is not read again. A reply
the assistant would have sent, which the new look holds or leaves, no longer counts for a raise, unless you marked it
right or wrong (`k`, `w`): your mark counts. When it finds nothing left to do, the item says that. Raising the level while such a
look runs can send its reply, as any raise from `shadow` can.

**Mixed versions.** A guess travels as its own action, which an older server or view doesn't know:

| Agent | Server | View | A guess shows as |
|---|---|---|---|
| any | new | new | `My guess` (or `No pick` where none may be) |
| any | new | old | not at all: the older view's own rule of thumb, or "No suggestion"; several questions have no numbered answers |
| new | old | new | `My guess`; no topic, no separate questions, nothing to look at first |
| new | old | old | not at all; but the reply an old server files with an item it held because the judge wasn't sure shows as `I'd say`, as before |
| old | old | new | `My guess`, for a reply that rests on a guess, on the session's own pick or on nothing it names, the held one above too |
| old | old | old | unmarked: nothing there knows a guess |

Facts travel beside the summary: a new agent writes every fact into the summary too, which is what an
older server keeps and screens and an older view shows. A brief without facts shows its summary.

Where the card has a rule of thumb, **your habit** takes its place, without a model: each open
item carries what you did with the last 5 like items (same profile, repo, kind of stall and
to-check flag, within 60 days). When you sent the same reply in your own words at least 3 times, the
card says it (`I'd say  2  Close it`, `Why  You said this the last 3 times a pooltime session left
something open.`); when you took at least 3 off the list, it would take this one off too (`You
took the last 4 like this off the list.`, and `tab` does). A question's habit counts only when the
reply is one of its answers now, and a reply of the assistant's you let stand is no answer of yours.
One marked wrong or undone among the five, a permission prompt, an item you always decide, or failed
checks ("The checks failed. Fix them." stays): no habit. A habit for an act that can't be taken
back is no suggestion, only a fact beside it: `No pick  Merging is yours to decide. You merged the last 4
like this (1).`, the number being the answer that does it. Above `watch` the judge's brief still wins. The
judge sees your record too, at `shadow` only: each run below `safe` gets up to 6 past stalls of the
same profile only (one marked wrong first, with your note; then the same repo; then the same kind of
stall in its other projects), each text cut to 240 characters and read as data, never as a rule.
They shape only the brief it writes for you (what it would recommend and why), never its verdict,
its reply or how sure it is, and a level that sends gets none (raised to one while such a run is in
flight, the stall is judged again without them): they never widen what the assistant
sends by itself, which the hard limits, the keyword screen and the level's rules still decide.

Without [a dialog](#the-question-dialog) the numbered answers are the session's options, the assistant's
suggested answers, or ready-made replies: "Merge it" once its checks passed (else "Merge it once the
checks pass"), "Close it" for an open PR,
none for a draft; "CI is done, carry on" only when it waits on CI or the checks; "Carry on" when it
waits on something else; "Yes, go ahead", "No, leave it" for an offer; "Carry on" after an
error. The keys that answer too are in the footer (`b`, `x`, `space`, and
`k` and `w` for a shadow reply).
A recommended reply that is none of the numbered answers comes first, as number 1,
the ready-made replies after it (without the ready-made one it stands in for: the judge's "Stop the
2 background shells." leaves out "Stop what you left running, …").
Options with descriptions take a line each, the description beside the label in grey; Claude Code's
"(Recommended)" mark is left off, since the label says it. A question with
several answers to pick, or assistant answers that aren't among the options list the session's
questions and options with `·` above it, and the numbers pick the assistant's answers.

Below a thin `── more` line: **The session said**, the session's latest message in full (wrapped,
with bold marks dropped, lists and paragraphs kept and tables in columns), read from its machine when the card opens
(or, when that can't be read, the line the item is about from its transcript; left out when it is
short and the brief quoted all of it); **Recent**, the last lines of the session's conversation
(`you`, `session`, `assistant` for what the assistant sent, `pooltime` for its other notes, `message` for
one from another session or agent, `task` for news of a background task; what else Claude Code puts
in is left out; Claude Code's own record of who typed a message decides, so words you typed stay yours
whatever they quote, and your `!` and `/` commands are shown as you typed them), the line it is about marked with an
amber `?` (when the transcript can't be read, the assistant's activity for the session instead,
titled "Assistant activity"); and **Notes** in grey, a sentence to a line under a label each: `Here`,
why it is listed ("The session stopped with a pull request still open. I found no question for you."); the
assistant's own reason when the why-line didn't say it, as `Yours`; `How sure` it was and what that rests on; and at `watch`, `Level`: "At watch I
only list things. Raise the project to shadow (l) and I read the session before I suggest." An item
listed before a raise, with no suggestion yet, says "Listed at watch, before the level went up." and
that it looks again (not on a permission prompt) until the look again replaces or updates it. A card
for a reply the assistant sent shows **It asked**, **I answered** (or **I guessed**) and "Nothing. Check
what I said.", with `tab keep · u undo · w wrong` as its keys and `Why` in Notes; its "The session said"
is the line the reply answered, from the transcript.

Links in what the session said are links: a markdown link shows its label underlined and hides its
address, and bare `https://` addresses, file paths and PR numbers of the session (`#412`) are
underlined too, all opened with a click (OSC 8) in terminals that support it. A label that looks like
another address (`https://…`, a path, or a host like `github.com/o/r/pull/9` on a link that goes
elsewhere: any dotted name, unless it ends in a file's extension like `main.rs`) shows the real one. A file of a session on another machine opens through the view's
loopback link server, and a `file://` address, bare or as a label, shows as the path it names, never
as it is.

The card uses what it reads only while it is about this item: not once you have written to the
session since, and for a question only while the session still has it open. Otherwise, or when the
session can't be read (its machine is offline, or an older agent), the card shows the question as
the server has it.

The card opens for **reading**: nothing you type goes to the session. Answers are given on it as on the page, in the same
places: **`tab` agrees** (`enter` then sends it, `esc` takes it off), `1`-`9` pick an answer, `space` writes your
own words under the question, and what is given on one shows on the other. Where the recommendation is an action (but [asking the session first](#asking-the-session-first), which is ticked), `tab` does it at once: opens the session for a
permission prompt, keeps a sent reply, or leaves the item on the page and goes back to it; with no
suggestion it does nothing and says so. `tab` never replaces words you typed, is ignored for the
first 400 ms after the card opens (so a key meant for the list doesn't agree), and never sends by
itself; where the answer does something that matters, the line under the answers [says what](#what-sending-does). Letters are commands (`→` or `o` opens
the session, `t` takes it over or hands it back, `l` sets the project's level from the same picker as
the first screen (the footer offers it at `watch`), `k` / `u` / `w` for a reply the assistant sent at `safe`
or `autopilot`, `k` / `w` for a shadow reply, `b` opens the PR, `x` takes the item off the list and
goes back to the page with the cursor on the next decision (`u` there brings it back; not with an answer
of yours here), `←` goes back to the page), and any other letter only says
"press space to write". `enter` does what it does on the page: the answer is held for 5 seconds, back on the page with
the cursor on the next decision, and `u` there takes it back.
`w` opens a line for its note (`Note`), which `enter` sends with the verdict and `esc` drops. The wheel, `PageUp`/`PageDown` and the arrows scroll the card when it is taller than the
screen, and a dim `↑ more` / `↓ more` on a row of its own above and below
says there is more (at the card's right edge, however wide the terminal). A profile that
keeps no text shows "(text isn't kept for this profile)" in place of what it doesn't have (the live
question, when the session still shows it).

The same from the command line, for a script or a quick change:

```text
pooltime view assistant                  # Needs you, To check and Projects (one line for no project), then exit
pooltime view assistant --json           # the server's answers, {"overview": ..., "projects": ...}
pooltime view assistant level shop-app safe --care strict
pooltime view assistant level homelab default    # back to the default level
pooltime view assistant level SESSION-ID autopilot
pooltime view assistant pause
pooltime view assistant resume
pooltime view assistant ask 12           # have item 12's session asked for what its question lacks
pooltime view assistant rules            # the rules it may answer on, numbered (admin view)
pooltime view assistant rules add "Fix flaky tests in this repo." --project o/shop-app
pooltime view assistant rules add "A new colour or font." --always-ask
pooltime view assistant rules remove 3   # by number, or by its exact words
pooltime view assistant rules accept p1  # a rule a session proposed (or decline p1)
pooltime view assistant tracker          # where each project's tickets open
pooltime view assistant tracker set o/shop-app ABC https://linear.app/acme
pooltime view assistant tracker remove o/shop-app ABC
```

`rules` and `tracker` are of one profile: `--profile ID`, else the one `CLAUDE_CONFIG_DIR` names, else `default`.
They need an admin view (`pooltime server promote NAME`; any view may list the trackers), and an older server says so instead.

**Only you decide its rules.** `rules add` from inside a session, or anywhere that is no terminal of your own,
only proposes the rule: `rules` lists it under `Proposed by sessions`, with where it is for before its words, the
activity feed says so, and nothing follows it until you run `rules accept`. That shows the rule once more and asks
`y/N`. Up to 20 wait at a time; a profile that keeps no text takes none. A session may decline a proposal, and
remove a rule that lets the assistant answer (in the file: a rule under `## Never ask` or a project's heading that is
not marked "(backs no answer)"; so put what must not go under `## Always ask`); any other rule, and a tracker's address, only you change. For that the
command wants a terminal with a keyboard, with no Claude Code session and no fleet agent (`pooltime ssh`) above it,
and says why when it doesn't take yours for one (such as a terminal that was opened from a session). This stops a
session that was talked into something by what it read. It is no wall: what runs as you, with your admin view's token,
can type into a terminal of yours (`tmux`), use an older pooltime, or ask the server directly. Levels and the pause
are not covered: `level` and `resume` work from a session too, so look at the feed.

`tracker set` says where the tickets of a project open, for the ids that start with `ABC-`: a Linear workspace
(`https://linear.app/acme`), a Jira site (`https://acme.atlassian.net`), or any `https://` address with `{id}`
where the id goes. Questions listed from then on link there, whatever other tracker page a session gives for the
id. A link to a place on the ticket's own page (a comment) stays, and so does what is no tracker page: a pull request
or a drawing put under the id is listed beside it, by its own name. A page under the id that has the id in its address
counts as a tracker's.

`level` takes a project or a session id: a name with a `/` (`owner/repo`), or one the assistant already
lists, is a project; anything else is looked up as a session id. `default` clears a level (or, after
`--care`, a care); a care you do not name is left alone. To scope it to one profile, add `--profile ID`
(`view assistant --profile ID …`, or before `assistant`); without it, `CLAUDE_CONFIG_DIR`
decides, as for the view.

### Raising a project, pausing

Levels and care live on the fleet server, per profile and project (and per session when you set one),
and every change is logged in the activity feed (`GET /fleet/v1/assistant/activity`). Change them from the view (`l` / `L` / `c` in the Assistant mode)
or the command line (any view client can also use `PUT /fleet/v1/assistant/settings`):

```text
pooltime view assistant level o/homelab shadow            # judge and show, send nothing
pooltime view assistant level o/homelab safe --care relaxed
pooltime view --profile claude-work assistant level o/shop-app safe --care strict
pooltime view assistant level SESSION-ID off              # leave this one session alone
```

Raising a level to `shadow` or above looks again at what is already listed for the sessions it
covers: an item filed at a lower level (listed at `watch`, say) is judged at the new level on the
next pass, within the budget, and what it comes to replaces the item (a would-reply at `shadow`;
at `safe` or `autopilot` it may be sent). When the judge leaves it to you, an item held for you stays
(what it is about is still there), now at the new level and with the judge's reason, and a "leave it"
never pushes; a suggestion the new level leaves is closed. When the look again holds the item for
you at `safe` or above, it pushes your phone only if this stall had no needs-input or held push yet
(a finished session that only had its "finished" push gets its first). An item filed at `safe` or above is never looked at again: a reply may
have gone for it. A session you are driving, or one the assistant is judging, is looked at once
that ends. Lowering a level, or the pause being lifted, never does: those apply to what comes
next. After a server restart (or a session back from offline) only items listed at `watch` under
a level that judges are looked at again; a raise from `shadow` made while the server was down is
not seen.

A level above the profile's `max_level` is stored but has no effect beyond the cap. `pooltime view
assistant pause` (or `P` in the view) is the global Pause: everything is capped at `shadow`, so the
assistant still judges and shows what it would have said but sends nothing, until `pooltime view
assistant resume` (the view shows a project above `shadow` as "shadow (paused)"). The Pause survives a server restart. Taking a session over (`t`) keeps the
assistant out of that one session until you hand it back.

### Where each project stands

A model writes two lines per project: `Overall`, where it is and what it is stuck on, and `Moving`, what
goes on without you. The first is the line under a project on the first screen (for a project that needs
nothing only under the cursor); both are at the top of its page. Where the page is short, `Moving` goes and
then `Overall`, before a decision is out of sight. Under 100 columns only the project under the cursor has
it: its first sentence, where nothing scrolls off for it; the page there has the facts.

While a decision of the project is open, a sentence that says nothing waits on you is left out, whenever it
was written.

They only tell. They suggest nothing, send nothing and change no decision; the judge never sees them.

- **Made from** what the server already has of that one profile: the open items' briefs, the sessions'
  names, states and one-line summaries, their pull requests, what the assistant answered there in the last
  day, and the last two lines. No transcript, no repo and no tools. Sessions below `shadow`, and ones you
  took over, are left out, also while their machine is offline. Two accounts under one profile name are
  never written about together: the lines are about the one the assistant may work for (of two, the one on
  the pool).
- **When**: 60 seconds after something they would say changed: an open item came or went, a pull request
  changed state or its checks ended, a session came, finished, or started or stopped working. Per project at
  most once in 10 minutes for the first 6 of a day, then in 30 minutes for 6 more, then in an hour; never on
  a timer, never because a view looked, and not while the assistant is paused. A run that fails waits 20
  minutes, then 40, and after three over the same state for the next change. A server restart keeps these
  waits.
- **Where**: only for projects at `shadow` or above, in the project's own profile, on a machine that serves
  it. Like a judge run it keeps no session, so none shows in any list, and it counts in the pool's usage as
  `pooltime-assistant`.
- **Cost**: about 7,000 to 8,500 tokens in (most of them Claude Code's own prompt) and up to 1,500 out a
  run, at most `daily_summary_cap` a day. The last quarter of it is for projects with fewer than 3 that
  day, so one busy project can't use it up.
- **When they no longer hold** (you answered something, or one of the changes above) they turn grey and
  say from when they are (`as of 13:46`, `as of yesterday 02:00`), until they are written again. Under the
  cursor on the first screen the decisions take their place. After a day they are gone, and once nothing is
  left to decide the facts show instead. Lines that still hold are dated too once they are 3 hours old.
- **Without them** (`watch` or below, an older agent or server, the cap reached, a run that failed) a
  project is one line, and its page shows its sessions and open pull requests (`PRs`).

They are kept like briefs: in `fleet.db` where the profile stores text, else in the server's memory only.

### Automating a work profile

A work profile (one whose settings do not point at the pool) is its own tenant, and it is `off`
until the config raises it:

```toml
[fleet.assistant.profiles.claude-work]
max_level = "safe"          # the most any work project may reach
default_care = "strict"     # optional: only private, reversible steps or what a rule allows
daily_judge_cap = 30        # optional: judge and compare runs a day for this profile
# store_text = true         # optional: keep this profile's session text in fleet.db (off by default)
```

Then raise the work projects you want, as above (`pooltime view --profile claude-work assistant
level ...`). What that means:

- **Its own account.** The judge runs `claude -p` on the machine the session runs on, with that
  profile's `CLAUDE_CONFIG_DIR`, so it bills the work profile's own account, never the pool, and
  never runs on another machine. It reads only the session's folder and that profile's memory and
  transcript folders for the project (not the session's folder when that is the home folder or
  holds a profile's or the agent's own folder); it has read-only tools (`Read`, `Grep`, `Glob`),
  starts none of the profile's MCP servers (`--strict-mcp-config`, every `mcp__*` tool refused),
  fires none of its hooks (`--settings '{"disableAllHooks":true}'`) and keeps no session of its
  own. The session's words reach it fenced, as data it is told never to take as rules.
- **Its own rules, budget and record.** The work profile has its own rules file (seeded with the
  always-ask list only, none of the personal rules), its own daily cap, its own items, activity and
  figures. No decision in one profile reads another profile's data.
- **No text on the server.** With `store_text` off (the default for every profile but the pooled
  one), `fleet.db` holds no session-derived text for the profile: its rows keep ids, levels, kinds
  and outcomes, short hashes of the lines delivered to sessions, plus the project and machine names (as the fleet itself lists them). The question and suggested answers are held in the server's memory only (gone after a
  restart; a view then fetches the live question from the machine with a peek), and the view shows
  "(text isn't kept for this profile)" where it has none.

### Rules and the decision log

The assistant's files are in the fleet server's `assistant` folder, beside `fleet.db`
(`~/.pooltime/fleet/assistant/` by default; `GET /fleet/v1/assistant` lists the rules paths under
`rules_paths`):

- `rules/<profile>.md`: your standing rules for one profile, in plain markdown (`## Never ask`,
  `## Always ask`, and `### owner/repo` headings for rules that apply to one project only). Each is
  made on first use: the pooled profile's with the personal starting rules, every other profile's
  with the always-ask list alone. See and change them with `view assistant rules` (an admin
  view; each change is in the activity feed, without its words for a profile that keeps no text), or in any editor; the next judge run reads the change.
  A session's `rules add` [only proposes the rule](#the-item-card) until you accept it. A rule
  backs an answer only in the file's own form: a list item under `## Never ask`, or under a project's
  heading, with no other heading over it and no sentence of its own in that section (one could turn
  the rules around). Rules in comments and code blocks, of a word or two ("Small follow-ups."), and
  ones that speak of asking, approval or what the session recommends back nothing. `rules` marks those
  "(backs no answer)". A change is refused when it would not read back as that rule, or when the same
  words are both a rule and something to ask. A session in a folder that is no repo has no rules of
  its own: a heading names a project only as `owner/repo`. The
  hard limits (money, going public, contacting people, secrets, destructive actions, physical or
  console steps, risky deploys) are code, not rules, and no rule loosens them. Files made before had the
  starting rule "Apply the session's own recommendation when it isn't marked ask-first.": it is no
  longer followed. That line, exactly, is taken out of a file once, which the activity feed says;
  the rest of the file is left alone.
- `decisions.md`: one line per item, resolution and level or care change, with ids, levels, kinds
  and outcomes (and the judge's reason, only for a profile that keeps text). It is pruned with the
  rest after `retention`.

### Turning it off

Set `enabled = false` (or remove the `[fleet.assistant]` table) and restart the fleet server. The
server, agents, pushes, views and the status line then behave as they did before it was on: the
Assistant mode and the `/fleet/v1/assistant` routes go away (404), sessions get the generic push
again, and each agent removes its `assistant-status.json` with its next report, so the status line
clause goes too. Settings, items and the rules files are kept for when you turn it back on; what is
past `retention` is still pruned once a day while it is off. Delete `~/.pooltime/fleet/assistant/`
to drop the rules files and the decision log at once. To stop it acting without turning it off, use
the Pause, or lower the projects to `watch`.

## Port tunnels

A session's dev server (Vite on `127.0.0.1:5173`, an API on `3000`) listens only on its machine's
loopback. Port tunnels open it in the phone app's in-app browser from anywhere the app reaches the
fleet server, with no port exposed on the machine or the server. The page behaves as if the phone
were the machine: it is opened at `http://127.0.0.1:<port>/`, so cookies, forms, redirects and
websockets (a dev server's hot reload) work unchanged. Android only for now; `pooltime view` does
not open tunnels.

**Which ports.** The agent reports, with each session, the TCP ports its processes listen on
(on loopback or all addresses): processes the session started (descendants of its process), or
processes running in the session's folder. Never Claude Code's own ports, the agent's, or those of
any process named `claude` or `pooltime`; and nothing by folder when the session runs in the home
folder or above it. It looks at most every 2 seconds, with `lsof` on macOS and `/proc` on Linux.
In the app, a session with ports shows them under its title bar (`5173 · node`); a tap opens the
browser.

**Only what you open, same numbers.** The browser screen listens on the phone's loopback
(`127.0.0.1`, and `::1` where the phone has it) on the port you tapped, on the same number, so a
dev server's hot reload on that port just works. A page that also calls another local port (an API
on 3000) needs that port open too: the browser's menu offers the machine's other session ports
(**Open 3000 · node**), and **Open another port…** any other where the machine allows it. A number
already taken on the phone, on either loopback, is not moved (the page would still call the
original): it is shown as unavailable. Pages of different machines share the same
`127.0.0.1:<port>` origins, so the browser clears its cookies, storage and cache when you open a
different machine than the last one it showed.

**How a connection travels.** Each TCP connection the browser opens becomes one tunnel: the app asks
`POST /fleet/v1/tunnels` for a grant (single use, valid 30 seconds) and opens the
`/fleet/v1/tunnels/{id}/view` websocket; the server asks the machine's agent, which checks the port
again (with a scan at most 2 seconds old, shared by tunnels opened together), connects to
`127.0.0.1:<port>` or `[::1]:<port>` (only an address the session's own process listens on and no
other process shares), and opens `/fleet/v1/tunnels/{id}/agent`. The server joins the two
websockets and copies bytes both ways, one frame in flight per direction so a slow reader slows the
sender instead of filling memory. A refused tunnel closes with the reason
("nothing is listening on 5173 on laptop"), which the browser shows as a page.

**Configuration** (`agent.toml`, read when the agent starts):

```toml
[tunnel]
enabled = true     # the default; false reports no ports and opens no tunnels
any_port = false   # true also opens a port no session owns, when a view asks for it by number
```

With `any_port`, the app offers **Open another port…** in the session and in the browser (it asks
with `any_port`, also when the tunnels open again after the background). A
machine lists the `tunnel` capability (and `tunnel_any_port`), and the server lists `tunnel` in its
snapshot's `server_capabilities`; the app shows ports only when both do, so an older server or agent
shows nothing new.

**Limits.**

- 32 open tunnels per view and 64 per machine; past that the server answers 429 and the app waits
  for a place (a page's parallel requests queue rather than fail). An agent also opens at most 64
  at once, and refuses more with a clear error.
- A grant nobody connects within 30 seconds is dropped; a view whose machine doesn't connect in 30
  seconds is closed with "the machine didn't answer".
- Both halves are pinged every 20 seconds and closed after 60 seconds without an answer. Time a
  half isn't read because its data waits for a slow reader on the other side doesn't count.
  Websocket frames are at most 1 MiB (the copy is 16 KiB at a time).
- A local port that takes nothing written to it for 60 seconds ends its tunnel.
- The app's listeners close when the browser screen closes and after 10 minutes in the background
  (the page reloads when you come back).
- TCP only, and the page talks HTTP/1.1 to the dev server, as a browser does to `http://`
  localhost.

**Security.** Only joined views get grants (not the daemon's own internal tokens), and a grant
names one machine and one port. The agent half needs that machine's own token. The agent connects
only to its own loopback, and only to a port one of its sessions owns, on an address that
session's process itself listens on, unless `any_port` is on and the view asked for it. Claude
Code's and pooltime's own ports are never a session's. The phone's listeners bind loopback only
(`127.0.0.1` and `::1`), so other apps on the phone could reach them while the browser screen is
open; they reach only the ports you opened, one at a time. Each machine's cookies stay its own. The server and agent log that a tunnel opened
and closed, with its port and byte counts, never its contents.

## Targeting and grouping

A project is identified by its GitHub `owner/repo` (from `git remote get-url origin`), plus the
subfolder when the session started below the repo root. That makes it the same project on every
machine, wherever each machine cloned it. A folder without a GitHub origin falls back to its path
under the home directory (`~/…`).

- The folder view groups sessions by project, so one project's sessions on several machines sit
  under one header.
- When the prompt names no repo, a new session goes to the project of the folder you ran
  `pooltime view` from (and its subfolder), if an online machine has that project. Otherwise, if
  only one repo is offered, it goes there. If several are and the prompt names a machine (`@mini`),
  it starts with no project, in a new folder on that machine (see below); with no machine named,
  the view asks you to add `@repo` (or `@home`).
- `@home` (or `@~`) starts a session with **no project**: the machine's agent makes a folder of the
  session's own, `~/pooltime-sessions/<yyyy-mm-dd>-<name>-<8 hex>` (`[cleanup] sessions_root`),
  trusts it in Claude Code, and starts the session there. The hint line says `a new folder (@home)`,
  the session's row shows the folder's size, and the folder is cleaned up after the session is done
  with it (see [Safe worktree auto-clean](#safe-worktree-auto-clean)); pin the session to keep it.
  A machine or repo named `home` wins over the word. Machines whose pooltime is older can't, and
  the view says so before `Enter`. `pooltime view start @home "…"` does the same from a script.
- Machines offer the repos from `--repo` and `--repo-root`. A repo matches by its local name or its
  GitHub project.

## Placement and resources

Without `@machine` or `Ctrl+O`, the server picks the machine, among those at the fleet's default
location while one of them can take it ([Where new sessions start](#where-new-sessions-start)).
Candidates are machines that:

- reported in the last 15 seconds;
- have the repo (by name or GitHub project), or can clone it from GitHub;
- run an agent that can start sessions.

**Project weights.** Sessions differ in cost: a Kotlin Multiplatform app with Gradle daemons,
emulators and Xcode is far heavier than a small cargo project. Each project has a weight in the
server's `config.toml`, by repo name or GitHub project:

```toml
[fleet.weights]
"mobile-app" = "heavy"            # 3
"acme/route-planner" = "medium"      # 2 (a project without a weight is medium)
handbook = "light"                # 1; a number (above 0, at most 10) works too
```

or with `pooltime server weights --set mobile-app=heavy` (`--clear NAME` removes one). A running
server reads the file again when it changes; no restart.

**Machines.** Each agent reports a role (`agent set --role`, `heavy` unless set) and a capacity in
weight units (`agent set --capacity`, from the hardware unless set). An older agent counts as
`heavy` with its `max_sessions` as its capacity.

**Busy weight** of a machine: the weights of all its working sessions (working or waiting for input,
not idle or scheduled), whoever started them, by the project whose folder holds each session (medium
when none matches), plus sessions placed there in the last 20 seconds that its reports don't list
yet (so a burst of starts spreads out), plus the new session.

```text
score = busy weight / capacity
      + 1-minute load average / cores
      + (1 - available memory fraction) * 2   (cached files count as available; Linux MemAvailable)
      + 0.25 if any swap is in use          (macOS keeps swap long after memory pressure ends)
      + the custom probe's number           (agent set --probe)
      + a disk penalty: 0 at 20% free disk or more, rising to 1 when the disk is full
```

The lowest score wins, equal scores take turns, after these rules:

- **Low disk:** a machine with less free disk than 10 GiB or 5% of the volume, whichever is more, is
  skipped unless every candidate is that low.
- **Memory pressure:** a machine under memory pressure (macOS' memory pressure level is warn or
  critical; Linux PSI `/proc/pressure/memory` `some avg10` over 10) is skipped unless every
  candidate is.
- **Light sessions** (automated ones, assistants, and those started as such) go to a
  [light machine](#a-light-machine) while one has room (busy weight within its capacity, no memory
  pressure), whatever their project weighs, and then to another machine with room.
- **Sessions that build** (of a medium or heavy project, or started as such) go to a `light`
  machine only when no `heavy` one can take them, however busy those are. This comes before the
  memory pressure rule.
- **Light projects** (weight 1 or less) take 0.5 off a `light` machine that has room.

**A machine doesn't need the repo.** Every online machine that can clone it (from the GitHub project
another machine's copy comes from; a project no machine has is only cloned on a machine or location
you name) counts, so a machine new to the fleet takes work before anyone
sets its repos up. It clones the repo before the session starts; that adds 0.1 to its score, which
only settles near ties. The clone gets 200 seconds. When the start names a Claude Code profile, a machine without the repo counts
only if it serves that profile. If the clone fails (no access to a private repo, or out of time), the session
starts on a machine that has the repo instead, when there is one.

There is no queue: when every machine is over capacity, the session still starts on the least bad
one, with a warning. A machine asked for (`@machine`, a machine picked in the app, or `Ctrl+O` for
a repo it has) is always used when it is online, has the repo or can clone it, and can start sessions, with the same warning when it
is over capacity or short of memory. `@remote` / `@local` keeps the machines at that location and
applies the rules above among them (rule `location`, or `light_preferred` for a light session on a
light machine).

**Why it went there.** Every placement says why, with the numbers it decided on:
`mini-a: least loaded · busy 6/12 · load 6.0/18 · 22.0 GB free` (the rule is one of least loaded,
least loaded remote (or local) machine for `@remote` / `@local`, kept off the light
machines, light session on a light machine, all busy: least bad, all short of memory: least bad,
asked for, the only machine that can take it, no remote (or local) machine can take it). The view's status
line shows it after a start, the phone app after a start and in the session's details, and the
dispatch answer carries it (`placement`), as do rows of sessions the server placed lately.

**Suggested weights.** Once a minute the server takes each machine's load (the larger of load per
core and memory used) times its capacity, splits it among the machine's working sessions by their
current weights, and keeps a week of these samples per project in `fleet.db`. A project's observed
cost is the median, in weight units. When it is clearly off the project's class (another of
light/medium/heavy, at least 0.75 away, over 5 or more sessions), the server suggests that class.
Suggestions are never applied on their own:

```sh
pooltime server weights                     # current, observed, sessions, suggested
pooltime server weights --apply web         # take the suggestion for web
```

The phone app lists them under Settings → Project weights, with Apply for an admin view (it
writes `[fleet.weights]` in the server's `config.toml`, the one in its `POOLTIME_HOME`).

### A light machine

A machine with little memory (a 16 GB Mac, say) can carry many sessions that watch, pass work on or
run on a schedule, but no builds. Give it the role `light`, on the machine:

```sh
pooltime agent set --role light --location remote --capacity 16 --fleet-login on
pooltime agent mcp use on
```

and restart its agent. `--fleet-login on` brings the fleet's [Bitwarden login](secrets.md), which
`pooltime secrets` needs (with `brew install bitwarden-cli`), and `mcp use on` the fleet's MCP
sign-ins. Setup does the first when you answered yes to its question about the fleet's secrets.

- **Set the capacity yourself.** Each automated session and assistant counts 1 there, and only while it works or waits for
  input. The
  capacity taken from the hardware is meant for builds and is 1 on a 16 GB machine, so it would
  be full at once. A session's process takes about 0.3 GB: 16 suits 16 GB.
- **Which sessions are light:** those tagged [automated](#automated-sessions-fleet_tag), a project's
  assistant (a session whose live [board](#a-sessions-board) names sessions it looks after), and any
  started with `work: "light"` (`fleet_start`). An assistant has no board before it runs: start it
  with `work: "light"`. That only picks the machine: a session that is neither tagged nor keeps a board
  counts there as its project does once it runs.
- **They go there while it has room.** When it is full, short of memory or down, they start on
  another machine; with every machine full, on the least bad one. Those already running stay where they are; one on a machine
  that went down is not started again elsewhere.
- **A light session that has to build** does that on a building machine: it moves there
  (`fleet_move` with `work: "build"` and no `to`) or starts a session for it (`fleet_start` with
  `work: "build"`, which also goes for an automated session that will build from the start).
  Sessions on a light machine are told so in the fleet tools' instructions.
- **Nothing is refused.** A session you send there by name starts there, and one that builds does
  too when no building machine is up. A [light project](#placement-and-resources) (weight 1) still
  prefers it: give a small project that compiles the weight `medium`.

### What uses a machine

`Ctrl+S` in `pooltime view` reaches the machines screen. Under each machine it shows what its
processor and memory go to, averaged over the last minute, the costliest first: emulators and
simulators by name, build daemons, browsers and other programs, with their project, worktree and
the session that started them. `↑`/`↓`, `PgUp`/`PgDn`, `Home` and `End` scroll.

- A project's Gradle or Kotlin daemons are one row (`gradle daemon ×4`), and so is all of Claude
  Code. Rows under half a core and 2 GB are added up in one line (`+ 6 smaller`), and on a machine that isn't busy so is all but the
  top three.
- Memory is what each process takes for itself (macOS' footprint, Linux' resident size).
- `system and everything else` is what other users' processes, and those too small to list, use.
- Amber needs a look: a machine short of processor or memory; an Android emulator without a window
  that was started without `-gpu host`, which then draws on the CPU and can take several cores; and
  an emulator, headless browser or Gradle test run whose session is done, or has not been on the
  machine for five minutes (`left behind`), with the command that stops it. Other programs are
  never called left behind: a database, `tmux` or a virtual machine may serve more than the session
  that started it.

- A simulator names the session that booted it, or one still at work that uses it, and how many
  more do (`web +2`); `no session known` when nothing says. It comes with `xcrun simctl shutdown`
  rather than `kill`: its processes come back when only stopped.

**Whose a simulator is.** It runs apart from the command that booted it, so two things tell:

- The pooltime plugin (its `SessionStart` hook) sets `SIMCTL_CHILD_CLAUDE_CODE_SESSION_ID` for a
  session's commands on macOS, which `simctl boot` hands to the simulator. Without the plugin set it
  yourself: `SIMCTL_CHILD_CLAUDE_CODE_SESSION_ID=$CLAUDE_CODE_SESSION_ID xcrun simctl boot <udid>`.
  One that Xcode or `xcodebuild` boots has no such mark.
- A session's command that names the device's id while the agent looks (`xcodebuild -destination
  id=…`, `simctl … <udid>`) makes that session a user of it too, until the simulator shuts down;
  a `simctl` or `xcodebuild` that names no id (`booted`, a device's name) counts for every booted
  one. A command that is over within seconds may be missed. Kept in
  `~/.pooltime/fleet/simulator-users.json`.

The agent looks every 15 seconds, reading the kernel's counters rather than running `ps`; a look
takes a few milliseconds. It sees the processes of its own user. It tells which session started a
process by `CLAUDE_CODE_SESSION_ID`, which Claude Code sets for the commands it runs, and reads
nothing else from a process's environment. macOS hides the environment of its own programs (`zsh`,
`sleep`), which count as their parent's session, or as none once the parent is gone.

### Safe worktree auto-clean

The agent removes linked git worktrees, never a repo's main checkout, of every project on the machine:

- its `--repo` repos: all their worktrees, wherever they are;
- any other checkout up to four folders below a `--repo-root` or the clone folder (`~/git`), or that
  a session of the machine works in, or that Claude Code was ever used in (the `projects` of the
  `.claude.json` of the machine's profiles; not one that is, or has a worktree, on another volume, behind
  a link or in a folder macOS guards, such as `~/Documents`): only those in a `.claude/worktrees/`, where Claude Code makes
  them. One made by hand elsewhere stays. `[cleanup] every_repo = false` leaves these projects'
  worktrees alone.

How long one must sit untouched first depends on whether a session still has it. The time counts from the
last change to its top folder, its last commit or checkout, or when a session that has it last worked with it,
whichever is latest.

**No session has it:** a worktree in a `.claude/worktrees/` goes after `unclaimed_hours` (3), merged or
not. A session has a worktree when it is listed (sleeping, done or stopped ones too, and those open in a
terminal) and it, or a subagent of it, works in it or named it in a tool call; being in the output of a
command, as in `git worktree list`, or in the news that a subagent or command ended doesn't count, and a
subagent's use counts for 2 days after it last worked. So does a background session of a Claude Code profile
the agent doesn't serve (`~/.claude`, `~/.claude-*`), and a conversation of such a profile from the last 7
days. When any of that, or what programs have open, can't be read, no worktree goes early. A terminal
session that was closed is not listed any more, and its worktree goes. A subagent's never-pushed
worktree keeps its limit below, as its session may still take the work over, unless that landed; commits
on a detached HEAD that nothing else has never go.

**Its work landed, and nobody is at it any more:** also after `unclaimed_hours`. That is so when only
subagents had it and none of them wrote anything for 3 hours (then also when they did nothing in it), or when the sessions that have it are done or
stopped and wrote nothing for 3 hours. A session with a pin, a schedule, a question or a flag for you, a board
or an open pull request, or one being moved, still has its worktree, and so does one where any of that can't be told. A done session whose work
didn't land keeps its own worktree: Claude Code says `done` after every turn, and a session can't be started
again once its folder is gone.

**A session has it, or it was made by hand:** by removal tiers. The worktree falls under the first that fits.
One in a `.claude/worktrees/` never waits longer than `stale_days` (3); the longer limits are for those made by
hand:

| Tier | Test | Idle limit |
|------|------|------------|
| merged | HEAD is in the remote default branch, or a merged pull request's head commit is exactly HEAD (a squash merge leaves no ancestry; `gh pr list --head <branch> --state merged`, the SHA not the branch name, which may be reused) | `worktree_idle_hours` (24) |
| upstream gone | its branch's upstream was deleted and nothing is unpushed | `worktree_idle_hours` |
| on a remote | HEAD is on some remote branch, not merged (an open pull request) | `on_remote_days` (30) |
| subagent | a folder named `agent-<17 hex>` (a Claude Code subagent's), never pushed | `subagent_days` (2) |
| local branch | a branch with commits only here | `local_days` (30) |
| detached | a detached HEAD with commits no branch or remote has | never |

For every tier but merged and upstream gone the agent first writes a backup ref (a branch "on a
remote" may only be on a stale remote-tracking ref, which the next `git fetch --prune` drops),
`refs/pooltime/kept/<branch>` (or `<branch>-<short sha>` when that name is taken, with `-` for `/` if need be; never moved),
in the repo, and reads it back; if it can't, the worktree stays. These refs are outside
`refs/heads/`, so branch listings and `[gone]`-branch cleaners don't see or drop them:
`git log refs/pooltime/kept/<branch>` shows the commits, `git branch <name> refs/pooltime/kept/<branch>`
brings one back, `git update-ref -d` drops one. Commits
that only the worktree's own history has (made on a detached HEAD, say) get one too, whatever the tier:
`refs/pooltime/kept/<branch>-stray`.

Whatever the tier, a worktree is removed only when all of these hold:

- it is not locked, or its lock names process ids (`git worktree lock --reason "… (pid N)"`, as
  Claude Code writes) that are all gone; such a stale lock is lifted only by the pass that then
  removes the worktree;
- it has no uncommitted changes and no untracked files, and no git-ignored files that hold the
  machine's own setup (`.env*`, `CLAUDE.local.md`, `.claude/settings.local.json`,
  `local.properties`) at any depth, and no git-ignored folder that holds a repo or worktree of its
  own. What tools make again doesn't count: a `local.properties` that names only SDK folders,
  `.env.example` and the like, such files inside `node_modules`, and clones whose remotes, on other
  machines, have all there is in them (no change, stash or commit of their own), nor the checkouts of
  Swift's package manager. Nor does a setup file that the main checkout has too, byte for byte, at the
  same place. The search
  doesn't follow symlinks, and a folder it can't read, or ignored folders too big to search, over a
  million entries or 300 clones, keep the worktree. Other ignored files, such as build output, go with it. `git status` failing counts as changes, and so does git
  failing to say whether the branch was ever pushed. Some untracked files are no change, and go with the
  worktree: folders whose tool marks them as a cache with a [`CACHEDIR.TAG`](https://bford.info/cachedir/)
  (SwiftPM's `.build`, cargo's `target`), `.gradle`, `.kotlin` and `__pycache__`, unless they
  hold a repo or setup file as above; `.DS_Store` and `.metadata_never_index`; and such a copy of the main
  checkout's setup file. Anything else that only looks like scratch (screenshots, a script, a tool's notes)
  keeps it: whether that is worth something a person or an agent has to say;
- it isn't in the middle of a rebase, merge, cherry-pick, revert or bisect (its files can be clean
  then), and no file in it is marked `skip-worktree` or `assume-unchanged`, whose changes git doesn't show;
- it holds no checked-out submodule (git doesn't remove such a worktree);
- it has a `.git` of its own, and no other worktree inside it (a worktree made from inside another
  goes first);
- nothing uses it (fail closed: a check that fails or can't be shown to work counts as "in use"):
  no process of this user has its working directory inside it (the process list must show the
  agent's own working directory, else it is not trusted; `adb`'s server, which stays for good wherever it was
  first started, doesn't count) or names it on its command line, no
  listed session (of any served profile) works in it (but one that is done with work that landed, above), and no transcript under a served profile's
  `projects/` written in the last 3 hours has it as its project folder or as a `"cwd"` field (a
  session that started in the main checkout and moved into the worktree; a transcript that only
  mentions the path in text doesn't count; subagents' transcripts do; a transcript that can't be read, or whose end is one
  line too long to read, counts as naming every path; a long path matches Claude Code's shortened,
  hashed folder name by its first 200 characters), and no process of this user has a file in it open
  (an editor that has read a file and closed it again can't be seen: a clean worktree shown in one can go);
- it has been untouched for its limit (above).

Each worktree is checked again from fresh git state, and the machine is sampled again, just before
removal. Removal is `git worktree remove` (which refuses a dirty tree; its build output goes with
it), then `git branch -d` for its branch unless that is the default branch (git refuses it for
unmerged work, so that branch stays too, and so does one whose log names commits nothing else has,
amended or dropped by a reset, as the log goes with the branch).

**Folders git no longer knows.** What is left in a `.claude/worktrees/` once its worktree is gone: a
folder that holds only empty folders (a build tool made them again) goes after `unclaimed_hours`, or
after `stale_days` when a session has it or that can't be told, when nothing uses it. So does one with nothing
but files in `build`, `target`, `.build`, `.gradle`, `.kotlin`, `DerivedData`, `node_modules` or `__pycache__`
folders, or an IDE's `.idea/*.xml` and `*.iml`, when git's ignore rules in the main checkout (your own for every repo too) cover every one of them and none is a
`.env` or the like. One with any other file in it stays whole, and is reported as an abandoned worktree (below). One that
is itself a git repository, or a worktree of another, is left alone, and so is a `.claude/worktrees` that is
a link.

**When a session is done with it.** The agent also removes a session's worktree at once, without
the idle wait, when its work is merged (the first two tiers): when the session's pull request has
merged and the session has been finished (done, failed or stopped) and quiet for
`merged_settle_minutes` (30); when the session is stopped; and when it is removed. The session's
own row counts as using the worktree only while it is working, waiting for input or pinned, or its
transcript was written within the settle time; every other rule above still applies, and one that another session has too waits for its
limit. A pinned
session keeps its worktree. The session stays listed, and its row says
`worktree removed (PR #12 merged)`. Unmerged worktrees always wait for their limit.

**Abandoned worktrees.** One in a `.claude/worktrees/` that no session has, that nobody changed
anything in for a day, and that holds something cleanup never deletes (uncommitted changes, commits on
a detached HEAD, a paused rebase, a `.env`), or that git no longer knows but still has files, or that a move left behind with something that didn't go
along, needs someone to look. The fleet server tells the project's
assistant session of it: what each one is, where, and what it holds. The assistant finds out what it is,
saves what is worth keeping and removes the rest; unsaved work it never throws away without asking you.

- A project's assistant is the one session whose live board ([`manages`](#a-sessions-board)) looks
  after sessions of that GitHub repo in its own profile, wherever it works itself. With none (its board
  is older than 10 minutes, or it looks after nobody there now), or more than one, nobody is told:
  `pooltime agent cleanup --dry-run` on the machine lists them.
- It hears of a project's worktrees at most once a day, of ten at a time, and of each one once unless
  something in it changed. Only while it runs and neither works nor waits for you (a command it left in the
  background is no work): a notice never wakes or restarts a session. The notice is marked as pooltime's, never as yours, and being told of a worktree
  doesn't make it the assistant's. What was told is kept in `fleet.db`.
- Nobody hears of a machine's worktrees while cleanup is off there: which sessions have them isn't looked
  up then. Nor does an assistant in a profile whose `crossSessionInbound` isn't `accept`.
- A process that works in one (an editor, a dev server) doesn't count as somebody using it here; the
  notice asks the assistant to check for that before it removes one.

**Sessions that do nothing.** One that did nothing for 3 days still keeps its worktree, often with work
that is out of date by then. The fleet server asks it to save what is worth keeping (a pushed branch, a
draft pull request, the issue tracker) and to remove itself; it asks you first when something needs your
decision. A sleeping session is started for it: one at a time on each machine, the longest idle first.
The next one waits until the last has gone or sleeps again, a day at most.

- Left out: a session that waits for you (a question, a permission prompt, `fleet_needs_you`), a pinned
  one, one with a schedule or something running, one that keeps a [board](#a-sessions-board) (a project's
  assistant), an [automated](#automated-sessions-fleet_tag) one (it has rules of its own), one you stopped, one
  that failed, one at a terminal, and one outside a `.claude/worktrees/`.
- Each is asked once, and again only after it worked and then did nothing for another 3 days. One that
  couldn't be asked is tried again a day later. What was asked is kept in `fleet.db`.
- One that ever set a schedule and didn't cancel it counts as having one, also after that fired. A
  machine on an older version can't say whether a session has one: nobody there is asked.
- Nothing is removed by the server: a session that says why it should stay, stays. A folder that
  `claude rm` leaves behind goes by the rules above.

**No-project folders** (`@home`): only direct children of `sessions_root` that carry a
`.pooltime-session.json` marker the agent wrote are ever touched, never through a symlink (a
`sessions_root` that is a symlink is left alone). A folder goes to `sessions_root/.trash/` when its
session was removed through the fleet, or when the session finished `folder_finished_days` (7)
ago, or, with no session listed for it (moved, or gone without a removal), when nothing in it
changed for that long. It stays while its session is pinned or not finished, while anything uses it
(the checks above), and while it holds a git repository with commits no remote has. After
`folder_trash_days` (2) in the trash it is deleted.

**Temporary folders.** What sessions, tests and tools left in `/tmp`, and on macOS in the user's own
`$TMPDIR` too, long ago, is deleted for good on every machine, local ones too. `[cleanup] temp_folders =
"report"` in a machine's `agent.toml` (restart the agent) only logs how many entries would go and
their size; `"off"` skips them. The settings for every cleaner (`mode`, `off`, `report_only`, below)
hold this one back too. The folders are the system's own (`$TMPDIR` as macOS defines it, whatever the
environment says), and an agent running as root cleans none.

An entry directly in one of them goes only as a whole, and only when all of this holds for it and
for everything in it:

- it belongs to this user, and for `temp_days` (7, at least 1) nothing in it was written or changed
  (a time in the future counts as recent). A recent read time keeps it too, but reads often leave
  none: macOS stamps only the first read after a write, and a `noatime` volume none;
- no process of this user has it open, mapped or as its working folder (`adb`'s server aside; by inode, so another name
  of the same file counts), no running process has its name anywhere on its command line, and no
  listed session or transcript written in the last 3 hours works in it;
- it holds no socket, pipe or device, no lock or pid file, no mount point (on Linux not in any
  container or sandbox either), no folder a container has mounted (seen on Linux only), no disk image, nothing marked protected (macOS marks its services'
  folders so), and no folder that can't be read or changed;
- it holds no jj, hg or svn checkout, and no git repository with a remote (of any kind), with other
  worktrees, that is itself a worktree, whose files lie elsewhere, or whose `config` includes other files or can't be read. One
  with a git repository that has no remote, bare or not, goes too, commits and all, but only after
  `temp_repo_days` (30) without a change;
- it isn't itself a link or a hidden name (but for `.tmpXXXXXX`, the Rust `tempfile` crate's), its
  name isn't one pooltime, Claude Code, ssh, tmux, launchd, systemd, Docker, emulators or simulators
  use (nor, while a Gradle or Kotlin daemon runs, one of theirs), and it holds no folder pooltime
  uses (its data, profiles, repos, the home folder).

Whatever can't be told keeps it, and a failed or incomplete list of processes or open files keeps
everything. Some uses can't be seen: another user's process (root's too) that has a file of this
user open without naming it, a program that only remembers a path, and one that only reads a file
now and then and closes it again (`git log` in a repository, say), and a repository elsewhere that
borrows this one's objects (`git clone --shared`) or keeps
its files elsewhere while its own folder here is named `.git` (`git init --separate-git-dir`); on macOS also a folder given to a container or
virtual machine, on Linux one that only backs an overlay or a loop device. On
Linux the few processes the kernel hides from their own user
(`sshd`, `ssh-agent`, `(sd-pam)` and the user's `systemd` manager) are passed over (`sshd` may be
writing a file someone uploads with `sftp`, which is then recent); any other one keeps everything, and
so does a `/proc` that hides processes (`hidepid`, `ProtectProc`).

To delete, the agent samples the machine again, checks the entry again and moves it into a private
`.pooltime-cleanup-…` folder beside it, where no path leads any more. Then it samples and checks once
more, and deletes it from there or puts it back. Links are never followed. An update waits until
the pass is done; if the agent is killed in between, the next one puts back what was left there soon
after it starts, whatever its settings (an entry whose name is taken by then stays in that folder,
which is never deleted, only counted). What is left of an entry it was already deleting is not put back:
the next pass that deletes finishes it. A pass spends about a minute looking and two deleting, and a
little longer to settle what it already moved (one huge entry can take longer); the rest waits for the next one. The cleanup log has
one line per folder for what went (the agent's own log names each entry). `pooltime agent cleanup --log` ends
with the last report's counts, and `pooltime agent cleanup --dry-run` lists every entry.

**Old conversations** (`conversations`, on by default). Claude Code keeps every conversation in
`<profile>/projects/` until its own `cleanupPeriodDays`, and a busy week can write tens of GB: most of
it subagents' conversations, and most of that the same screenshots two or three times over. Of a session
that is gone, untouched for

- `conversation_extras_days` (1), its subagents' conversations and the tool output kept in files go;
  the conversation still opens with `claude --resume <id>`, but its old subagents can't be asked again;
- `conversation_days` (7), the conversation goes too.

A session is gone when for a day the profile's `claude agents` list hasn't had it (those open in a
terminal are on it; one closed there is not), and no job, running session, process, open file, or move
of the last week names it. That day counts only while the agent looks: a machine that sleeps takes
longer. Beside a listed background session that got a new id (a `/clear`, a compaction) everything
stays, as an earlier part of it may be there. Sessions on the list, sleeping ones too, keep every byte
whatever their age, and when any of this can't be told, everything stays. Only profiles this agent
serves are looked at (not one whose `projects/` another profile links to), and in them never Claude
Code's memory.

The text is saved first, and read back before anything is deleted: what you and Claude wrote, questions
and answers, tool calls, errors and results. Pictures, Claude Code's log of its API requests and what it
adds by itself (lists of skills, reminders) aren't kept, and of long tool output and other files in the
session's folder only the start and the end (errors are kept whole). It is a few percent of the size, in
`~/.pooltime/fleet/conversation-text/<profile>/<project>/<session>.jsonl.gz`, with the subagents' in
`<session>/`, readable only by you, on the machine the session ran on. Nothing opens it as a session. It
goes `conversation_text_days` (365) after it was saved. To search it: `find
~/.pooltime/fleet/conversation-text -name '*.gz' -exec zgrep -l WORDS {} +`.

A pass saves for five minutes at most, which an update waits for too; the next one goes on. `off =
["conversations"]` turns this cleaner off, `report_only` makes it only count.

**Modes and the log.** `[cleanup] mode = "report"` runs every cleaner's plan and logs it without
deleting anything; `off = [...]` and `report_only = [...]` do the same per cleaner (`worktrees`,
`build-output`, `caches`, `session-folders`, `temp-folders`, `processes`, `conversations`). Every removal and failure is written to
`~/.pooltime/fleet/cleanup-log.json` (30 days, and at most the last 1,000 entries of each
cleaner; what went from a cache in one pass is one entry, and the agent's own log says more), with one
summary per pass that counts what each cleaner kept, by reason, and what one in report mode would have removed.

**Processes** (`processes`, on by default): once a minute the agent stops what sessions left
running, on every machine it runs on.

- An Android emulator without a window, a headless browser or a Gradle test run whose session
  finished over an hour ago (and isn't pinned, and has nothing running, scheduled or asked), or has
  been gone from this machine for 30 minutes (removed, moved away, or its terminal closed). As a
  session's id changes with `/clear`, one counts as gone only when every session of the same folder
  finished over an hour ago, and none of those is pinned.
- An iOS simulator that a session booted, once every session known to have used it is over in the
  same way ([whose a simulator is](#what-uses-a-machine)), with `simctl shutdown`. It stays while
  Simulator.app is open, when an installed app was started in it within the last hour, while a
  session of the same project isn't over (it may use it unseen), and when no session is known to
  have booted it, or that one was gone before the agent saw where it worked. One a minute; one that doesn't shut down is tried again an hour later.
- `cat`, `grep x`, `head` and the like in a session's command, without a file to read, that have
  waited 30 minutes for the input Claude Code gave the command, which never comes. The command they
  are part of then goes on or ends, and its session hears of it.
- A shell that a program of a session's left behind (its parent is gone; known by the session's id,
  or by a working folder in a `.claude/worktrees/`), whose script ends in a loop that only sleeps
  until a file is there, in a randomly named temporary folder (`.tmpXXXXXX`, `tmp.XXXXXX`) that no
  longer exists: that file never comes. It must have looked so for 30 minutes, at one look a
  minute, with nothing but the loop's own short pauses seen under it, and write to no other
  program. About one in ten such folders has a name that could be a word; a shell waiting in one
  stays.

Everything else stays, whoever started it: build daemons (they end by themselves when idle), `adb`,
databases, `tmux`, servers, emulators with a window, and anything still running under
Claude Code. An emulator goes with the session that started it, even if another uses it. When the
sessions can't all be listed, nothing is stopped. Stopping is SIGTERM to the process and what runs
under it, after a second look shows it is the same process; one that ignores it is left. Each is in
the cleanup log (`reaped`), with why, beside a count of what was spared, by reason. With
`report_only = ["processes"]` nothing is stopped, and the log names what would have been.

**Commands that never end.** A command of a session that has used less than 1% of a core for two
hours is probably stuck: a poll whose condition never comes true, a program waiting for something
that won't happen. The agent tells the session once, as a message from `pooltime`, with the process
id and how long it has run; the session stops it or leaves it. The agent never stops it itself, as a
long wait that is meant looks the same. Commands that hold an `ssh` connection or listen on a port
are left out, and a session that waits for your answer is told after you gave it. This uses the
messages between sessions ([below](#sessions-talking-across-machines)), so peers must be on for the
profile and its `crossSessionInbound` be `accept`, or the message would wait for you to accept it.
`[peers] stuck_notices = false` in `agent.toml` turns it off; `inbound = false` alone does too,
unless you set `crossSessionInbound` yourself.

**Build output** (`[cleanup] build_output`, on by default): a worktree that isn't removed yet
(still inside its idle wait, or kept for an untracked file) loses its `target/` and `build/`
folders, however much of the disk is free, only when all of these hold: its work has landed (commits were made on the branch, per its
reflog, and they are in the default branch; or its upstream was deleted with nothing unpushed); it
has no changes to tracked files; nothing changed its tracked files or index for at least an hour;
and no session or process has its working directory inside it or names it on its command line.
Only folders that git lists as untracked and ignored go, at any depth, that hold no tracked file,
no git checkout anywhere inside, and nothing written in the last hour. Just before deleting,
the agent lists sessions and processes again and re-reads git; any doubt keeps the folders. Its
sources stay until the worktree's own rule removes it.

With `build_output_hours` set (0, the default, leaves this off), such folders also go from a worktree whose
work hasn't landed, or that has changes, once nothing wrote to anything in them for that many hours. As that work
isn't finished, only what is sure to be build output goes: `target/` beside a `Cargo.toml`, `pom.xml` or
`build.sbt`, `build/` beside a Gradle build or settings file, a `CMakeLists.txt` or a `package.json`, with nothing in it that would
keep a worktree (a repo with work of its own or a `.env`, at any depth, as above). A session
that only sits there doesn't keep them, even one that waits for you, as Claude Code's own processes stay in a
worktree for days: it builds again when it goes on. A key or a note someone put into such a folder goes with it, as a
`gradle clean` would take it. They stay while any other program works in the worktree or
names it, a file in them is open, a session that works there wrote to its conversation in the last 3 hours, the
worktree is locked by hand, or by a move that left something there which didn't go along (a lock that names no
process), or any of that can't be told. The folder is first
renamed into the worktree's own git folder, so a session that goes on meanwhile finds all of its build or none.

**Caches:** the entries of a cache folder that were written to least recently (by the newest time
inside each, a few levels deep) go while it is over its cap (never `/`, the home folder or a parent
of it, never through a symlink). A cache is left alone for the pass while the tool that fills it
runs: Xcode or `xcodebuild` for DerivedData, a Gradle or Kotlin daemon (or `gradle`) for
`~/.gradle`, `cargo` or `rustc` for `~/.cargo`; and also when the agent can't list processes. This
is checked again before each entry goes, and trimming stops if the tool started meanwhile.
Built in (`[cleanup] builtin_caches`, on by default), each only when it exists: Xcode's
`~/Library/Developer/Xcode/DerivedData` (40 GB), Gradle's `~/.gradle/caches/build-cache-1` and each
transforms folder (`transforms-*`, `<version>/transforms`; 20 GB each), and cargo's
`~/.cargo/registry/cache/<registry>` (10 GB). A `[[cleanup.caches]]` entry with the same path sets
another cap.

Gradle's build cache is the exception to that wait, as on a busy machine some Gradle always runs:
its entries are single files that never change, so one that goes is only built again. While a Gradle
runs, the ones over the cap go too, oldest first, but never one less than a day old or one a process
has open.

**Leftovers of builds** go on every pass, however much of the disk is free (with `builtin_caches` on;
the modes below hold them back as `caches`): the logs of Gradle daemons that ended (`~/.gradle/daemon`)
an hour after their last write; and after a day files in Gradle's scratch folder `~/.gradle/.tmp` and the
memory dumps of Java programs that ended (`java_pid<N>.hprof`, gigabytes each). Dumps are looked for
directly in the temporary folders (unless `temp-folders` is held back), the home folder,
`~/.gradle/daemon/<version>`, and the worktrees that stay with their main checkouts (none that git
tracks); one moved to another folder stays. Nothing goes that a process has open or names, or when that
can't be told.

A Kotlin/Native toolchain (`~/.konan/kotlin-native-…`, 1 to 6 GB) goes in the same way once no build used
its version for 30 days, by its `.lock` file, which every build writes; Gradle downloads it again when a
project needs it. What the toolchains share (`~/.konan/dependencies`) stays.

**Keeping half of the disk free.** Disks slow down and wear faster as they fill up, so each pass ends
by looking at the free space. With less than `[cleanup] keep_free_percent` (50) of the disk free, what
nothing wrote to for `old_days` (3) goes, caches first, until enough is free; if that isn't enough,
what is older than a day goes too:

- entries of Gradle's build cache; a Gradle version's whole folder in `~/.gradle/caches` that no build
  used that long; Xcode's DerivedData, a project's
  folder at a time; Homebrew's downloads (installed versions stay). A folder is renamed first and then
  deleted, so its tool finds all of it or none;
- what tools downloaded and fetch again by themselves, but only after 30 days: SwiftPM's repositories and
  archives (`org.swift.swiftpm` in the user's cache folder) and Yarn 1's cache. Not uv's and pnpm's, as
  environments and projects can link into those, nor the packages `npx` runs (`~/.npm/_npx`): a running
  one can't always be told;
- the build output of linked worktrees on that disk, merged or not, with changed files or not: a
  `target/` or `build/` folder that git ignores, with no tracked file or git checkout inside, once no
  session or process uses the worktree. This covers every repo the machine offers, not only `--repo`
  ones. Sources, notes and commits stay, and a main checkout keeps its builds.

Nothing goes that a process has open or names, or whose tool runs (Xcode, Swift, Yarn, Homebrew, a Gradle daemon of
that version), and nothing at all when open files can't be listed. A cache with a `[[cleanup.caches]]`
entry keeps to its own cap. This only ever deletes: sessions and builds start as before, however full
the disk is, and with nothing old left it stays that full. The modes below hold it back as `caches`
and `build-output`.

Every three hours the agent also measures what takes the space (Gradle, Android emulators and SDK, iOS
simulators, worktrees, conversations, ...), including what it never deletes, and reports it to the
fleet server (`disk_use` in the machine's resources). The machines screen and the phone app show it
while less than half of the disk is free.

#### Cleanup times from the fleet server

A machine that needs its disk back sooner than others, as it also runs CI, say, can get shorter times from the
fleet server, without touching its `agent.toml`:

```sh
# on the fleet server's host
pooltime server cleanup mini-a --set unclaimed_hours=1,worktree_idle_hours=4,build_output_hours=12,old_days=1
pooltime server cleanup                      # every machine that has times set here
pooltime server cleanup mini-a --clear all   # back to its agent.toml
```

They are `[fleet.machines."mini-a".cleanup]` in the server's `config.toml`, which a running server reads again.
The agent takes them from the answer to its next report, within seconds, and its next pass uses them. They stand
for the keys of the same name in its own `[cleanup]`, and hold while the server is away and over the agent's
restarts (`~/.pooltime/fleet/cleanup-times.json`), or can't read its config. Only these four can be set there, from 1 to
8760 (a year in hours). `build_output_hours` is a rule that is off unless set, so setting it here turns it on, and 0 turns it
off, whatever `agent.toml` has. Whether cleanup runs at all, in which mode and which cleaners (`enabled`, `mode`, `off`,
`report_only`, `build_output`) stays the machine's own setting. An agent older than this ignores them, and one keeps the
times it last heard from a server that goes back to an older version: clear them first, or delete that file and restart the
agent.
`pooltime agent cleanup --dry-run` on the machine says which times the server set and what would go.

The first pass runs 2 minutes after the agent starts, then every `interval_minutes` (default 30),
2 minutes after a session moved to the machine or away from it (with 10 minutes between two passes),
and at once (at most every 10 minutes) while free disk is under the low-disk floor (10 GiB or 5% of
the volume). `[cleanup] enabled = false` turns it off. To see what it would do, or to run it once
now:

```sh
pooltime agent cleanup --dry-run   # print what would go and why each worktree stays
pooltime agent cleanup             # do it now
pooltime agent cleanup --log       # what earlier passes removed (--json for the raw log)
```

## Updates

The fleet server is the version authority: every machine's agent keeps its pooltime on the
server's version by itself, so the fleet stays in step. Update the server (and its pool) and the
machines follow within the hour, or at once with `pooltime fleet update`.

### Update everything from any machine

From a joined admin view (any machine where `pooltime view` runs as an admin):

```sh
pooltime fleet update            # the server's host first, then every machine, with progress
pooltime fleet update --check    # what would happen; nothing changes
pooltime fleet update --no-wait  # ask, and return without following the machines
```

- **The server's host** updates itself to the newest release (or the fleet's pin) in the
  background, as `pooltime server self-update` does: the download is checked, the pool moves onto
  the new binary without closing its port (the old binary is put back if it can't), and the fleet
  server's service restarts. If the newest release is installed but an older one still runs, it
  only moves and restarts. A host that can't update itself this way (Homebrew, a root-owned or
  source-built binary, no pool or fleet server service to restart, or macOS without the
  self-update timer: `pooltime server self-update --timer on` once) is reported with what to do.
- **Every machine's agent** is asked to update now, [one at a time](#one-machine-first): it doesn't
  wait for session turns (sessions keep running; only a command changing sessions still holds it
  for its few seconds), and what didn't work yet is tried again every minute instead of hourly.
  Before it restarts, an agent lets the answers its inference relay carries finish (up to 5
  minutes; new requests wait meanwhile). Restarting an agent does cut the port tunnels and
  `pooltime ssh` connections to its machine (an `rsync` or `scp` over one stops), uploads in
  flight and transcript watches. The command says how many ssh connections it ends and to which
  machines, `--check` too: to spare a long copy, wait for it, or leave the update to the agents,
  which [wait for it themselves](#how-an-agent-updates). The fleet server's restart briefly
  breaks brokered MCP calls; whether it cuts connections depends on how it runs
  ([below](#ssh-connections-and-restarts)).
- **Progress:** one line per machine listed when the command started, as it changes; it ends
  when the server and every machine are there. Machines that are offline, have auto-update off or
  run an agent too old to update itself are listed but not waited for. When an update fails, the
  machines after it stay on their version and the command exits 1. So it does, listing who is
  still behind, when no machine has got further for 20 minutes. While a machine installs, its line says which step
  runs (`running \`brew upgrade\` (up to 5 min)`).
- **The server's self-update failed:** the server keeps running, and naming, its old version, so
  machines that follow it (the default) stay there too. The command says so and waits for them
  only up to that version: fix the server (the line says why it failed) and run it again.
- **First time:** a server older than this command answers that it can't be updated from here;
  run `pooltime server self-update` on its host once.

### One machine first

Machines go to a new version one at a time, whether or not anyone ran `pooltime fleet update`, so
a bad release reaches one machine and not all of them. The server decides whose turn it is:

- Remote machines go before local ones (`location`), and of those the one with the fewest running
  turns. One whose update waits for its turns lets a machine without any go first. Machines that
  are offline, have auto-update off or can't update themselves are passed over. One that doesn't
  begin within 15 minutes, or that Homebrew doesn't offer the version to yet, is tried again later, at
  most an hour apart.
  Set `pooltime agent set --location local` on a laptop: a remote machine that goes offline when
  its turn comes counts as failed.
- The next one goes once the last has been online on the new version for a minute.
- **The first failure stops it**: an update that fails, isn't done within an hour, or leaves the
  machine offline for 10 minutes. The others stay on the version they run. It goes on with the next
  release, when you run `pooltime fleet update` again, or when the machine that failed has been online
  on the new version for a minute after all (it was slow to come back, or you put it right).
- **You are told what failed and what to do**, in the same words everywhere: `mini-2: update to 1.71.0
  failed, still on 1.70.0` (try again with `pooltime fleet update`), or `mini-2: offline since its update
  to 1.71.0` (look at that machine). The top of `pooltime view`'s list says it, its machines page says why
  and which machines wait, the phone app shows it above the sessions until you dismiss it, and
  `pooltime fleet update` and `pooltime agent doctor` say it too. With [push](push.md) on, your phone gets
  one alert for each machine and version, held while you are at a view.

A waiting machine's agent is told the version it already runs, so agents from before this wait too;
`pooltime agent doctor` there says what it waits for. The state is in `rollout.json` in the server's
fleet dir. With `--target latest` on a server that can't look up releases itself, each machine
still finds the newest one on its own, all at once.

### What the machines follow

The server names a target version in the answer to every report (and in `whoami`). By default it
is the server's own version. Change it on the server; a running server uses the change at once:

```sh
pooltime server update-policy                    # the target, self-update state, each machine's versions
pooltime server update-policy --target latest    # the newest release, as each machine finds it
pooltime server update-policy --target 1.28.0    # pin one version (machines newer than it go back)
pooltime server update-policy --target server    # back to the server's own version (the default)
```

A pin must be 1.28.0 or newer, the first signed release: pooltime installs only signed releases
(see [install.md](install.md)), so machines couldn't go to an older one. (Older agents also don't
follow their server: before 1.20.0 they would update past the pin again.) A pin from before
signing that an older server saved still loads; machines on 1.28.0 or newer then report why they
can't go to it instead of trying every hour. The policy is kept in `update-policy.json` in the server's fleet dir.

### How an agent updates

`auto_update = true` (the default) in `agent.toml`; `pooltime agent set --auto-update off` turns it
off (and `on` back on; restart the agent to apply). The agent checks a minute after it starts,
whenever the server's target changes, and every hour:

- **Behind the target** it installs the target the way pooltime was installed on that machine. It
  never goes back to an older version unless the server pins one.
  - **Homebrew** (`chrisjenx/tap/pooltime`): `brew update`, `brew fetch` (the download, while the
    old version still works), then `brew upgrade chrisjenx/tap/pooltime`, non-interactively. An
    upgrade that takes over 5 minutes is stuck: brew and everything it started is ended. When an
    upgrade fails or was killed and left no working `pooltime` command, the newest version in the
    Cellar that runs is linked back, within a minute or so. (So to
    remove pooltime for good, first `pooltime agent service uninstall`, then `brew uninstall --force
    pooltime`: while the agent runs it puts the command back.) The version before stays in the Cellar for that until the next
    upgrade. With `HOMEBREW_NO_AUTO_UPDATE` set in the agent's
    environment `brew update` is left out, and the agent reports the version Homebrew still offers.
    Homebrew installs only the tap's newest release: a machine can end up newer than the target,
    and a pin older than the installed version is reported, not installed.
  - **A release tarball** (a standalone binary, e.g. `install.sh`'s `~/.local/bin`): the release's
    `pooltime-X.Y.Z-<target>.tar.gz` is downloaded and checked against the release's `SHA256SUMS`,
    whose Ed25519 and ML-DSA-65 signatures must check against the keys built into pooltime
    ([signed releases](install.md#signed-releases)); a bad or missing signature, a mismatch, or a
    list that doesn't name the file, is refused. The new binary must run and
    name the version (`--version`) before it replaces the old one, which is kept beside it as
    `pooltime.previous`.
  - **A binary this user can't write** (root-owned `/usr/local/bin`) is reported as "needs root";
    nothing runs `sudo`. Builds from source (`cargo install`, a `target/` build) never update.
- **Then** the new version takes over beside the old one, and gives way to it when it doesn't work
  ([below](#when-a-new-version-doesnt-work)). Sessions keep running: they belong to Claude Code's
  own background supervisor, not to the agent. A pool service on that machine moves onto the new
  binary, without closing its port (`pooltime update --service-only`), once the agent has passed its
  trial.
- **Not mid-turn.** While a session is running a turn, or the agent is running a command that
  changes sessions (a dispatch, reply, stop, rewind), the update waits and looks again every 5
  minutes. It looks again just before the restart too: a turn that started during the install
  holds the restart (the new binary stays installed). After 6 hours of waiting it goes ahead
  anyway: restarting the agent never stops a session.
- **Not mid-copy.** An ssh connection to this machine that is in use holds the update the same
  way, within the same 6 hours: one running a command without a terminal (`rsync`, `scp`,
  `sftp`, a build), or a terminal with something typed or shown in the last 10 minutes. A
  terminal left open doesn't hold it, and neither does a port tunnel. `pooltime fleet update`
  doesn't wait for any of them.
- **Not mid-answer.** Last, it lets the answers its inference relay still carries finish (a
  subagent's, or any session's after `pooltime fleet update`), for up to 5 minutes. New requests
  wait in the relay until the agent has restarted. A command or a move that starts meanwhile puts
  the restart off, and the waiting requests go on.
- **One at a time.** Whatever replaces the binary (an agent, `server self-update`) holds
  `.pooltime.update.lock` beside it (in the fleet dir when that folder can't hold it) through the
  install, the pool move and any rollback; a second updater waits for its next check. Leftover
  staging files of an interrupted install are removed first, and a version already installed is
  not downloaded again (so `pooltime.previous` keeps the version before it).

### When a new version doesn't work

The agent's service starts a small launcher, `pooltime agent launch`, which runs the agent from a
copy of its version and keeps the version before it:

| In the agent's fleet dir | |
|---|---|
| `launcher/pooltime` | what launchd or systemd starts; an update never changes it |
| `slots/<version>/pooltime` | the version that runs, and the one before it |
| `slots.json` | which is which, and the versions that didn't work here, with why |

- **The switch.** The new version starts on standby while the old one still works: it loads the
  config and signs in to the fleet server, and changes nothing. One that can't within a minute never
  takes over. Then the old agent exits and the new one is the agent, on trial, with the old version
  on standby.
- **The trial** ends with the first report the server accepts. If the new agent exits, or the server
  takes no report from it for 3 minutes, the old version is the agent again. While the server
  doesn't answer the old version either, those minutes don't count.
- **Later**, a version that exits 5 times in a row, each time within a minute of its start, gives
  way to the version before it. A config that can't be read, or a second agent, doesn't count.
- **After going back** the `pooltime` command is put back on the version that runs, and the machine
  reports the update as failed. It doesn't try that version again until `pooltime fleet update` is
  run, or the fleet's target is another version. The command stays on the new version when a pool or a
  fleet server on that machine already runs from it: its database may not open in an older one.
- **A newer version you install by hand** is tried the same way when the service starts again
  (`pooltime agent restart`), also with auto-update off.
- **A service from before the launcher** (pooltime 1.69 or older) is moved onto it by its agent, 5
  minutes after it started on a version that has the launcher, if auto-update is on. That is a
  restart, so it waits for turns, copies and answers as an update does; when the server doesn't hear the agent within 3 minutes of it, the service is put back as
  it was. A headless launchd daemon can only be changed by root: run `pooltime agent service install
  --headless` on that machine once, at its own terminal or over plain `ssh`: a `pooltime ssh`
  connection ends with the agent, halfway through. Until then its agent replaces itself in place, and can't go back.
- **An agent run by hand** (`pooltime agent run`) has no launcher and replaces itself in place.
- A version from before the launcher can't be run by it, so a fleet pinned to one shows such
  machines as blocked.

An older fleet server names no target: its agents follow the newest release instead, as before.
A report answer the agent can't read changes nothing: it keeps the last target.

### Seeing where it stands

- `pooltime agent restart` on a machine (also over `pooltime ssh`) restarts its agent, and is
  the fix when macOS refuses to start it: launchd can hold a service to the exact binary it was
  loaded with, and then refuses the one an update put there (`EX_CONFIG`, "needs LWCR update").
  Don't use `launchctl kickstart -k` after an update: it doesn't load the service again.
- `pooltime agent doctor` on a machine: whether the agent's service runs, or launchd refuses it;
  whether the launcher runs it, and versions that didn't work here; a
  missing `pooltime` command or a stuck Homebrew upgrade; auto-update on or off, the machine's version against the
  fleet's target, why it can't update (needs root, Homebrew can't go back, a source build), and
  the last attempt with its result.
- `pooltime server tokens` and `pooltime server update-policy` on the server: each machine's
  pooltime and Claude Code versions and its update state (`current`, `behind`, `deferred`,
  `failed`, `blocked`), from the server's `machine-versions.json`, so it works with the server
  stopped.
- `pooltime view`'s machines page: each machine's versions, an amber note when its update is
  behind, waiting, failed or blocked, and which machines wait for one whose update failed.

### The server and its pool: `pooltime server self-update`

The fleet server's own host (a pool and fleet server installed from a release tarball) updates
only when asked: it is off by default.

```sh
pooltime server self-update --check    # is a newer version to go to? changes nothing
pooltime server self-update            # asks first; --yes (or -y) without a terminal
pooltime server self-update --timer on # run it every 6 hours (a systemd user timer; launchd on macOS)
pooltime server self-update --timer off
```

It moves to the newest release, or with a pinned policy (`update-policy --target X.Y.Z`) to the pin
and never past it (and never back from a newer version). Carefully, because the pool must not go
down:

1. The release tarball is checked against the signed `SHA256SUMS` ([signed
   releases](install.md#signed-releases)), and the new binary must run and name the
   release before it replaces the old one (kept as `pooltime.previous`). Any failure changes
   nothing.
2. The pool moves onto it without closing its port (the supervisor re-executes in place, as
   `pooltime update` does). If it can't, the pool keeps serving the old version and the old binary
   is put back.
3. The fleet server's service restarts onto it (a server inside `pooltime serve` moved with the
   pool). Its machines then follow within the hour. With neither a pool service nor a fleet server
   service to move, it says what is left to restart and doesn't record the update as done.

Only a binary this user can write is replaced, and `--timer on` refuses an install it could never
update (root-owned, Homebrew, a build from source). Homebrew installs use `pooltime update`. A
root-owned `/usr/local/bin/pooltime` run by user services is reported as "needs root"; self-update
never runs sudo. Update such an install by hand:

```sh
# as root: install the release binary into /usr/local/bin
curl -fsSL https://raw.githubusercontent.com/chrisjenx/pooltime/main/install.sh | sudo env POOLTIME_INSTALL_DIR=/usr/local/bin sh
# then as the service user: move the pool without closing its port, restart the fleet server
pooltime update --service-only --yes
systemctl --user restart pooltime-fleet-server
```

Or install pooltime where the service user can write (`install.sh`'s default, `~/.local/bin`) and
install the services from there, so self-update can do it. The last attempt is kept in
`self-update.json` in the fleet dir and shown by `pooltime server update-policy`. To undo an update
by hand, move `pooltime.previous` back over `pooltime` and run `pooltime update --service-only
--yes`.

### Claude Code

Claude Code updates itself: a native install checks in the background and installs new releases
(`claude update` does it now). `DISABLE_AUTOUPDATER=1` (or `DISABLE_UPDATES`) in a profile's
`settings.json` `env` turns that off; with [shared settings](#shared-claude-files) it is off on
every machine. Homebrew's `claude-code` cask updates with `brew upgrade` instead.

The server tells each agent the newest Claude Code any online machine runs. An agent whose Claude
Code is older runs `claude update`: at most every 6 hours, never while a turn runs, only with
`auto_update` on, and not when it would be pointless. With Claude Code's updates turned off, on
the stable channel (`autoUpdatesChannel`, which updates on that channel's schedule), or installed
with Homebrew, the agent leaves it alone and says why once in its log. `pooltime agent doctor` warns
when this machine's Claude Code is older than the fleet's newest and could update, or when its
updates are off; on the stable channel or a Homebrew cask it only says so.

#### Sessions on an older Claude Code

A background session keeps running the Claude Code it started on until `claude respawn` restarts it.
The agent does that by itself once a newer version is installed, for a session that has done nothing
for 10 minutes. It leaves a session alone while a turn, subagent, background shell, MCP task or
monitor runs, while it waits for your answer, while a terminal has it open, while it moves, and when
its folder is gone. Session crons and `/loop` wake-ups carry on after a respawn; MCP servers
reconnect, and the next message may have to fill the prompt cache again.

Sessions are respawned one at a time: the next one in a profile waits until the last has run the new
version for a minute. When a respawn fails, or the session is not running or still on its old version
after that minute, the agent stops respawning that profile's sessions by itself until a newer version
is installed or the agent restarts, and says why in its log and on the outdated sessions. So a broken
release costs one session at most. A message sent to a session during its respawn waits for it, and is
refused after 30 seconds.

`[respawn]` in `agent.toml` sets the idle time and turns this off, as does
`pooltime agent set --auto-respawn off`. To respawn sooner, whatever the setting:

```sh
pooltime fleet respawn my-session    # its id, the start of its id, or its name
pooltime fleet respawn --all         # every running session on an older version; it names the
                                     # machines it can't tell for
```

`Ctrl+L` in the view does it for the selected session, and
`POST /fleet/v1/sessions/{id}/respawn` for any client (the answer's `model_change` is `applied`,
`after_turn` or `next_start`). A busy session is respawned when its work ends (it is given up after a
day). Peeking at a session on an older version shows both versions. Agents and servers with the
`respawn` capability do this; each running session's row carries `claude`: the `version` it runs, the
newer installed one (`update`), `pending` and `error`.

A daily CI job (`.github/workflows/claude-compat.yml`) runs the latest Claude Code release, with a
fake model upstream, against what fleet mode depends on: what the agent reads (`claude agents
--json`, `--bg` sessions, `state.json`, stop and remove), `←` leaving `claude attach` through the
view's relay, the text of `claude agents` the view copies, and the built-in `/` commands the view
offers. When it breaks it opens an issue; when only the `/` commands changed, the run's
`cc_commands` artifact is the new `src/fleet/view/cc_commands.json`.

A view says so in its status line when a newer release is out; it never replaces itself, because
`pooltime update` also moves the pool service on that machine.

## Shared Claude files

Agents can keep Claude Code's own files the same on every machine: settings, skills, rules, user
MCP servers, plugins and project memory. Claude Code is not told anything; it just finds the
files. Only the agent's default profile is ever written (see [Profiles](#profiles)).

There are two ways, one per machine:

- **Through the fleet server** (`--server`, recommended): every machine pushes and pulls through the
  always-on fleet server, so it works with any machine, the laptop included, switched off. It also
  carries user-scope MCP servers and the server's [secrets](#secrets-for-mcp-servers).
- **Through a shared folder** (`--dir`): a shared filesystem, such as CephFS, mounted on every
  machine. Folders are symlinked into it.

Credentials are never shared either way: the keys listed under [Kept per machine](#kept-per-machine),
every delivered secret, and any `env` value that is more than a `${VAR}` reference and either is
named like a credential (`TOKEN`, `KEY`, `SECRET`, `PASSWORD`, `PASS`, `AUTH`, `CREDENTIAL`, `PAT`,
`COOKIE`, `SESSION`, `DSN`, `WEBHOOK`, `PRIVATE`) or looks like one (a password or token in a URL,
a well-known token prefix, a long random value) stay in each machine's own `settings.json`.
Claude Code settings such as `MAX_THINKING_TOKENS` (anything starting `MAX_` or ending `_TOKENS`)
still sync.

### Through the fleet server

```sh
pooltime agent share --server --seed   # on the machine whose Claude files everyone starts from
pooltime agent share --server --join   # on every other machine
```

`agent join` asks too (answer `server`). A running agent picks the setting up within seconds and
syncs every 15 seconds. The fleet server keeps each profile's files in `sync.db` beside its
`fleet.db`, by profile id (`claude-personal` for `~/.claude-personal`).

| What | Where it lands on each machine |
|---|---|
| `settings.json` | the profile's `settings.json`, minus the [machine-local keys](#kept-per-machine), each machine's own values kept |
| `CLAUDE.md`, `CLAUDE.local.md`, `keybindings.json` | the same files |
| `skills`, `rules`, `hooks`, `commands`, `agents`, `output-styles` | every file in those folders, one by one (no symlinks), the executable bit kept |
| User-scope MCP servers | `mcpServers` in the profile's `.claude.json` (`~/.claude.json` for `~/.claude`); nothing else in that file is read or written |
| A repo's local-scope MCP servers (`claude mcp add` in the repo) | `projects[<repo>].mcpServers` and `disabledMcpServers` in the profile's `.claude.json`, under the main checkout of the same repo on each machine wherever it is cloned; nothing else in that file is read or written |
| Repo trust | `projects[<repo>].hasTrustDialogAccepted` of the same repo on each machine: a repo you trusted on one machine is trusted on the others |
| Project memory | `projects/<project>/memory/` of the same repo on each machine, wherever it is cloned |
| Each repo's `.claude/settings.local.json` and `CLAUDE.local.md` | the same files in the same repo; `permissions` in `settings.local.json` stays on each machine (approved commands often hold a typed-in token) unless `[share] repo_permissions = true`, and pooltime's own `statusLine` there (`pooltime statusline --project`) always does: each machine puts its own in |
| The status line inside pooltime's | the command the pooltime status line runs before its own part, so every machine shows the same line |
| Scripts the status line or a hook runs | the same files in the config dir: a file at its top with a script extension (`statusline-command.sh`, `notify.sh`, `.py`, `.js`…) or under `scripts/` or `bin/`, named by the `statusLine` command, its inner one or a hook command; the executable bit kept |
| [Default colours by project](#default-colours-by-project) | `[colors]` in the agent's `agent.toml`, home paths fitted to each machine |
| Plugins | enabled plugins this machine lacks are installed, for the user or for a repo; a marketplace it doesn't know is added first |
| Whether Claude Code's diff panel is closed | `plugins/store/cc-plugin-diff_builtin-*.json`, the built-in diff mod's own store: Claude Code opens the panel by itself once Claude edits a file in a terminal 144 columns wide or more, until you close it, so a panel you closed on one machine stays closed in sessions on the others (and one you open again with `/diff` opens there too). Other mods' stores stay on each machine |

- **Project memory** is matched by repo: the repo's `origin` URL (`git@github.com:me/app.git` and
  `https://github.com/me/app` are the same repo), or for a folder with no origin its path inside
  a repo root (the repo roots folder itself counts too). The agent looks at its repos, every folder
  in its repo roots, and the roots. Memory of a repo a machine hasn't got stays off that machine
  (and is never deleted because of it). A repo cloned twice on one machine uses the first.
- **Paths in memory:** a memory file's mention of its own repo's folder (`/Users/me/git/app/src`
  or `~/git/app/src`) is shared as a marker and written back as that machine's clone, under home as
  `~/…` (`~/src/app/src` on a mini that cloned it to `~/src/app`); other home paths are swapped as
  in every shared file. Only a whole path counts (not one inside a longer path or name). The seed
  also adds the rule `rules/portable-paths.md` (described under [Kept per machine](#kept-per-machine))
  once, when its profile has a `rules` folder; the other machines get it through sync. It also
  adds and keeps current `rules/pooltime-fleet.md` (see the fleet rule under
  [Kept per machine](#kept-per-machine)), after its first pass reaches the server. A machine on
  an older pooltime writes the marker as it is; once updated, the agent replaces a marker it finds
  in a memory file with that machine's clone.
- **Memory of a moved repo:** Claude Code keeps memory under the project's path, so a repo moved or
  renamed leaves its memory behind in a folder nothing uses. `pooltime agent doctor` lists those
  folders (it looks only at the paths `.claude.json` and the folder's own transcripts name, never
  the whole disk); merge one into the repo's live memory, before seeding if you can:

  ```sh
  pooltime agent share --adopt-memory -Users-me-git-old-name app    # a slug doctor listed
  pooltime agent share --adopt-memory ~/git/old-name app             # or the project's old path
  ```

  Files the live memory lacks are added, lines of the old `MEMORY.md` index it lacks are added to
  it, and where both have a file with different text the live one is kept. Given the old path,
  mentions of it in the adopted files are rewritten to the repo's. Only a memory folder of the
  profile (`projects/<slug>/memory`) whose project folder is gone is accepted; anything else is
  refused. The old folder is moved to `~/.pooltime/fleet/memory-adopted/`, so nothing is lost.
- **A repo's local-scope MCP servers** follow the same rules as user-scope ones below
  (deny-by-default, literal values and whole entries with a credential stay on their machine, a
  broker entry stays local). They are keyed by repo like memory. Claude Code reads a repo's
  local-scope servers only under its main checkout's git root (symlinks resolved), for the main
  checkout and every worktree; the agent reads and writes that entry only (making it if missing,
  matching a symlinked spelling of the path) and never touches another one. An entry with no server
  and nothing disabled (Claude Code writes `"mcpServers": {}` for every folder it opens) has no say:
  it removes nothing and gets the fleet's servers. A clone that moved meets the fleet's copy as at
  first contact, the servers of both kept. Disabling a server only this machine has stays on this
  machine. A `.claude.json` that isn't valid JSON is never written; the machines screen says so.
  Before a change from the server the agent keeps the entry as it was under
  `~/.pooltime/fleet/sync-backup/mcp-project/<time>.json` (mode 0600, the last 10).
- **Repo trust** follows you, not the clones: a repo is trusted on the machines that sync only
  when you trusted it on one (Claude Code's trust prompt, or `pooltime agent trust`), as
  `repos/<repo>/trust.json` in the bundle. Trusts the agent granted (for its `--repo` repos, or
  from the bundle) are recorded and never synced as yours; trust found before a fleet dir's first
  pass, with no record yet, counts as the agent's (claim it with `pooltime agent trust NAME`).
  The fleet is one trust domain: any machine holding a machine token can publish a repo's trust
  to every other machine, so add only machines you trust as much as the laptop. A trust can't be
  revoked through sync yet: untrusting a repo on one machine leaves it trusted on the others
  (untrust it on each). A trust is recorded for the repo, and on each machine it applies to the
  folder that repo's clone is in; Claude Code's own trust is by path, so a stale trust left at a
  path counts for whatever repo is cloned there now.
- **The pooltime status line** (`pooltime statusline --wrap <profile>`, from
  `connect --statusline`) is rewritten to each machine's own `pooltime`; a machine with no
  `pooltime` keeps its own status line. The status line it runs inside (kept in the profile's
  pooltime snapshot, `~/.pooltime/run/profiles/<profile>.json`) syncs too, home paths swapped: a
  machine with a snapshot gets it there (nothing else in the snapshot changes), one without gets
  `~/.pooltime/fleet/statusline-prior-<profile>.json`, which the wrapper runs when the snapshot has
  none. A repo whose tracked settings set a status line of its own gets the pool line added through
  its `.claude/settings.local.json` on every machine (see
  [Repos with their own status line](profiles.md#repos-with-their-own-status-line)): the agent
  keeps it in step for the profile's and its own repos every minute, and before a session starts in
  a repo (one just cloned too). Scripts it, the `statusLine` or a hook names inside the config dir sync with it, through the
  same credential check as every file (a script that seems to hold one stays put, and the machines
  screen says "hook points at a script that couldn't sync"). Once synced, a script keeps syncing
  while it exists; deleting it deletes it everywhere.
- **Repo permissions:** with `repo_permissions = true` under `[share]` in `agent.toml` (off by
  default), `permissions` of each repo's `.claude/settings.local.json` syncs as well, except each
  rule the credential check flags (one with a typed-in token), which stays on its machine and is kept
  there when the shared rules come in. A machine with it off keeps its own rules and passes the
  shared ones on unchanged; turn it on everywhere to share the rules both ways. When a machine
  turns it on, its rules first join the fleet's (the rules it lacks are added to its file, kept as
  it was under `~/.pooltime/fleet/sync-backup/repo-settings/`, mode 0600, the last 10), so a second
  machine never replaces the first one's rules; from then on a rule removed anywhere is removed
  everywhere.
- **MCP servers** are shared deny-by-default. Of each entry only `type`, `command`, `args`, `url`,
  and the `env` and `headers` values made only of `${VAR}` references are shared; any other field
  and any literal value stays on its machine (and is kept there when the shared entry comes in).
  A whole entry stays on its machine when it names the machine (the `pooltime` entry, which holds
  this machine's MCP key, or a server on `127.0.0.1`/`localhost`) or has a credential written into
  its `command`, `args` or `url`: a value after a flag such as `--api-key`, `--token`, `-k` or
  `--header`, an `Authorization` or `Bearer` value, a `NAME=value` assignment (`-e GITHUB_TOKEN=…`,
  `sh -c "API_KEY=… …"`), a password in a URL or connection string (`postgresql://u:p@h`), a
  well-known token prefix (`ghp_`, `github_pat_`, `sk-`, `xoxb-`, `AKIA`, `glpat-`…), a
  token-looking URL path segment (letters and digits, or 24 or more letters alone) or a long
  random-looking value. A value partly made of a
  reference (`Bearer sk-… ${X}`) counts as literal. Write `"Authorization": "Bearer ${MY_TOKEN}"`
  (or `--header "Authorization: Bearer ${MY_TOKEN}"`) and set `MY_TOKEN` as a
  [secret](#secrets-for-mcp-servers) to share the entry whole.
- **Credential check:** before every push each file is checked for a credential: a well-known
  token prefix, a private key block, a JWT, a password or token in a URL, or a credential-looking
  value next to a credential-sounding name (`password: …`, `"apiKey": "…"`, `X-API-Key: …`,
  `GH_PAT=…`, `Password=…;`), flag (`--token …`, `-p …`, `-u user:pass`) or auth scheme
  (`Bearer …`, `Basic …`). After a name or flag the value has to look like a credential: a
  well-known token prefix, or a long random-looking string of mixed case and digits. So
  `cargo test -p my-crate`, `Auth: OAuth2` or `password: see the keychain` don't count, and neither
  does a random-looking string on its own, such as a git commit hash. A file that seems to hold one is not synced, and the machines screen names the file
  (never the value). Move the value to a secret or an environment variable.
- **Plugins:** only the seed publishes the sources of the marketplaces it knows (not their install
  paths). A plugin enabled in the shared settings and missing here is installed with
  `claude plugin install`, after `claude plugin marketplace add` for a marketplace this machine
  doesn't know (from `extraKnownMarketplaces` in the profile's settings or the seed's list). A
  plugin enabled in the `.claude/settings.json` or `.claude/settings.local.json` of a repo you
  trusted (on this machine or, synced, on another) and that isn't installed for that repo is
  installed with `claude plugin install <id> --scope project` (or `--scope local`), run in the repo.
  A marketplace only the repo's own settings name is never added: a cloned repo can't bring one in.
  Each is tried at most hourly. A plugin whose marketplace no machine knows is still tried (Claude
  Code may know it), and named on the machines screen until it installs. pooltime's own plugin,
  where it is installed for the user in the synced profile, is also brought up to date
  (`claude plugin update`) when the agent starts and once a day: Claude Code doesn't do that by itself for a plugin from here, and
  its skills and hook go with the agent.
- **Changes** are copied file by file. A change made on one machine reaches the others; deleting a
  file deletes it everywhere. When two machines changed the same file before syncing, JSON files
  are merged key by key where they can be; otherwise the newer edit wins (an edit time ahead of
  the server's clock counts as when the server got it) and the other copy is kept on the server
  under `sync-conflicts/<profile>/` in its fleet dir, named `<file>.<machine>.<time>-<n>`.
  `pooltime server sync` lists them; the machines screen counts them.
- **Guards against losing files:**
  - A folder that is missing or can't be read whole (a memory folder moved away, a permissions
    problem) never counts as deleted, and neither does a file that can't be read.
  - A pass spreads at most 5 deletions, and no more than a quarter of one folder's files (two or
    more, so emptying a folder of 2 or more files counts): past that, the deletions wait and the
    machines screen says `held back: run pooltime agent share --confirm-deletes`. If they are
    meant, run that on the machine; the next pass spreads them. Deleting a single file, such as the
    only `CLAUDE.md` or the only skill, spreads as usual.
  - A folder that was missing at the previous pass and is back (a wiped and recreated config dir,
    a memory folder moved back) gets the server's copies of the files it lacks, unless the deletion
    is confirmed.
  - `settings.json`, a repo's settings or the MCP servers losing most of their keys (settings with
    4 or more, servers with 2 or more) is held back the same way.
  - A change that fails to apply 3 times is skipped until it changes again.
- **History and restore:** the server keeps the 10 copies before the current one of every file,
  overwritten or deleted. On the fleet server:

  ```sh
  pooltime server sync restore claude-personal config/CLAUDE.md               # list the copies
  pooltime server sync restore claude-personal config/CLAUDE.md --version 42  # bring one back
  ```

  A restored copy is a new change every machine takes on its next pass. After a mass deletion
  confirmed by mistake, `pooltime server sync restore claude-personal --deleted-since
  2026-12-18T09:00:00Z` brings back every file deleted since then. Conflict copies, and a deleted
  file's content and history, are dropped after 30 days.
- **Limits:** a profile holds at most 50 MiB and 20,000 files on the server; a push past that is
  refused. A machine can read and write only the profiles it reports serving.
- **First contact:** a joining machine takes the server's copy of each file it also has, keeping
  its own under `~/.pooltime/fleet/sync-backup/`. The seed's copy wins instead, at its first
  contact only. A file this machine has that was already deleted on the server is neither deleted
  here nor sent back, until it is edited here.
- **MCP servers are never replaced wholesale:** at first contact (the seed's too) a machine keeps
  every server it has and adds the server's, and sends the union back. Two machines writing the
  servers at once are merged by server name on the fleet server; a server that the pushing
  machine's last agreed copy had and its new copy lacks stays removed. A union can still bring back
  a removed server in two cases: the other machine's concurrent change still has it and the
  pushing machine never saw it, or a machine joins again with no sync state (its state dir wiped)
  while it still has the server. Remove it again once the fleet has settled. A server kept local on
  a machine (it holds a literal credential) never takes part: that machine keeps sending the
  fleet's entry of the same name unchanged, so it neither removes nor overwrites the others' copy,
  and the fleet's copy never replaces the local one. Before a copy from the server changes
  `mcpServers`, the agent keeps this machine's own as they were (literal values and fields that
  never sync included) under `~/.pooltime/fleet/sync-backup/mcp/<time>.json`, mode 0600: one per
  change, the last 10 and none older than 30 days.
- Files over 1 MiB, symlinks to files, symlinks to folders outside the profile and `.DS_Store` are
  left out.
- An older fleet server has no config sync: the machines screen says `the fleet server keeps no
  config: update pooltime on it` and nothing is touched.

**Trust:** any machine token can push skills, hooks, commands, settings and enabled plugins, which
run on every machine that syncs. Giving a machine a token is giving it code execution on all the
others; revoke a lost or retired machine at once (`pooltime server revoke NAME`).

### Secrets for MCP servers

The fleet server can hand environment values to machines that ask for them, which put them in
their default profile's `settings.json` `env`: for example `GITHUB_PERSONAL_ACCESS_TOKEN`, which
the github MCP plugin reads (`${GITHUB_PERSONAL_ACCESS_TOKEN}` in its server entry). Delivery is
off until each machine names the profile that takes them, which must be its agent's default
profile:

```sh
pooltime agent share --secrets-profile claude-personal   # on each machine that should get them
pooltime agent share --secrets-profile ""                # off again; the values are taken out
```

On the fleet server:

```sh
gh auth token | pooltime server secret set GITHUB_PERSONAL_ACCESS_TOKEN   # value from stdin, never an argument
# (gh needs no copy by hand: the laptop publishes it, see Command-line sign-ins from the laptop)
pooltime server secret set MY_TOKEN       # on a terminal: a hidden prompt
pooltime server secret set DB_PASSWORD --machines mini-1,mini-2   # only those machines get it
pooltime server secret list               # names, when each was set and for which machines
pooltime server secret rm MY_TOKEN
```

- Names are environment variable names (`A-Z`, `0-9`, `_`). The pool's own key and endpoint
  (`ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL` and the other `env.*` keys under
  [Kept per machine](#kept-per-machine)) are refused, and so is any name that changes what
  programs run or load: `PATH`, `HOME`, `SHELL`, `NODE_OPTIONS`, `BASH_ENV`, `PYTHONPATH`,
  `GIT_SSH_COMMAND`, `GIT_ASKPASS`, `SSH_ASKPASS`, `NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`,
  `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `JAVA_TOOL_OPTIONS`, `XDG_CONFIG_HOME`, `PROMPT_COMMAND`
  and the like, and anything starting `DYLD_`, `LD_`, `GIT_CONFIG_`, `NPM_CONFIG_`, `ANTHROPIC_`,
  `CLAUDE_` or `POOLTIME_`.
- A secret set with `--machines` goes only to those machines; without it, to every machine that
  takes secrets.
- Agents fetch them every minute (`GET /fleet/v1/secrets`, machine tokens only), write each into
  `env` and take out the ones the server no longer has, putting back whatever the name held there
  before the first delivery. They keep the names, and those earlier values, in
  `~/.pooltime/fleet/secrets-<profile>.json` (mode 0600); the names are saved before the settings
  change, so a value written is always known as a secret.
- Delivered secrets are machine-local keys: never shared through either backend.
- `pooltime server revoke NAME` stops delivery to that machine; its agent also takes the values it
  wrote out of its settings when the server refuses its token.
- Values live in the server's `sync.db` (mode 0600) and never appear in a log, report or CLI
  output.

### Command-line sign-ins from the laptop

Tools you are signed in to on the laptop (`gh`, and any other command-line tool you name) work
in every session on every machine, with no sign-in there: the laptop's agent reads each tool's
current credential and publishes it as secrets (above), which every machine that takes secrets
puts in its Claude Code settings' `env`.

```sh
# On the fleet server, once: this machine may publish its sign-ins.
pooltime server secret allow-adopt laptop
# On the laptop:
pooltime agent credentials list               # the tools, whether each is signed in here (never a value)
pooltime agent credentials adopt --dry-run    # what would be published
pooltime agent credentials adopt              # publish now (or name some: adopt gh)
pooltime agent credentials adopt --auto on    # and every new sign-in, each minute (the agent does it)
pooltime agent credentials adopt --auto off   # stop (what was published stays: secret rm NAME)
```

- **Built in:** `gh`. The agent runs `gh auth token` and publishes it as `GH_TOKEN` (read by `gh`,
  and by git through `gh auth setup-git`) and `GITHUB_PERSONAL_ACCESS_TOKEN` (read by the github
  MCP plugin). A machine's sessions then use your GitHub account; one with a `gh` login of its own
  still prefers `GH_TOKEN` there. The agent's own pull request lookups use it only where the machine
  has no `gh` login that works.
- **Any other tool** is a few lines of `~/.pooltime/fleet/agent.toml` on the laptop: a command that
  prints the credential (one word on stdout, exit 0 when signed in) and the variables it goes
  into. `unset` names more variables to take out of the command's environment (others the tool
  would print instead of its own sign-in; `gh`'s are `GITHUB_TOKEN` and the enterprise ones). A
  `[[credentials.tools]]` named like a built-in one replaces it, and `skip` leaves tools out:

  ```toml
  [credentials]
  adopt = true
  skip = []

  [[credentials.tools]]
  name = "mytool"
  command = ["mytool", "auth", "print-token"]   # a full path, or found on PATH, in ~/.local/bin, /opt/homebrew/bin, /usr/local/bin
  env = ["MYTOOL_TOKEN"]
  unset = []                                    # optional
  ```

  Wrap a tool that prints more than the credential in `sh -c '…'`. The names follow the secret
  rules above (no `PATH`, `ANTHROPIC_*` and the like), at most 16 per tool.
- **A copy, not a move.** It suits credentials that stay valid while copied: an API key, a GitHub
  OAuth token. A sign-in whose refresh token rotates would sign the copies out; MCP sign-ins move
  to the broker instead ([below](#moving-this-machines-sign-ins-to-the-broker)).
- **When it is sent.** Each pass runs every tool's command with the tool's own variables taken out
  of its environment (so it reports its own sign-in). A tool that isn't installed, isn't signed
  in, or prints anything but one word is skipped, and nothing on the server changes. A sign-in is
  sent when it differs from the last one published from here, and again every 6 hours; the agent
  keeps a digest of what it sent (never the value; keyed with a random key of this machine's) in
  `~/.pooltime/fleet/credentials-adopted.json`. Signing in again on the laptop (a new token)
  reaches every machine within about two minutes.
- **Who may.** Only a machine the owner named with `pooltime server secret allow-adopt MACHINE`
  (`--off` takes it back; `pooltime server revoke MACHINE` does too), so a stolen machine token
  alone can't put values in every machine's settings. `pooltime server secret list` shows
  `adopted from laptop (gh)`. The same grant lets the machine share its Bitwarden login with the
  fleet (`pooltime secrets share`), so it is a trust grant: anyone holding that machine's token
  can replace the login every machine's deploys use (with one of the same account; see
  [Deploy keys](secrets.md)).
- **The admin's choice wins.** A name set with `pooltime server secret set` (a fine-grained
  `GITHUB_PERSONAL_ACCESS_TOKEN`, say) is never replaced by a published value: `adopt` says it was
  left as set. To let the laptop's sign-in take it over, `pooltime server secret rm` it first and
  run `pooltime agent credentials adopt`.
- **Removing it.** Signing out on the laptop doesn't remove the published copy (a tool that can't
  be read is skipped, never taken as signed out): `pooltime server secret rm GH_TOKEN` does, and
  the laptop doesn't publish that same value again. A new sign-in there (a different token) is
  published as usual.

### MCP servers that sign in (OAuth)

Servers such as linear, slack and sentry sign in with OAuth, and their tokens can't be copied: they
are credentials, and refresh tokens rotate, so two machines holding one copy sign each other out.
There are two ways to have them on every machine: the fleet server signs in once for all of them
([the MCP broker](#one-sign-in-for-every-machine-the-mcp-broker)), or each machine signs in
itself ([below](#signing-each-machine-in)).

#### One sign-in for every machine: the MCP broker

The fleet server is its own OAuth client of each server: you sign it in once, from any device, it
keeps the only refresh token and refreshes it, and every machine reaches the server through it.

```sh
# On the fleet server:
pooltime server mcp login linear --url https://mcp.linear.app/mcp
pooltime server mcp login home-assistant --url https://ha.example.com/mcp_server/sse
pooltime server mcp list                # status, token expiry, last refresh; never a token, nor a URL's query
pooltime server mcp logout linear       # machines take it out within a minute
```

`login` prints a link: open it on any device (a phone works), approve, and the browser comes back
to the fleet server's public URL (`/fleet/v1/mcp-callback`), which finishes the sign-in. The link
works once, for 10 minutes; the callback takes only a `state` the server issued, once. So the
public URL must be reachable from that device: set it first with
`pooltime server join-url https://fleet.example.com --trust system` if machines don't already join
that way. From the laptop, `pooltime agent mcp login NAME` signs the server in with the browser
coming back to the laptop instead, for any server it uses, Slack's included
([below](#signing-the-broker-in-from-the-machine-with-the-browser)).

- **Discovery.** The server follows the MCP authorization spec: protected-resource metadata (from
  the 401's `WWW-Authenticate`, else the `/.well-known/oauth-protected-resource` URLs), the
  authorization server's metadata, dynamic client registration, PKCE (S256) and the `resource`
  parameter. Linear and most remote MCP servers register clients dynamically. A server that
  doesn't, such as Slack's, is signed in the way its Claude Code plugin signs in, with the
  plugin's own client id and a localhost callback and no app of yours: see
  [Signing the broker in from the machine with the browser](#signing-the-broker-in-from-the-machine-with-the-browser). Otherwise it
  needs an OAuth app you register with it, whose redirect URL is what
  `pooltime server mcp callback-url` prints:
  `pooltime server mcp login NAME --url URL --client-id ID [--client-secret]` (the secret is read
  from stdin, never an argument).
- **Checks.** A sign-in is refused when the resource metadata is on another origin than the MCP
  server, names a resource that doesn't cover its URL (the same URL, a path prefix or the
  origin), or when the authorization server's metadata names another issuer than the one it was
  found as. The broker never connects to a private, link-local, shared (CGNAT) or local address
  (checked after DNS, at every connection), except loopback for an MCP server on the fleet
  server's own machine; so a server on your LAN can't be brokered. A URL with a `*` or a
  fragment is refused. Errors name a coarse class (`could not connect`, `timed out`), never the
  system's text.
- **Who may do what.** Adding a name, pointing it at another URL and signing it out are the
  owner's: `pooltime server mcp` on the server (or an admin token). A joined machine may sign a
  name the server already brokers in again, at the same URL (after `needs_login`; never one of
  the work profile's):
  `pooltime agent mcp login linear` (the URL is the server's; `--client-id`, `--scope` and
  `--profile` as for `server mcp login`). It may add a new name only with the grant that lets it
  hand the broker its own sign-ins ([Who may](#moving-this-machines-sign-ins-to-the-broker):
  `pooltime server secret allow-adopt MACHINE` or `server mcp allow-adopt MACHINE --profile ID`),
  never in the work profile, nor at a private address or the fleet server's own machine. So a
  machine token can't redirect a server, not even by signing it out and in again. A sign-in
  completes only if the name still points where it did when the sign-in started (else: start it
  again).
- **Refresh.** An access token is refreshed a minute before it expires (or at half its lifetime,
  when that is shorter), or when the server refuses it, under one lock per server (plus a file
  lock, so a restart's overlapping process can't refresh at once). A refused refresh
  (`invalid_grant`) marks the server `needs_login`: sign in again. A network error or 5xx is
  `error` and the refresh token is kept; refreshes then back off (5 seconds, doubling up to 5
  minutes), and meanwhile requests fail at once (or use the old token while it is still valid)
  instead of each waiting on the dead server. A refresh runs to the end, and stores the rotated
  refresh token (retried; a failure is logged as an error), even when the request that started
  it goes away. A sign-in finishing meanwhile takes the same lock, so a refresh can't write an
  older sign-in's tokens over it, and a refresh never brings back a server signed out meanwhile.
- **Storage.** `~/.pooltime/fleet/mcp.db` (mode 0600, beside `fleet.db`): tokens, client
  registrations and pending sign-ins (only a hash of each `state`). Nothing in it is ever served,
  logged or printed. `pooltime server mcp` run as root gives the file back to the fleet dir's
  owner (the service user); run as another user it warns.
- **Profiles.** A sign-in belongs to a profile id (`--profile`, default `claude-personal`; from a
  machine, its agent's default profile). Machines use the ones of their default profile.
- **One repo.** `--repo` binds a sign-in to one repo, for a server whose account is per project
  (a Sentry or Linear workspace per client): see [Per-repo sign-ins](#per-repo-sign-ins).
- The broker's connections ignore `HTTP(S)_PROXY`, so the address checks above are the ones that
  apply.

#### Signing the broker in from the machine with the browser

`pooltime agent mcp login`, run on the laptop, signs the fleet server in to an MCP server the way
Claude Code signs in to it there: the browser comes back to the laptop
(`http://localhost:PORT/callback`, the redirect form Claude Code uses), and the laptop hands the
sign-in to the fleet server. No app of yours, no secret, and the fleet server's public URL need not
be reachable from the browser.

```sh
pooltime agent mcp login slack            # a plugin's server
pooltime agent mcp login linear           # a user-scope server
cd ~/src/app && pooltime agent mcp login sentry   # this repo's own sentry (its .mcp.json)
pooltime agent mcp login sentry --repo github.com/acme/other   # another repo's, from anywhere
pooltime agent mcp login --all --dry-run  # what --all would sign in, and what it leaves and why
pooltime agent mcp login --all            # each one in turn, one browser sign-in each
```

- **Which server.** Any remote server the agent's default profile uses (`--profile` for another),
  from every tier: a plugin's (`plugins/cache/…/.mcp.json`), the user scope's (`.claude.json`
  `mcpServers`), a project's tracked `.mcp.json`, or a project's local scope (`.claude.json`
  `projects[<path>].mcpServers`). Not a command (stdio) server, the broker's own entries, or one
  that sends its own `Authorization` (a `headers` API key or a `headersHelper`). A project's
  server is signed in bound to its repo (config sync's repo key, as
  [`--repo`](#per-repo-sign-ins) on the server), so two repos that each define their own
  `sentry` (another organisation, another account) get two sign-ins, each refreshed and
  delivered to that repo's checkouts only. Run inside a repo that defines NAME (or that the
  broker has NAME for), that repo's is meant; elsewhere the user scope's or the plugin's.
  `--repo` picks one from anywhere. A local scope outranks a `.mcp.json` of the same name, as in
  Claude Code, in any checkout of the repo; checkouts and worktrees of one repo count once. A
  plugin's server of a name the user scope uses for another URL is left out (the broker serves a
  name once). Plugins are the versions `plugins/installed_plugins.json` lists (one installed for
  a project only inside it), on or off as `enabledPlugins` says in the user's settings and, inside
  a repo, its `.claude/settings.json` and `.claude/settings.local.json`. A repo's files may turn
  a plugin on only where you trust the folder, and its local settings only while git doesn't
  track them; otherwise they may only turn one off.
- **Only what Claude Code uses.** A `.mcp.json` server counts only when Claude Code would connect
  it. A rejection counts from any file: `disabledMcpjsonServers` in the managed settings, the
  repo's `.claude/settings.local.json` or `.claude/settings.json`, its `.claude.json` entry or the
  user's `settings.json`. An approval (`enabledMcpjsonServers` naming it, or
  `enableAllProjectMcpServers`) counts only from files the folder's own trust allows (its
  `hasTrustDialogAccepted`; a trusted parent folder doesn't count): not trusted, the managed and
  user settings and its `.claude.json` entry alone, so a cloned repo can't approve its own
  servers; trusted, also its shared settings, and its local settings unless git tracks them. For
  `enableAllProjectMcpServers` the most specific of those that sets it decides, the managed
  settings above all. The approval sessions the agent starts get
  ([above](#2-each-agent)) isn't looked at: approve a server in Claude Code to have it signed in
  here. A server turned off for a project with `/mcp` (`disabledMcpServers`)
  doesn't count either, nor, in any tier, one the machine's managed policy keeps out: a
  `managed-mcp.json` (then none of yours load), `deniedMcpServers` (by name or URL pattern, from
  any settings file), or an `allowedMcpServers` list it isn't on (the managed one alone with
  `allowManagedMcpServersOnly`). A URL pattern is matched part by part, as Claude Code's
  [managed MCP docs](https://code.claude.com/docs/en/managed-mcp) say: the scheme (`*`: any);
  the host in any case, a trailing dot aside, `*` within the host only
  (`https://*.example.com/*` never matches `https://evil.net/a.example.com/x`); the port (`:*`:
  any; none given: every port for a host with a `*` in it, the scheme's default port only for a
  hostname written out in full); the path with `*`, case-sensitive (none given: any path). A
  pattern or URL that can't be read is denied, never allowed. On an allowlist with `serverUrl`
  entries, a `serverName` entry doesn't let a remote server in. The managed files are in `/Library/Application Support/ClaudeCode/` on macOS and
  `/etc/claude-code/` on Linux. `--all` leaves these, and says why. `login NAME` says why too and asks before signing one in (the broker would hand it to
  every machine, where Claude Code connects it without asking); without a terminal it refuses
  unless `--yes`. A turned-off server never hides a usable one of the same name in another
  checkout.
- **Which client.** A server whose config has an `oauth` block (`"oauth": {"clientId": "…",
  "callbackPort": 3118}`, as Slack's plugin ships: Slack's MCP server registers no clients
  dynamically and takes only that client, with only `http://localhost:3118/callback`) is signed
  in with that public client and port: the client id, PKCE, no secret. Any other server registers
  a client dynamically with a localhost redirect on a free port. That is what Claude Code does
  for every such server (Linear, Sentry, Notion…), so a server that accepts Claude Code accepts
  this; the fleet server's own callback (`server mcp login`, or `--no-listen` here) needs its
  public URL reachable from the browser, and a server that only takes localhost redirects for
  dynamic clients would refuse it. `--client-id` and `--callback-port` override the config's;
  `--url` and `--scope` as for `server mcp login`.
- **The callback.** The port is bound on `127.0.0.1` (and `[::1]` at the same port where it can
  be, so `localhost` lands whichever address the browser picks) before anything starts (a busy
  port, such as
  a Claude Code sign-in to the same server waiting for its browser, is an error then), the fleet
  server starts the sign-in and answers the link, the browser opens it, and the one callback
  carrying the sign-in's `state` is relayed to the fleet server
  (`POST /fleet/v1/mcp-broker/finish`, with the machine's own token; the server exchanges the
  code as for its public callback). Any other request gets a 400 and the wait goes on; after 5
  minutes it gives up. Should the relay fail (the fleet server out of reach), the code is still
  unused in the browser's address bar: copy it and run `pbpaste | pooltime agent mcp finish`. A fleet server too
  old for localhost callbacks (its broker list doesn't say `local_callbacks`) is caught before
  anything is sent to it, so it never registers a client for nothing.
- **Who may.** Signing a name the broker has in again (after `needs_login`, at the same URL) takes
  nothing. Adding a name (Slack the first time, a repo's `sentry`) takes the owner's grant to add
  names from that machine, once on the server: `pooltime server secret allow-adopt MACHINE` (for
  the profiles it serves) or `pooltime server mcp allow-adopt MACHINE --profile ID`. Nothing in
  the work profile from a machine, not even signing one of its names in again (as `adopt`): its
  sign-ins belong to another account and are made on the fleet server
  (`pooltime server mcp login`). `--profile` must be one this machine serves.
- **`--all`.** Every server of every tier above that Claude Code uses, projects' only for the
  repos config sync tracks (its `repos` and the repos under its repo roots) and the current one,
  plus every name the broker has for the profile that doesn't work (`needs_login`, `error`) even
  if it isn't configured here; one browser sign-in at a time, each labelled with its tier and
  repo (`sentry (project .mcp.json, repo git__github.com__acme__app)`). It leaves the ones the
  broker has and that work for that name and repo (a repo's server is its own sign-in, whatever
  the broker has for every repo, even at the same URL: another account), ones brokered at
  another URL (the owner's to change on the server), names this machine keeps to itself
  (`agent mcp use --skip`), and any whose URL carries a query or user info (a key, maybe: sign
  it in by name if meant), and says why. A name only the broker has goes through the same
  checks: the policy, `--skip`, and a rejection or `/mcp` turn-off the machine can see (in the
  user's settings, or in a checkout of its repo). URLs are printed without their query or user
  info. It carries on past a failure and ends with what was signed in, what only had its link
  printed (`--no-listen`, an SSH session) and what wasn't signed in.
- **An organisation's policy.** Where an admin policy on the machine says anything about MCP
  servers or plugins (`allowedMcpServers`, `deniedMcpServers`, `allowManagedMcpServersOnly`,
  `managedMcpServers`, `strictPluginOnlyCustomization`, `strictKnownMarketplaces`,
  `enabledPlugins`, a `policyHelper`, the `.mcp.json` approvals…), `--all` signs nothing in: it names the policy's sources and asks you to name the
  servers one at a time (`login NAME`), which checks what it can of the policy and says so
  before signing in. The sources read: `managed-settings.json` and `managed-settings.d/*.json`,
  a `managed-mcp.json`, the managed preferences `com.anthropic.claudecode` on macOS (the
  device's and the user's, in `/Library/Managed Preferences/`), and the settings Claude Code
  keeps from an organisation's server-managed policy (`remote-settings.json` in the profile's
  folder). One that can't be read, or whose folder can't be looked in, counts as saying
  something.
- **The laptop's own sign-in** is a separate grant: the laptop keeps using its own unless it uses
  the broker (`pooltime agent mcp use on`, or move its sign-in with `agent mcp adopt`). Should a
  server sign one out when the other signs in (one grant per user and client), have the laptop
  use the broker for it too.

With no browser on the machine (`--no-listen`, the default in an SSH session), it only prints the
link: a server with no `oauth` block then comes back to the fleet server's public URL (any device,
a phone too); one with an `oauth` block comes back to a localhost nothing listens on, so sign in
and paste the address the browser ended on (a page that doesn't load,
`http://localhost:PORT/callback?code=…&state=…`), within 10 minutes:

```sh
pooltime agent mcp login slack --no-listen     # prints the link only
pbpaste | pooltime agent mcp finish            # the address the browser ended on, copied

# Or all on the fleet server, with the plugin's client id and port given by hand:
pooltime server mcp login slack --url https://mcp.slack.com/mcp --client-id ID --callback-port 3118
pbpaste | pooltime server mcp finish           # (on Linux: xclip -o, or paste it when it asks)
```

`finish` reads the address from stdin, so the code never lands in the shell's history; at a
terminal with nothing piped in it asks for it (hidden, read whole however long it is; Ctrl-C or
a closed terminal puts the terminal back as it was). It never takes the address as an argument.
A public client's
refresh sends the client id and no secret. Slack answers every token error with HTTP 200 and
`"ok": false`; the broker reads any of them as a refusal (`needs_login`), but a rate limit and
Slack's own trouble (`ratelimited`, `internal_error`, `service_unavailable` and the like), which
pass.

**On each machine.** Every minute the agent asks for the brokered servers of its default profile
and, for each, writes an entry into that profile's `.claude.json`:

```json
"linear": {
  "type": "http",
  "url": "https://fleet.example.com/fleet/v1/mcp/claude-personal/linear",
  "headersHelper": "'/opt/homebrew/bin/pooltime' agent mcp header --fleet-dir '<home>/.pooltime/fleet'"
}
```

Claude Code runs the `headersHelper` on each connection and sends the `Authorization` header it
prints: the machine's own fleet token, which never lands in `.claude.json`. (The helper answers
only for its own fleet server's proxy URL, from `CLAUDE_CODE_MCP_SERVER_URL`, and never on a
terminal.) An `Authorization` header from a helper also keeps Claude Code from starting its own
OAuth for the server.

- **Giving a name back** (signed out on the server, `use off`, `--skip`, a revoked token,
  `pooltime agent service uninstall`): with config sync through the fleet server on, the name
  takes the fleet's agreed entry (with this machine's own fields from before), so a server the
  laptop added or changed meanwhile is neither deleted nor rolled back. Without it, it takes what
  it held before (kept in `~/.pooltime/fleet/mcp-broker-<profile>.json`), or goes.
- **A `.claude.json` that doesn't parse** (Claude Code writing it at that moment) skips the pass:
  nothing is written or let go, and the next minute tries again. A missing one is empty.
- **Your edits win.** An entry you change by hand while it is brokered (anything but the entry
  the agent last wrote) is never overwritten: the agent lets that name go on this machine and
  logs why; `pooltime agent mcp use` (any form) takes it back, keeping your entry as what is put
  back later.
- **When the helper fails** Claude Code shows nothing (it tries its own OAuth), so every refusal
  is appended to `~/.pooltime/fleet/mcp-helper.log` (no tokens, capped at 64 KiB), and
  `pooltime agent mcp list` runs each entry's helper as Claude Code would and shows
  `helper OK` or why not, which installed plugin's server each one replaces, names let go after
  an edit, and the helper's last refusals.

**Plugin servers** (the slack and linear plugins' `.mcp.json`) are a separate source: Claude Code
connects to one server once per endpoint, preferring user scope over plugins, but it matches
plugins by URL, not name, so the broker's entry (a different URL) doesn't hide the plugin's. The
agent therefore also adds `{"serverUrl": "<upstream URL>"}` to the profile's `settings.json`
`deniedMcpServers`, which Claude Code honours from user settings: nothing on the machine talks to
the upstream directly, the plugin's copy included, and the plugin's skills and commands stay. The
URL is written normalised (lower-case scheme and host, no default port, query or trailing slash),
the same with a trailing slash, and as signed in when that differs (Claude Code matches the host
literally, and a pattern without a port only on the default port); `agent mcp list` matches
plugin URLs the same way. A deny entry you already had is left yours: never
taken over or removed. When no installed plugin's `.mcp.json` uses the brokered URL, the agent
logs a warning (`agent mcp list` shows it too): a plugin spelling it differently would still
connect. The
tools then appear as `mcp__linear__*` rather than `mcp__plugin_linear_linear__*`. Disabling one
server in `/mcp` works too, but it is stored per project, so the agent doesn't use it.

- Broker entries and, while the agent has written to it, `deniedMcpServers` are machine-local:
  config sync never shares them, so the laptop's own entries are untouched and never replaced.
- The broker needs the fleet server at a URL with a public certificate (system trust): Claude Code
  checks certificates against the system's authorities, so a pinned (self-signed) server can't be
  reached from it, and agents joined with a pinned code don't write entries (the agent logs why).
- **Who uses it.** By default every machine whose role is `heavy` (the minis); a `light` machine
  (the laptop) keeps signing in itself. Change it per machine:

```sh
pooltime agent mcp use on                 # use brokered servers here, whatever the role
pooltime agent mcp use off                # never; entries written earlier are taken out
pooltime agent mcp use auto --skip slack  # the default, but keep signing in to slack here
pooltime agent mcp list                   # the brokered servers and whether this machine uses them
```

- **Trade-off.** Brokered MCP depends on the fleet server: while it is down, those servers are
  down on every machine using it. Machines that sign in themselves are unaffected. Inference
  goes through it too ([the relay](#inference-over-the-fleet-servers-tls)): inside the pool's
  daemon it restarts with the pool (a handoff keeps both serving); a standalone server is one
  more service that can be down, and its restarts (an update) are a gap the relay and Claude Code
  retry through.
- The proxy (`/fleet/v1/mcp/<profile>/<name>`) takes machine tokens only (no token: 401). It
  passes the request and its `Mcp-Session-Id`, `Mcp-Protocol-Version`, `Accept`, `Content-Type`
  and `Last-Event-Id` headers on, streams the answer (SSE included) back as it comes, and drops
  the caller's `Authorization`, cookies and any other header. It never logs bodies or tokens.
  The server sees every tool call and result that passes through it.
- `pooltime server revoke NAME` cuts that machine off at once (its token fails at the proxy).

#### Moving this machine's sign-ins to the broker

The servers you already signed in to with Claude Code on the laptop (`/mcp`, `claude mcp login`, a
plugin's server) can move to the broker instead of being signed in again on the fleet server:

```sh
# On the fleet server, once: this machine may add names to the broker. The machine you sign in
# on (`pooltime server secret allow-adopt laptop`, as for gh) already may, for the profiles it
# serves; otherwise allow it for one profile:
pooltime server mcp allow-adopt laptop --profile claude-personal
# On the laptop (Claude Code sessions may keep running):
pooltime agent mcp adopt --dry-run      # what would move, and what stays and why
pooltime agent mcp adopt                # move every signed-in server (or name some: adopt slack linear)
pooltime agent mcp adopt --auto on      # and every new sign-in, each minute (the agent does it)
pooltime agent mcp adopt --auto off     # stop moving new ones (moved names stay moved)
pooltime agent mcp adopt --restore      # put back sign-ins an unsettled move holds (below)
pooltime agent mcp adopt --drop NAME    # delete a held copy of NAME's sign-in (put back nowhere)
pooltime agent mcp forget NAME --force  # stop treating NAME as moved from here (lifts its deny)
```

- **A transfer, not a copy.** Refresh tokens rotate, so the laptop and the broker can't both hold
  one. The agent reads the sign-in from Claude Code's credential store (the macOS Keychain item
  `Claude Code-credentials`, with a suffix for a `CLAUDE_CONFIG_DIR` profile, or the profile's
  `.credentials.json`) and sends its client id (and client secret, if any), refresh token, scope
  and authorization server over its own authenticated channel
  (`POST /fleet/v1/mcp-broker/<profile>/<name>/adopt`). The fleet server finds the server's token
  endpoint as `server mcp login` does and refuses a sign-in made with another authorization
  server (or naming none). It stores the sign-in first, marked unusable (with what it replaces
  kept aside), then refreshes once to prove it and updates the stored copy. The server finishes
  an adopt it started even if the laptop stops waiting, and answers within a few minutes (the
  laptop waits longer). If the fleet server stops halfway, its next start puts back what was
  there. Once it took the sign-in, the name is recorded in
  `~/.pooltime/fleet/mcp-adopted-<profile>.json` and the agent writes the broker's entry and
  denies the upstream URL (as on the minis).
- **Claude Code's Keychain item (macOS) is never written.** pooltime only reads it, through
  `/usr/bin/security` (which the item trusts, so no dialog), and never needs anyone to answer a
  Keychain dialog: a write from another program would change who may read the item silently, and
  every later read (Claude Code's own too) would then ask for the login Keychain's password. A
  sign-in in the Keychain moves while Claude Code's copy stays in the item, and only at a pass
  with no Claude Code process of the profile running and its access token good for more than
  about 14 minutes (none can then be connected to the server
  or refresh it meanwhile; a session isn't relied on to drop a server denied mid-session). Once
  the broker has it, the deny keeps Claude Code here off the upstream, so it never refreshes that
  copy, and the broker serves the name. If a session started while it moved, the agent says so
  once: the deny is in, and that session should be restarted. A hand-over that got no answer is
  denied here at once (the broker may hold its successor) until the fleet server says it took it
  (kept) or never used it (let go); each such name is asked again on its own backoff (2 minutes,
  doubling up to 4 hours), also while adopting is off, so other names keep moving. If a sign-in is in `.credentials.json` too, that copy is taken out as usual; only
  the Keychain's stays. Nothing is taken out of the Keychain, so nothing is put back. Every
  `security` run is stopped and fails after 5 seconds in the agent (`--auto`; nobody would see a
  dialog) and after 60 seconds in a terminal. After a pass with a Keychain read that failed
  (refused, or stopped), or a held sign-in that couldn't be settled, the agent waits 2 minutes
  before the next, then twice as long each time it fails again, up to 4 hours; it says so once
  when that starts and once when passes work again. Only a `security` that ran counts.
- **A deny stays while Claude Code holds the used-up copy.** The hash of the refresh token
  handed over is recorded (never the token). While Claude Code's store still holds that refresh
  token (a store that can't be read counts as holding it), the name's deny stays: a Claude Code
  that reached the upstream would refresh a token the broker already used, and the provider may
  then revoke the broker's sign-in for every machine. (A denied URL can't be signed in to again
  with `/mcp` either.) So:
  - `pooltime agent mcp use --skip NAME` refuses such a name and says why.
  - A revoked machine token or a pinned server keeps the deny, and the agent says so once.
  - `pooltime agent service uninstall` keeps the deny and says so.
  - If the broker no longer serves the name, it holds no successor to protect, so the deny goes.
  - `pooltime agent mcp forget NAME` explains the risk; with `--force` it takes the adopt lock,
    stops treating the name as moved from here, and the agent lifts its deny at its next pass
    (run it before an uninstall to lift one).

  The agent reads Claude Code's store for this at most hourly, right after an adopt pass, or for a
  name not checked yet, and never while the backoff above lasts (a failed read starts it, and
  isn't counted for the adopt pass). A record of moved names (`mcp-adopted-<profile>.json`) that
  can't be read changes nothing: no adopt pass runs, and brokered servers and their denies stay
  as they are.
- **`.credentials.json`** (Linux, or a profile without the Keychain) is edited only for those
  entries: read, read again just before writing (anything changed: start over), write, read back.
  A store the write damaged (it read back cut short or not JSON) is put back as it was; a read
  back that failed only says so (nothing more is written, and it isn't called damaged). A work
  profile (`claude-work`) is never read.
- **Sessions keep running.** Two refreshers of one refresh token sign each other out (providers
  that catch a reused refresh token revoke both copies), so no running session may refresh a
  sign-in while the broker does. Before it is sent, the sign-in is taken out of Claude Code's
  `.credentials.json` (never its Keychain item) and the laptop keeps the copy
  (`~/.pooltime/fleet/mcp-adopt-held-<profile>.json`, 0600, gone once settled). A session that needs it meanwhile finds no sign-in (that server asks for
  one in that session until the move ends; it can't reuse the old token). With a Claude Code
  process of the profile running (a session, a session host, its daemon, one run by Node;
  `claude attach` aside; processes that can't be listed count as one), the store is read again
  3 seconds later: a session that refreshed the sign-in just then has written its successor back,
  which stays where it is, nothing is sent (every other entry of the same server goes back), and
  it moves at the next pass. The take-out itself only ever removes the entry while it is still
  the one read (the same refresh token): a newer one a session saves in between is never taken.
  Then:
  - **Taken** (`adopted`, `adopted-before`): anything written back meanwhile (a session that
    refreshed from a copy it read before) is taken out again: the broker's sign-in, proved by its
    refresh, wins, and `adopt` says so (if that sign-in stops working, sign it in again through
    the broker, `pooltime agent mcp login NAME`). The deny reaches running sessions (Claude Code
    applies settings changes to running interactive sessions), so none of them reaches the
    upstream, or refreshes there, again; each uses the broker's entry from its next connection
    to the server (`/mcp` reconnect, or the next session).
  - **Refused or failed** (the server's answer, a 4xx): the copy goes back into Claude Code's
    store as it was, never over an entry Claude Code wrote meanwhile (a newer sign-in, or one it
    is in the middle of: then the copy stays held until that one is done).
  - **No answer** (none, a 5xx from the server or a proxy in front of it, or a body that isn't an
    answer): the copy stays held (the broker may hold its successor, so putting it back could
    sign both out). A fleet server answers an adopt that used nothing with 424; one from before
    this answered it with 502 and an error message, which the laptop still takes as a refusal
    (the server marks its answers, so a 502 from a current one, or a 502 without its error
    message, is a proxy's: no answer). `pooltime agent doctor` and `agent mcp list` show each
    held sign-in and for how long. The next pass first takes the server's entries out of the store again (in
    case this machine stopped before they left it, or a session wrote them back), then sends
    exactly the sign-in it sent before, and puts it back or drops it by the answer.
  - **Refused** (`invalid_grant`): the copy is dead. It goes back only where nobody wrote since;
    an entry a session changed or emptied meanwhile stays, and the copy is dropped.
  - **Putting held sign-ins back.** `adopt --auto off`, the agent (each minute) while adopting
    is off, and `pooltime agent service uninstall` put held copies back, never over an entry
    Claude Code wrote meanwhile. Each first asks the fleet server, by the refresh token's hash,
    whether it took the sign-in (`POST /fleet/v1/mcp-broker/<profile>/<name>/adopt-check`,
    which hands nothing over): one it took is used up, so it is recorded as moved instead of
    put back (a session refreshing a dead token would be signed out, and a provider that catches
    the reuse would revoke the broker's too). One it never took goes back. When the server
    can't be asked (unreachable, or too old), the copy stays held and the output says so.
    `pooltime agent mcp adopt --restore` asks the same way but, for a fleet server that is gone,
    puts the copy back anyway: if the broker had taken it, it is used up, and that server then
    needs a new sign-in with `/mcp`.
  - **Held out of the Keychain by an older pooltime.** Never written back. The next pass hands
    it to the broker: taken, or the broker already serves the name, and the held copy is dropped;
    a dead copy (422 with `invalid_grant`) is dropped. Refused as not allowed or not valid (403,
    400), the copy stays held, the agent says so once and stops trying it (`agent doctor` shows
    it); `pooltime agent mcp adopt` in a terminal tries again. Any other refusal (a refused client,
    424, 409, 429, 401, 404) or no answer is tried again later, under the backoff above. A new
    sign-in for the name in Claude Code's Keychain item (another refresh token; a copy in
    `.credentials.json` doesn't count) replaces the held copy, which is dropped, and the new one
    moves. `pooltime agent mcp adopt --drop NAME` deletes a held copy (put back nowhere; it takes
    the adopt lock). `--restore` (and adopting turned off) says pooltime no longer edits the
    Keychain and keeps the copy: sign in to the server again with `/mcp` if you need it here.
  - The broker took it, but a session later saves an older copy of the store with it (Claude
    Code rewrites the whole store): the agent knows that refresh token by its hash (in
    `mcp-adopted-<profile>.json`, never the token) and takes it out of `.credentials.json` again
    (in the Keychain it stays, unused behind the deny).
- **When the store can't be edited** (the Keychain item always, or a `.credentials.json` that
  can't be written). A sign-in then moves while it stays in Claude Code's store only if no
  session would refresh it meanwhile: none runs, or its access token is good for more than about
  14 minutes (Claude Code refreshes one only near its expiry, or after the server turned it
  down). Otherwise it waits for its next refresh.
- **When it fails.** A refused refresh, a server that can't be reached, or any error before the
  refresh changes nothing on the laptop. If the authorization server gave no answer to the refresh,
  or the fleet server couldn't store the result, the sign-in may be used up: the laptop keeps its
  entry and the message says to sign in again if it stops working. If the laptop gets no answer
  from the fleet server, it sends the same hand-over once more (answered from the token's hash,
  below); with no answer again, the copy stays held (above) and the next pass (or run) asks again.
- **On the laptop afterwards** a moved name is used through the broker whatever
  `pooltime agent mcp use` says (`use off` keeps only the names you moved). `--skip NAME` still
  keeps a name off; a sign-in the broker took from here is gone, so it then needs a local sign-in
  again.
- **Where each server goes.** A plugin's server (`plugin:slack:slack` in Claude Code) is brokered
  under its server name (`slack`), a user-scope server under its name, and a server of one repo
  (its local scope or `.mcp.json`) bound to that repo, as `server mcp login --repo` would.
- **Kept on the laptop, with the reason in the output:** a server whose server gave no refresh
  token (sign the fleet server in to it with `server mcp login` instead), one on the laptop's own
  network, one in a repo config sync can't key, one in `--skip`, one whose access token Claude
  Code is about to refresh (the next pass takes it), and claude.ai connectors (`claude.ai …`:
  signed in on claude.ai, not by Claude Code; out of scope).
- **Already brokered.** For a name the broker serves at the same URL and that works, nothing is
  sent: the laptop switches to the broker's sign-in and keeps its own unused (it may be another
  account; `--skip NAME` stops using the broker for it here). At another URL the name stays on the laptop (pointing a
  name elsewhere is `server mcp login`'s). One whose sign-in the server refused (`needs_login`)
  takes the laptop's.
- **Interrupted transfers.** The server keeps a hash (never the token) of each refresh token it
  adopted, so the same hand-over sent again is answered `adopted-before` and stores nothing: the
  laptop's copy is used up, so it goes from Claude Code's store as after `adopted`. A name the
  broker lists as adopted from this machine is always asked about this way, never assumed.
- **Two seeds.** A second machine moving its own sign-in of a name the broker already has finds it
  working and switches to it; nothing is replaced.
- **Who may.** Adding a name to the broker stays the owner's call: an admin token, the machine
  the owner named as where it signs in (`pooltime server secret allow-adopt MACHINE`), for the
  profiles that machine reports serving (so a plugin's server signed in to there for the first
  time moves with no step on the server), or a machine named for one profile with
  `pooltime server mcp allow-adopt MACHINE --profile ID`. No machine may adopt into the work
  profile (`claude-work`, another account's), whatever it is allowed, nor into the profile ids
  listed in the fleet server's `config.toml` as `[fleet] mcp_adopt_refuse = ["claude-client"]`. The server logs each name
  added under the sign-in machine's grant, and `pooltime server mcp list` names them
  (`added by the sign-in machine`). `--off` takes each back (taking back `mcp allow-adopt`
  leaves what `secret allow-adopt` gives); `pooltime server revoke MACHINE` takes back both. Any machine
  may hand over a sign-in for a name already brokered at the same URL whose sign-in was refused,
  the same right `pooltime agent mcp login` gives it. No machine may point a name at another URL,
  or have the broker reach a server on the fleet server's own machine or a private address: those
  take an admin.
- **Uninstalling.** `pooltime agent service uninstall` (and `agent mcp use --skip`) gives a moved
  name back on the laptop like any brokered name: the broker's entry and the deny go. The broker
  keeps the sign-in and the minis keep using it; the laptop needs a local sign-in for the server
  again. The record of moved names stays, so an agent installed again uses the broker for them.
- `pooltime agent mcp list`, `pooltime agent doctor` and bare `pooltime` name the servers moved
  from this machine; `pooltime server mcp list` shows `adopted from <machine>` and the machines
  allowed to, per profile.
- The laptop's fleet server must be at a public https URL (as for any use of the broker): a pinned
  server moves nothing.

#### Per-repo sign-ins

Some servers are signed in per project: each client's repo talks to its own Sentry organisation.
Bind a sign-in to a repo and only that repo's checkouts get it:

```sh
pooltime server mcp login sentry --url https://mcp.sentry.dev/mcp --repo git@github.com:acme/app.git
pooltime server mcp login sentry --url https://mcp.sentry.dev/mcp --repo git__github.com__acme__other
pooltime server mcp logout sentry --repo git__github.com__acme__app
```

- `--repo` takes the repo's remote URL (any spelling: `git@host:owner/repo.git`,
  `https://host/owner/repo`) or the key config sync uses for it (`git__<host>__<owner>__<repo>`,
  printed by `login`; `path__<dir>` for a folder with no origin). One name can have a user-wide
  sign-in and any number of per-repo ones; each is its own grant with its own tokens.
  `pooltime agent mcp login NAME` inside the repo (or with `--repo …`) signs it in from the
  laptop with a localhost callback
  ([above](#signing-the-broker-in-from-the-machine-with-the-browser)).
- **On each machine** the agent finds that repo among its checkouts (the same matching as
  [project memory](#through-the-fleet-server): its repos, its repo roots' folders, by origin URL)
  and writes the entry into the profile's `.claude.json` under `projects[<key>].mcpServers`,
  Claude Code's *local* scope, which outranks project (`.mcp.json`) and user scope for the same
  name. Claude Code keys (and trusts) a git checkout's local scope by its main worktree's root
  only: a session in a linked worktree or a subfolder uses that key too, and a key for the
  worktree's or subfolder's own path is never read (a linked worktree of a bare repo such as
  `app.git` is keyed at that bare repo's folder). So the entry goes into that one key, as a
  physical path (symlinks resolved, case as on disk). A repo with no origin is bound by its
  `path__` key and gets the entry the same way, at its top. Outside git the key is the session's
  folder exactly, so a sign-in bound to a plain folder (`path__…`) also goes into the folders
  below it Claude Code already knows, except those in a git repo of their own; one bound to the
  repo roots folder itself (`path__.`) only into that folder. Where two plain-folder sign-ins of
  one name reach a folder, the one bound deepest wins. The URL is
  `/fleet/v1/mcp/<profile>/<name>/repo/<key>`.
- Everything about the user-wide entries holds per checkout: what it held before is given back
  (with config sync on, the fleet's agreed entry of the repo's local scope when there is one),
  an edit by hand releases the name there, a `.claude.json` that doesn't parse skips the pass, and
  a project Claude Code forgot is forgotten. A `projects` entry (or its `mcpServers`) the agent had
  to make, for a checkout Claude Code hasn't opened yet, goes again with the last entry. Claude
  Code lists a local-scope server in a folder whose trust prompt nobody accepted, but never runs
  its `headersHelper` there: trust the repo (`pooltime agent trust`).
- The upstream URL is denied in `settings.json` as for user-wide entries, which applies to the
  whole machine: a `.mcp.json` in another repo naming the same URL is dropped without a word
  (Claude Code checks the deny list before loading any server, from every scope), while a
  local-scope entry of the same name at another URL connects. `pooltime agent doctor` names the
  `.mcp.json` servers of this machine's repos that the deny drops (not one whose name the broker
  serves here, at user scope or in that repo's local scope: that entry outranks it). Give that repo its own
  sign-in, or don't broker that server.
- Per-repo entries are machine-local: config sync never shares a repo's `.claude.json` entries.
  Agents older than this release don't ask for per-repo sign-ins, so they never get one.

#### The pool's MCP server on every machine

The pooltime MCP server (pool health, usage, errors) answers on the pool's loopback port only. A
fleet server running inside `pooltime serve` passes it on to machines at `/fleet/v1/pool-mcp`
(machine tokens only), and every machine without a pool of its own gets a user-scope `pooltime`
entry pointing there, with the same `headersHelper` as brokered servers:

```json
"pooltime": {
  "type": "http",
  "url": "https://fleet.example.com/fleet/v1/pool-mcp",
  "headersHelper": "'/opt/homebrew/bin/pooltime' agent mcp header --fleet-dir '<home>/.pooltime/fleet'"
}
```

- A machine whose `.claude.json` already has a `pooltime` entry (its own pool's, from
  `pooltime connect`) keeps it; an entry you edit is let go, as for brokered servers. It follows
  `pooltime agent mcp use` (`--skip pooltime` keeps it off) and is taken out like the others.
- It is off, with the reason in `agent mcp list` and `agent doctor`, when the fleet server runs
  no pool (a standalone `pooltime server run`), when it is turned off there
  (`[fleet] pool_mcp = false` in the pool's `config.toml`), or when the fleet server is pinned
  (Claude Code needs system trust, as above).
- **Which tools.** Machines get the read-only tools by default (`[fleet] pool_mcp = "read"`):
  `pool_health`, `pool_usage`, `usage_by_project`, `recent_errors`, `explain_request` and
  `explain_routing`. `pool_mcp = "full"` adds `set_weight`, which steers the pool's routing for
  everyone. `start_relogin` is never offered: its sign-in comes back to the pool host's
  loopback, which no other machine's browser reaches. The fleet server filters `tools/list` and
  refuses any other `tools/call`; a tool added to the pool later stays off until it is allowed.
- The read tools show the whole pool: `usage_by_project` and `recent_errors` include every
  machine's projects and failed requests. That is the owner's own fleet; set `pool_mcp = false`
  where machines shouldn't see each other's.

#### MCP servers kept on one machine

A user-scope MCP server whose entry holds a literal credential (see
[Through the fleet server](#through-the-fleet-server)) stays on its machine.
`pooltime agent mcp list` and `agent doctor` name them (only the name) with the fix: write the
value as `${VAR}` in the entry and set it once with `pooltime server secret set VAR` on the fleet
server; then the entry is shared like any other. Project (local-scope) entries with a credential
are named too, with their project, but get no fix: config sync doesn't share a project's local
scope.

#### Signing each machine in

Sign each machine in once. Claude Code keeps the tokens with its own login: in
the macOS Keychain, or in `<profile>/.credentials.json` (mode 0600) when the Keychain can't be
written, which is the case over SSH, where the login Keychain is locked. The agent's service
(a LaunchDaemon) has no unlocked Keychain either, so it reads the same file: signing in over SSH
puts the tokens where the headless agent finds them.

```sh
ssh -t me@mini-1.example.lan 'CLAUDE_CONFIG_DIR=~/.claude-personal claude mcp login linear --no-browser'
```

It prints an authorization URL: open it in the laptop's browser, approve, and paste the whole
address the browser ends on (`http://localhost:…/callback?code=…`, even though that page doesn't
load) back at the prompt. Repeat for each server (`slack`, `sentry`), or use `/mcp` inside a
`claude` started over `ssh -t`. For a server registered with a fixed callback port
(`claude mcp add --callback-port 8080`), forward it instead: `ssh -L 8080:127.0.0.1:8080 -t …` and
the browser's redirect reaches the machine. `claude mcp list` there shows each server's state.

The pooltime MCP server answers on loopback only; other machines reach it through the fleet
server ([above](#the-pools-mcp-server-on-every-machine)).

### Through a shared folder

`agent join` asks on a terminal. Or later:

```sh
pooltime agent share --dir /mnt/shared/claude --seed   # on the first machine
pooltime agent share --dir /mnt/shared/claude --join   # on every other machine
```

- **Seed:** this machine's files are the starting point. Where the share already has a different
  copy, the seed's copy wins and the share's is kept under `conflicts/`.
- **Join:** this machine takes the shared files. Its own copies are backed up first, under
  `~/.pooltime/fleet/share-backup/`.

A running agent picks the setting up within a few seconds.

#### What is shared

| What | How |
|---|---|
| Folders of the Claude config dir: `skills`, `rules`, `hooks`, `commands`, `agents`, `output-styles` | linked: the local folder becomes a symlink into the share. What it held is copied in first (never over the share's files) and backed up |
| Files of the Claude config dir: `settings.json`, `CLAUDE.md`, `CLAUDE.local.md`, `keybindings.json` | synced every 3 seconds (they hold per-machine values, so they are copies, not links) |
| Project memory | each repo's `projects/<…>/memory` folder linked to the share by GitHub project, so the same project's memory is shared whatever its path on each machine. Only projects that have memory here or in the share |
| Each repo's `.claude/settings.local.json` and `CLAUDE.local.md` | synced, by GitHub project |
| Plugins | plugins the shared settings enable but this machine lacks are installed with `claude plugin install` (retried at most hourly) |

Repos without a GitHub origin take no part in memory or repo-file sharing.

#### Kept per machine

Credentials and endpoints (`env.ANTHROPIC_BASE_URL`,
`env.ANTHROPIC_AUTH_TOKEN`, `env.ANTHROPIC_API_KEY`, `env.ANTHROPIC_CUSTOM_HEADERS`,
`env.CLAUDE_CODE_OAUTH_TOKEN`, `apiKeyHelper`, `awsAuthRefresh`, `awsCredentialExport`,
`otelHeadersHelper`), and every secret the fleet server delivered, never go into the share (folder
or server); each machine keeps its own values in its `settings.json`. `[share] machine_keys` in
`agent.toml` adds more keys to that list; it can never remove these. Credential-named `env` values
(see [Shared Claude files](#shared-claude-files)) stay per machine too. In a shared folder, an
`env` key of that kind that the shared copy already holds (shared by a machine on an older
pooltime) is left as it is there, so that machine keeps its value; new ones are never added.

**Home paths:** in shared copies the home directory (`/Users/me`, `/home/me`) is replaced by a
marker and filled back in on each machine, so paths fit every machine.

**Paths rule:** sharing adds one rule, `rules/portable-paths.md`, asking every session to write
lasting paths relative to the repo or with `~`/`$HOME`, never as an absolute home path. It is added
once; edit or delete it as you like.

**Fleet rule:** sharing also adds `rules/pooltime-fleet.md` (`FLEET_RULE_TEXT` in
`src/fleet/agent/share.rs`), which tells every session, in any project, how to live on the fleet:
machines are temporary, where lasting work goes, every file a session makes in its worktree's
`.scratch/` and saved elsewhere as it goes when it couldn't be remade (a move carries the worktree
and the conversation, nothing else), how to show you a file (left in the worktree on its own
machine and linked by its full path, in a type both the app and the view open, never copied to
your laptop), keys (a missing one: ask you,
then add it on your laptop through the tunnel, the value on stdin, for you to approve with Touch
ID), sign-ins, sessions, headless tools, waiting on GitHub's events rather than polling (every
session shares your account's hourly limits), cleaning up, and other machines. In a shared folder,
upgrade the machines together when a release changes the text: an older pooltime takes the newer text for
one it wrote and puts its own back, until every machine has the new one. A new pooltime brings
its newer text while the file still holds text
pooltime wrote; once you edit or delete it, it is left alone, also by a machine that joins or is
rebuilt later. Through the fleet server only the seed writes it (the others get it through sync),
once its profile has a `rules` folder (`pooltime agent share --server --seed`, and answering
the seed at `agent join`, make one when it is missing); in a shared folder, `.pooltime-fleet-rule` at the share's
top records what was written last.

#### How files stay in step

- Each file sync holds an exclusive `flock` on a lock file in the share (`.locks/`), so two machines
  never write the same file at once. CephFS honours these across machines.
- Each side is compared with the copy both last agreed on. A change on one side is copied over.
  Changes on both sides are merged three ways:
  - JSON settings merge key by key;
  - lists of plain values take both sides' additions and removals;
  - text files merge line by line with `git merge-file`.
- Only the same key or the same lines changed differently on both sides is a conflict. Then the
  newer edit wins and the other copy is kept in the share under
  `conflicts/<file>.<machine>.<time>`. The machines screen counts them.
- A file deleted on one side is copied back rather than deleted everywhere.
- If the share is not mounted, nothing is touched; the machines screen says `share not mounted`.

### Turning it off

```sh
pooltime agent share --off             # stop syncing (either way); the folder links stay
pooltime agent share --off --restore   # also turn each linked folder back into a real folder
```

`--restore` copies what the share holds now into each folder, so nothing written while shared is
lost. Folders that sharing created and that are still empty are removed. Files were never links, so
they stay as they are.

## Command delivery

A command from a view (start, stop, remove, pin, rename, reorder, reply, rewind, move, a file) waits on the
server until the machine's agent picks it up with its next poll. A command survives a lost poll
answer (a network drop, or the agent restarting mid-poll): the server keeps each command it
handed out until the agent confirms receipt (it lists the ids on its next poll) or sends the
result, and hands it out again on every poll until then. The agent remembers the ids it has taken
and runs each command once, even when it arrives twice. If the agent never confirms, the server
stops after 5 tries, and the view's request times out as before. A start or a reply is also noted
on disk (`commands/` in the agent's fleet folder, kept for a day), so one handed out again after
the agent restarted, or to a second agent running on the same pooltime home, is not run again: a
finished one is answered with its first result. One left unfinished by an agent that stopped
midway is answered with an error saying so (it may have started a session), not run again. A
rewind, and an upload's fetch, are noted the same way. A move's commands are different: each one
only starts a step, the agent reports its progress in its next reports, the server sends a command
again every 2 minutes until the agent acts on it, and each runs once per move (a move record on the
agent says which have).

### Starting a session

A new session shows in the view at once, as a placeholder row. The agent runs `claude --bg`, reads
the new session from its job file (no `claude agents` listing in the way) and answers with the
session's row. If the job file doesn't name the session within 300 ms (a Claude Code release that
writes it differently), the agent falls back to `claude agents`, waiting up to 5 seconds for the
job to be listed. The server lists that row straight away, before the machine's next report, and the
view swaps its placeholder for it: by the id the view gave the start (`client_ref`, which the
agent also puts on the session in its reports for a few minutes), else by session or job id. So
each new session is one row however the answer and the reports race, and `Opt+Enter` opens it as
soon as the answer is in. A session the answer did not describe (an older agent or server) is
opened once it is listed, waiting up to 30 seconds, after which the view says so.

Agents and servers of older versions still work together. An older agent doesn't confirm, so the
server hands it each command once, as before. An older server ignores the confirmations and hands
out each command once; the agent sees that the server doesn't track receipts (no
`x-pooltime-fleet-acks` header) and runs whatever it sends. Command ids include a random part
picked at each server start, so an id from before a server restart is never reused. An older
agent or server leaves the new session out of a start's answer; the view then waits for the
machine's report as before.

## Sessions talking across machines

A Claude Code session on one fleet machine can see the sessions on the other machines and message
them, through Claude Code's own tools. Claude doesn't need to know the fleet exists. A session on
`mini-a` shows up in `laptop`'s `ListAgents` and takes `SendMessage` like a local one. Sessions can
also start new fleet sessions with the `fleet_start` tool, and stop or remove them with
`fleet_stop` and `fleet_remove`. Sleeping sessions are listed too, and a message wakes them. It is
on by default and macOS only.

### What appears

- **Stand-ins.** For every session on another machine, the agent publishes a stand-in in the
  profile's `sessions/` folder: a small helper process with its own peer entry and socket. Claude
  Code lists it as a peer, with the remote session's status, and `SendMessage` and `@"Name"` reach
  it. A stand-in follows the remote session: a rename, a status change, a restart on the other
  side (a restarting session keeps its stand-in for 15 seconds) and its machine going offline
  all show up. At most 64 stand-ins per profile, running sessions first.
- **Names.** A stand-in has the remote session's name, for example `refactor helper`, when that
  name is unique in the profile here. It is called `<name> (<machine>)`, for example
  `refactor helper (mini-a)`, when a local session or another stand-in has the same name (in any
  case). A session without a name shows the first 8 characters of its session id with the
  machine, for example `0a1b2c3d (mini-a)`, until it gets a name. Once a stand-in shows its
  machine because of a clash it keeps it while it runs, so a name a session uses doesn't change
  under it; a clash that comes later renames the stand-in in place. A session listed on two
  machines (it moved, and the machine it left hasn't reported yet) gets one stand-in, for the
  newest start, and never clashes with itself. Its old stand-in goes at once when the session
  started later on the new machine, else after the usual 15 seconds. The machine is always in the stand-in's peer entry (`pooltimePeer`) and
  in every failure notice. Its folder is the remote session's folder, as the remote machine
  reports it (it need not exist here).
- **Same profile only.** A stand-in lives only in the same Claude Code profile as the session it
  stands for, and only on machines that serve that profile. Sessions never cross profiles
  (personal and work stay apart).
- **No stand-ins of stand-ins.** A machine never exports a stand-in, so sessions don't echo from
  machine to machine. A message crosses the fleet at most once: the server hands it to the
  target's machine, which only ever delivers it to a real local session, never on.
- **Sleeping sessions.** Claude Code stops an idle background session after about an hour and then
  no longer lists it. pooltime keeps it listed, on every machine that serves the profile, its own
  included: every background session `pooltime view` shows is in `ListAgents`, until it is removed.
  One that sleeps has no state after its kind (`bg · started 2h ago`). A message to it starts it
  again with its conversation, then reaches it like any other message; it takes a second or so.
  When it doesn't start (its folder is gone, say), the sender gets a notice with the reason. A
  session you stopped yourself wakes the same way. On its own machine, its stand-in has ids of its
  own: with the session's, Claude Code would take the stand-in for the session. When a sleeping and a
  running session share a name, only the sleeping one shows its machine. A terminal session
  (`claude` in a shell) that ended can't be woken and isn't listed, nor is one on a machine that is
  offline. A session that is restarting gets 20 seconds to come back before the sender is told it
  isn't running.
- **Moves.** While a session moves, its stand-ins are held off. The machine it left stops the
  stand-in it starts there for the session before removing the session's old job (the stand-in
  would hold that job), and the stand-in comes back at once when the move ends, without the
  backoff a stand-in that keeps failing gets.
- **Not shown elsewhere.** `claude agents` doesn't list stand-ins, and neither do `pooltime
  view` or the phone app: they show real sessions only.

### Messages

A message is one line that Claude Code writes to the stand-in's socket. The agent posts it to the
server (`POST /fleet/v1/peers/send`, machine tokens only). The server checks it and passes it to
the agent on the target's machine, which rewrites the sender to the sender's own stand-in there
and writes it to the real session. The session wakes as for a local message, and its reply comes
back the same way, through the stand-in of the sender.

The server refuses a message in these cases:

- it is for a session on the sender's own machine;
- one of the two machines doesn't serve the profile, or the target machine has
  `[peers] inbound = false`;
- the server hasn't seen the target, or the sending session, in its machine's report in the last
  30 seconds (but see moved sessions below);
- the line is over 1 MiB (the route's body limit is 2 MiB) or isn't one JSON line with
  `msgV: 1`.

**Moved sessions.** When the target's machine doesn't list it any more but exactly one other
online machine does (in the last 30 seconds), serves the profile, takes inbound messages and
isn't the sender's machine, the server delivers the message there instead. This covers a session
that just moved, before the sender's stand-in follows it.

**Retries.** Only failures that may pass are retried: the server can't be reached or answers
500 or 503 (or a proxy's 502), or the target session isn't running (the server hasn't seen it,
or its machine waited 20 seconds for it). The sender's agent then tries again after 5 seconds and
again 15 seconds after that. The target's machine drops a message id it already delivered in the
last 10 minutes. A refusal the target's machine answers (unknown format, profile not served, no
stand-in for the sender) is answered 422 and never retried. When the target machine's stand-in
took the line but didn't confirm it, the line may have been written: the machine remembers the
message id as delivered, the server answers 504, and like any timeout it is never retried. An
unknown sender gets one retry, 3 seconds after the agent sends a fresh report.

A machine may send 30 messages in a burst, then 2 a second (429 with `Retry-After`). The server
waits up to 75 seconds for the target machine's answer; a timeout says the message may still
arrive, so don't resend.

**Notices.** A message that isn't delivered in the end always gets the sender a short automatic
notice, from the stand-in it wrote to. It names the target session and its machine and says why.
When that stand-in is gone (it stopped while the message was in flight), another stand-in in the
profile writes the notice, one of the target's machine if there is one; the notice then says it
comes from pooltime and that a reply would go to that stand-in's session. A line that reaches
the agent after its stand-in stopped gets a notice too.
There is at most one notice per sending session, target and kind of failure every 30 seconds;
the next one says how many failures in between went without a notice. A notice that couldn't be
written doesn't count. A notice that the target isn't running says to list agents again before
resending. The notice says not to reply, so a failure can't ping-pong.

A message from another machine is not owner activity, and nothing about it reaches the phone. The only change to
pushes is that a turn which a peer message started doesn't push "finished", since two chatting
sessions would buzz the phone on every exchange. "Needs input" still pushes.

### Settings (`[peers]`)

In `agent.toml`:

```toml
[peers]
enabled = true            # default; macOS only
# profiles = ["claude-personal"]   # default: every profile this machine serves
accept_starts = true      # others may start sessions here through fleet_start
inbound = true            # sessions on other machines may message sessions here
stuck_notices = true      # pooltime tells a session of its commands that never end
```

- `pooltime agent set --peers on|off` turns the whole feature on or off (`enabled`); restart the
  agent to apply it. It is off on anything but macOS, whatever the file says.
- A profile is peered only if its Claude Code is at least 2.1.353 and every live session in it
  speaks peer protocol 1 with its socket under a `cc-socks` folder (a profile with no live
  session passes). Otherwise the profile is skipped, and `pooltime agent doctor` says why. Until
  the agent first runs this check, no profile is peered.
- `inbound = false` stops other machines' sessions from messaging sessions here and the agent
  takes its `crossSessionInbound` value back (below). This machine's own sessions can still
  message out.
- `accept_starts = false` opts the machine out of `fleet_start` (see below). It takes effect only
  while peers are on and a profile here passes the version check above; otherwise the machine
  takes no starts either way.

### Messages across permission modes: `crossSessionInbound`

Claude Code holds a cross-session message whose sender runs in a different permission mode than the
receiver, until its owner accepts it. Sessions on the minis and the laptop often differ, so while
peers are on and `inbound` is true, the agent writes `"crossSessionInbound": "accept"` into the
default profile's `settings.json`, only when the key isn't there. It records that it wrote the key,
removes it when peers are turned off, and never overwrites a value you set: a different value stays
as it is and `agent doctor` says so. The key is this machine's own for config sync. Other profiles
are not written: in them, messages across modes are held for review, as Claude Code does for local
sessions. This setting means a session on any fleet machine can wake sessions here in any mode,
sleeping ones and ones that run without prompts included. See the trust note below.

### Starting and ending sessions: `fleet_start`, `fleet_machines`, `fleet_stop`, `fleet_remove`

The agent adds a user-scope MCP server named `pooltime-fleet` to the default profile's
`.claude.json`, pointing at the fleet server (`/fleet/v1/fleet-mcp/<profile>`) and signed with the
machine token through the same `headersHelper` as the other fleet entries. It has these four
tools, `fleet_move`, `fleet_tag` and `fleet_answer` (below), `fleet_needs_you`
([Sessions that need you while they work](#sessions-that-need-you-while-they-work)) and `fleet_tune`
([Model and effort](#changing-it-while-the-session-works-fleet_tune)). Files and apps go between machines over SSH
([Fetching files and showing apps over SSH](#fetching-files-and-showing-apps-over-ssh)): the
`fleet_fetch`, `fleet_show_app` and `fleet_action_status` tools of earlier versions are gone, and
a call to one answers with that pointer.

- `fleet_machines`: the online machines that serve the profile, with location, role, load and whether each
  accepts `fleet_start`.
- `fleet_start`: starts a session. The tool and the fleet rule tell sessions that when you say a
  new, different or separate session you mean this, and that a subagent, subworker or background
  agent is one inside the session you are talking to. `prompt` is required, and `project` or `folder: true`; `name`,
  `machine`, `model`, `effort` (`low`, `medium`, `high`, `xhigh` or `max`), `automated` and
  `started_by` are optional (the last two: [Automated sessions](#automated-sessions-fleet_tag)), and so is
  `work`, `light` or `build`, for the machine picked ([A light machine](#a-light-machine)).
  Without `model` or `effort` the session runs on the profile's. `project` is `owner/repo[/subdir]`, as in the session's
  `git remote`, or a repo name the fleet knows; `folder: true` starts it with no project, in a new
  folder of its own (as `@home` in the view). Without `machine`, the server places it as for the view's new
  sessions (on a remote machine, unless [`start_on`](#where-new-sessions-start) says otherwise), among the machines that accept starts; `machine` may also be `@remote` or `@local`,
  placed the same way among the machines at that location. The session starts in the same
  profile, shows in `ListAgents` under its name (with ` (<machine>)` added when that name isn't
  unique there, as for any stand-in), and pushes like any other session. The tool's answer
  doesn't promise one form, since only the asking machine knows the names it has.
- `fleet_stop`: stops a session in the same profile, on whichever machine holds it (as Stop in
  the view: `claude stop`). Its worktree and transcript stay, and a message wakes it.
- `fleet_remove`: removes a session in the same profile (as Remove in the view: `claude rm`). The
  machine refuses one whose worktree has commits that are on no remote, and the tool says why.

Both take `session`: the session id `fleet_start` answered, its job id, or its exact name (when
only one session has it). This lets a session clean up after the ones it started, for example
removing a helper once its pull request is merged.

### Automated sessions: `fleet_tag`

A session that runs on a schedule and the sessions it starts can be tagged automated, so they list
apart from yours. Nothing is guessed: a session nobody tagged is yours. A session is tagged by:

- `fleet_tag { session, automated, waiting_on }`: tags any session in the same profile, the caller
  included (`automated: false` untags it, except in a call that also has `waiting_on`, where it is
  ignored). The answer says whether it was tagged before. `session` is its id, job id or exact
  name; one just started with `claude --bg` is waited for, up to 15 seconds, until its machine
  lists it.
  `waiting_on` alone tags nothing: it only changes a session that is tagged already.
- `fleet_start` with `automated: true`, or with `started_by` naming a session that is tagged.
- a view: `POST /fleet/v1/sessions/{id}/automated` with `{"automated": true}`.

An automated session runs only on machines whose `--location` is
`remote`, since the one you work at may go offline: `fleet_start` places it among those and refuses a
`local` machine, and so does a move that a session asks for or that names no machine. With no remote
machine to take it, it doesn't start. You can still move one to a local machine from the view. A
session tagged only after it started (with `claude --bg`, say) stays where it is.

A session you untag from a view stays yours: `fleet_tag` can't tag it again, only a view can.

`waiting_on` says where the answer a session ended its turn to wait for comes from (`Slack`). The
session sets it before it waits and clears it (`""`) once answered, leaving `automated` out of both
calls.

The server removes a tagged session (`claude rm`) once it has been done or stopped for 30 minutes
with nothing keeping it. The 30 minutes start again when something did (a hold cleared, a pin taken
off, a pull request merged, a tag set long after it finished) and when the fleet server restarts.
It stays while it is pinned, moving, asking something, waiting on something, running or scheduled
work, or has a pull request that is open or can't be looked up. A failed session stays, and so does
one that has had a repeating schedule (the one that starts the others), even once that schedule is
gone. A loop that sets its own next wake-up counts as one. The machine looks again right before it
removes one, so a session just woken up, sent a message or finished again since stays. When Claude
Code refuses (commits on no remote), the session stays and says why; it is tried again only after it
has worked again. A removal that fails any other way (no answer, a timeout) is tried again an hour
later. Only machines on this version or later are asked.

Tagged sessions send no phone pushes and raise no flags.

The fleet server keeps the tags in `fleet.db`, by session id, so a move or a restart keeps them. The
tag of a session no machine has listed for 90 days is forgotten.

### Answering another session's question: `fleet_answer`

`fleet_answer { session, dialog, answers, skipped, from }` puts your answer into the question dialog that another
session of the same profile has open, on any machine. It is for a session that shows you the questions of
others: you pick there, and it passes on what you chose, in your words. The tool tells sessions never to answer
from their own judgement; the server can't check that.

- `session`: its id, job id or exact name.
- `dialog`: the `tool_use` id (`toolu_…`) of the `AskUserQuestion` call in that session's transcript, or the
  `unwritten:…` id of [one that isn't there](#each-question-of-a-dialog-its-own-answer). Refused when
  another dialog is open by now, also one that asks in the same words ("Merge this PR?" about the next one).
- `answers`: a list of `{question, picked, words, note}`, as in
  [Each question of a dialog its own answer](#each-question-of-a-dialog-its-own-answer).
- `skipped`, optional: the texts of the questions you chose not to answer. The dialog closes with the answer, so
  one that leaves out a question without naming it here is refused.
- `from`, optional: the caller's own session id. Its own dialog is refused; without `from` the server can't tell,
  as it knows only the caller's machine.

Anything else in the call is refused, so that nothing you said is dropped unseen.

The server looks at the session first and sends the answer only when a dialog is open that has those questions and
labels. It goes to the [hook that waits beside it](#each-question-of-a-dialog-its-own-answer). Where none does, a
dialog of one question gets it as its one text, with a note after a dash, through Claude Code's background service. Right
before that the machine looks once more: that very dialog has to be the only one open, with nothing in front of it (such as a
permission prompt), in a session that runs. A slash command and a label with a hidden part don't go this way. A dialog of
several questions takes nothing without its hook, as one text would close it with the others unanswered.

So the answer never goes to another dialog or as a message, but for a gap: Claude Code's service can't be told
which dialog a text is for. Two things can happen in the moment between that look and the text, and after both the
caller hears `not sure`:

- You answer the dialog in the session yourself: the text is a message there.
- A permission prompt opens in front of the dialog: Claude Code keeps the text for later, and the dialog goes on
  waiting.

A text that may have arrived is never sent a second time.

The caller hears one of these:

| What it hears | When |
|---|---|
| the session took the answer | it is in the dialog; says how many questions were skipped |
| nothing was sent | no dialog is open, another one is, the answer doesn't fit it or leaves a question out, the session can't be looked at or is stopped for a move, or nothing can hand it to the dialog (above, or its [process ended](#each-question-of-a-dialog-its-own-answer)), which the reason says. Where part of the question is hidden (`•••`) or nothing can hand it over, open the session and answer there; for a dialog of several questions right after an update, try again in a minute first |
| it was answered already | you or another view were first; this answer was not used |
| not sure | nothing confirmed it: look at the session before sending it again |

### Moving a session from inside it: `fleet_move` and `/pooltime:move`

- `fleet_move { to, session, work }`: moves a session in the same profile to `to` (a machine,
  `@remote` or `@local`; left out, the machine the fleet picks by load, and by `work`, `light` or `build`:
  [A light machine](#a-light-machine)), exactly as
  `pooltime fleet move` without `--force`
  ([Moving a session](#moving-a-session)). `session` is its id (or another it goes by), job id or
  exact name; a session moving itself passes its own id, which is in `$CLAUDE_CODE_SESSION_ID` (the tool says so when
  it is left out). It answers once the machines have checked the move (45 seconds for each at
  most; when the call is cancelled before its answer is out and the move is still checking, the
  move is aborted; once the check passed the move is on, and the session hears so from the
  answer or from the wind-down message): when the check blocks it, as an error saying why, and the session never winds down;
  otherwise that the move started, with the check's notes, and the session winds down when its
  turn ends. With `check: true` it only checks the move (as `pooltime fleet move --check`) and
  says what was found; nothing moves.
- The pooltime plugin for Claude Code (in this repo, `plugins/pooltime`) adds the skill
  `/pooltime:move [machine | @remote | @local]`: the session calls `fleet_move` with its own id
  (Claude Code fills in `${CLAUDE_SESSION_ID}`) and ends its turn; with no argument (or a name
  that matches no machine) it lists the machines in a picker. `/pooltime:move-remote` and
  `/pooltime:move-local` do the same for `@remote` and `@local`. Claude Code completes skill
  names as you type, but not their arguments, so these two are the quickest to type. Install it once, on any machine of the fleet (profile sync installs it on
  the others):

  ```sh
  claude plugin marketplace add chrisjenx/pooltime
  claude plugin install pooltime@pooltime
  ```

  It is a plugin skill because Claude Code names MCP prompts `/mcp__<server>__<prompt>` (no
  argument hints or suggestions) and turns MCP skills off behind a custom `ANTHROPIC_BASE_URL`
  such as the pool; plugin skills work there.
- The plugin's other skills are shortcuts you type for the other tools (Claude doesn't pick
  them by itself; it calls the tools directly):

  | Skill | Does |
  |---|---|
  | `/pooltime:move-remote`, `/pooltime:move-local` | moves this session to `@remote` / `@local` (`fleet_move`) |
  | `/pooltime:machines` | lists the machines (`fleet_machines`) |
  | `/pooltime:start [machine \| @remote \| @local] <task>` | starts a session in this project doing the task (`fleet_start`) |

  The tools stay on the `pooltime-fleet` MCP server: a plugin can't add tools of its own.
- `/pooltime:audit [report]` brings an older project in line with the fleet rule: it reads the
  project's instruction files, `.claude/` files and memory, reports what assumes one machine,
  relies on secrets on disk, wastes the machine (an emulator per session, waits without a limit),
  keeps files outside the worktree (`/tmp`, `~/Downloads`, a folder of
  the project's own in the home folder), keeps status in memory or is duplicated, and then
  (without `report`) fixes it. It moves or deletes no file without your yes, offers to add the
  keys it found in env files on your laptop to `pooltime secrets` for you (secrets elsewhere it
  lists for you to add), and has costly state saved to lasting storage
  as sessions work. It also asks the project's other running sessions to keep their files in
  their worktree's `.scratch/`. Its checklist is
  [`plugins/pooltime/skills/audit/SKILL.md`](../plugins/pooltime/skills/audit/SKILL.md).

The entry is left out when the fleet server is pinned (Claude Code needs a publicly trusted URL
for MCP, as for the broker). An entry of yours under the same name, or one you edited, stays
yours (as for the pool's entry).

### Deploying from any machine: `pooltime secrets`

A session on a mini can run a deployment itself, with keys from a Bitwarden collection that a
read-only "fleet" account can see, even with the laptop off:
`pooltime secrets run Deploy -- ./deploy.sh`. Give the fleet server the fleet account's login
once, and every Mac you allowed it when setting it up takes it:

```sh
pooltime server secrets-login set              # on the fleet server (hidden prompts, or --stdin)
pooltime server secret allow-adopt mini-1      # or let mini-1 send the login it has...
pooltime secrets share                         # ...on mini-1
```

Each minute the agent of every Mac that [takes it](secrets.md) fetches it
(`GET /fleet/v1/secrets/login`, machine tokens only, and only a machine whose last report says
it takes the login; others get `403`) and saves it in
`~/.pooltime/secrets/creds` as `pooltime secrets setup` would; the server's login wins over one
typed on the machine, and `[secrets] fleet_login = false` in `agent.toml` keeps whatever the
machine has (so does `--no-secrets` at setup). `pooltime server secrets-login rm` (or revoking
the machine) makes each agent delete the copy it saved, if the file is still that copy.
`pooltime secrets share` checks the login works and asks on the terminal, naming the server,
before it sends anything. Allowing a machine to share is a trust grant: anyone holding its token
can replace the fleet's login with another of the same account (a login of another account is
refused; that switch is made on the server), including a broken one that makes every deploy
fail until you set a working one. `pooltime agent doctor` says where the machine's login came from, and `pooltime view`
shows it per machine. A machine outside the fleet still uses `pooltime secrets setup`. Keep
Claude sessions away from the login, and from the fleet tokens in `agent.toml` and `view.toml`
that open the server's API, with `pooltime secrets guard` (or `pooltime agent doctor --fix`). See
[Deploy keys](secrets.md).

### Peers: trust and limits

- **A grant.** `fleet_start` is the one place where a session, not you, starts work. Any fleet
  machine that serves a profile can start sessions in that profile on every machine that has
  `accept_starts` on, and that is the default. The prompt becomes a real session there, under that
  machine's own Claude Code settings. Machines you don't want to take starts set
  `[peers] accept_starts = false` (`pooltime agent doctor` shows the state). The server also
  refuses `fleet_start` for a profile the calling machine doesn't serve. The same holds for
  `fleet_stop` and `fleet_remove`: any machine that serves a profile can stop or remove any of
  that profile's sessions on every machine, not just the ones it started. Likewise any machine can
  message sessions on every machine with `inbound` on, in the profiles both serve; set
  `inbound = false` where that is not wanted.
- **Starts are rate-limited**, because sessions can start sessions that start sessions: a loop is
  slowed to 3 a minute and 20 an hour for each machine (the tool answers with a message Claude can
  read; a start that fails counts too). Nothing limits how many run at once: when the machines are
  full, add a machine.
- **Limits.** One line is at most 1 MiB; at most 16 connections to a stand-in at once; the server
  remembers sessions it saw for 30 seconds; a message id is delivered once (the last 1024 ids in
  10 minutes).
- **macOS only.** Elsewhere the feature stays off.
- **Claude Code internals.** The entries follow Claude Code 2.1.353 (see
  [the spike notes](spikes.md#fleet-peers-claude-code-21353-2026-12-18-to-20)). An older Claude
  Code, or a different peer protocol, turns the profile off, with the reason in `agent doctor`.

`pooltime agent doctor` has a peers section: for each served profile whether it passes the
version gate or why not, how many stand-ins run, whether messages in and starts are on, the
state of `crossSessionInbound` and the last relay error.

## SSH to any fleet machine

`pooltime ssh` gives you, and your sessions, a full shell on any other fleet machine, as the user
its agent runs as. It goes through the fleet server, so it works wherever the server is reachable
(off the LAN too), and no machine opens a port: Remote Login can stay off. `ssh`, `scp`, `sftp`
and `rsync` work as usual. It is on by default; read [the trust model](#trust-model-who-can-get-a-shell)
before relying on it, and narrow it with `[shell] allow_from` or turn it off per machine.

```sh
pooltime ssh setup                 # once per machine: the host list, ~/.ssh/config's Include, the classifier rules
ssh mini-1                         # a login shell on mini-1
ssh mini-1 'cd ~/git/app && make test'
scp mini-1:/tmp/report.pdf .
rsync -av mini-1:~/git/app/build/ ./build/
pooltime ssh <machine> -- uname -a # the same without the Include, refreshing the host list first
```

The setup script (`pooltime server add-machine`, `pooltime fleet onboard`) runs
`pooltime ssh setup` on the new machine it sets up, and only there, and says so. Nothing changes
`~/.ssh/config` or a profile's settings on the machine you onboard from: `pooltime fleet onboard`
ends by printing the `pooltime ssh setup` command for you to run there. Run `pooltime ssh config`
to refresh the host list after a machine joins (or use `pooltime ssh <machine>`, which refreshes
it each time).

**How it travels.** `ssh` runs `pooltime ssh --proxy <machine>` as its `ProxyCommand`. That asks
the fleet server for a single-use grant with this machine's token, and the server asks the target's
agent to dial back. The agent runs an SSH server built into pooltime on that one connection: it
never listens on a socket, and the system `sshd` plays no part. SSH runs end to end between your
`ssh` and that agent, so the fleet server passes encrypted bytes, inside its own TLS.

What the target runs:

- a shell: your login shell there with `-l`, so PATH is what a terminal there has (Homebrew
  included). On a terminal (PTY) when `ssh` asks for one.
- a command (`ssh mini-1 cmd`, and what `scp -O` and `rsync` use): `<shell> -l -c cmd`. stdout,
  stderr and the exit code come back as from any SSH server.
- `sftp` (what modern `scp` uses): the system's `sftp-server`, started directly
  (`/usr/libexec/sftp-server` on macOS, which is there with Remote Login off; the usual paths on
  Linux). A machine without one says to use `scp -O` or `rsync`.

**Login shells, a trade-off.** Commands run through a login shell (`-l`) so that they find what a
terminal there finds (Homebrew, `adb`, `xcrun`, version managers). The price: the shell's startup
files (`~/.zprofile`, `~/.profile`, …) run before every command, `scp` and `rsync` included. A
startup file that prints something breaks `scp -O` and `rsync` (their protocol reads the
command's output), and a slow one slows every command. Keep startup files quiet when stdout is
not a terminal.

Everything runs in the home folder, with `HOME`, `USER`, `LOGNAME`, `SHELL`, `PATH`,
`SSH_CONNECTION`, `SSH_CLIENT` (placeholders: the connection comes through the server, so there is
no client address), `SSH_TTY` (on a PTY) and `POOLTIME_SSH_FROM` (who asked: `machine <name>` or
`view <name>`) set, and `POOLTIME_BIN` (the agent's own `pooltime` binary, which a moving
session's source calls to make its inbox, and either end to fetch or push its commits:
[Moving a session](#moving-a-session)). Only `LANG`,
`LC_*`, `TERM` and `COLORTERM` are taken from your side. Port forwarding, agent forwarding and X11
are refused.

**On a Mac, what a shell can reach.** Commands run in the agent's own context, not a terminal's:

- A headless agent (a launchd daemon) has no login session (no Aqua session): nothing that needs
  the window server works, `open -a Simulator` and other GUI apps included. A login-session agent
  (`--gui`) runs in the logged-in user's session, so they do.
- macOS privacy prompts (TCC: Full Disk Access, the Desktop, Documents and Downloads folders,
  removable volumes, Automation) are answered for the agent's process, not for Terminal.
  Unanswered, a read there fails with "Operation not permitted", and no prompt appears for anyone
  to answer.
- The login keychain is unlocked only in a logged-in session. From a headless agent, `security`
  and tools that store logins in it (`gh` with keychain storage, `git` credential helpers)
  can't read it; that is why setup tells you to sign `gh` in with `--insecure-storage`.

**The generated files.** `pooltime ssh config` writes `~/.pooltime/ssh/config` and
`~/.pooltime/ssh/known_hosts`. The config has one `Host` per machine that takes shells (never
this one), answering to its fleet name and to `<name>.pooltime`, and a comment line listing every
fleet machine (for the classifier rules). `pooltime ssh setup` adds one
`Include ~/.pooltime/ssh/config` line at the top of `~/.ssh/config`, once, and changes nothing
else. Before it changes the file it keeps a copy as it was (`~/.ssh/config.pooltime-bak`,
refreshed each time it adds the line); if the file changes while it writes, it reads it again.
No other pooltime command touches `~/.ssh/config`; it keeps the file's bytes as they are, UTF-8
or not. A machine name can't end in `.pooltime` (joining refuses it), so an alias never means
another machine. On a machine that also has a joined view (your laptop) and takes shells from
every fleet machine, setup ends with a reminder that `[shell] allow_from` can narrow that.

**Your own Host entries win.** If your `~/.ssh/config` (or a file it includes) already has a
`Host` for a fleet machine's name, by name or by address, that entry is left alone, and pooltime's
block answers only to `<name>.pooltime`: `ssh mini-1` keeps going wherever you pointed it, and
`ssh mini-1.pooltime` goes through the fleet server. `pooltime ssh setup` and
`pooltime ssh config` list which names clash. A name you add later takes over the same way the
next time the config is written.

**Host keys.** Each agent makes its own Ed25519 host key once
(`~/.pooltime/fleet/ssh_host_ed25519_key`, mode 0600) and reports the public half to the
server. The generated `known_hosts` pins each machine's key from the server's list, with
`StrictHostKeyChecking yes`: there is no prompt to accept a key, and a key that doesn't match
fails the connection. A machine that made a new key (say, a reinstall) is reachable again after
the next `pooltime ssh config`. A reported key must be exactly one `ssh-ed25519 <key>` (decoded
and checked): the server drops anything else when the report comes in, and the client checks
again before writing `known_hosts`, so no report can add a second line, a `@cert-authority` or a
`@revoked` entry there.

**Who may open a shell.** A joined machine (its agent's token) or your admin view. A plain view
(a phone, say) may not, and neither may a machine open one to itself. Both ends must take shells:
the target, and a machine asking, list `ssh` in their capabilities (pooltime from this release,
unless turned off), and the server lists `ssh`. An older agent is never asked to open one. The
target's `[shell] allow_from` must name the asker; the server refuses early, and the target's
agent checks again itself. The answer names what is missing.

**Settings** (`agent.toml`, on the target; restart the agent after changing them):

```toml
[shell]
enabled = true        # false: this machine neither takes shells nor opens them
allow_from = []       # who may open one here: machine names, "view:NAME" for the admin view NAME; empty: all
max_sessions = 8      # SSH connections at once; one more is refused (read on each new connection)
idle_minutes = 60     # close a connection with no data either way for this long; 0: never
# login_shell = "/bin/zsh"   # default: the user's shell from the system, else $SHELL
```

One connection has at most 10 channels (shells, commands, sftp) open at once, running or not.
A connection must sign in within 15 seconds of opening (its SSH id, the key exchange, the
sign-in); one that doesn't is closed and gives its place back. The server also allows at most 16
grants waiting or open per asking machine and per target.

**Audit.** The target's agent logs each connection (log target `pooltime::ssh`): who asked, each
channel's kind (shell, exec, sftp), for a command only its program (the first word, at most 64
characters, escaped), the command line's length and a short hash of it (the same command logs
the same hash), and at the end how long it lasted and how many bytes went each way. Never the
command's arguments, what was typed, the output or environment values. The agent's log file
(`~/.pooltime/logs/fleet-agent.log`) and its folder are made private (0600 and 0700) when the
agent starts. The server logs open and close as for tunnels. `pooltime view`'s machines screen
(ctrl+s) shows each open shell under its machine: `ssh from machine laptop · 5m`.

**Revoking.** `pooltime server revoke NAME` also closes NAME's open shells, port tunnels and
attach streams within 15 seconds, both those it opened and those to it. The commands they ran are
hung up.

<a id="ssh-connections-and-restarts"></a>**Restarts.** What an update or a restart does to open
connections:

- **The fleet server in the pool's daemon** (`[fleet] enabled`, run as the service) keeps them:
  the generation that hands off stays until its last ssh connection or port tunnel ends, for up
  to 12 hours, while the new one serves everything else. `pooltime service status` counts such
  generations. They cost only memory; tokens you revoke still close their connections; the
  machines screen lists only connections the new generation opened. Stopping the service (or
  its supervisor crashing) ends them.
- **A standalone fleet server** cuts them all when it restarts: nothing takes over from it.
- **An agent** ends the connections to its machine when it restarts, so its update
  [waits for those in use](#how-an-agent-updates). Restarting it by hand
  (`pooltime agent service`) doesn't wait. The machine a connection comes from may restart its
  agent freely.
- **A session move** tries its `rsync` three times, then sends the files through the server.
- The fleet server and each agent need this version: the first update to it still cuts connections, as the versions
  before did.

For a copy that must get through, run `rsync --partial` again until it succeeds: it skips the files
that arrived.

**Large copies.** SSH's own flow control, the agent's pipe (which waits for a slow reader instead
of dropping it) and the server's splice (one frame of at most 1 MiB held each way) keep memory
bounded, so an `rsync` of a gigabyte streams at the link's speed. A command that stops reading its
input pauses its whole connection (every channel on it, output included) until it reads again or
ends; the generated config shares no connections (`ControlMaster no`), so each `ssh` command has
its own. It never keeps the connection open: when the connection goes, or is idle for
`idle_minutes`, the command is hung up.

**Memory.** What a connection can make the target's agent hold is bounded: at worst about 55 MiB
(its 10 channels' input buffers, about 32 MiB, and the 21 MiB queue that keeps the websocket
read), up to about 75 MiB counting the smaller buffers on the way, and that only while its
commands don't read their input. Only an asker allowed to open a shell there (`allow_from`) can
reach it, and `max_sessions` caps how many connections do.

### Trust model: who can get a shell

Shells are on by default (`[shell] enabled = true`), so the fleet works without extra steps. That
makes these true; decide whether they suit you:

- **Any fleet machine's token is a shell on every machine with shells on.** A machine token is in
  that machine's `~/.pooltime/fleet/agent.toml`. Whoever has it (a stolen backup, a session that
  read it, a compromised machine) can open a shell as your user on every other machine, and read
  everything there: your files, other profiles, keys. The same holds for your admin view's token
  (`view.toml`).
- **A compromised fleet server is a shell on every machine with shells on.** The server issues
  the grants and asks agents to dial back; it can ask any agent for a shell for itself.
- **The server can sit in the middle.** Host keys come from the server's list, not from a key you
  checked on each machine, so a compromised server can hand out its own key and read and change a
  session's traffic. End-to-end SSH protects you from the network and from a server that is only
  curious, not from one that is controlled by someone else.
- **Sessions decide what to run.** A Claude session with shell access can run anything there that
  it could run here; what stops it is the auto mode classifier and the rules below, as for local
  commands.

To narrow it:

- `allow_from` on a machine limits who may open a shell there, for example only the laptop:
  `allow_from = ["laptop"]`, or only your admin view: `allow_from = ["view:owner"]`. The agent
  enforces it itself, so a server that is only misconfigured can't get past it. The agent learns
  who asks from the server, though, so a compromised server can still claim a name on the list.
- `enabled = false` on a machine takes it out entirely: it takes no shells and opens none.
- `pooltime server revoke NAME` takes a lost machine's token away and closes its connections.
- `pooltime agent doctor` warns when shells are on but a served profile lacks the classifier rules,
  and prints the command that adds them (`pooltime ssh setup`); it never adds them itself.

### Profiles and the work profile

A shell is per machine, not per Claude Code profile. Every profile on a machine belongs to the
same OS user, so a shell there can read any of them, as a terminal at that machine can; a rule
per profile could not be enforced on a process running as that user. So there is no per-account
rule. The work profile stays separate where pooltime keeps it separate: its own account (never
the pool), and config sync never carries it. pooltime moves no
profile data over SSH. What SSH does add, a session in one profile reaching another profile's
files on another machine, is covered by the classifier rules below; if a machine must not be
reachable from the others at all, turn its shells off.

### Sessions and the classifier

Sessions use `ssh` like any command, so Claude Code's auto mode classifier decides each remote
command as it would a local one. `pooltime ssh setup` (on a machine with an agent, for its default
profile and any other it serves that uses the pool) and `pooltime secrets guard` add these
`autoMode` rules to the profiles' `settings.json`, next to the [secrets rules](secrets.md):

- **environment:** the owner's fleet machines, by name (written in when `pooltime ssh setup`
  runs: every fleet machine, so the text is the same on each and config sync carries one), reached
  as `NAME` or `NAME.pooltime` or through `~/.pooltime/ssh/config`; a command run there is judged
  exactly as if it ran here, and one whose content can't be seen here (`bash -s < script`, a
  heredoc, a script copied there first) is an unknown command.
- **allow:** running there what would be allowed here, serves the task and is visible in full
  here, and copying the task's own files with `scp`, `rsync` or `sftp`.
- **soft deny:** commands there unrelated to the task, or whose content can't be seen here;
  changing that machine's pooltime, fleet agent, Claude Code profiles, services, system settings
  or startup files (shell rc files, crontab, launchd, systemd, `authorized_keys`); running Claude
  Code there in another profile; port, agent or X11 forwarding.
- **hard deny:** reading, printing, listing or copying secrets on or between machines over `ssh`,
  `scp`, `sftp` or `rsync`, in either direction (anything under `~/.pooltime` except its logs,
  `~/.ssh`, keychains, `.env` files, cloud and tool credentials, Claude Code credentials, or the
  environment there), and starting an agent on another machine with its permission checks off. A
  `Read(...)` deny rule can't reach a file on another machine, so this rule is what stops it. Its
  one exception: a new key's value, piped from the command that made it, on stdin to `pooltime
  secrets add <collection> NAME` on your laptop (named: the one machine marked `local`; with
  none or several, nothing over `ssh`), after you said yes in that conversation to adding it (an
  `allow` rule in the [secrets rules](secrets.md#guard-rules) says the same).

The rules are deliberately short: auto mode's own defaults already cover the rest, and these only
add what it can't know (which hosts are fleet machines, and that a command there counts as one
run here). An older, longer text pooltime wrote is replaced in place by the current one.

When a machine joins or leaves, or another is marked `local`, `pooltime ssh setup` brings the
environment rule's machine list and the laptop the `secrets add` rules name up to date in
place, if the entry is still the text pooltime wrote; one you reworded is left as it is (and not
added a second time). `pooltime agent doctor` and `pooltime secrets guard --check` count these
with the other guard rules. Updates [keep them current](secrets.md#guard-rules) too, but not the
names in them.

**Secrets don't travel over SSH.** Deploy keys and other secrets still come from
`pooltime secrets` and the Bitwarden Deploy collection on each machine (see
[Deploy keys](secrets.md)); MCP sign-ins, `gh` and Claude Code settings still come through config
sync and the MCP broker. SSH is not a way to copy keys, tokens or `.env` files between machines,
and the classifier rules treat doing so as exfiltration. The one way a secret crosses SSH: a key
a session needs and you said yes to adding, piped on stdin to `pooltime secrets add` on your
laptop (the `local` machine), where you approve Touch ID (see
[Deploy keys](secrets.md#commands)).

### Fetching files and showing apps over SSH

Copying files between machines and showing an app on another machine's emulator or Simulator are
done over SSH, with the usual tools. (Earlier versions had `fleet_fetch` and `fleet_show_app` for
this. An older server or agent that still asks for them gets an answer saying they were removed.)
`mini-1` below is any fleet machine. Run `pooltime ssh setup` once on the machine you work from,
so `mini-1` and `mini-1.pooltime` work as hosts.

- **Fetch a file:** `scp mini-1:/path/to/report.pdf .`
- **Fetch a folder:** `rsync -a --safe-links mini-1:/path/to/dir/ ./dir/`. Use `rsync` rather than
  `scp -r`: `scp -r` follows links, so a link in the folder copies whatever it points at, outside
  the folder included. `--safe-links` leaves out links that point outside the folder.
- Nothing limits which folders you can copy from. The classifier rules above decide, and they
  keep secrets out. Files land where you put them: keep them out of git (`.gitignore`) when they
  land in a checkout.
- **Show an Android app** on a machine with an emulator:

  ```sh
  dir=$(ssh mini-1 mktemp -d)   # a private folder there, not a shared, guessable /tmp path
  [ -n "$dir" ] || echo "no folder on mini-1: check ssh mini-1 works, then start again"   # and stop here
  scp app/build/outputs/apk/debug/app-debug.apk "mini-1:$dir/app.apk"
  ssh mini-1 'adb devices'      # an emulator listed? If not, start one (it outlives the ssh):
  ssh mini-1 'nohup emulator -avd Pixel_8 >/dev/null 2>&1 &'
  ssh mini-1 'adb wait-for-device shell "while [ \"\$(getprop sys.boot_completed)\" != 1 ]; do sleep 1; done"'
  ssh mini-1 "adb install -r $dir/app.apk; s=\$?; rm -rf $dir; exit \$s"   # install's status, folder gone either way
  ssh mini-1 'adb shell monkey -p com.example.app -c android.intent.category.LAUNCHER 1'
  ```

  - `emulator -list-avds` lists the AVDs. Before you copy the app, `aapt2 dump packagename
    app-debug.apk` (in the SDK's build-tools) prints its package.
  - `adb`, `emulator` and `aapt2` are on PATH when the login shell puts them there
    (`$ANDROID_HOME`, by default `~/Library/Android/sdk`, with its `platform-tools`, `emulator`
    and `build-tools/<version>` folders).
  - The emulator's output goes to `/dev/null` so the command ends. When a command ends while
    something it started still holds its output, the agent ends that too.
- **Show an iOS app** in a Mac's Simulator:

  ```sh
  # A Simulator build: xcodebuild -sdk iphonesimulator. A device build doesn't install.
  plutil -extract DTPlatformName raw App.app/Info.plist        # iphonesimulator
  plutil -extract CFBundleIdentifier raw App.app/Info.plist    # com.example.App
  udid=$(ssh mini-1 xcrun simctl list -j devices available | jq -r '
    [.devices | to_entries[] | select(.key | contains("SimRuntime.iOS-")) | .value[]
     | select((.deviceTypeIdentifier // "") | contains("SimDeviceType.iPhone"))]
    | (map(select(.state == "Booted")) + reverse) | .[0].udid // empty')
  [ -n "$udid" ] || echo "no iPhone simulator on mini-1: add one in Xcode, then start again"   # and stop here
  dir=$(ssh mini-1 mktemp -d)
  [ -n "$dir" ] || echo "no folder on mini-1: check ssh mini-1 works, then start again"   # and stop here
  rsync -a --safe-links build/Build/Products/Debug-iphonesimulator/App.app "mini-1:$dir/"
  ssh mini-1 "xcrun simctl bootstatus $udid -b && open -a Simulator"
  ssh mini-1 "xcrun simctl install $udid $dir/App.app && xcrun simctl launch $udid com.example.App"
  ssh mini-1 "rm -rf $dir"
  ```

  - **Which simulator.** The `jq` line picks a booted iPhone, else the last iPhone listed
    (usually the newest runtime). It matches on `deviceTypeIdentifier`, so an iPhone you renamed
    still counts; a device without one is skipped. An empty `$udid` means no iPhone simulator is
    set up there: stop rather than run `simctl` with no device. `xcrun simctl list -j devices available` maps each runtime to its devices; some
    runtimes have none.
  - **Booting.** `simctl bootstatus <udid> -b` boots the simulator if it isn't running and waits
    until it is ready. `simctl boot` instead fails on one that is already booted.
  - **Copying the bundle.** Send it as a folder with `rsync`, not as a zip: there is no archive to
    unpack on the other side, so nothing to check for oversized entries or entries that land
    outside the app. `--safe-links` leaves out links that point outside the bundle.
- **The window.** An emulator or Simulator window shows only when the agent runs in the user's
  logged-in session (see the macOS notes above). An agent installed with `--headless` runs outside
  that session.

## Security model

- **TLS with a pinned certificate.** The server speaks only HTTPS, with a self-signed certificate.
  A join code carries the certificate's SHA-256 fingerprint; joining checks it, then saves the
  certificate. From then on agents and views trust only that certificate, no certificate
  authority. A system-trust code (`--trust system`, for a server behind a reverse proxy) is
  the one exception: it carries no fingerprint, and joiners verify the proxy's public certificate
  and host name with the system trust store instead. A pinned (`ptj1.`) code is never treated as
  a system-trust one. The trade-off: system trust also accepts root certificates installed locally on
  the device (a corporate TLS-inspection proxy's, for example), and whoever holds such a root can
  read the token and the traffic; a pinned code accepts only the server's own certificate.
- **Join codes and tokens.** A join code is single-use and expires after 10 minutes. Joining
  exchanges it for a bearer token. The server stores codes and tokens only as SHA-256 hashes in
  `fleet.db` and compares them in constant time. Agents and views keep their token in `agent.toml`
  or `view.toml`, mode 0600. [Renaming a machine](#renaming-a-machine) keeps its token. `pooltime server revoke NAME` takes a token away on the next request.
- **Roles.**
  - `machine` (an agent): report its sessions, take commands.
  - `view`: list sessions and machines, follow live updates, start, stop, remove, pin, rename,
    reorder, reply to and rewind sessions, and fetch files from under a machine's repos, repo
    roots, temp folders, its sessions' job folders and its running sessions' git work trees, never
    credentials files (see [Files from remote sessions](#files-from-remote-sessions)). It can
    also upload a file into a session's `.pooltime-uploads/` folder (see
    [Uploads from the phone app](#uploads-from-the-phone-app)); only the view that started an
    upload can add to, finish or cancel it, and only the machine it is for can fetch it.
  - `admin`: everything a view can do, plus the pool the server runs in (`pooltime serve` with
    `[fleet]`): `pooltime view status` shows its accounts, and `pooltime view login NAME` signs an
    account in from here (open the URL in any browser, paste the code it shows; a new name creates
    the account; `pooltime accounts login NAME` does the same on a machine whose pooled
    profiles all use this pool through the relay). Only those calls reach the pool. Managing tokens is
    done with `pooltime server` on the server host.
  A view token can't report; a machine token can't start or list sessions.
- **Bind address.** The server binds 127.0.0.1 unless you pass `--bind`. Prefer a private network
  or overlay (Tailscale, WireGuard) over the open internet. [Remote access](remote-access.md)
  covers Tailscale and reverse proxies step by step.
- **Opening sessions** goes through the fleet server for machines reporting `attach` (when the
  server relays it too): it carries the
  terminal bytes between the view and the agent without logging them (only open and close, view,
  machine and byte counts). A joined view can then drive `claude attach` on any such machine (`!`
  commands and permission prompts included) as the agent's user, as ssh gave; `[attach] enabled =
  false` turns it off per machine. For older agents the view uses your own SSH (keys, Tailscale SSH
  or OpenSSH), which the server never sees, and runs the SSH target and Claude Code command a
  machine reports, with your keys: only join machines you trust. A target that isn't a plain `[user@]host` is refused, and so
  is a Claude Code command that isn't plain words (letters, digits and `_./=@:+%,-`, the first not
  starting with `-`); each word is quoted for the remote shell. Only the view's own `agent.toml`
  makes a machine local: a machine reporting the view's host name is still opened remotely, through
  the server when it reports `attach` and the server relays it, else over ssh.
  PR links open only when they are plain `http(s)://` URLs.
- **Assistant text on the server.** While the [removed Assistant](#assistant-fleetassistant) was on, the server
  stored text derived from sessions at level `watch` and above: the question a session is stuck on,
  the replies it would send or sent, the assistant's reasons, two lines on where each project stands (from
  `shadow`), and the decision log
  (`fleet/assistant/decisions.md`). It lives in `fleet.db` (mode 0600) and is deleted after
  `retention`. Sessions at `off` stored none, and neither did a
  profile with `store_text = false`: its rows keep only ids, levels and outcomes, and its
  `decisions.md` lines hold no text.
- **Port tunnels** reach only a machine's own loopback, on ports its sessions listen on unless the
  machine allows any port; see [Port tunnels](#port-tunnels).
- **Brokered MCP servers.** The fleet server holds the refresh token of every server signed in
  with `pooltime server mcp login` or moved there from a machine (`mcp.db`, mode 0600) and sees
  every tool call and result that machines send through it. Any machine or admin token may start
  a sign-in; only the owner approving in the browser completes one. Signing out, and pointing a
  name at another URL, take an admin. A machine may move its own Claude Code sign-in of a name
  the broker lacks only once the owner allowed that machine for that profile on the server
  (`pooltime server mcp allow-adopt`), so a stolen machine token alone can't add servers to
  every machine, nor make the broker reach a private address; the sign-in travels once, over
  that machine's authenticated channel, and the machine stops using its copy. See
  [the MCP broker](#one-sign-in-for-every-machine-the-mcp-broker).
- **Sessions talking across machines.** Any machine token can message sessions on other machines
  and, with `fleet_start`, start sessions there; a machine opts out with `[peers] inbound = false`
  and `accept_starts = false`. See [Peers: trust and limits](#peers-trust-and-limits).
- **Shells on other machines.** Any machine token, and the admin view, can open a full shell as
  the agent's user on every other machine that takes shells (`pooltime ssh`), which is the
  default; so can a compromised fleet server, which can also sit in the middle (it hands out the
  host keys). The SSH layer itself asks for no key or password: the grant (single-use, 30 seconds,
  for that asker), the token and the agent's own dial-out decide who connects, and nothing listens
  for it. What sessions do with a shell is up to the auto mode classifier and its rules, which
  treat reading or copying secrets over SSH as exfiltration. `[shell] allow_from` narrows who may
  connect, `[shell] enabled = false` turns it off per machine, and revoking a token closes its
  connections. See [SSH to any fleet machine](#ssh-to-any-fleet-machine).

### What leaves a machine

An agent sends the server, and the server passes to every view:

- the machine's name, host name, user name, Claude Code and pooltime versions, SSH target and the
  command that runs Claude Code (with its config dir);
- its repos (names, paths, GitHub projects) and the names and descriptions of the slash commands
  and skills a new session could use;
- its role and capacity; load, memory, swap, memory pressure and disk numbers; what uses it (program,
  emulator and simulator names, project, worktree, session id, processor and memory use, never a
  command line); its worktrees (path, branch, size, state) and what cleanup
  removed; the state of shared Claude files;
- for each session: name, folder, project, state, the row summary and the question it asks, what it
  [needs you for](#sessions-that-need-you-while-they-work), the title, first open question and number of open
  questions of its [board](#a-sessions-board) and that file's path, what a finished one came to in a line, PR numbers, links and check status, colour, branch and times;
- the message of a session's `PushNotification` call, for its row and your phone; the server keeps it in `fleet.db`
  until something newer takes its place, and for up to a week until it has gone to the phone.
- for a session being moved: the move's step, the machines and a short detail or error, and the names
  of the files left out of the pack (never their contents).

Never sent on its own: transcripts, file contents, or the model's output. The agent reads a
session's transcript on the machine to find its PR links; only the links leave. A transcript
leaves only while a view asks for it (a peek, or a session it has open; see
[Session transcripts](#session-transcripts)), masked and capped, through the server, which keeps
it in memory only while passing it on. The same goes for rewind points (prompt previews and the
names of files a restore would change). A file goes
to a view only when that view asks for it (a clicked link), through the server, which keeps it in
memory only while passing it on. An image pasted into a prompt or reply goes the other way, from
the view to the session's machine with that prompt; the agent saves it in a private folder in its
temp dir. A file uploaded from the phone app goes the same way, through the server's disk: it waits
there (at most an hour) until the machine fetches it into the session's `.pooltime-uploads/`
folder, then the server deletes it.
An SSH connection (`pooltime ssh`) carries whatever its commands send, both ways, through the
server, encrypted end to end between the two machines; the server keeps none of it and logs only
who opened it, to which machine, for how long and the byte counts. The target's agent logs each
command's program name, length and a short hash, never its arguments, input or output.

Text you type in a view does travel: a new session's prompt and a peek reply go view → server →
agent, because that is how they reach the session. The server keeps them in memory only until the
agent confirms or answers the command; its session list is in memory too and is rebuilt from agent reports.

A **move's pack** is the exception to "never sent on its own": it holds the session's whole transcript,
its git work in progress, and the ignored files it carries, which include `.env*` files. It goes from
the source agent through the fleet server's disk to the target agent. The server stores it 0600 and
never logs its name or content, and deletes it when the move commits or aborts, else 2 hours after the
upload completes. Anyone with the server's disk has it until then. When the files go with rsync over
fleet SSH instead, they cross the server only inside the SSH connection's encryption, and its disk
holds just the manifest (file names and paths, schedules and the handover; no file content).

Inference: a machine's Claude Code pointed at the fleet's pool (by `agent join` with
`inference_url`) sends prompts and gets replies through its agent's loopback relay and the fleet
server, over the server's TLS (see
[Inference over the fleet server's TLS](#inference-over-the-fleet-servers-tls)). The server passes
them to its pool (in its own process, or a standalone server's pool on its host over loopback)
and keeps none of them; it logs nothing of them. A profile
`agent setup` pointed at another pool talks to that pool directly.

## Remote test runbook

A way to try fleet mode with a laptop (server, agent, view) and one remote worker, without changing
the laptop's live pooltime or the worker's own Claude Code. `mini-1`, `me` and the paths are
placeholders.

**1. Laptop: a fleet-only home, the server and a join code.**

```sh
export POOLTIME_HOME=$HOME/.pooltime-fleet-test
pooltime server run                       # keep running; binds 127.0.0.1:3470
pooltime server add-machine mini-1        # in another terminal, same POOLTIME_HOME
pooltime server add-machine laptop
pooltime server add-view laptop-view
```

**2. Tunnels.** From the laptop, give the worker the fleet server and the laptop's pooltime on its
own loopback, so nothing has to listen on the network:

```sh
ssh -N -R 3470:127.0.0.1:3470 -R 3460:127.0.0.1:3460 me@mini-1
```

On the worker, `https://127.0.0.1:3470` is now the laptop's fleet server (the join code's default
URL, and `127.0.0.1` is always in the certificate) and `http://127.0.0.1:3460` the laptop's pool.

**3. Worker: Claude Code in a contained config dir.** Use a separate `CLAUDE_CONFIG_DIR` so the
worker's own Claude Code setup is not touched:

```sh
mkdir -p ~/.claude-fleet
# the pool's proxy key, copied from the laptop's config.toml (proxy_key); never print it
pooltime agent setup --base-url http://127.0.0.1:3460 --auth-token-file ~/pool-key \
    --claude-config-dir ~/.claude-fleet
pooltime agent join <code for mini-1>
pooltime agent set --claude-config-dir /Users/me/.claude-fleet --ssh me@mini-1 \
    --repo app=/Users/me/git/app
pooltime agent run
```

A wrapper script works too. Name its folder with `--claude-config-dir` all the same. The script must keep a
`CLAUDE_CONFIG_DIR` that is set, as this one does: with one that sets its own, the machine can't check whether a
[waiting shell](#sessions-that-need-you-while-they-work) needs you.

```sh
cat > ~/bin/claude-fleet <<'EOF'
#!/bin/sh
export CLAUDE_CONFIG_DIR="${CLAUDE_CONFIG_DIR:-$HOME/.claude-fleet}"
exec claude "$@"
EOF
chmod +x ~/bin/claude-fleet
pooltime agent set --claude /Users/me/bin/claude-fleet --claude-config-dir /Users/me/.claude-fleet
```

Trust the repo once: `cd ~/git/app`, run Claude Code with that config dir and accept the workspace
prompt. Background sessions refuse an untrusted folder.

**4. Laptop: agent and view** (same `POOLTIME_HOME` as the server, so the view knows which machine
is local):

```sh
pooltime agent join <code for laptop>
pooltime agent set --repo app=/Users/me/git/app
pooltime agent run                        # keep running
pooltime view join <code for laptop-view>
cd ~/git/app && pooltime view
```

**5. Check:** both machines' sessions listed with live states; open and return (`←`, `Ctrl+]`) on
both; start a session with placement, then with `@mini-1`; peek and reply; stop and remove; restart
the server (agents and view recover); stop the worker's agent (its sessions drop out after 15 s and
come back when it restarts).

## Known limits

- **Not yet done:**
  - simulators and emulators: a remote build cannot yet install onto your device or launch on
    the emulator or simulator where you sit (it needs tunnels or remote commands, likely through
    an MCP);
  - usage by project resolves a remote machine's working directories on the pool's host, so
    their requests show no project.
- **Brokered MCP needs the server.** While the fleet server is down, MCP servers brokered through
  it are down on the machines that use them, and so is relayed inference. Inside the pool's
  daemon the server hands off with the pool; a standalone one is down while it restarts.
- **One active server.** There is no high availability. To move the server, stop it and start it
  elsewhere with the same `~/.pooltime/fleet/` (`fleet.db` and `tls/`), reachable at the same
  address, so tokens and the pinned certificate stay valid. Agents and views keep one server URL
  and reconnect on their own; the session list rebuilds from the next reports.
- **Claude Code internals.** Row summaries, questions, PRs, pins, order, rename and replies use
  Claude Code's internal files and its background service. If a Claude Code release changes them,
  rows fall back to the documented fields (name, state, age) and those actions may fail.
- **Workspace trust.** A new session can't start in a folder Claude Code doesn't trust on that
  machine yet; open Claude Code there once and accept.
- **Moving a session** doesn't carry running processes, MCP tasks, stashes, other local branches or build
  output, and a code rewind to before the move is gone (see [Moving a session](#moving-a-session)).
  The server's disk holds a pack, up to 200 MiB, while a move runs (only the manifest when the
  files go with rsync over fleet SSH, up to 10 GiB in all). Bulk moves ("everything on the
  laptop") aren't built: move sessions one at a time.
- **Opening a session on a machine on an older pooltime needs SSH** from the view's machine to the
  agent's `--ssh` target. A current agent needs none.
