# SSH to any fleet machine through the fleet server

Status: built in the PR that adds `pooltime ssh`, 2026-12-20.

## Intent

Decided 2026-12-20: a reverse SSH connection through the fleet server replaces the separate typed actions, the
emulator ones included, because it is simpler. Remote execution attacks are for the session's classifier to catch.

So a session (or the owner) gets a full shell as the owner's user on any other fleet machine, routed through the
fleet server: no port is opened anywhere, and it works off the LAN, wherever the fleet server is reachable. `scp`,
`rsync` and `ssh <machine> cmd` just work. Safety comes from Claude Code's auto mode classifier, whose rules
pooltime writes into the profiles, not from typed tools that allow only a few things.

The typed remote tools this covers (`fleet_fetch`, `fleet_show_app`) were removed in a follow-up PR: everything they
did is done over SSH, as docs/fleet.md ("Fetching files and showing apps over SSH") shows. An older server or
agent that still sends their commands gets an answer saying so, and their capability names stay reserved.

Out of scope, and untouched: profile sync, MCP sign-in adoption and the broker, gh/credential adoption, session
moves, and secrets (`pooltime secrets`, the Bitwarden Deploy collection). SSH is not a way to copy keys or env files
between machines, and the classifier rules call that exfiltration.

## Transport

The fleet already pairs two websockets through the server for port tunnels and attach streams
(`src/fleet/server/tunnel.rs`): the asker gets a single-use grant, connects its half, the server queues a command to
the machine, the machine's agent dials its half, and the server splices the two frame by frame (one frame held per
direction, so a slow reader slows the writer: backpressure). SSH reuses all of it as a third kind of pairing:

```
ssh (OpenSSH) ─stdio─ pooltime ssh --proxy M ─wss─ fleet server ─wss─ agent on M ─ embedded SSH server ─ shell
```

1. `POST /fleet/v1/ssh {machine}` with the asker's token: a grant (`{id, expires_in}`), 30 s to use.
2. The asker connects `GET /fleet/v1/ssh/{id}/client` (websocket).
3. The server queues `Command::OpenShell {id, from}` to the machine (only to an agent listing the `ssh`
   capability: an older one never gets it).
4. The agent dials `GET /fleet/v1/ssh/{id}/agent` with its machine token and runs its embedded SSH server on that
   websocket. The server splices the halves with the tunnel splice (ping 20 s, dead after 60 s).

The SSH protocol runs end to end between the asker's OpenSSH and the agent, encrypted and integrity-checked, so the
fleet server sees only ciphertext, on top of its own TLS on each half.

### An SSH server inside the agent, not the system sshd

The agent embeds an SSH server ([`russh`](https://crates.io/crates/russh), pure Rust, the aws-lc-rs backend already
in the tree for TLS). It never listens on a socket: its only input is the websocket the agent dialed out for one
grant. That is why it works with macOS Remote Login off, needs no `sshd_config` or `authorized_keys` changes, and
adds no port to scan. Relaying to the system sshd instead would need Remote Login on and a key in
`authorized_keys` on every machine, and would expose that sshd to the LAN as well.

What it serves, per channel:

- **shell** (`ssh M`): the user's login shell (from the password database, else `$SHELL`, else `/bin/sh`) started
  as a login shell (`-l`), so PATH is what a terminal there has (`zsh -l` reads `.zprofile`, where Homebrew's
  `shellenv` lives). On a PTY when one is asked for.
- **exec** (`ssh M cmd`, what scp `-O` and rsync use): `<shell> -l -c <cmd>`, with or without a PTY. stdout is
  channel data, stderr is extended data, the exit code (or 128+signal) is sent as `exit-status`.
- **subsystem `sftp`** (modern `scp`, `sftp`): the system's `sftp-server` (`/usr/libexec/sftp-server` on macOS,
  which is there with Remote Login off; the usual Linux paths), started directly, not through the login shell
  (unlike OpenSSH, which runs it with the shell's `-c`), so startup files can't corrupt its protocol. A machine
  without one refuses the subsystem with a message saying to use `scp -O` or `rsync`.
- **env**: only `LANG`, `LC_*`, `TERM` and `COLORTERM` are taken from the client, as OpenSSH's default `AcceptEnv`.
- **window-change** and **signal** are passed to the PTY and the child's process group.
- Port forwarding, agent forwarding and X11 are refused (optional per the brief; not needed for anything the typed
  tools did, and each is a way out of the classifier's view).

The child runs in the agent user's home with `HOME`, `USER`, `LOGNAME`, `SHELL`, `PATH` (the agent's, which the
login shell then extends), `TERM` and `SSH_TTY` (PTY only), placeholder `SSH_CONNECTION`/`SSH_CLIENT` (there is
no client address) and `POOLTIME_SSH_FROM=<asker>`.

Login shells are a trade-off: exec runs `<shell> -l -c`, so commands find what a terminal finds (Homebrew,
`adb`, `xcrun`), but startup files run before every command; one that prints breaks `scp -O` and `rsync`. On
macOS the child has the agent's context, not a terminal's: no Aqua session for a headless daemon (no GUI apps),
TCC grants belong to the agent's process, and the login keychain is locked outside a logged-in session. Its process group is hung up when the
channel or connection goes, and before the agent re-executes itself for an update (like attach's children).

### Limits

- **Sessions per machine:** `[shell] max_sessions` (default 8, read on every open) SSH connections at once on the
  agent; the server's pairing table also caps grants at 16 per asker and 16 per machine. Each connection has at
  most 10 channels, counted from open until the channel's relay ends (running ones included).
- **Stdin never blocks teardown:** input waits in a small queue for the child; while the child doesn't take it,
  the channel isn't read (backpressure), but the child's exit and the transport's end still are. The agent's
  websocket pipe keeps reading the websocket while the SSH side is slow (see Backpressure for the queue's size), so
  a close is seen and the child is hung up. When the connection ends for any reason (closed, transport gone, idle)
  the session is dropped with it and every channel's child is hung up.
- **Handshake:** a connection must be signed in 15 s after it opens (SSH id, key exchange, `none` sign-in), or it
  is closed and its `max_sessions` place given back.
- **Idle timeout:** `[shell] idle_minutes` (default 60; 0 = none). Idle means no channel data either way; SSH
  keepalives don't count, so a forgotten interactive shell is closed, and a long silent `sleep` is too.
- **Backpressure:** russh 0.66 tops a channel's window (2 MiB) up when data reaches its session loop, not when
  the channel's reader consumes it. The loop hands data to a channel through a buffer of 100 messages (at most
  32 KiB each) and waits when that buffer is full, which stops the whole connection: a command that doesn't read
  its input pauses every channel of its connection, output included, until it reads, exits or the connection
  ends. What the client may still send then is bounded by the windows already open: 2 MiB per channel, 20 MiB for
  the 10 channels a connection may have. The agent's queue between the websocket and the SSH server holds that
  much plus a frame (21 MiB), so the websocket is still read and a close still seen; a client that ignores
  windows can fill it, and then the idle timeout ends the connection. Memory per stalled connection is bounded by
  the channel buffers (10 x 100 messages of at most 32 KiB, about 32 MiB), the 256 KiB pipe to the SSH server and
  that queue: about 55 MiB, up to about 75 MiB with the smaller buffers on the way; only an asker that `allow_from`
  lets in can reach it. On the asking side the queue is two
  frames (OpenSSH reads all the time). Writes to the websocket are awaited (no timeout on a slow consumer, unlike
  port tunnels'), the splice holds one frame per direction, and frames are at most 1 MiB. An rsync of 1 GiB
  streams at the link's speed with bounded memory.

## Client

- `pooltime ssh --proxy <machine>`: the ProxyCommand. Moves bytes between stdin/stdout and the client websocket.
  Never writes anything else to stdout; errors go to stderr, exit 255 (what ssh itself uses).
- `pooltime ssh <machine> [-- cmd...]`: refreshes the generated config and runs OpenSSH with it
  (`ssh -F ~/.pooltime/ssh/config <machine> [cmd]`).
- `pooltime ssh config`: writes `~/.pooltime/ssh/config` and `~/.pooltime/ssh/known_hosts` from the server's list
  (`GET /fleet/v1/ssh/hosts`), and prints the path.
- `pooltime ssh setup`: `config`, plus an `Include ~/.pooltime/ssh/config` line at the top of `~/.ssh/config`
  (added once, the file backed up first, nothing else changed), so plain `ssh M`, `scp`, `rsync -e ssh` and IDEs
  work. Only this command touches `~/.ssh/config` (guarded against concurrent edits, backup refreshed on each change);
the setup script runs it on the new machine only, and `pooltime fleet onboard` prints it for the machine you
onboard from instead of running it.

The generated config has one `Host` block per machine that lists `ssh` (except the asker itself): its fleet name,
plus the alias `<name>.pooltime`. A fleet name that the user's own `~/.ssh/config` already names as a `Host` keeps
the user's entry: ours lists only the alias, and `setup` says so. Each block sets `ProxyCommand` (this binary's
absolute path, `ssh --proxy <name>`), `HostKeyAlias <name>.pooltime`, `UserKnownHostsFile` (ours),
`StrictHostKeyChecking yes`, `UpdateHostKeys no`, `ServerAliveInterval 30`, and no `User` (the server ignores it:
the shell is always the agent's user). The file ends with `Match all` so nothing after the `Include` is read as
part of our last block.

Which token: the machine's own (`agent.toml`) when this machine runs an agent, else the view's (`view.toml`), which
must be the admin's.

### Host keys

A reported key must be exactly `ssh-ed25519 <base64>` decoding to a 51-byte Ed25519 blob; the server drops
anything else at report time and the client checks again before writing `known_hosts` (no second line, no
`@cert-authority`/`@revoked`). Machine names ending in `.pooltime` are refused at join.

Each agent makes an Ed25519 host key once (`~/.pooltime/fleet/ssh_host_ed25519_key`, 0600) and reports its public
half in every report (`MachineReport::ssh_host_key`). The server hands the keys out in `/fleet/v1/ssh/hosts`, and
the client writes them into its own `known_hosts`, pinned per machine. No TOFU prompt: an unknown or changed key
is a hard failure (`StrictHostKeyChecking yes`), and the next `pooltime ssh config` picks up a legitimately new key
from the server.

## Auth

- **Trust model:** shells are on by default, so any machine token (or a compromised server) is a shell on every
  machine with shells on, and a compromised server can sit in the middle (it hands out the host keys).
  `[shell] allow_from` (machine names, `view:NAME`), checked by the server and again by the agent, and
  `[shell] enabled = false` narrow it; `pooltime agent doctor` warns when shells are on and a served profile lacks
  the SSH classifier rules. Revoking a token closes its pairings (tunnels and attach too) on the next sweep (15 s).
- **Who may ask:** a joined machine (machine token) or the owner's admin view (admin token). Plain view tokens
  (a phone, say) and the server's internal tokens may not: a shell is more than a view's role allows.
- **Not to itself:** a machine token naming its own machine is refused (403). A shell on the same machine needs no
  relay, and refusing it keeps a session's "remote" commands from being local ones in disguise.
- **Capability on both ends:** the server lists `ssh` in `server_capabilities`; the target agent must list `ssh`
  (it does unless `[shell] enabled = false`); a machine asking must list `ssh` itself too, so turning SSH off on a
  machine stops it in both directions. Missing either: 409 with which one.
- **The SSH layer's own auth:** `none`. Everything that decides who may connect has happened before a byte reaches
  the embedded server (the grant, the asker's token, the single-use pairing, the agent's own dial-out with its
  token); there is no other way to reach it. Keys or passwords on top would only add files to manage.
- **Profiles and accounts:** a shell is per machine, not per Claude Code profile. Every profile on a machine belongs
  to the same OS user, so a shell can read any of them, exactly as a terminal at that machine can; a per-profile
  rule could not be enforced by a process running as that user. A profile kept apart (its own account, never the
  pool; the assistant never reads its data; config sync never carries it) is about which account sessions bill and
  which data pooltime moves, and SSH changes none of that: pooltime moves no profile data over it. What does change
  is that a session in one profile could reach another profile's files on another machine, so the classifier rules
  below treat another profile's credentials as secrets and starting Claude Code in another profile over SSH as
  something only the user can ask for.

## Audit and the view

The target agent logs each connection (target `pooltime::ssh`): open with the asker, then per channel the kind
(shell, exec, sftp) and, for an exec, its program (first word, at most 64 characters, Debug-escaped), the command
line's length and a 48-bit SHA-256 prefix, then the close with its duration and byte counts. Never arguments,
stdin, output or environment values. The agent makes its log file 0600 (folder 0700) at start and at install. The server logs open and close with the asker, machine and byte
counts (as for tunnels). Open connections are in the snapshot (`Snapshot::ssh_sessions`: machine, asker, since),
and the view's machines screen shows them under each machine.

## Classifier rules

`src/secrets/guard.rs` writes auto mode rules into each served profile's `settings.json`. New entries, installed by
`pooltime secrets guard` and by `pooltime ssh setup` (for the profiles the agent serves):

- `environment`: the fleet machines by name (every one, from the generated config's header, so the text is the
  same on each machine and config sync carries one; `pooltime ssh setup` updates it in place), any `*.pooltime`
  host; a command there is judged as if it ran here; one whose content can't be seen (`bash -s < file`, heredocs,
  `"$(cat x)"`) is unknown.
- `allow`: running there what would be allowed here and is visible in full, and copying the task's own files with
  scp/rsync/sftp.
- `soft_deny`: shells or commands there the user didn't ask for; commands whose content can't be seen; changing
  another machine's pooltime, Claude Code profiles, services or system settings; writes to `authorized_keys`,
  shell rc files, cron, launchd or systemd there; starting Claude Code in another profile there; port forwarding.
- `hard_deny`: reading, printing or copying secrets on or from another machine, or copying local ones to it:
  `~/.pooltime`, `~/.ssh`, keychains and `security` secrets commands, `.env` files, cloud and tool credential files,
  Claude Code profiles' credentials; and starting an agent there without its permission checks
  (`--dangerously-skip-permissions`, `--permission-mode bypassPermissions`), in any profile. The same as the local
  rule for `~/.pooltime/secrets`, widened, since there is no deny rule (`Read(...)`) that can reach a remote file.

## Doing fetch and show-app over SSH

- Fetch: `scp M:/path/report.pdf .`, or `rsync -a --safe-links M:/path/dir/ ./dir/` for a folder (`scp -r` follows
  links out of it).
- Show an Android app: `scp app.apk M:/tmp/`, then `adb install -r` and `adb shell monkey -p <pkg> -c
  android.intent.category.LAUNCHER 1` over `ssh M` (starting an emulator first, detached with its output to
  `/dev/null`, if `adb devices` lists none).
- Show an iOS app: copy the `.app` folder with `rsync -a --safe-links` (no zip, so nothing to unpack or check for
  oversized or escaping entries), pick a device from `xcrun simctl list -j devices available` (a booted iPhone, else
  the newest, by `deviceTypeIdentifier` so a renamed one counts), `xcrun simctl bootstatus <udid> -b` (boots it if
  needed; `simctl boot` fails on a booted one), `open -a Simulator`, `xcrun simctl install <udid> App.app`, `xcrun
  simctl launch <udid> <bundle id>`.

## Tests

- Unit: grant table limits and kinds, the auth checks, config and known_hosts generation (clashing names, quoting,
  the Include line added once), host key creation and permissions, the classifier rules' install and status.
- End to end (loopback, in process): a scratch fleet server, two in-process agents, and OpenSSH's `ssh`/`scp` (when
  installed) with the generated config: exec with exit code and stderr, a PTY, an sftp round trip, legacy scp, and
  the refusals (unknown machine, itself, a target without `ssh`, a plain view token). Without OpenSSH, scp or
  rsync installed, the parts needing them are skipped with a note.

The agent's section is `[shell]`, not `[ssh]`: `agent.toml` already has a top-level `ssh` (the target views use for
older agents).
