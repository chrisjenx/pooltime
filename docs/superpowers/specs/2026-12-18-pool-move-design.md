# Moving the pool off the laptop: design

Status: prepared, not executed. The steps are in the [runbook](../../pool-move-runbook.md); this
document is the why. Placeholders throughout: `pool-host` (the always-on machine),
`pool-host.example-tailnet.ts.net` / `100.64.0.10` (its tailnet name and address), `laptop`,
`mini-1`, `acct-a`.

## Why

Today the subscription pool (`pooltime serve`, launchd label `dev.pooltime.daemon`) runs only on the
laptop, bound to `127.0.0.1:3460`, holding every Claude Max and ChatGPT/Codex account. Every Claude
Code profile on the laptop (`~/.claude-personal`, `~/.claude-work`) points `env.ANTHROPIC_BASE_URL`
at it. The fleet server already runs elsewhere (a small always-on Linux container behind an HTTPS
reverse proxy), and more machines, such as Mac minis, can join. With the pool on the laptop, a
closed laptop means no inference for the minis, and the minis cannot reach a loopback-bound pool at
all without SSH tunnels.

Goals:

1. The pool runs on an always-on host; machines work with the laptop off.
2. The laptop becomes a client of that pool, reaching it over Tailscale (never a public endpoint).
3. At every step there is a way back that takes under two minutes, and a break-glass path that
   needs no pool at all, because a broken pool cuts off every Claude session, including the one
   doing the move.

Non-goals: high availability (two live pools), a public inference endpoint, moving the fleet
server's public name.

## The hazard: refresh tokens rotate

**Finding: both providers' refresh tokens rotate on every refresh, and pooltime persists the new
one.** Code references (all on `main` at the time of writing):

- `src/providers/refresh.rs:1-13` (module docs): refreshes are single-flight per account, behind an
  in-process mutex and a cross-process `flock` on `accounts/<id>/lock`, and the credentials are
  re-read after each layer "because whoever held it may have refreshed (refresh tokens rotate, so
  spending the old one again would kill the account)".
- `src/providers/anthropic/oauth.rs:153` and `src/providers/openai/oauth.rs:302`, in each
  provider's `next_credentials`: `// Rotation: persist the new refresh token, else keep the old
  one.` The token response's `refresh_token` replaces the stored one.
- `src/providers/anthropic/oauth.rs:122-125` (`on_rejected`): an `invalid_grant` marks the refresh
  token *dead* (`StateBook::mark_refresh_dead`), and `src/providers/refresh.rs:329` never posts a
  known-dead token again: the account sits in `needs_login` until someone signs it in.
- `src/providers/openai/oauth.rs:352`: OpenAI's token endpoint has a dedicated
  `refresh_token_reused` error (classified `TokenReused`), i.e. it detects reuse of a spent token.
  OAuth servers that detect reuse commonly revoke the whole token family, which would log out
  *both* copies, not just the stale one.
- `docs/spikes.md` §S2 (line 240 on): measured on live accounts, "Confirmed: Anthropic rotates the
  refresh token on every refresh" (every refreshed account got a new token, none kept the old one),
  with the design consequence already written down there: a copied account is "a fork of the
  refresh-token chain: after the first refresh by either side, the other side's copy may be dead".

And an idle pool still refreshes. Nothing needs to send a request:

- the usage sweeper polls each account's usage and takes an access token first
  (`src/providers/anthropic/usage.rs:250`, `src/providers/openai/usage.rs:166`), refreshing when it
  is within `token_refresh_skew` of expiry (access tokens last about 8 hours);
- the expiry probe (`src/health/mod.rs:90`) force-refreshes accounts whose login expiry is due.

The per-account `flock` only coordinates processes that share the same `accounts/` directory. Two
machines share nothing, so nothing stops them refreshing the same account.

**Consequence: the move must be a transfer, never two live copies.** At no moment may two pools
that can refresh hold the same account. Concretely:

- export takes the accounts *out of* the laptop's pool in the same step, under each account's
  refresh lock, so the file holds the newest sign-ins and the laptop cannot refresh them afterwards
  (`pooltime accounts export --transfer`, below);
- the laptop's pool is stopped but kept (binary, home and its `transferred/` copy stay; the service
  is reinstalled in one command if we roll back);
- going back after the host has served is the same move in reverse (export `--transfer` on the
  host, import on the laptop), never "start the laptop pool again with what it had": its copies may
  be dead by then.

A copy for safe keeping (`export --copy`) is allowed, but importing a copy anywhere while the
source runs is exactly the hazard.

## Where the pool runs

| | A small Linux container (resized) | A Mac mini |
|---|---|---|
| Resources | a container sized for the fleet server alone may have 1 GB RAM. The pool's worker is about 140 MB RSS on the laptop plus a 15 MB supervisor; a seamless restart briefly runs two workers. The DB is about 40 MB and logs about 50 MB under default retention. **Resize to 2 GB RAM** for headroom (the fleet server is in the same container); a few GB of disk are enough. | 16+ GB, far more than needed, but shared with the agent's Claude Code sessions and builds (CPU, memory and disk pressure from builds land on the pool's latency) |
| Starts after power loss / reboot | yes: systemd user unit + `loginctl enable-linger` runs without a login (`docs/install.md`) | **not today**: the pool service is a launchd *user agent* that runs only in a logged-in GUI session; only the fleet agent has `--headless` (a LaunchDaemon). Needs auto-login (incompatible with FileVault) or a new `service install --headless` for the pool. FileVault also stops a reboot at the unlock screen |
| Reboots | rare, scheduled by you (host updates) | macOS updates restart it; more moving parts (Xcode, agents, users) |
| Network | wired, always on. Tailscale in an unprivileged container needs `/dev/net/tun` passed through from its host. Userspace networking (`--tun=userspace-networking`) is **not** enough: the tailnet address is then not a real interface, pooltime cannot bind it, and a loopback-bound pool refuses a non-loopback `Host` | wired, Tailscale is a normal app/daemon |
| Fleet server | already there: the pool's daemon can host it (`[fleet] enabled`), which is what gives each machine its own proxy key (`inference_url`) | stays in the container (no per-machine keys: every machine shares the pool's `proxy_key`), or moves too (the reverse proxy is re-pointed) |
| Blast radius | the pool and the fleet server fail together (one container) | the pool fails with the mini's own workload (a runaway build, a full disk) |
| Builds | musl Linux release binary, `pooltime update` / install script | Homebrew |

**Recommendation: the container, resized to 2 GB**, with the pool's daemon also hosting the fleet
server. It is the only option that starts unattended today, it is isolated from build load, and
putting the fleet server inside the pool's daemon is what unlocks per-machine proxy keys (revocable
one machine at a time, and the journal records which machine sent each request). The mini becomes
the fallback host if the container is a problem; it needs `service install --headless` for the pool
first (not built in this change, see "Open items").

## Network: Tailscale only

- `pool-host` and `laptop` (and every mini) join the tailnet; MagicDNS gives
  `pool-host.example-tailnet.ts.net`.
- The pool binds every interface: `host = "0.0.0.0"` in the host's `config.toml`, with the host's
  firewall letting port 3460 in on `tailscale0` only (for example
  `ufw allow in on tailscale0 to any port 3460` and `ufw deny 3460`). A non-loopback bind requires a
  `proxy_key`; the daemon refuses to start without one.
- **Not** the tailnet address alone (`host = "100.64.0.10"`, which `docs/remote-access.md`
  suggests): the CLI on the host finds the daemon at the configured address and sends
  `Host: 100.64.0.10:3460`, which the management API's Host guard refuses
  (`src/server/auth.rs`, `host_allowed` accepts only `127.0.0.1:<port>` / `localhost:<port>`), and
  nothing listens on loopback. `pooltime status`, `accounts login`, `doctor` and the dashboard on
  the host would stop working. A wildcard bind is probed on loopback (`probe_addr`), so they keep
  working. (Fixing the CLI to send a loopback `Host` to a specific bind is an open item.)
- `tailscale serve --tcp` cannot front the pool's inference: a loopback-bound pool refuses a
  non-loopback `Host` on `/v1/*` (`docs/remote-access.md`, path 1 step 3). Bind the tailnet address.
- Inside the tailnet, plain `http://` is fine: WireGuard encrypts it. The public reverse proxy keeps
  exposing only `/fleet/v1/*`, never `/v1/*`.
- Tailnet ACL (recommended): tag the host `tag:pooltime`, grant `tcp:3460` and `tcp:3470` to your
  own devices only (`docs/remote-access.md`, step 5).
- The dashboard and management API stay loopback-only on the host: reach them with
  `ssh -L 3460:127.0.0.1:3460 pool-host` (the local port must be 3460 too, because the pool checks
  `Host: 127.0.0.1:3460`; so stop the laptop's pool first, which the move does anyway). Re-logins on
  the host: `pooltime accounts login <name> --mode paste` over SSH.

## Keys: `[fleet] inference_url` and per-machine keys

On the host:

```toml
host = "0.0.0.0"               # firewall: 3460 on tailscale0 only
proxy_key = "..."              # taken from the laptop by `accounts import --replace-network-settings`
[fleet]
enabled = true
bind = "0.0.0.0"               # what the reverse proxy and tailnet reach today
advertise = ["fleet.example.com"]
inference_url = "http://pool-host.example-tailnet.ts.net:3460"
```

- `inference_url` set: every machine that joins (`agent join`) gets its own proxy key, which the
  pool accepts alongside `proxy_key` (`src/server/auth.rs`, `require_proxy_key`), and `agent join`
  writes the URL and key into that machine's Claude Code `settings.json`. `pooltime server revoke
  NAME` kills one machine's key.
- Per-machine keys exist only when the fleet server runs *inside the pool's daemon*. Running the
  pool and a standalone fleet server side by side in the container is possible but gives no
  per-machine keys; the standalone `server service` must be uninstalled before `[fleet]` is enabled
  in the daemon (both want port 3470). `~/.pooltime/fleet/` (`fleet.db`, `tls/`) is the same
  directory either way, so tokens and the pinned certificate survive the switch.
- The laptop keeps using the shared `proxy_key` at first: the import copies the laptop's
  `proxy_key` to the host (`--replace-network-settings`), so the laptop's profiles already send a
  key the host accepts and `connect --remote URL` needs no key file. A per-machine key for the
  laptop later means re-joining its agent with `inference_url` set, and `agent join` writes into the
  agent's Claude Code config dir: check which profile that is first.
- The minis: onboarded after the pool moves, `fleet onboard` / `agent join` points them at the host
  with their own keys. A mini that joined before needs `agent setup --base-url
  http://pool-host.example-tailnet.ts.net:3460 --auth-token-file <key file>` (shared key) or a
  re-join.

## The laptop becomes a client

`pooltime connect` grew three targets (built in this change; `docs/profiles.md#switch-between-pools`):

- `connect --remote URL [--auth-token-file F] <profile>`: checks that the URL answers as a pooltime
  and accepts the key (with a request refused before it reaches any upstream, so no quota), then
  writes `ANTHROPIC_BASE_URL`/`ANTHROPIC_AUTH_TOKEN` with the same snapshot machinery as a local
  connect, pins from the remote catalog. It takes the profile off the laptop pool's
  `[[profiles]]` list so a laptop daemon, if started, never pulls it back, and so
  `service uninstall` on the laptop never touches it. It records the profile in
  `run/remote-profiles.json` (no key).
- `connect --local <profile>`: back to the laptop's own pool (it must be running).
- `connect --direct <profile>`: no pool; restores the profile's own values and strips any pool
  keys no snapshot accounts for (backup first). Works with every pool and pooltime's daemon down.
- `--dry-run` on all three; with no profile named they list where each profile points.

Sessions already running keep the base URL they started with: a switch affects new sessions.

## Health

- `pooltime doctor` on the laptop checks every remote pool the profiles use: answers, accounts
  ready, each profile's key accepted, with the commands back in the hint. A machine whose
  profiles all use a remote pool (no accounts, no pool service) is a *client*: local pool checks
  are skipped instead of failing.
- The status line of a remote-pointed profile shows `pool 3/4 · remote`, `⚠ remote pool
  unreachable`, `remote pool restarting` or `remote pool ?`. It still makes no network call itself:
  at most every 30 s it starts a detached `pooltime statusline --probe-remote` that rewrites
  `run/remote-health.json`.
- The minis' agents already report "can't reach the model API" (PR #118) to the fleet server, so a
  dead pool shows up on the phone and in the view.

## Fallback and break-glass

Ordered from least to most drastic:

1. **Remote pool down, laptop pool still has the accounts** (before the transfer): nothing to do;
   profiles still point at the laptop.
2. **Remote pool down after the transfer, and it never served** (the host never started, or it
   started and failed before any refresh): `pooltime accounts reclaim` on the laptop,
   `pooltime service install`, `pooltime connect --local <profiles>`. Under two minutes.
3. **Remote pool down after it has served**: the laptop's kept copies may be dead. If the host is
   reachable over SSH: `pooltime accounts export --transfer` there, import on the laptop, start the
   laptop pool, `connect --local`. If the host is gone: the laptop copies are tried anyway
   (reclaim); accounts that come back `needs login` are re-signed in with `pooltime accounts login`.
4. **Break-glass, no pool at all**: `pooltime connect --direct <profiles>`, then `claude` and
   `/login` with one subscription. If pooltime itself is broken, a `python3 -I` or `jq` one-liner
   (in the runbook) removes the pool keys from `settings.json` with a backup. Also check the shell
   for an exported `ANTHROPIC_BASE_URL`/`ANTHROPIC_AUTH_TOKEN`.

## What changed in this PR

- `accounts export --transfer`: lock every account (waits out a refresh in flight), check that
  `transferred/` is on the same disk, write `FILE.partial`, move each account directory to
  `~/.pooltime/transferred/<time>/`, rename the file to `FILE`, release. Any failure moves every
  account back and removes the partial file ("nothing was transferred"); a crash leaves at most a
  `.partial` file and the accounts in place. The bundle is marked as a transfer.
  `accounts reclaim [--from NAME] [--dry-run] [--yes]` moves them back after naming the two-pools
  risk and asking.
- Refresh takes the account lock with `lock_existing`: a refresh waiting on the transfer's lock
  finds the account gone and fails without posting (and without recreating a lock-only directory).
- A plain `accounts export` while the pool runs (or when it cannot tell) is refused unless
  `--transfer` or `--copy`.
- `--with-history`: the bundle carries a consistent copy of `pooltime.db` (`VACUUM INTO`), restored
  by `import` where pooltime is not running and no pool service is installed (and never over an
  existing DB without `--replace`).
- `import` reports a transfer. For accounts it imported with a usable sign-in it moves stale copies
  from transfers older than the bundle to `~/.pooltime/superseded/`; it never deletes them.
- `connect --remote/--local/--direct/--dry-run`, remote checks in `doctor`, the remote status line
  segment (shown only while the profile still points at the recorded URL) and its background
  probe. The daemon's minute-by-minute profile sync re-reads `config.toml` before applying, and
  `connect --remote` re-checks the route afterwards while a local pool runs, so a sync in flight
  cannot undo the switch. Plain `connect`/`disconnect` forget the remote record. `--all` in the
  route modes skips `~/.claude-work`.

The bundle stays format version 1 (the new fields are optional), so an older pooltime can still
read it (ignoring the history and the transfer mark).

## Open items and decisions for the owner

1. **Host**: a container resized to 2 GB (recommended) or a mini (needs a headless pool service
   first).
2. **Fleet server inside the pool's daemon** in the container (recommended; per-machine keys), or
   keep it standalone (shared key only).
3. **Bind**: `0.0.0.0` plus a firewall rule limiting 3460 to `tailscale0` (recommended), or fix
   the CLI's Host header first and bind the tailnet address only.
4. **Usage history**: carry it over (`--with-history`, recommended: keeps the weekly burn and
   runway forecast) or start fresh.
5. **Profiles to move**: `claude-personal` first; `claude-work` only by its owner's decision (the
   project rules keep development hands off that profile).
6. **When**: a quiet moment with the laptop on the same network, the runbook printed, and one Claude
   subscription signed in somewhere independent (a phone app or a browser) in case everything else
   fails.
7. **Later**: a headless pool service on macOS; the remote pool syncing pins to remote-pointed
   profiles (today: re-run `connect --remote`); per-machine keys without a re-join; a `serve`
   start-up guard that refuses accounts another live pool also holds (the bro-era
   `--i-stopped-bro` check is the model).
