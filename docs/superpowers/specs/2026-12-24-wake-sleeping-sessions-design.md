# Waking sleeping sessions with SendMessage

Status: the owner chose the direction on 2026-12-24 ("ideally if ListAgents matches what we see in
pooltime view ... then it can message them to wake them ... less tooling for agents to know is
best. would need to test if this works first"). The test passed (below).

## Intent

Claude Code stops an idle background session after about an hour. It then drops out of
`ListAgents`, and `SendMessage` can't reach it. A watcher that waits for a person's answer finds the
session it belongs to gone, and starts a new one that has lost the conversation.

A session should see every session of its profile that `pooltime view` lists, asleep or not, on any
machine, and wake a sleeping one just by messaging it. No new tool, no SSH.

## Goals

- `ListAgents` shows sleeping background sessions, on this machine and the others, by name.
- `SendMessage` to one restarts it with its conversation, then delivers the message as one from
  another session (never as the user's words). Its reply comes back as usual.
- Removed sessions are not listed.
- The fleet tools' instructions and the fleet rule say so in a sentence.

## Non-goals

- New MCP tools (the fallback if the test had failed).
- Waking a session on a machine that is offline, or across profiles.
- Terminal sessions (`claude` in a shell): they have no job to restart.

## Approaches

| | How | Trade-off |
|-|-----|-----------|
| **Stand-ins for sleeping sessions (picked)** | The stand-ins that make remote sessions visible also stand for sleeping ones, on every machine, the session's own included | Nothing new for Claude to know; one small process (~10 MB) per sleeping session per machine; rests on Claude Code internals already relied on |
| Fleet tools | `fleet_sessions` and `fleet_wake` | Sturdier, but a second way to message that every agent must know about |

## Verified (Claude Code 2.1.358, sandbox config dir, 2026-12-24)

1. A stand-in for a stopped job of the same config dir is listed and takes `SendMessage`.
2. When its entry has the job's own `jobId` or `sessionId`, it is taken for the job's session.
   With the `jobId`, `claude agents` shows its pid on the job and `claude respawn` kills it; with
   the `sessionId`, `respawn` refuses ("already open in another running Claude session"). With ids
   of its own, neither happens.
3. `claude respawn` on a stopped job, then the unchanged message line written to the new process's
   socket: delivered 0.4 s after the send. The session had its conversation, saw the message as
   `origin.kind: "peer"` and answered the sender.
4. A `status` of `asleep` is listed with no state (`bg · started 1h ago`) and is messageable.

## Design

- **Export.** With each report, the agent also exports the background sessions of its listing that
  have no process, as peers with status `asleep`: same `PeerEntry`, so servers and agents of any
  version pass them on. The id is the one the session runs under (`resumeSessionId`, else
  `sessionId`), as its live entry had, so a stand-in keeps its key and name when a session falls
  asleep or wakes. A session being moved is left out.
- **Stand-ins.** Other machines need no change to show them. The session's own machine makes one
  too, with ids derived from the session's (fact 2), marked with this machine. It goes as soon as
  the session has a live entry. The cap stays 64 per profile, sessions with a process first. It
  works with the fleet server unreachable.
- **Delivery.** One path for both: look for the live session; if there is none, wake it (under the
  session's lock; refused while a move has it stopped; not when the background service has it
  running or a restart is under way), then wait for its live entry and write the line. A message
  from this machine keeps its sender's address; one from another machine is rewritten to the
  sender's stand-in as today. Two messages at once restart it once.
- **Until it has the message.** From before its start until the line is written, the session counts
  as restarting, and then as just replied to: no automatic removal, respawn or model change gets
  in between, and a move waits until the message is in. It stays listed meanwhile.
- **Slow starts.** A message from another machine gives the start 45 seconds, its turn behind other
  messages included (the server waits 75 for the answer), and then counts as "not running", which
  the sender's machine retries. One from the same machine waits up to 150 seconds. A session that
  something else is starting (a reply, a respawn, a rewind) is waited for the same way.
- **Names.** A sleeping session never changes a live one's name: when they share one, only the
  sleeping one shows its machine. Two sleeping ones that still look the same are told apart by the
  `[ref]` Claude Code adds.
- **At the cap.** A live session, or a sender that needs a stand-in, takes a sleeping one's place at
  once.
- **pooltime's own notices** never wake a session.
- **Failure.** The sender gets the usual notice saying the session did not start and why.
  `claude respawn` answers before the session is up, so a job that turns `failed` after it was
  asked for counts too, with the reason Claude Code gives.
- **Just started.** A new or restarted session is listed for a moment before its process is: it
  counts as asleep only 15 seconds after it started.
- **Words.** `fleet_start`'s server instructions, the fleet rule and `docs/fleet.md`.

## Checked end to end

Two peer managers as two machines, with the real `pooltime agent peer` and Claude Code 2.1.358 in
sandbox profiles: a session told only to use `ListAgents` and `SendMessage` woke a sleeping session
on its own machine and one on the other, and got both their answers. The server's route was not in
the loop (its tests cover it; it passes `asleep` on as any other status).

## Afterwards

A watcher whose instructions replace sleeping sessions, or look for them over SSH, can message them
instead.
