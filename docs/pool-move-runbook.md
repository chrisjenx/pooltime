# Runbook: move the pool to an always-on host

The steps to move the subscription pool from a laptop to an always-on host (the why and the
choices: [design](superpowers/specs/2026-12-18-pool-move-design.md)). Every step says how to check
it and how to get back to the laptop's pool. Placeholders: `pool-host` (the host),
`pool-host.example-tailnet.ts.net` and `100.64.0.10` (its tailnet name and address), `laptop`,
`mini-1`, `claude-personal` (a Claude Code profile, `~/.claude-personal`).

**Print this page or keep it on your phone.** If the pool breaks, Claude Code on every connected
profile stops working, including any Claude session you would ask for help.

## Break-glass: Claude Code without any pool

Use this when no pool works and you need Claude now. It points a profile back at Claude Code's own
login (one subscription, `claude /login`).

**1. With pooltime working** (no pool needs to run):

```sh
pooltime connect --direct claude-personal       # name each profile; --dry-run first if you like
claude                                          # a NEW session; /login if it asks
```

It restores the profile's own settings from the snapshot taken when it was first connected, and
removes any pool key left over (saving `settings.json.pooltime-backup-<time>` first).

**2. With pooltime itself broken**, edit `settings.json` directly. Either one-liner removes only
the pool keys from `env` (`ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN`, the pool's marker, and
`CLAUDE_CODE_MAX_CONTEXT_TOKENS` only while it still holds the pool's value: a limit you set
yourself stays). It leaves a file without pool keys alone. Otherwise it backs the file up next to
itself first (`settings.json.break-glass-<time>`) and writes the new one beside it before moving
it into place, so a failure never leaves a half-written file. The python backup is mode 0600; the
jq one keeps the original's mode (`cp -p`).

```sh
python3 -I -c 'import json,os,sys,time
p=os.path.realpath(os.path.expanduser(sys.argv[1])); raw=open(p,"rb").read(); d=json.loads(raw); old=d.get("env") or {}; e=dict(old)
m=e.pop("POOLTIME_MANAGED_MAX_CONTEXT_TOKENS",None)
if m is not None and e.get("CLAUDE_CODE_MAX_CONTEXT_TOKENS")==m: e.pop("CLAUDE_CODE_MAX_CONTEXT_TOKENS")
e.pop("ANTHROPIC_BASE_URL",None); e.pop("ANTHROPIC_AUTH_TOKEN",None)
if e==old: sys.exit(print("unchanged: no pool keys in",p))
b=p+".break-glass-%d"%time.time_ns(); fd=os.open(b,os.O_WRONLY|os.O_CREAT|os.O_EXCL,0o600); os.write(fd,raw); os.close(fd)
d["env"]=e
if not e: d.pop("env")
t=p+".tmp"; fd=os.open(t,os.O_WRONLY|os.O_CREAT|os.O_TRUNC,os.stat(p).st_mode&0o777); os.write(fd,(json.dumps(d,indent=2,ensure_ascii=False)+"\n").encode()); os.fsync(fd); os.close(fd); os.replace(t,p); print("backup:",b)' ~/.claude-personal/settings.json
```

Or with `jq` (it stops, changing nothing, if `jq` is not installed):

```sh
P=~/.claude-personal/settings.json; command -v jq >/dev/null || { echo "no jq: use the python3 line"; false; } && if jq -e '(.env // {}) | has("ANTHROPIC_BASE_URL") or has("ANTHROPIC_AUTH_TOKEN") or has("POOLTIME_MANAGED_MAX_CONTEXT_TOKENS")' "$P" >/dev/null; then B="$P.break-glass-$(date +%s)"; cp -p "$P" "$B" && (umask 077; jq '(.env // {}) as $e | ($e | del(.ANTHROPIC_BASE_URL, .ANTHROPIC_AUTH_TOKEN, .POOLTIME_MANAGED_MAX_CONTEXT_TOKENS) | if $e.POOLTIME_MANAGED_MAX_CONTEXT_TOKENS != null and $e.POOLTIME_MANAGED_MAX_CONTEXT_TOKENS == $e.CLAUDE_CODE_MAX_CONTEXT_TOKENS then del(.CLAUDE_CODE_MAX_CONTEXT_TOKENS) else . end) as $n | if $n == {} then del(.env) else .env = $n end' "$B" > "$P.tmp") && mv "$P.tmp" "$P" && echo "backup: $B"; else echo "unchanged: no pool keys in $P"; fi
```

For `~/.claude` the file is `~/.claude/settings.json`. Then:

- `env | grep ANTHROPIC_`: a shell that exports `ANTHROPIC_BASE_URL` or `ANTHROPIC_AUTH_TOKEN`
  overrides the file; `unset` them.
- Start a **new** `claude` session (running ones keep the old settings) and `/login`.
- Undo later: `pooltime connect --remote URL claude-personal` or `--local`, or copy the backup
  back.

**3. No terminal access to Claude Code at all:** use Claude in a browser or the phone app with
one subscription. Keep one signed in before you start.

## Keep handy (offline)

- This page, printed or on the phone.
- The export passphrase (a password manager the phone can open).
- SSH access to `pool-host` that does not depend on Claude (a terminal, keys loaded).
- One Claude subscription signed in independently (browser or phone app).
- The four rollback commands for the laptop:
  `pooltime accounts reclaim`, `pooltime service install`,
  `pooltime connect --local claude-personal`, `pooltime connect --direct claude-personal`.

## Pre-flight (laptop and host, nothing changes)

1. Same pooltime on both, new enough to have `--transfer` (and on the laptop, `connect --remote`):

   ```sh
   pooltime --version                                    # laptop and host
   pooltime accounts export --help | grep -- --transfer   # must print a line
   pooltime connect --help | grep -- --remote
   ```

2. The laptop's pool is healthy and every account is ready:

   ```sh
   pooltime doctor
   pooltime status
   ```

3. Where each profile points now (record it):

   ```sh
   pooltime connect --direct    # without a name: lists every profile and its pool, writes nothing (exits 2)
   ```

4. A copy of each profile's settings, just in case:

   ```sh
   cp -p ~/.claude-personal/settings.json ~/.claude-personal/settings.json.pre-move
   ```

5. A quiet moment: no long agent runs in flight. Sessions running during the switch keep the old
   pool until restarted.

**Rollback:** nothing changed.

## Step 1: Tailscale on the host and the laptop

On `pool-host` install Tailscale and sign in to the same tailnet as the laptop. If the host is an
unprivileged container, first pass `/dev/net/tun` through to it and restart it (userspace networking
is not enough, see the design). Give the host at least 2 GB of memory.

**Check** (laptop):

```sh
tailscale status | grep pool-host
tailscale ping pool-host
ssh pool-host true
```

**Rollback:** nothing to undo for inference (the laptop's pool is untouched).

## Step 2: pooltime on the host, not started

On `pool-host`:

```sh
curl -fsSL https://raw.githubusercontent.com/chrisjenx/pooltime/main/install.sh | sh
pooltime --version
loginctl enable-linger "$USER"                 # user services run without a login
ls -l ~/.pooltime/config.toml 2>/dev/null && cp -p ~/.pooltime/config.toml ~/.pooltime/config.toml.pre-move
```

If the fleet server already runs on this host it keeps running as it is (`pooltime server
service ...`); the pool is a separate service on port 3460.

**Check:** `pooltime --version` matches the laptop.

**Rollback:** nothing to undo.

## Step 3: the switch window (about 5 minutes)

From here until step 3e the laptop's profiles get errors. **Run this from a plain terminal, not
from a Claude session** (that session loses Claude halfway). Read 3a to 3f once before starting.

**3a. Laptop: transfer the accounts out of the laptop's pool.**

```sh
pooltime accounts export ~/pool.age --transfer --with-history
```

It asks for a passphrase twice. It waits for any token refresh in flight and holds every account
while it writes `~/pool.age.partial`, moves every account to `~/.pooltime/transferred/<time>/`
(where nothing refreshes it), then renames the file to `~/pool.age`. If anything fails it puts the
accounts back, removes the partial file and says `nothing was transferred`; a `~/pool.age.partial`
left by a crash is never a valid export (delete it; the accounts are still in the pool).

- **Check:** it prints `took N accounts out of this pool`; `pooltime accounts list` shows none.
- **Rollback (under a minute):** `pooltime accounts reclaim` (it names the two-pools risk and
  asks first; `--yes` skips the question), then `pooltime service restart`.
  Profiles never changed.

**3b. Copy the file to the host over the tailnet.**

```sh
scp ~/pool.age pool-host:pool.age
```

- **Rollback:** as 3a (`pooltime accounts reclaim` on the laptop). The host has not imported,
  nothing ran there.

**3c. Host: import, bind the tailnet address, start.**

```sh
pooltime accounts import ~/pool.age --replace-network-settings   # add --replace if config.toml existed (step 2)
( umask 077; awk '!t && /^\[/ { if (!h) print "host = \"0.0.0.0\""; h=1; t=1 } !t && /^host *=/ { if (!h) print "host = \"0.0.0.0\""; h=1; next } { print } END { if (!h) print "host = \"0.0.0.0\"" }' ~/.pooltime/config.toml > ~/.pooltime/config.toml.new ) && mv ~/.pooltime/config.toml.new ~/.pooltime/config.toml
grep -n '^host' ~/.pooltime/config.toml                          # the first match is the top-level one
pooltime service install
rm ~/pool.age
```

(The `awk` line sets only the top-level `host`, above the first `[table]`, and adds it if missing;
a `host` inside a table such as `[fleet]` is left alone. Or edit it by hand.) `--replace-network-settings` takes the laptop's `proxy_key` (and
port 3460), so the laptop's profiles already send a key this pool accepts. A non-loopback `host`
needs that key; the daemon refuses to start without one. Use `0.0.0.0`, not the tailnet address:
with a specific address the `pooltime` commands on the host can no longer reach the management
API (see the design). Limit port 3460 to the tailnet with the host's firewall, for example:

```sh
sudo ufw allow in on tailscale0 to any port 3460 && sudo ufw deny 3460
```

- **Check (host):** `pooltime doctor` (service running, accounts ready), and
  `curl -s http://127.0.0.1:3460/health` shows `"status":"ok"` with the accounts count.
- **Check (laptop):** `curl -s http://pool-host.example-tailnet.ts.net:3460/health` answers the same.
- **Rollback, if the host never served a request** (it failed to start, or you stop now):
  on the host `pooltime service uninstall`; on the laptop `pooltime accounts reclaim` and
  `pooltime service restart`. Done: profiles never changed. If the host *did* run for a while (usage checks refresh sign-ins even
  without requests), do the 3e rollback instead.

**3d. Laptop: a test request through a throwaway profile.**

```sh
( umask 077; sed -n 's/^proxy_key = "\(.*\)"$/\1/p' ~/.pooltime/config.toml > ~/.pooltime/pool-key )
mkdir -p ~/.claude-pooltest && echo '{}' > ~/.claude-pooltest/settings.json
pooltime connect --remote http://pool-host.example-tailnet.ts.net:3460 \
    --auth-token-file ~/.pooltime/pool-key ~/.claude-pooltest
CLAUDE_CONFIG_DIR=~/.claude-pooltest claude -p "Reply with the single word OK"
pooltime connect --direct ~/.claude-pooltest && rm -rf ~/.claude-pooltest
rm ~/.pooltime/pool-key
```

The first line writes the laptop's `proxy_key` to a private file (never print it); the last one removes it.

`connect --remote` first checks the pool answers and takes the key (without using any quota).

- **Check:** `claude -p` prints `OK`. On the host, `pooltime logs` shows the request.
- **Rollback:** as in 3e.

**3e. Laptop: point the profiles at the host.**

```sh
pooltime connect --remote http://pool-host.example-tailnet.ts.net:3460 --dry-run claude-personal
pooltime connect --remote http://pool-host.example-tailnet.ts.net:3460 claude-personal
```

It reuses the key the profile already sends. The window ends here for new sessions; restart
running Claude sessions.

- **Check:** `pooltime doctor` shows `remote pool ...: ... key accepted; used by claude-personal`;
  a new `claude` session in that profile answers; its status line (if wrapped) reads
  `pool N/M · remote`.
- **Rollback, after the host has served (under 2 minutes).** If the host already runs the fleet
  server (step 6), its `[fleet]` settings come back with the import: remove them from the laptop's
  `~/.pooltime/config.toml` after the `import` line and before `pooltime service install`.

  ```sh
  ssh -t pool-host 'pooltime accounts export ~/back.age --transfer --with-history'
  scp pool-host:back.age ~/back.age && ssh pool-host 'rm ~/back.age'
  pooltime accounts import ~/back.age --replace && rm ~/back.age
  pooltime service install            # the laptop's pool, if it is not running
  pooltime connect --local claude-personal
  ```

  If `connect` says "pooltime is not running", the service is still starting: run it again after a
  few seconds.

  If the host is unreachable: `pooltime accounts reclaim`, `pooltime service install`,
  `pooltime connect --local claude-personal`; any account that shows `needs login` was refreshed
  on the host meanwhile: `pooltime accounts login <name>`. If even that fails: break-glass (top).

**3f. Laptop: stop the laptop's pool (keep everything else).**

```sh
pooltime connect --direct    # lists every profile: none may still point at the laptop's pool
pooltime service uninstall
```

`service uninstall` releases only profiles still connected to the laptop's pool; remote-pointed
ones are not touched. The binary, `~/.pooltime` and the `transferred/` copy stay.

- **Check:** `pooltime doctor` says `this machine uses a pool on another machine` (`agent-only
  machine` if the laptop is a fleet machine too), and its `remote pool` line is ✓.
- **Rollback:** `pooltime service install` brings the laptop's (empty) pool back; then follow the
  3e rollback to bring the accounts with it.

## Step 4: the other profiles

Repeat 3e for each other profile (`--dry-run` first). `claude-work` only when its owner decides.

**Rollback:** `pooltime connect --local <profile>` (needs the laptop's pool and accounts, see 3e)
or `pooltime connect --direct <profile>`.

## Step 5: the minis

A mini onboarded from now on: point it at the host's pool:

```sh
# on mini-1, with the host's proxy_key in a 0600 file (never printed)
pooltime agent setup --base-url http://pool-host.example-tailnet.ts.net:3460 --auth-token-file ~/pool-key
```

(Per-machine keys instead: step 6.) **Check:** `pooltime agent doctor` on the mini, and the fleet
view shows no "can't reach the model API" for it. **Rollback:** the mini has nothing else to fall
back to; break-glass on the mini (its Claude config dir) if the host is down.

## Step 6 (another day): the fleet server inside the pool's daemon

This gives each machine its own proxy key (`[fleet] inference_url`). On `pool-host`:

```sh
systemctl --user cat pooltime-fleet-server.service   # note the current --bind/--advertise, for rollback
pooltime server service uninstall
```

Add to `~/.pooltime/config.toml` (same `bind`/`advertise` as the standalone server had):

```toml
[fleet]
enabled = true
bind = "0.0.0.0"
advertise = ["fleet.example.com"]
inference_url = "http://pool-host.example-tailnet.ts.net:3460"
```

```sh
pooltime service restart
pooltime server tokens                # the same machines and views as before
```

`~/.pooltime/fleet/` (tokens, certificate) is the same directory, so agents and views reconnect on
their own. New joins get their own proxy key; an existing machine gets one by joining again.

- **Check:** agents and views reconnect (fleet view, phone); `pooltime doctor` on the host.
- **Rollback:** remove the `[fleet]` table, `pooltime service restart`, then
  `pooltime server service install` with the options noted above.

## After the move

- Plain `pooltime` on the laptop prints where the pool is, whether it is up, accounts ready,
  alerts, where each profile points, and the fleet agent and view.
- Manage the pool from the laptop (once): on the host `pooltime remote-admin enable`, then on the
  laptop
  `pooltime pool use-remote http://pool-host:3460 --ssh pool-host`.
  The key is full admin, separate from the proxy key the minis hold, and never shown on screen
  ([details](remote-access.md#manage-a-pool-on-another-machine)). Then `pooltime status`,
  `pooltime accounts login <name>` (paste mode), `pooltime accounts remove`/`set`,
  `pooltime unlock` and `pooltime open` work from the laptop against the host's pool.
- `pooltime doctor` on the laptop now and then: it checks the remote pool, each profile's key and
  the remote admin key.
- The dashboard: `ssh -N -L 3460:127.0.0.1:3460 pool-host`, then
  `pooltime open` on the laptop (it opens `http://127.0.0.1:3460` with a one-time code), or open
  it yourself and type the code from `pooltime unlock`. The dashboard does not answer at
  `http://pool-host:3460/` (it only takes a loopback `Host`); the forwarded port must be free on
  the laptop (no local pool on 3460).
- Without remote admin, re-logins happen on the host: `ssh pool-host`,
  `pooltime accounts login <name> --mode paste`.
- Importing a newer export later moves any kept copy of the same account aside to
  `~/.pooltime/superseded/` (never deleted; only when the imported sign-in works).
- Delete `~/.pooltime/transferred/` on the laptop once the host has run for a day (its sign-ins
  are dead by then anyway): `rm -rf ~/.pooltime/transferred`.

Related: [Accounts](accounts.md#move-the-pool-to-a-new-machine),
[Profiles](profiles.md#switch-between-pools), [Remote access](remote-access.md).
