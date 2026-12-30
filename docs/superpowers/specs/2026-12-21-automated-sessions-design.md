# Automated sessions: one folded group, removed when done

Status: approved by the owner, 2026-12-21.

## Why

A scheduled watcher session polls outside sources (a chat channel, a feedback inbox) and starts a
worker session per item. The workers fill Needs input, Working and Completed, although their
questions are asked and answered in those outside sources, not in the session. Finished ones stay
listed whenever the watcher misses them.

**Goals:** automated sessions never appear among the owner's own; finished ones go by themselves.
**Non-goals:** where sessions are placed (handled separately); any change to the owner's own sessions.
**Must not happen:** a session of the owner's removed or hidden without being tagged; unpushed work lost.

## Owner's decisions (2026-12-21)

- One folded Automated group. A session waiting for input stays in it: its answer comes from elsewhere.
- Finished automated sessions are removed after 30 quiet minutes. This replaces, for automated
  sessions only, decision 3 of `2026-12-19-fleet-cleanup-design.md` ("never an automatic `claude rm`").

## Approaches

1. **Tag kept by the fleet server (chosen).** Keyed by session id, which survives a move, so moves need
   no change. The server already has the state, PRs, pin and finish time that removal needs.
2. **Tag kept by each machine's agent.** Works with the server down, but moves must carry it and every
   agent must be updated first.
3. **Guess from names or from who started it.** No tagging, but Claude Code records no parent for a
   `claude --bg` session, and a wrong guess would remove one of the owner's sessions.

## Design

**Tag.** Stored in the fleet server's database, sent to views as `SessionInfo.automated`. Set by:
- `fleet_start` with `automated: true`, or with `started_by: <session id>` naming a tagged session.
- a new tool, `fleet_tag`, on any session in the profile, itself included. It takes a session id, job id
  or exact name, and waits briefly for a session just started with `claude --bg` to be listed.
- the owner, with an action on the row in the terminal view and the app, which also untags.

**Telling agents.** The fleet rules pooltime writes for every session, and the tools' descriptions, say: a
session that runs on a schedule and starts sessions nobody asked for by hand tags itself and them. Nothing
is guessed: an untagged session is the owner's. One the owner untagged can't be tagged again by a session.

**Group.** Automated is the last group before Offline, folded at first, in the state and folder views and
the app. Its header counts what is inside: `Automated 9 · 2 waiting · 5 working · 2 completed`. The
top-line counts leave these sessions out and add `9 automated`. A search still finds them. Pinned and
Offline win over Automated.

**Quiet.** No phone pushes for automated sessions, and the Assistant neither judges them nor counts them
under "need you".

**Removal.** The server sends the existing Remove command when a tagged session is done or stopped, has
been finished for 30 minutes, and has no open PR, pending background work, schedule, pin, move or hold.
The 30 minutes count from when nothing kept it any more, so a late tag or a cleared hold never removes a
session at once. The machine checks again first: a message or restart on its way keeps it.
A session that has had a repeating schedule while tagged (the watcher) is never removed, even once the
schedule is gone: a dead watcher should be seen, not vanish. Failed sessions stay too, so a failure is
not hidden. `claude rm` refuses when commits are on no remote; the
session then stays, with the reason on its row. Each removal is logged.

**Hold.** Claude Code can report a session `done` when it ended its turn to wait for an outside answer.
`fleet_tag` therefore takes `waiting_on: "<where>"`, which blocks removal and shows on the row until the
session clears it.

**The watcher's playbook** (outside this repo): the watcher tags itself and each worker it starts; a worker
sets the hold when it asks a question and clears it when answered. The watcher's own cleanup stays.

## Known limits

- A worker that asks outside and forgets the hold can be removed after 30 minutes if Claude Code calls it
  done. The item itself is untouched and the watcher starts a new worker on the next reply.
- An app or view older than this shows automated sessions in the usual groups.

## Left to the builder

Key binding, exact wording, storage layout. Tests: grouping and counts in both clients, tag inheritance,
each condition that blocks removal, untagged sessions never removed, no push for tagged sessions.
