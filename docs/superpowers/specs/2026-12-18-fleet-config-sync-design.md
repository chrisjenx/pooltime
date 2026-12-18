# Fleet config sync through the fleet server

Status: design for the owner's request of 2026-12-18 (Mac minis arriving). Extends
[`[share]`](../../fleet.md#shared-claude-files) (`src/fleet/agent/share.rs`) with a second
backend; the shared-folder backend stays as it is.

## Intent

Every machine runs with the laptop off; only the pool (inference) and the fleet server (always on)
stay up. A remote machine should still have the owner's Claude Code memory, settings, skills,
plugins and MCP servers, and the auth those need, so a session started there behaves like one
started on the laptop.

Today `[share]` syncs settings, skills, rules and project memory through a mounted shared folder.
The minis have no shared filesystem, the laptop has sharing off, and it never carried memory by
anything but symlinks, nor MCP servers at all. A rehearsal on a remote machine found:

| Found | Cause | Answer here |
|---|---|---|
| `statusLine` points at the laptop's pooltime | the wrapper names `/opt/homebrew/bin/pooltime` and the laptop's `POOLTIME_HOME` | the wrapper is rewritten for each machine's own `pooltime` |
| the github MCP plugin has no `GITHUB_PERSONAL_ACCESS_TOKEN` | the laptop gets it from a shell function | a server-side secret store, delivered into each machine's `settings.json` `env` as a machine-local key |
| linear, slack and sentry MCP plugins are signed out | OAuth tokens live in the laptop's Keychain | per-machine sign-in (`claude mcp login --no-browser` over `ssh -t`); a later MCP gateway is proposed below |
| the pooltime MCP is missing | it accepts loopback only and its entry holds the laptop's local key | its entry stays machine-local; the gateway proposal covers it too |
| user-scope `mcpServers` aren't carried | they live in `$CLAUDE_CONFIG_DIR/.claude.json`, a big file Claude Code owns | only that key is merged, never the rest of the file |

## Owner principles (hard constraints)

- The laptop being off must not matter: the hub is the fleet server, never a machine.
- Credentials are never copied by sharing. PR #116 made `CREDENTIAL_KEYS` always machine-local;
  that stays true for both backends, and every secret name the store delivers joins that list.
- Any machine can be the source of a change.

## Non-goals

- Syncing the work profile or any non-default profile. As in the profiles design, writes go to the
  agent's default profile only (bundles are per profile id so a later change can lift this).
- Copying Claude Code's own login (`.credentials.json`, Keychain) or MCP OAuth tokens.
- Building the MCP gateway (proposed, not built).
- Real-time sync: a pass every 15 seconds is enough for settings and memory.

## Design

### Backends

`[share]` gains `server = true`: sync through the fleet server instead of a mounted folder. The two
are exclusive (`pooltime agent share --server` clears `dir`, `--dir` clears `server`). The folder
backend is unchanged.

```toml
[share]
server = true   # through the fleet server
seed = false    # first contact: the server's copy wins (true: this machine's copy wins)
```

`pooltime agent share --server --seed` on the first machine (the laptop, or whichever holds the
owner's real config), `--server --join` on the others. `agent join` offers it on a terminal.

### Server store

`<fleet dir>/sync.db` (SQLite, 0600, beside `fleet.db`):

- `sync_files(profile, path, seq, sha256, edited_ms, machine, exec, deleted, body)`: the current
  copy of every bundle file per profile. `seq` is a per-server counter bumped by every accepted
  write, so `since=N` returns exactly what changed.
- `secrets(name, value, updated_ms)`.

Conflict copies are plain files under `<fleet dir>/sync-conflicts/<profile>/<path>.<machine>.<ms>`,
so the owner can read them with `cat` on the server; `pooltime server sync` lists them.

### API (machine tokens only)

- `GET /fleet/v1/sync/{profile}?since=N` → `{seq, files: [{path, seq, sha256, edited_ms, machine,
  exec, deleted, body (base64)}]}`: every file whose `seq > N`.
- `POST /fleet/v1/sync/{profile}` with `{changes: [{path, base_seq, sha256, edited_ms, exec,
  deleted, body, force}]}` → one outcome per change:
  - `base_seq` equals the server's current `seq` for the path (0: absent): **accepted**;
  - same content as the server's: **accepted** (nothing written);
  - otherwise a concurrent write happened: the **newer `edited_ms` wins** (a tie keeps the
    server's copy); the loser is written as a conflict copy. `force` (a seed's first contact) makes
    the incoming copy win. The outcome is `won` (with the conflict copy's name) or `lost` (with the
    server's current file, which the agent applies).
- `GET /fleet/v1/secrets` → `{secrets: {NAME: value}}`.

Paths are validated (relative, no `..`, no empty or dot components, under one of the bundle's top
folders, at most 1 MiB per file). `machines/<name>/…` may only be written by that machine. A
revoked machine's token fails `verify`, so a revoked machine gets neither files nor secrets. The
server never logs bodies or secret values; it logs paths and machine names only.

`Snapshot.server_capabilities` gains `config_sync`. An older server answers the routes 404; the
agent reports "the fleet server has no config sync: update it" and touches nothing.

### The bundle (what syncs)

Bundle paths are the same on every machine; each maps to a local place:

| Bundle path | Local place | How |
|---|---|---|
| `config/settings.json` | `settings.json` | JSON; machine-local keys stripped and kept; `statusLine` rewritten (below) |
| `config/CLAUDE.md`, `config/CLAUDE.local.md`, `config/keybindings.json` | the same files | text |
| `config/{skills,rules,hooks,commands,agents,output-styles}/…` | every regular file in those folders | file by file (no symlinks), exec bit kept |
| `mcp/servers.json` | `mcpServers` of the profile's `.claude.json` | only that key is read and written (`patch_json_keys`); machine-local entries kept out |
| `memory/<repo key>/…` | `projects/<slug>/memory/…` | file by file, mapped by repo identity (below) |
| `repos/<repo key>/{.claude/settings.local.json,CLAUDE.local.md}` | in each repo | as the folder backend does, JSON ones with the same key rules |
| `machines/<machine>/marketplaces.json` | this machine: derived from `plugins/known_marketplaces.json` (name → source only); others: a cache in the fleet dir | read-only on every machine but its writer |

Home paths are swapped for `@@POOLTIME_HOME@@` in text, as the folder backend does. Files over
1 MiB, `.DS_Store` and symlinks inside folders are skipped (and counted as problems).

**settings.json.** `CREDENTIAL_KEYS`, `[share] machine_keys` and every delivered secret name
(`env.NAME`) are machine-local: never in the bundle, and each machine's own values are put back
when a shared copy is applied.

**statusLine.** A pooltime wrapper (`<bin> statusline --wrap <id>`, optionally with
`POOLTIME_HOME=`) is stored as `@@POOLTIME_BIN@@ statusline --wrap <id>`. On apply the marker
becomes this machine's own `pooltime` (on `PATH`, else the Homebrew and `~/.local/bin` places,
else the running binary); with no `pooltime` at all the machine keeps its own `statusLine`
(or none). Any other `statusLine` syncs as written, home paths swapped.

**MCP servers.** From `mcpServers` the bundle leaves out, per machine:

- the `pooltime` entry (`pooltime connect` writes it with this machine's MCP token);
- any entry whose `url` is loopback (`127.0.0.1`, `localhost`, `::1`): it names this machine;
- any entry with a credential written into its `command`, `args` or `url` (a value after a
  secret-sounding flag such as `--api-key`, a secret-sounding query parameter, a URL password).
  The live test found one (an API key in a user MCP server's `args`);
- every `headers` and `env` value that is literal rather than a `${VAR}` reference. The entry
  syncs without it, and each machine keeps its own value. A portable entry writes
  `"Authorization": "Bearer ${MY_TOKEN}"` and puts `MY_TOKEN` in the secret store.

Applying merges into `.claude.json` with `patch_json_keys(["mcpServers"])`: shared entries, each
machine's literal values put back, then this machine's local entries. Nothing else in the file is
read into memory or rewritten.

**Plugins.** `enabledPlugins` and `extraKnownMarketplaces` ride in `settings.json`. Each machine
publishes its known marketplaces' sources (`machines/<m>/marketplaces.json`, no install paths). An
enabled plugin missing here is installed with `claude plugin install name@market`; when `market`
is not known here, its source (from `extraKnownMarketplaces` or another machine's list) is added
first with `claude plugin marketplace add <owner/repo or url>`. Each id is tried at most hourly.

### Memory

Claude Code keeps auto-memory per project in `$CLAUDE_CONFIG_DIR/projects/<slug>/memory/`
(`MEMORY.md` index plus one file per memory, flat). The slug is the project's absolute path with
`/` and `.` turned into `-` (`/Users/me/git/app` → `-Users-me-git-app`); a session in a worktree
uses its main checkout's slug. Read on the laptop: nine projects have memory (2 to 135 files, no
subfolders); one is the repo-roots folder itself, which is not a git repo; one repo is cloned twice
under different roots.

The slug differs per machine (user, home, roots), so memory is keyed by repo identity:

1. `git:<host>/<owner>/<repo>` from `remote.origin.url`, normalised (scheme, user and `.git`
   dropped, host lower-cased; `git@host:o/r`, `ssh://git@host/o/r`, `https://host/o/r.git` agree);
2. else `path:<path relative to its repo root>` (`path:.` for a root itself), for folders under a
   configured `repo_roots` entry that have no origin.

Candidates are the agent's repos, every folder in its repo roots, and the roots themselves. When
two local folders share a key (a repo cloned twice), the first in that order is used and the other
is left alone. Memory of a repo that isn't on a machine is neither written there nor deleted
anywhere: a bundle path that maps to no local place is ignored.

### The agent's pass (every 15 s)

State per profile in `<fleet dir>/sync-state-<profile>.json`: the last server `seq` seen and, per
bundle path, the `seq` and sha256 both sides last agreed on, plus the agreed text for JSON files
(the base for a three-way merge).

1. Collect the local bundle.
2. `GET since=<seq>`. For each changed file:
   - local equals it: just record it;
   - local unchanged since the last agreement: apply it (write, or delete for a tombstone). Writes
     use the guarded patch: a file Claude Code changed meanwhile is left for the next pass;
   - changed on both sides: JSON files are merged three ways (key by key, as the folder backend
     does) and the merge is pushed against the new `seq`; anything else is pushed against the old
     `seq`, so the server applies newest-wins and keeps the loser;
   - first contact (never agreed) with a different local copy: the server's copy wins and the
     local one is kept under `<fleet dir>/sync-backup/` (a seed pushes with `force` instead, and
     the server keeps its old copy as a conflict copy).
3. Push every local file that differs from its agreed state (new, changed, or deleted after an
   agreement), in one request, and record the outcomes; a `lost` outcome applies the server's
   copy.

Deletions spread, as tombstones (the server keeps the last body in the tombstone, so a deleted
memory can be recovered from `sync.db`). A file that was never agreed is never deleted.

The machines screen shows the state (`claude files synced via the fleet server · N conflicts`).

### Secrets

- `pooltime server secret set NAME` reads the value from stdin (a terminal gets a hidden prompt);
  never argv. `pooltime server secret list` prints names and when each was set, never values;
  `pooltime server secret rm NAME`.
- Names are `[A-Z_][A-Z0-9_]*`; the `env.*` names in `CREDENTIAL_KEYS` (the pool's own key and
  endpoint) are refused, by the server and by the agent.
- Every agent (with `[share] secrets = true`, the default) fetches `GET /fleet/v1/secrets` every
  60 s and writes each into its default profile's `settings.json` `env`, removing the ones it wrote
  earlier that the server no longer has. It remembers the names it wrote
  (`<fleet dir>/secrets-<profile>.json`, names only). Those names are machine-local keys for both
  backends.
- Revoking a machine stops delivery (its token fails). On a 401 the agent also removes the values
  it wrote.
- Values never reach a log, the report, the journal or CLI output.

`GITHUB_PERSONAL_ACCESS_TOKEN` is the first use: the github plugin's MCP entry expands
`${GITHUB_PERSONAL_ACCESS_TOKEN}`, and Claude Code puts `settings.json` `env` into its environment.

### OAuth MCP servers (linear, slack, sentry)

Their tokens are per machine and can't be copied (and shouldn't be: they're credentials). Claude
Code stores them with its login: the macOS Keychain, keyed by the config dir, or
`$CLAUDE_CONFIG_DIR/.credentials.json` when the Keychain can't be written (an SSH session, where
the login Keychain is locked). A LaunchDaemon agent has no unlocked login Keychain either, so it
reads the file. Signing in over SSH therefore writes where the headless agent reads.

Per-machine sign-in, once per server:

```sh
ssh -t me@mini-1 'CLAUDE_CONFIG_DIR=~/.claude-personal claude mcp login linear --no-browser'
```

It prints the authorization URL; open it on the laptop, approve, and paste the full redirect URL
from the browser's address bar back at the prompt (no callback port needed). Alternatively forward
the callback: `claude mcp add` with `--callback-port 8080` (or `MCP_OAUTH_CALLBACK_PORT`) and
`ssh -L 8080:127.0.0.1:8080`, then `/mcp` in a `claude` over that SSH session.

Findings on a test mini (Claude Code 2.1.352, macOS 26, over SSH):

- The SSH session is a `Background` launchd session; the login Keychain answers `User interaction
  is not allowed` (locked). A LaunchDaemon has no unlocked login Keychain either, so both fall back
  to `.credentials.json` in the profile, the store a sign-in over SSH writes.
- `claude mcp login <server> --no-browser` refuses to run without a terminal ("re-run in one, e.g.
  `ssh -t`"); with one it prints the authorization URL and waits. Its redirect is
  `http://localhost:<random port>/callback` on the mini, so forwarding a port only works with a
  fixed callback port; pasting the redirect URL back is the general way. Nothing is stored before
  the authorization completes.
- With the plugins installed by the agent, `claude mcp list` there shows linear, slack and the
  context7 plugin as `Needs authentication`, and the github plugin's server takes the delivered
  `GITHUB_PERSONAL_ACCESS_TOKEN` (a well-formed fake token got GitHub's 401 "token
  authentication failed" instead of the 400 "Authorization header is badly formatted" an
  unexpanded `${…}` gets).

### Proposed, not built: an MCP gateway on the pool host

Superseded: the fleet server now brokers remote MCP servers' sign-ins instead
([2026-12-19-mcp-broker-design.md](2026-12-19-mcp-broker-design.md)).

One always-on host (the pool or fleet server) runs the OAuth-signed-in MCP clients (linear, slack,
sentry, pooltime) and re-exposes them as HTTP MCP servers under `/fleet/v1/mcp/<name>`, behind each
machine's fleet token (the agent writes a `headers.Authorization: Bearer ${POOLTIME_FLEET_MCP}` entry
and delivers the token as a secret). Sign in once, on one host; machines carry no OAuth tokens; a
revoked machine loses every MCP at once; the pooltime MCP becomes reachable from every machine.
Costs: the gateway sees every tool call; streaming and per-session state of MCP must be proxied
faithfully; tokens refresh in one place, so one host's outage takes MCP off every machine.

## Hardening after review (overrides the sections above where they differ)

The first review of the PR found ways credentials could leak and files could be lost at scale.
What changed:

- **MCP servers are deny-by-default.** Only `type`, `command`, `args`, `url`, and `env`/`headers`
  values made purely of `${VAR}` references sync (a header may start with its auth scheme). Every
  other field and literal value stays local and survives a merge. A whole entry stays local on a
  credential in its command line or URL: a secret-sounding flag's value (`--api-key`, `-k`,
  `--header`), `Authorization`/`Bearer` with a literal value, `NAME=value` (also inside
  `sh -c "…"`), URL userinfo passwords (positional connection strings too), well-known token
  prefixes, token-looking URL path segments, long high-entropy runs. Partial interpolation counts
  as literal. The shared form is sorted, so every machine makes the same bytes.
- **Settings:** `env` keys whose names contain `TOKEN|KEY|SECRET|PASSWORD|PASS|AUTH|CREDENTIAL` stay
  local unless the value is a pure reference (both backends). A repo's `settings.local.json` keeps
  `permissions` local.
- **Outgoing scan:** every pushed body is checked for token patterns (prefixes, private key
  blocks, `Bearer` values, URL passwords, `NAME_TOKEN=value`); a match is refused and reported by
  path only.
- **Deletion guards:** collect records how each folder read (`config`, `config/<dir>`,
  `memory/<repo>`, `repos/<repo>`). Missing or unreadable folders, and unreadable files, never
  produce tombstones. More than 5 deletions in a pass, more than a quarter of a folder (two or
  more), or an emptied folder wait for `pooltime agent share --confirm-deletes` (a one-pass flag
  file, `sync-confirm`, in the agent's fleet dir). Settings or MCP copies keeping under half the
  agreed keys (base of 4 / 2 or more) are held the same way. The memory slug prefers the folder
  that has files, so an empty newer `projects/<slug>` can't hide the older one's.
- **Server history:** every overwrite and deletion keeps the replaced row in `sync_history` (last
  10 per file); `pooltime server sync restore PROFILE PATH [--version SEQ]` lists them or writes
  one back as a new change. Per-profile caps (50 MiB, 20,000 live files) are checked inside the
  push transaction. Machines may use only profile ids they reported. Conflict copies, tombstone
  bodies and deleted files' history are pruned after 30 days. Pulls are paged (`limit`, `more`).
  Edit times are capped at the server's receive time; conflict copies are written after the
  commit, with unique names.
- **Engine:** a full pass (`since=0`) no longer undoes a local deletion when the server's copy is
  the agreed one. The seed forces only before its first successful pass (`seeded` in the state
  file) and never over a tombstone. A file deleted on the server before this machine agreed on it
  is kept, not deleted and not sent back, until edited here. The first-contact MCP backup is the
  raw `mcpServers` value (0600). A change that fails to apply 3 times is skipped until it changes.
  Reads go through an (mtime, size) cache, and `.claude.json` is read with `read_top_key`.
  Symlinked folders are followed once and only inside the profile.
- **Repo keys** escape each part (`_` and anything else outside `[A-Za-z0-9.-]` as `%XX`), keep an
  ssh port, and lower-case host and path.
- **Secrets** are opt-in: `[share] secrets_profile` (set by `pooltime agent share
  --secrets-profile ID`) must equal the agent's default profile. Names that change what runs
  (`PATH`, `HOME`, `NODE_OPTIONS`, `DYLD_*`, `LD_*`, `ANTHROPIC_*`, `CLAUDE_*`…) are refused. The
  names file (`{"names", "prior"}`) is saved with the union of old and new names before settings
  change, and a removed name gets back the value it held before the first delivery.
- **Trust:** a machine token can push hooks, skills and plugins, i.e. run code on every syncing
  machine (documented). Only the seed publishes marketplaces; others add marketplaces only from
  `extraKnownMarketplaces` or the seed's list.

### Second review

- **MCP servers are never replaced wholesale.** At first contact (seed included, never forced) the
  agent pushes the union of the server's and its own servers by name. The server merges
  concurrent writes of `mcp/servers.json` by name instead of picking a winner (new outcome
  `merged`, carrying the stored copy to apply). Every change the server's copy makes to local
  `mcpServers` first saves the raw value (0600) under `sync-backup/`.
- **Text scanner:** name-aware. A credential-looking value (6+ characters, not a placeholder or a
  number, with digits, mixed case or symbols) next to a credential-sounding name (split into words:
  `password`, `token`, `pat`, `dsn`, `api key`, `client secret`…, but not `token_count` or
  `session_id`) in `name=value`, `name: value`, `name = value` (split on `;` too), after a flag
  (`--token`, `-p`, `-k`; `-u user:pass`), or after `Bearer`/`Basic`; JWTs; URL query tokens.
  Entropy alone never counts.
- **Env:** names with `PAT`, `COOKIE`, `SESSION`, `DSN`, `WEBHOOK`, `PRIVATE` too, and any value that
  itself looks like a credential; `MAX_*` and `*_TOKENS` sync.
- **Wiped folders:** a folder that was missing in the previous collect, or lost every file this
  machine agreed on (a missing config subfolder counts as emptied while the config dir exists),
  drops those agreements and asks for a full pass: the server's copies come back, no tombstones,
  unless the deletion is confirmed.
- **Folder backend, mixed versions:** credential-named `env` keys already in the shared file stay as
  they are there; only new ones aren't added.
- **Secrets:** `pooltime server secret set NAME --machines a,b` limits delivery; more names that
  change what runs are refused; a failed delivery re-reads the names file.
- **Bulk restore:** `pooltime server sync restore PROFILE --deleted-since TIME`.

### Third review

- **Scanner:** after a name or flag the value must look like a credential: a known token prefix, a
  JWT, or 16+ characters that look random or mix upper case, lower case and digits (`name=value`
  and JSON pairs also take 8+ letters and digits with no `-`, `:`, `/`, `.` or space). Short flags
  (`-p`, `-k`, `-t`, ...) take only the strong form; `auth` and `session` alone are not secret flag
  names. A test runs the scanner over `AGENTS.md` and `docs/*.md`: none may be refused.
- **Local MCP names:** the shared form of `mcpServers` carries the agreed entry for any name that is
  local on this machine, so a local entry never deletes or overwrites the fleet's entry of the same
  name, and the fleet's never replaces it.
- **Deletions:** only a folder missing in the previous collect is treated as wiped; deleting a
  folder's only file spreads. Emptying a folder of 2+ files trips the quarter cap and is held with
  `held back: run pooltime agent share --confirm-deletes`. (Overrides "Wiped folders" above.)
- **MCP backups:** one per apply, outside the retried patch, under `sync-backup/mcp/<ms>.json`;
  the last 10, none older than 30 days.
- **Server MCP merge:** a name in the pusher's base and missing on either side stays removed. A
  union can still bring a removed server back after a concurrent change the pusher never saw, or a
  stateless re-join.

### Onboarding and visibility

- **Onboarding turns sync on.** The one-line setup script (and `fleet onboard`) runs
  `pooltime agent share --server --join` and `pooltime agent share --secrets-profile <profile id>`
  on every machine that isn't `light`, after the agent is configured. A machine already sharing
  (server or folder) or already taking secrets into a profile is left alone; an older pooltime
  without those flags is told what to run. `--no-share` / `--no-secrets` on `add-machine` and
  `fleet onboard`, or `POOLTIME_SETUP_NO_SHARE=1` / `POOLTIME_SETUP_NO_SECRETS=1`, opt out.
  Each is decided once per machine: once the script has turned it on, found it set or been told
  to leave it off, a marker beside `agent.toml` (`setup-share.done`, `setup-secrets.done`)
  records that and later runs only report, so neither an opt-out nor `agent share --off` since
  is undone. A run that couldn't turn it on (an older pooltime, a failure) records nothing, and
  the markers are cleared when the script finds no `agent.toml` (the machine joins afresh).
  `agent doctor` warns on a non-light machine with sync or secrets off.
- **Held-local entries.** `agent mcp list` and `agent doctor` name the MCP entries kept on this
  machine because they hold a literal credential (names and project only, never values), with
  the fix: a `${VAR}` reference and `pooltime server secret set VAR`.
- **Broker entries per repo** (`projects[<path>].mcpServers`) are machine-local through the same
  `is_broker_entry` rule as user-scope broker entries. A name given back in a repo takes the
  fleet's agreed entry of the repo's synced local scope (`sync::agreed_project_servers`, passed as
  `agent::mcp::Agreed::projects`), not a stale `prior`.
- **Held-local listing** names project entries with a credential without the `${VAR}` advice,
  until a project's local scope syncs.

## Per-project scopes

An audit found what a session on a mini still lacked compared with one on the
laptop: a repo's local-scope MCP servers, plugins a repo enables, the status line inside pooltime's
(and the scripts it and the hooks run), memory that names the laptop's clone path, memory left
behind by a moved repo, trust for repos added after setup, and (opt-in) a repo's approved commands.
Everything below is the server backend's; the folder backend is unchanged. The safety rules above
(deny-by-default MCP, literal credentials local, the outgoing scanner, the deletion guards, backups)
apply to every new bundle file.

| Bundle path | Local place | How |
|---|---|---|
| `repos/<repo key>/claude-project.json` | `projects[<main checkout>].{mcpServers,disabledMcpServers}` of the profile's `.claude.json` | `{"mcpServers": {…}, "disabledMcpServers": […]}`, servers by the user-scope rules |
| `repos/<repo key>/trust.json` | `projects[<main checkout>].hasTrustDialogAccepted` | `{"trusted": true}`, only for a trust the owner gave |
| `config/statusline-prior.json` | the profile snapshot's `statusline_prior` (`<pooltime home>/run/profiles/<id>.json`), else `<fleet dir>/statusline-prior-<id>.json` | the prior `statusLine` value, home paths marked |
| `config/<script>` | the same file in the config dir | text, home paths marked, exec bit kept |

**Local-scope MCP servers.** Claude Code stores a server added with `claude mcp add` (local scope,
the default) under `projects[<path>]` of the profile's `.claude.json`. Checked live on Claude Code
2.1.353: the entry is keyed and read only at the main worktree's git root; worktree and subfolder
keys are never read. So the agent reads and writes only the entry of the repo's main checkout
(`git worktree list --porcelain`, first line, canonicalised; a folder outside git: itself,
canonicalised). A key that is another spelling of that folder (a symlinked path) is matched and
the entry is written under the resolved path. No other entry is ever touched. Each write patches
`projects` with `patch_json_keys`, changing only `mcpServers` and `disabledMcpServers` of that
entry. The servers' shared form is the user-scope one (deny-by-default fields, `${VAR}` values
only, local entries out, a local name carrying the agreed entry), with the repo's folder marked.
`disabledMcpServers` merges: the shared list plus this machine's disables of its own local-only
servers, which never leave it.

No opinion: an entry with no server and nothing disabled (Claude Code writes `"mcpServers": {}`
for every folder it opens), or no entry, reads as the agreed copy: it removes nothing, and the
fleet's changes still apply. The agent records each repo's main checkout (`project_roots` in its
state); when it changes (a moved clone), the agreement is dropped, so the next pass meets the
server's copy as at first contact: the union of servers by name and both disabled lists. A
`.claude.json` that doesn't parse makes the place unreadable: never written, never taken for
empty, retried each pass. Before a write that changes the entry, its raw values are kept under
`sync-backup/mcp-project/` (0600, last 10, 30 days). Shrinking under half the agreed servers (2 or
more) is held back like the user-scope servers.

**Trust follows the owner.** Trust gates a repo's `.claude/settings.json` hooks, allow rules and
`extraKnownMarketplaces`, and plugin installs, so the agent never trusts a repo for being cloned.
A machine reports `repos/<key>/trust.json` when the main checkout's entry has
`hasTrustDialogAccepted` and the agent didn't grant it: the agent records every trust it grants in
`<fleet dir>/trust-granted-<profile>.json` (written before the trust, 0600), and a recorded one is
never reported as the owner's (no laundering). A recorded trust that the fleet already agreed on
reads as agreed, so it neither goes back to the server nor turns into a deletion. Applying the file
grants (and records) the trust; a deletion never untrusts, and trust files never delete. Only with
config sync on (`[share] server`) does the agent grant trust at all: to the bundle's trusted repos
and, every minute, its configured `repos` (from `agent set --repo` or setup), never the
`repo_roots` scan.

With no sync state (no pass has agreed on anything) and no ledger, the agent's earlier grants
can't be told from the owner's (a new, wiped or re-joined fleet dir), so the first collect seeds
the ledger with every repo trusted at that moment, and until then no trust file is read.
`pooltime agent trust NAME` (an owner action; not `agent set --trust`, which setup runs) takes the
repo out of the ledger, so its trust syncs.

Limits, by design for now:

- **One trust domain.** The server takes `repos/<key>/trust.json` from any machine token, so any
  machine in the fleet can make every other machine trust a repo (and so run its hooks and
  install its plugins). Machine tokens must be held only by machines trusted like the laptop.
- **No revocation.** `Place::Trust` is not deletable: a trust file is never deleted by a sync
  and applying one never untrusts. Untrusting on one machine leaves the others trusted.
- **Path flag.** Claude Code's `hasTrustDialogAccepted` is per path. A stale flag left at a path
  (a repo removed and another cloned there) counts for whatever repo now sits at that path, and is
  read as the owner's trust of it.

**Plugins a repo enables.** For every repo the owner trusted (here, as `.claude.json` says minus
the agent's own grants, or through a synced trust file), `enabledPlugins` in
`.claude/settings.json` (project scope) and `.claude/settings.local.json` (local scope) are checked
against `plugins/installed_plugins.json`: installed means a `user` install, or one of that scope
whose `projectPath` is the folder. A missing one is installed with `claude plugin install <id>
--scope project|local` run in the folder, after `claude plugin marketplace add` when the marketplace
is unknown here, from the profile's `extraKnownMarketplaces` or the seed's list only: a marketplace
only the repo names is never added. One with no known source is still tried (Claude Code may know
it) and reported on the machines screen until it installs. Hourly per id, scope and folder.

**Status line prior and scripts.** The wrapper's inner command lived only in the laptop's snapshot,
so the minis showed the pool segment alone. It now syncs; on a machine with a snapshot it is written
into it (every other field kept), else into the fleet dir, where `pooltime statusline --wrap` looks
when the snapshot has none. A prior that is itself the wrapper is never shared. Scripts: words of
the `statusLine` command, the prior's and each hook command that name a file in the config dir (as
`~/…`, `$HOME/…`, `$CLAUDE_CONFIG_DIR/…` or absolute) and are a top-level file with a script
extension or under `scripts/` or `bin/` (never hidden, JSON or Claude Code's own folders) join the
bundle. Once agreed, a script stays in the bundle while it exists, so a settings change applied a
pass later can't turn it into a deletion. The outgoing scanner sees them like any file; a refused
script is reported as "hook points at a script that couldn't sync".

**Portable memory.** Memory files name their repo by absolute path. On push, the repo's own folder
(absolute, or `~/…` under home) becomes `@@POOLTIME_REPO@@` where it stands alone (the character
before it and after it can't continue a path or name), before home paths are marked; on apply the
marker becomes this machine's clone, `~/…` under home (an MCP entry's gets the absolute path, since
commands don't expand `~`). The round trip is stable on each machine. A literal marker found in a
local memory file (written by an older pooltime) is replaced with the clone's path before reading.
The folder backend's `rules/portable-paths.md` is also added once by this backend on the seed
(state flag `paths_rule`), when the profile has a `rules` folder; the others get it through sync,
so a deletion on any machine spreads and the rule never comes back.

**Orphans.** A moved repo leaves `projects/<old slug>/memory` behind. A slug can't be turned back
into a path, and walking the disk is slow and intrusive, so candidates come only from the
`projects` keys of `.claude.json` and the `cwd` of the newest transcripts in `projects/<slug>/`
(first 50 lines of the 3 newest). A slug with memory is an orphan when a candidate's slug (either
form) matches it and that path is gone; only those paths are stat-ed, on a blocking thread.
`agent doctor` lists orphans by name and file count. `pooltime agent share --adopt-memory
<slug|dir|old path> <repo>` accepts only `<config>/projects/<slug>/memory` (given as the slug, the
project folder, the memory folder, or the old project path) whose project folder is gone; anything
else is refused. It merges into the repo's live memory: missing files added, missing `MEMORY.md`
lines appended, the live copy kept on a difference, the old path rewritten when it was given, and
the orphan moved to `<fleet dir>/memory-adopted/`.

**Repo permissions (opt-in).** `[share] repo_permissions = true` syncs `permissions` of a repo's
`settings.local.json`. Each rule the outgoing scanner flags is left out and kept locally on apply.
A copy without `permissions` has no opinion: local rules stay. A machine with it off carries the
agreed `permissions` in its shared form unchanged, so mixed machines settle instead of removing
each other's rules. When a machine turns it on (or first sees a repo with it on), each settings
file's rules join the fleet's first: the agreed rules the file lacks are added to it (the file
backed up under `sync-backup/repo-settings/`, 0600) and the file is marked joined
(`permissions_joined` in the state); before that, applying the server's copy keeps every local
rule. After joining, a removal anywhere is a removal everywhere. Turning it off clears the marks.

## Testing

- Unit: path validation, remote normalisation, statusLine rewrite, MCP local-entry rules, the
  server's newest-wins and force rules, secret name rules.
- Engine: two machines (temp homes, different home paths and repo roots) against one in-process
  store: settings with credentials and a secret never reach the store; memory follows the repo;
  deletes spread; a both-sides edit keeps the loser as a conflict copy; first contact backs up.
- HTTP: routes need a machine token; a revoked token gets 401 for files and secrets; a machine
  can't write another's `machines/` folder.
- Live: a temporary branch-built fleet server on the laptop, a sandboxed agent on a real mini.
