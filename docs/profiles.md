# Claude Code profiles

A Claude Code *profile* is a settings directory: `~/.claude` (id `default`) or any `~/.claude-<name>`
(id `claude-<name>`) that contains a `settings.json`. Its state file is `~/.claude.json` for
`~/.claude`, and `<dir>/.claude.json` for every other directory.

To see which you have: `ls -d ~/.claude*` (ignore `~/.claude.json`, a file, and bro's
`~/.claude-max-pool`), or `pooltime connect` with the pool running.

Connecting a profile points Claude Code at the pool; disconnecting puts back exactly what was there.

## Connect

Every `connect` to this machine's pool, including the bare listing form, needs that pool running
(it asks the pool and checks its `/health` first); start it with `pooltime service install` or
`pooltime serve`. Pointing a profile at a pool on another machine, or at no pool, needs none:
see [Switch between pools](#switch-between-pools).

```sh
pooltime connect                    # list the profiles found and their state; changes nothing
pooltime connect default            # ~/.claude
pooltime connect claude-personal    # ~/.claude-personal
pooltime connect --all              # every ~/.claude* profile found
pooltime connect ~/work/claude-dir  # any settings directory, by path (contains a /)
```

A bare word is always a profile id, never a path relative to the current directory. A profile's
id is its directory name without leading dots, so two directories with the same name (say
`/a/.claude-x` and `/b/.claude-x`) cannot both be connected: `connect` refuses the second (`disconnect` still releases either).

Options:

- `--statusline` also wraps the profile's status line with the pool segment (see below).
- `--mcp` also registers the pool's MCP server in the profile's `.claude.json` (see below).

What `connect` writes, in the `env` block of `<profile>/settings.json`:

| Key | Value |
|---|---|
| `ANTHROPIC_BASE_URL` | `http://127.0.0.1:<port>` |
| `ANTHROPIC_AUTH_TOKEN` | the pool's proxy key (random, generated once) |
| `CLAUDE_CODE_MAX_CONTEXT_TOKENS` | the smallest Codex context window, when Codex routes are served |
| `POOLTIME_MANAGED_MAX_CONTEXT_TOKENS` | marker written next to it, so pooltime can tell its own context value from one you set (bro's `BRO_POOL_MANAGED_MAX_CONTEXT_TOKENS` is recognised and cleaned up too) |

No model is pinned: `opus`, `sonnet` and `haiku` are Claude Code's own aliases, so they move to a new
Claude release with Claude Code. Pins that bro or pooltime up to 1.48 wrote are recognised and removed
(on the next sync, or by the machine's fleet agent); pins you set yourself are left alone.

It also refreshes Claude Code's cached Fable model rows in `.claude.json`. The values it replaces are
saved first in a per-profile snapshot (`~/.pooltime/run/profiles/<id>.json`) and the profile is
recorded in `config.toml`.

Writes are safe against a running Claude Code: a file is only rewritten when its bytes would change,
key order and unknown fields are kept, the write is atomic, and if Claude Code changed the file in
between, pooltime re-reads and retries instead of overwriting it. A symlinked `settings.json` is
written through the link.

### Voice dictation

Claude Code's `/voice` dictation does not work in a connected profile: Claude Code turns voice
off while `ANTHROPIC_AUTH_TOKEN` is set, and voice audio goes straight to api.anthropic.com, never
to `ANTHROPIC_BASE_URL`, so the pool cannot carry it. Use the OS dictation instead (macOS: press
Fn twice, or set it up in System Settings → Keyboard → Dictation). `pooltime doctor` notes this
with an `i voice` line.

## Switch between pools

A profile can use this machine's pool, a pool on another machine (an always-on host, reached over
Tailscale or your LAN), or no pool at all. One command switches it, atomically per file, and
`--dry-run` shows what it would do first:

```sh
pooltime connect --remote http://pool-host:3460 --auth-token-file ~/pool-key claude-personal
pooltime connect --local claude-personal      # back to this machine's pool (it must be running)
pooltime connect --direct claude-personal     # no pool: Claude Code's own login
pooltime connect --remote http://pool-host:3460 --dry-run --all
```

`--remote URL` (the pool's root URL; `http://` is fine inside a tailnet, which encrypts):

- first checks the pool: its `/health` must answer as a pooltime, and it must take the key
  (checked with a request that is refused before anything goes upstream, so it costs no quota).
  If either fails, nothing is written (`--no-check` switches anyway);
- sends the key from `--auth-token-file` (its first line; `-` reads standard input; never a
  command-line argument), else the key the profile already sends (enough when the remote pool
  took over this machine's `proxy_key`, see `accounts import --replace-network-settings`);
- writes `ANTHROPIC_BASE_URL` and `ANTHROPIC_AUTH_TOKEN` with the same snapshot rules as a local
  connect, and the context fallback from the remote pool's catalog (kept as it is when it has
  none);
- takes the profile off this machine's pool: it leaves `config.toml`'s `[[profiles]]` (so a local
  daemon never pulls it back, and `service uninstall` does not touch it) and loses its MCP entry
  (the MCP server is loopback-only). A status line wrapper stays and reports the remote pool;
- records the profile in `~/.pooltime/run/remote-profiles.json` (id, directory, URL; never the key).

Needs no pool on this machine. Sessions already running keep the settings they started with;
restart them.

The key `--remote` sends only buys inference. To manage that pool from this machine too
(`pooltime status`, `pooltime accounts ...`, `pooltime unlock`, the dashboard), set up its remote
admin key: `pooltime remote-admin enable` on the pool's machine, then here
`pooltime pool use-remote http://pool-host:3460 --ssh pool-host`
([details](remote-access.md#manage-a-pool-on-another-machine)). `connect --remote` prints this
when it is not set up yet.

`--local` is a plain `connect` (it needs the pool here). It does not bring the MCP entry back
unless you add `--mcp` (it says so). A plain `connect` or `disconnect` of a remote-pointed profile
also forgets its remote record once the profile no longer points at that pool (`disconnect`
restores the profile's own settings, like `--direct`), also when another profile of the same command
fails; so does the pool's regular sync when it points a connected profile back at itself. The status
line never reports a pool the profile no longer uses: it shows the remote segment only while the
profile still points at the recorded URL.

`--all` with `--local`, `--remote` or `--direct` skips `~/.claude-work` (a profile with its own
owner); name it to include it.

`--direct` is the break-glass: it works with every pool down and pooltime's daemon not running.
It disconnects the profile (restoring its own values from the snapshot), and if an
`ANTHROPIC_BASE_URL` or `ANTHROPIC_AUTH_TOKEN` is still set afterwards (one `agent setup` wrote,
or one from before any pool), it saves `settings.json` as `settings.json.pooltime-backup-<time>`
(0600) and removes both. Claude Code then uses its own login: run `claude` and `/login` with one
subscription if it asks. If pooltime itself is broken, the
[runbook](pool-move-runbook.md#break-glass-claude-code-without-any-pool) has the same edit as a
one-line shell command.

With nothing named, `--local`, `--remote` and `--direct` list the profiles found and where each
points now, and change nothing.

`pooltime doctor` checks each remote pool the profiles use (answers, accounts ready, takes each
profile's key) and prints the commands back. On a machine whose profiles all use a remote pool
(no accounts and no pool service here) it skips the local pool checks. The status line segment of
a remote-pointed profile reads `pool 5/6 · remote`, `⚠ remote pool unreachable`, `remote pool
restarting`, or `remote pool ?` (not checked in the last two minutes). The status line itself
still makes no network call: every 30 seconds at most it starts a background
`pooltime statusline --probe-remote` that checks the pool's `/health` and updates
`~/.pooltime/run/remote-health.json`. The pool it reports is the one in the profile's own
`settings.json` (`ANTHROPIC_BASE_URL`), the address Claude Code uses, so it follows any change of
address by itself.

## Keeping profiles in sync

While the pool runs it re-applies these settings to every connected profile every minute, so a new
Fable or a changed port reaches all of them without reconnecting. When the catalog cannot be read
(no usable Claude account, upstream down) the context fallback and Fable rows are kept; only the base URL and key
follow the pool. Force a catalog refresh with:

```sh
pooltime models refresh
pooltime models list        # what Claude Code sees
```

## Disconnect

```sh
pooltime disconnect                  # every connected profile
pooltime disconnect claude-personal  # just this one
```

`disconnect` restores each profile's own values (a key that did not exist is removed again) and
works with the pool down. `pooltime service uninstall` disconnects every profile first: Claude Code
has no fallback for an unreachable base URL, so a profile must never point at a pool that is gone.
`pooltime doctor` and the status line flag "connected, pool down".

## Status line

```sh
pooltime connect default --statusline
```

The profile's `statusLine` becomes `<absolute path to pooltime> statusline --wrap default` (prefixed
with `POOLTIME_HOME=<dir>` when your data dir is not the default `~/.pooltime`), e.g.
`/opt/homebrew/bin/pooltime statusline --wrap default`. It runs your original
status line command (with Claude Code's stdin), then appends the pool segment:

```text
pool 6/8 · wk 3.7 used · 5.0 left · ⚠ 2 need login
```

`6/8` is accounts ready of all. `wk 3.7 used` is what the pool consumed since the week began, in
subscriptions (it never drops within a week), and `5.0 left` the rolling headroom: the accounts'
7-day windows added up, which jumps up when an account's window resets. These are the figures of
the pool line of `pooltime status`. When the usage history can't be read the segment shows the
rolling share instead, `7d 59% used` (the accounts' 7-day usage added up, over the number of
accounts).
While the [runway forecast](relogin.md#runway-forecast) is at risk it adds `⚠ 7d out ~14h early`
(`⚠ 7d out for ~20h` when the pool is already out); otherwise nothing.

It reads a cache file the daemon keeps current (`~/.pooltime/run/status-cache.json`; counts only)
and never makes a network call. A cache older than 150 s prints `pool down`. `disconnect` puts the
original `statusLine` back.

### Repos with their own status line

Claude Code takes `statusLine` from the highest scope that sets it: a repo's
`.claude/settings.local.json` over its tracked `.claude/settings.json` over the profile's
`settings.json`. A repo whose tracked settings set a status line would hide the profile's wrapper,
so pooltime puts one more in that repo's local settings:

```json
"statusLine": {"type": "command", "command": "/opt/homebrew/bin/pooltime statusline --project"}
```

`pooltime statusline --project` shows what Claude Code would have shown without it: the repo's own
line, read from its tracked `.claude/settings.json` on every refresh (so an edit there shows at
once; `$CLAUDE_PROJECT_DIR` and the stdin reach it unchanged), and once the repo drops it, the
profile's. It adds the pool segment only when the session's profile (`$CLAUDE_CONFIG_DIR`) shows
it, so a profile without the wrapper sees exactly its own line. When pooltime's part can't be had in
time, the repo's line is shown alone.

- **Which repos:** every folder the profile's `.claude.json` has opened, the fleet agent's repos,
  and a repo a fleet session is about to start in (one just cloned too). `connect --statusline`
  does it at once; the daemon's profile sync and the fleet agent keep it in step every minute.
- **Where:** the main checkout's `.claude/settings.local.json` (Claude Code reads it there for a
  worktree or a subfolder too). The repo's other local settings are kept. A local file git tracks
  is never written, and one nothing ignores yet is added to the repo's `.git/info/exclude`.
- **Left alone:** a repo whose local settings already have a status line of yours (it wins, as in
  Claude Code), the home folder, and repos inside a profile dir (`~/.claude`, `~/.claude-*`).
- **Undone:** when the repo drops its line, and by `disconnect` (for the profile's repos); a file
  that held only the wrapper is removed.

With the fleet assistant on, the line also gets a short clause after the pool segment:

```text
pool 6/8 · wk 3.7 used · 5.0 left │ ✻ 3 need you · shadow · strict
```

`✻ 3 need you` is the number of items waiting on you in this profile (`--wrap <profile-id>`; a bare
`pooltime statusline` speaks for `default`), so a `claude-work` line counts only `claude-work`
items. `shadow · strict` is this session's level (from `shadow` up) and care (left out when
`normal`), and `paused` appears while the assistant is paused. The agent keeps the numbers in
`~/.pooltime/fleet/assistant-status.json` from the server's answers to its reports (counts, session
ids, levels and care only, never text), and the line makes no network call. With nothing to say, the
assistant off, or no fresh file (older than 150 s), there is no clause. To print the segment alone:

```sh run
pooltime statusline
```

## MCP server

```sh
pooltime connect default --mcp
```

Adds `mcpServers.pooltime` (`http://127.0.0.1:<port>/mcp`) to the profile's `.claude.json`, with its
own MCP token (`~/.pooltime/run/mcp.key`), never the management key. Tools: `pool_usage` (7-day usage, weekly burn, runway forecast),
`pool_health`, `start_relogin` (returns the sign-in link), `set_weight` (optionally until a time),
`recent_errors`, `explain_request`, `explain_routing` (which account the next request for a model
goes to, and why), `usage_by_project` (which projects and sessions used the pool over the last
`24h`, `7d` or `30d`: requests, tokens, share, serving accounts and estimated quota; see
[Dashboard](dashboard.md#reading-the-projects-view)). There is no tool to remove accounts, read tokens or change
Claude Code connections. `disconnect` removes the entry.

Related: [Install](install.md), [Debugging](debugging.md).
