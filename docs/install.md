# Install

pooltime is one binary for macOS on Apple silicon (arm64) and Linux (x86_64, arm64; static musl
builds). There is no Intel Mac or Windows build: on an Intel Mac, build it
[from source](#from-source); Homebrew, the install script and `pooltime update` refuse it.

> These docs describe pooltime **v1.0.0** or later. v0.1.0 has the proxy, accounts,
> profiles, import, service and dashboard, but not: the `expiring`/`erroring` states and
> `pooltime accounts relogin`, the status line (`pooltime statusline`, `connect --statusline`),
> desktop notifications, the request journal (`pooltime logs --request`, Requests/Events views),
> weekly burn, MCP (`connect --mcp`) and the full `pooltime doctor`. Install v1.0.0 or later for
> those.

## Homebrew (macOS, Linux)

```sh
brew install chrisjenx/tap/pooltime
```

Optional on macOS: `brew install terminal-notifier`, so clicking an alert opens the dashboard
(see [Re-login](relogin.md#notifications)).

## Install script

Downloads the release binary for your platform, checks the release's signatures and the binary's
sha256, and puts it in `~/.local/bin`. It never uses sudo.

```sh
curl -fsSL https://raw.githubusercontent.com/chrisjenx/pooltime/main/install.sh | sh
```

| Variable | Default | Meaning |
|---|---|---|
| `POOLTIME_INSTALL_DIR` | `~/.local/bin` | where to put the binary |
| `POOLTIME_VERSION` | latest release | pin a version, e.g. `1.0.0` |
| `POOLTIME_RELEASE_BASE` | GitHub releases | download base URL (mirrors) |
| `POOLTIME_ALLOW_UNSIGNED` | unset | `1` installs a release with no signatures (releases from before signing) |

Prebuilt archives are also attached to each [GitHub release](https://github.com/chrisjenx/pooltime/releases).

### Signed releases

Every release's `SHA256SUMS` is signed twice: with Ed25519, and with ML-DSA-65 (the NIST
post-quantum signature standard, FIPS 204) so that the signatures stay unforgeable once quantum
computers can break Ed25519. The public keys are built into pooltime and `install.sh`, and kept in
[`packaging/release-keys/`](../packaging/release-keys/). The private keys exist only as a
release-workflow secret and in the owner's password manager.

- `pooltime update`, a fleet agent following its server's version and `pooltime server
  self-update` install a release only when **both** signatures check and the tarball matches
  `SHA256SUMS`. A release with a missing or wrong signature is refused, wherever it was downloaded
  from (GitHub, a `POOLTIME_RELEASE_BASE` mirror or anything in between).
- `install.sh` checks the signatures with `openssl` where it can, found by checking a signature
  of its own first: OpenSSL 3.5 or newer checks both, OpenSSL 3.0 to 3.4 Ed25519 only, and OpenSSL
  1.1.1 (Debian 11, Ubuntu 20.04, RHEL 8) and LibreSSL (macOS's `/usr/bin/openssl`) neither; it
  says which it skipped, and then relies on HTTPS and the checksum. A signature that is checked
  and doesn't match stops the install; so does one that can't be downloaded. A release with none
  (anything before 1.28.0) stops it unless `POOLTIME_ALLOW_UNSIGNED=1`.
- pooltime itself can't install a release from before 1.28.0, the first signed one: a fleet pin
  below it is refused, and an agent told to go to one reports why instead.
- Homebrew installs check the formula's sha256 instead, which the release workflow writes from the
  same `SHA256SUMS`.

To check a download by hand (OpenSSL 3.5+):

```sh
for alg in ed25519 mldsa65; do
  openssl pkeyutl -verify -pubin -inkey packaging/release-keys/$alg.pub.pem -rawin \
    -in SHA256SUMS -sigfile SHA256SUMS.$alg.sig
done
sha256sum -c --ignore-missing SHA256SUMS
```

pooltime's own HTTPS connections (to the model providers, GitHub and the fleet server) offer the
hybrid post-quantum key exchange X25519MLKEM768 first, so traffic recorded today can't be decrypted
later by a quantum computer.

## From source

Needs a stable Rust toolchain.

```sh
cargo install --locked --git https://github.com/chrisjenx/pooltime pooltime
```

## Check it

```sh run
pooltime --version
pooltime --help
```

## Next

Run the wizard:

```sh
pooltime setup
```

It is safe to re-run. In order it:

1. **Accounts**: does nothing if pooltime already has one; otherwise offers to import from bro
   (when `~/.claude-max-pool` or `~/.bro` exists), else signs in a first Claude account.
2. **Service**: offers to install the background service (launchd on macOS, systemd `--user` on
   Linux) and waits for it to answer.
3. **Profiles**: connects the Claude Code profiles you pick (see [Profiles](profiles.md)).
4. Runs `pooltime doctor` and prints the dashboard URL.

For a scripted, no-questions setup (flags for every prompt), see [`llms.txt`](../llms.txt). The
status line and MCP server are added with `pooltime connect --statusline --mcp` afterwards
(`setup` does not add them yet).

## Background service

```sh
pooltime service install     # install and start; over a running service, update it in place when it can
pooltime service status      # installed? running?
pooltime service restart     # new worker takes new requests; the old one finishes its streams
pooltime service uninstall   # disconnects every Claude Code profile first, then removes it
```

The service runs `pooltime serve --supervise`: a small supervisor that owns the port and runs
the daemon as a worker process. `pooltime service restart` starts a new worker from the installed
binary, which takes new connections within about a second, while the old worker finishes its
in-flight requests (streams included) and exits; the port never closes, so nothing is refused or
answered with 503. A worker that crashes is replaced at once (clients wait on the open port
meanwhile). `pooltime service status` shows the supervisor and the worker generations.

- **Upgrading from 1.0.x:** the service definition changed. Run `pooltime service install` once
  (or `pooltime service restart`, which notices the old definition and reinstalls it). That
  restart still waits for in-flight requests like before; `pooltime doctor` warns until it is
  done.
- The supervisor itself is replaced by `pooltime update` without closing the port (see
  [Upgrading](#upgrading)); a supervisor from before 1.3 only by `pooltime service install` (a
  full restart that drains first). `pooltime doctor` and `service status` show the supervisor's
  and worker's versions.
- A changed `port` or `host` needs `pooltime service install`: the supervisor keeps the socket it
  bound, so `service install` notices the change and does a full restart.
- On macOS the service is an `Interactive` launchd job (`ProcessType`). launchd runs a job without
  one at a lower priority, so on a Mac busy with builds the pool answered Claude Code behind them.
  A service installed by an earlier release gets it from `pooltime service install` (the
  definition changed: a full restart that waits for in-flight requests). `pooltime update` moves
  the running supervisor onto the new binary in place, which keeps the settings launchd started
  it with, so run `pooltime service install` once after it.

**Re-running `pooltime service install`** over a running service does not stop it when it does not
have to. If the definition it would write is byte-identical to the installed one (same binary path,
same `POOLTIME_HOME`; on systemd also the unit systemd has loaded), the supervisor is 1.3 or newer,
runs that binary and listens where `config.toml` says, it moves the running service onto this
binary without closing the port, as `pooltime update` does:

- the supervisor runs another version: it replaces itself in place (same pid) and hands over to a
  worker from this binary;
- only the worker runs another version: a new worker takes over, as with `service restart`;
- both already run this version: the supervisor still replaces itself in place, so the service
  runs the installed binary (a rebuilt or reinstalled binary keeps its version); it says
  "reloaded onto the installed binary".

After an in-place replacement the new supervisor reports the address of the socket it kept; if
that is not the `host`/`port` in `config.toml` it says so and exits 1 (run `pooltime service
install --restart`). Edits to the rest of `config.toml` are picked up by the new worker either
way; `pooltime service restart` is the usual way to apply them.

It prints the versions before and after and checks the result; if the supervisor refuses the
upgrade (or ends up on another version) it says why and exits 1, with the service still serving:
it never falls back to a stop and start by itself.

Anything else (a changed definition or binary path, a changed host or port, a supervisor from
before 1.3, a definition changed on disk but not reloaded) needs a **full restart**: the service
stops, finishes its in-flight requests (up to 10 minutes) while new requests get errors, and
starts again from the new definition. `service install` says why and warns first; on a terminal it
asks (`[y/N]`), and without one it changes nothing unless you pass `--yes`. `--restart` forces a
full restart even when the in-place path would do. Nothing running: it installs and starts the
service without asking.

What "unchanged" can see: the definition file itself; on macOS, the loaded job's arguments,
`POOLTIME_HOME` and log paths as `launchctl print` shows them (other plist keys edited by hand and
not reloaded are not noticed); on Linux, systemd's `NeedDaemonReload` for the unit file. systemd
drop-ins (`pooltime.service.d/*.conf`) and files they pull in (`EnvironmentFile=`) are yours:
`service install` neither writes nor compares them, so after changing them run `systemctl --user
daemon-reload` and `pooltime service install --restart`.

- **macOS**: a LaunchAgent at `~/Library/LaunchAgents/dev.pooltime.daemon.plist` (label
  `dev.pooltime.daemon`), loaded into your GUI session. It restarts the daemon if it exits.
- **Linux**: a systemd user unit at `~/.config/systemd/user/pooltime.service` (honours
  `XDG_CONFIG_HOME`), `Restart=on-failure`, `TimeoutStopSec=600`, `KillMode=mixed` (a stop
  reaches the supervisor, which stops its workers), `ExecReload` = the restart signal (sent by `pooltime` itself, so no `/bin/kill` is needed). A user unit stops when you log
  out; to keep it running (servers, SSH-only machines):

  ```sh
  loginctl enable-linger "$USER"
  ```

Both run `pooltime serve --supervise` with `POOLTIME_HOME` set; when installed by Homebrew they point at the
stable `<prefix>/bin/pooltime` symlink, so an upgrade takes effect without reinstalling the service.
The service does not see your shell's `POOLTIME_PORT`/`POOLTIME_HOST`: put a non-default port in
`config.toml` instead (see [Configuration](configuration.md)).

Without the service, run the daemon in a terminal:

```sh
pooltime serve
```

Stopping it (Ctrl-C / SIGTERM) drains in-flight requests for up to 10 minutes; a second signal
stops it at once.

## Upgrading

```sh
pooltime update --check   # installed, latest release and service versions; changes nothing
pooltime update           # asks first; --yes (or -y) to skip the question, required without a terminal
pooltime update --service-only --yes   # only move the running service onto this binary; no release lookup
```

`pooltime update` installs the latest [GitHub release](https://github.com/chrisjenx/pooltime/releases)
the way this binary was installed:

| Installed with | `pooltime update` runs |
|---|---|
| Homebrew (`<prefix>/Cellar/pooltime/...`) | `brew upgrade chrisjenx/tap/pooltime` |
| the install script (a `pooltime` binary in a directory you can write, e.g. `~/.local/bin`) | the release's tarball into the same directory: signatures and sha256 checked ([signed releases](#signed-releases)), the new binary run, atomic replace (the old one kept as `pooltime.previous`) |
| `cargo install` (`~/.cargo/bin`) | nothing: it prints the `cargo install` command and exits 1 |
| a build under a cargo `target/` directory, or anything else | nothing: it says what to do and exits 1 |

Then, if the background service is running, it moves the service onto the new binary without
closing the port: the supervisor (the process launchd/systemd started) replaces itself in place
with the new binary (an `exec` in the same process, so the pid the service manager tracks stays
the same), keeps the listening socket and its worker, starts a worker from the new binary and
hands over to it as `service restart` does: in-flight requests and streams finish on the old
worker, new ones go to the new one, nothing is refused. It prints the versions before and after.

- Before replacing the supervisor, the new binary is asked whether it can take over (an older
  binary cannot), whether `config.toml` loads and whether the log directory can be written. If not, or if anything else goes wrong, the
  running service keeps serving as it was and `pooltime update` prints why and exits 1.
- It only signals the supervisor that runs right now: the state file is read again and its pid
  must still be a `pooltime serve --supervise` process. If the service runs a different binary
  than the one updated (installed from another place), it says so, names both paths and exits 1.
- Already on the latest release (say, after a manual `brew upgrade`)? `pooltime update` still
  moves a service that runs an older version onto the installed binary.
- A supervisor from before 1.3 cannot replace itself: `pooltime update` gives it new workers
  (`service restart`) and tells you to run `pooltime service install` once.
- No service running: only the binary is replaced.
- The release check uses GitHub's API (`POOLTIME_RELEASES_API` points it elsewhere, as for
  `doctor`); the install script honours `POOLTIME_RELEASE_BASE` (mirrors).

The same in-place replacement can be triggered by hand with `kill -USR2 <supervisor pid>` (the pid
is in `pooltime service status`); `SIGHUP` (`service restart`) keeps replacing only the workers.

## Data directory

Everything lives in `~/.pooltime` (override with `POOLTIME_HOME`), mode 0700:

| Path | What |
|---|---|
| `config.toml` | settings ([Configuration](configuration.md)), 0600 |
| `models.toml` | model table and family mappings (edited from the dashboard) |
| `accounts/<name>/` | `account.toml`, `credentials.json` (0600), a lock file |
| `pooltime.db` | SQLite: journal, account timeline, usage history, alert de-dup |
| `logs/` | `pooltime.log.<date>` JSON lines ([Retention](retention.md)) |
| `run/` | `mgmt.key`, `mcp.key`, `status-cache.json`, per-profile snapshots in `profiles/`, `remote-profiles.json` and `remote-health.json` (profiles pointed at a pool on another machine, see [Profiles](profiles.md#switch-between-pools)) |
| `remote-admin.toml` | on a pool other machines manage: the remote admin key and who may use it, 0600 (`pooltime remote-admin enable`, [Remote access](remote-access.md#manage-a-pool-on-another-machine)) |
| `client-keys.json` | names and SHA-256 hashes of the [client keys](remote-access.md#client-keys-for-ci-and-scripts) (`pooltime keys`), 0600 |
| `remote-pool.toml` | on a machine that manages a pool elsewhere: its URL and remote admin key, 0600 (`pooltime pool use-remote`) |
| `transferred/<time>/` | accounts taken out of this pool by `accounts export --transfer`, until `accounts reclaim` or a later import ([Accounts](accounts.md#move-the-pool-to-a-new-machine)); unfinished exports leave `FILE.partial` next to the export, never a valid file |
| `superseded/<time>/` | copies from `transferred/` that a newer import replaced with a working sign-in; never deleted by pooltime |
| `fleet/` | fleet mode: this machine's agent, view and server settings, tokens and databases ([Fleet](fleet.md)) |
| `secrets/` | the Bitwarden login of `pooltime secrets`, for pooltime only ([Deploy keys](secrets.md)) |
| `plugins/<name>/` | a plugin's state ([Plugins](plugins.md)) |

`pooltime doctor` checks the permissions.

## Uninstall

```sh
pooltime agent service uninstall     # only on a fleet machine
pooltime server service uninstall    # only where the fleet server runs as its own service
pooltime connect --direct            # lists the ~/.claude* profiles and where each points
pooltime connect --direct <profile>  # each one that uses a pool on another machine (elsewhere: its path)
pooltime service uninstall           # restores every profile on this machine's pool, removes the service
pooltime disconnect                  # (if you ran without the service) restore profiles
brew uninstall --force pooltime      # the older versions that updates kept too; or delete the binary from ~/.local/bin
rm -rf ~/.pooltime                   # removes accounts, history and this machine's fleet sign-in
```
