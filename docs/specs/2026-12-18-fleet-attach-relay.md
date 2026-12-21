# Fleet attach relay: open any session without ssh

## Why

`pooltime view` opens a session on another machine with `ssh -t <machine.ssh> 'cd <cwd>; claude attach <job>'`
inside a local PTY ([`src/fleet/view/relay.rs`](../../src/fleet/view/relay.rs)). That only works when the viewer's
ssh keys are authorized on the target and nothing in `~/.ssh/config` gets in the way. A `Host` wildcard that forced
the wrong key once dropped the view into a password prompt halfway through opening a session.

Goal: any machine signed in to pooltime (laptop, a mini, later the phone) opens every fleet session, local ones
included, with no ssh keys, `authorized_keys` or `~/.ssh/config` set up per machine. The fleet adopts the laptop's
sign-in; there is no second login step.

Owner's priorities, in order: **safe, simple, fast**. Relayed typing must not feel laggy.

## Approaches considered

| | What | Verdict |
|---|---|---|
| **A** | The agent runs `claude attach` in a PTY and streams it to the view through the fleet server (tokens already authenticate both ends). | **Picked.** No sshd, no ssh trust files, works from any network the server is reachable from, and the same stream later serves a terminal in the mobile app. |
| B | The server is an SSH CA: it signs short-lived user certs, and agents add `cert-authority` to `authorized_keys`. | Needs Remote Login (sshd) on every machine (an admin step on macOS), edits ssh trust files, still needs a direct route, and the phone has no ssh client. |
| C | Keep ssh, with `ProxyCommand` through the tunnel broker. | Fixes reachability, not authorization (today's failure). Only useful on top of B. |

Direct view→agent connections are left out: on a LAN the relay adds a millisecond or two per keystroke, and a
listening agent would get macOS firewall prompts on headless machines (again after every update). Revisit only
if measurements call for it.

An independent review (Fable, read-only) found A sound and asked for six changes, all adopted below: TCP_NODELAY on
the fleet server; attach as its own kind with its own limits and switch; the view sends only a session id; the
helper's token stays out of argv and no bytes are logged; faster dead-link detection; automatic reconnect instead of
a detached per-attach host.

## Goals

- Open a remote session through the fleet server with only the view's token; no ssh involved.
- Typing feels local: one small frame per keystroke, flushed at once, no Nagle anywhere on the path.
- Opening a session is as quick as today with a spare (pre-paired stream) and adds no more than ~150 ms without one.
- Keep everything that already works in the relay: interstitial, keeper, leave keys, Ctrl+] detach, resize, spares.
- A lost link (laptop sleep, network change, server or agent restart) reconnects on its own.
- Older agents (no `attach` capability) keep opening over ssh exactly as now.

## Non-goals

- A terminal in the mobile app (the stream is ready for it; the widget is later work).
- Direct (non-relayed) connections.
- Removing the ssh path or `pooltime agent set --ssh`.

## Anti-goals

- Anything a view sends becomes a command line or a shell word on the agent.
- Session bytes in any log.
- A view's token on a process command line.
- Opening a session in a different profile than its own.

## Design

### Shape

```
view (TUI) ── local PTY ── pooltime view attach-pty ══wss══ fleet server ══wss══ agent ── PTY ── claude attach <job>
```

The view keeps running its relay over a local PTY. Where it ran `ssh …` it now runs the hidden helper
`pooltime view attach-pty --machine <M> (--session <S> | --spare)`. The helper is to this stream what ssh is to
sshd: it sets its tty raw, sends keys up, writes output down, sends the size on start and on SIGWINCH, and exits
with the session's exit status. relay.rs (keeper, leaver, detach, interstitial) is unchanged apart from which
command it runs and how a spare is handed its session.

Local sessions are unchanged: `claude attach <job>` runs directly, no hop.

### Server

- `fleet::server::serve` sets `TCP_NODELAY` on every accepted socket (today only the agent and view dialers do).
- The tunnel pairing table gains a kind: `Port { port, any_port }` (unchanged behavior) or `Attach`. Limits are
  counted per kind: attach allows 16 per view and 32 per machine, separate from port tunnels' 32/64, so a view's
  spares never starve the phone's browser.
- New routes, mirroring port tunnels:
  - `POST /fleet/v1/attach` `{ "machine": "<M>" }` → `TunnelGrant { id, expires_in }`. View token; internal tokens
    are refused, as for tunnels. Refused when the machine is unknown, offline, or doesn't report the `attach`
    capability.
  - `GET /fleet/v1/attach/{id}/view` (websocket) → queues `Command::OpenAttach { id }` to the machine and waits for
    the agent's half (as `view_side` does).
  - `GET /fleet/v1/attach/{id}/agent` (websocket, that machine's token).
- Attach streams are spliced with a 5 s ping and 15 s dead time (port tunnels keep 20 s / 60 s).
- Logged: open and close with view name, machine and byte counts. Never the session id or any bytes.

### Protocol (view ⇄ agent, passed through unmodified)

- Binary frames: raw terminal bytes, both ways.
- Text frames: one JSON object each, `t` names it.
  - view → agent `{"t":"start","session":"<id>","cols":N,"rows":N,"term":"xterm-256color"}`: exactly once, first.
    A spare sends it when it is handed a session. Optional fields, left out when the view has nothing to say:
    `"colorterm":"truecolor"` (the view's `COLORTERM` says 24-bit colour), and `"term_program"` and
    `"term_program_version"` (the view's `TERM_PROGRAM` and `TERM_PROGRAM_VERSION`, when plain). An agent ignores
    fields it does not know.
  - view → agent `{"t":"size","cols":N,"rows":N}`.
  - agent → view `{"t":"exit","code":N}`, then close: the session's `claude attach` ended.
  - agent → view `{"t":"error","message":"…"}`, then close: refused or failed to start (unknown session, attach off).
- Unknown `t` is ignored either way (room to grow).
- `proto::PROTOCOL_VERSION` unchanged: the routes and command are additive.

### Agent

- Capability `attach`; `[attach] enabled = true` in `agent.toml` (default on) turns it off per machine.
- `Command::OpenAttach { id }`: take a place (at most 32 attaches at once), dial `/fleet/v1/attach/{id}/agent`,
  answer ok, and run the attach in its own task.
- Waits for `start` (an idle spare is closed after 30 minutes). Then resolves the session id itself, from its last
  good listing (falling back to one fresh listing): job id, folder and profile. The job id must pass
  `valid_job_id`. The child is that profile's own Claude Code command (`ProfileCli.cli`: argv and env, with its
  `CLAUDE_CONFIG_DIR`) plus `attach <job>`, run with no shell, in the session's folder (home when the folder is
  gone), in a new PTY of the given size, in its own session with the PTY as its controlling terminal.
- `TERM` comes from `start` when it is plain (`[A-Za-z0-9._+-]`, ≤ 64), else `xterm-256color`. `COLORTERM=truecolor`
  is set when the view's own `COLORTERM` says so. `TERM_PROGRAM` and `TERM_PROGRAM_VERSION` come from `start` when
  plain (same rule; the version only with a name) and are removed otherwise: Claude Code enables the kitty keyboard
  flags and modifyOtherKeys, which tell Shift+Enter from Enter, only for a terminal it knows by `TERM_PROGRAM`.
  Nothing else from the view reaches the environment.
- Output: each read of the PTY (up to 16 KiB) goes out as one binary frame at once. Input: binary frames are
  written to the PTY in order.
- Link lost (websocket closed or silent for 15 s): the child is hung up (`SIGHUP`, then killed after 2 s), as sshd
  does. The session itself runs on in Claude Code's background service; only this attach client ends.
- Agent restart or self-update ends its attach tasks the same way. The view reconnects (below).

### View

- `attach_session`: a remote session opens over the relay when its machine reports `attach`; else over ssh as
  today (when it has an ssh target). Local sessions as today.
- Helper `pooltime view attach-pty` (hidden):
  - Reads `view.toml` for server, trust and token; nothing secret on its command line.
  - `--session S`: POST grant, dial the view websocket, send `start` (size from its tty, `TERM` from its env).
  - `--spare`: grant and dial first, then (raw, no echo) read one line from stdin, the session id, and send
    `start`. A line with anything but a plain id ends it.
  - Keys: whatever stdin has, one binary frame per read, no batching delay. SIGWINCH sends `size`.
  - Output: binary frames to stdout as they come.
  - `exit` → exits with that code. `error` → prints the message as its last line and exits 1 (the relay shows it as
    `End::Exited`).
  - Link lost before `exit`: reconnects with a fresh grant and `start` (back off 0.2, 0.5, 1, 2, 4… s, give up after
    60 s, printing why). Keys typed while disconnected are dropped, never replayed into a session. The new
    `claude attach` redraws the screen. A leave key the relay keeps resending still takes it out.
- Spares: one per machine that reports `attach` (keyed by machine and server), `attach-pty --spare` in a PTY, with
  the same retry and sleep rules as ssh spares. `Spare::start` hands it `"<session id>\n"` (ssh spares still get
  `"<cwd>\n<job>\n"`). `warm_ssh` and the ssh mux are only used for ssh machines.
- The helper is the running binary (`std::env::current_exe`).

### Safety

- What a view can do grows from "send prompts and replies" (Dispatch, Reply) to "drive `claude attach`", which
  includes `!` shell commands and answering permission prompts, as the agent's user. This is the same trust ssh
  gave, now through the view token. It needs a joined view's token; `[attach] enabled = false` turns it off per
  machine.
- The view names a session; the agent picks the command, profile and folder from its own state. No shell anywhere.
- Ids and frames are checked on both ends; frames are limited to 1 MiB as for tunnels.
- Token only from `view.toml`. No bytes, session ids or tokens in logs.

## Testing

- Unit: grant/claim per kind and limits; nodelay on accepted sockets; frame encode/decode; `start` validation;
  session resolution (unknown, duplicate, bad job id); helper reconnect schedule; spare handoff bytes.
- Integration (no network beyond loopback): an in-process fleet server, an agent with a fake Claude Code
  (`attach` prints its argv, cwd, `TERM` and size, echoes input, exits on `q`), and the helper in a PTY: open, type,
  resize, exit code, error, link loss with reconnect, spare.
- Latency: a loopback test asserting a keystroke echo through server and agent stays well under 10 ms (median of
  many), guarding against Nagle or batching regressions.
- End-to-end before rollout (manual, this machine, scratch HOMEs, live fleet untouched): a private fleet server, an
  agent and a view; attach to a real `claude attach` session; check typing, resize, Ctrl+], `←` leave, agent
  restart and server restart mid-session; measure echo and open times against ssh.

## Left to the builder

Module layout, the exact retry constants, and how the shared PTY code is split out of relay.rs.
