# Needs you: flags from sessions that keep working

Status: approved 2026-12-24 (owner picked "build it, push once" and added the shell check).

## Intent

A session can need the owner while it still works. On 2026-12-24 an iOS session polled for the
owner's phone from a background shell for about 7 h 25 min, beside other work. It mentioned the
phone only at the end of status messages. pooltime knows "needs input" only as a stopped session
or an open dialog, and the Assistant also looks for questions, so nothing was listed or pushed.
Owner: "a script waiting for me to do something should flag as needs me (plug phone in, add key
etc)".

A second case was live the same day: `mocks.py wait <name>`, which blocks until the owner sends
feedback on a mock, showed as "waiting on 1 background shell".

## Goals

- An agent can say what it needs from the owner, keep working, and say when it is settled.
- A background shell that waits on the owner raises the same flag without the agent's help.
- `PushNotification` reaches the owner's phone. Today it answers "Mobile push not sent (Remote
  Control inactive)" and pooltime ignores the call.
- Flags show under Needs input in the view and the app, and in the Assistant.

## Non-goals and anti-goals

- Not a buzz for progress, or for waits on CI, a deploy, a timer, another session or a third party.
- No new notification category: a flag is "Needs you" and follows that setting.
- Automated sessions still never notify.

## Approaches

1. **`PushNotification` only.** No new tool, but it can't say "settled", so flags would go stale.
2. **The Assistant guesses from the transcript.** Needs nothing from agents, but it is a guess, and
   the only signal was a status line.
3. **An explicit flag, plus a check of the shells (picked).** The flag is exact and can be settled;
   the check covers agents that forget. `PushNotification` is delivered as one-off news.

## Design

### The flag

Kept by the server per session id in `fleet.db`, like the automated tag, and listed on the session:

`needs_you: { what, blocked, source: "agent" | "shell", shell_id?, since }`

- One per source and session: a newer one from the same source replaces it. The agent's shows first.
- It ends when the agent settles it, its shell ends, the owner dismisses it, or the session is
  removed. A dismissed shell flag does not come back for that shell.
- A shell's flag that shows stays up to 2 minutes after its shell ended: polls are often given a time
  limit and started again, and the same command started within that time is the same wait. Without
  this each restart would push again. Meanwhile it pushes nothing, keeps no "finished" back, and one
  that did not show does not come up.
- A shell's flag behind the agent's often says the same in other words, but may be another wait. When the
  agent's is settled, replaced or dismissed, one that runs is listed as soon as no other covers it, and
  pushed 2 minutes later if the shell still runs then and the owner was not told of it before. So is one
  that has just ended, if it is started again: a poll's end often wakes the turn that settles the flag.
  Only the owner's dismissal takes an ended one along. In the same words it is the same wait: told of,
  or dismissed, with the agent's.
- It moves with the session and outlasts a server restart, without a second push. Which flags the owner
  was told of is kept too, so one not pushed yet goes after the restart.

### Raising it

- **Tool** `fleet_needs_you { session, what, blocked, settled }` on the `pooltime-fleet` MCP.
  `what` is one line that starts with a verb ("Plug in your iPhone").
- **Shell check.** `fan` in a job's `state.json` lists its shells with id, command (cut short) and
  start; one without `doneAt` runs. The machine's agent takes shells older than 10 minutes and
  asks a small model once per shell: does this wait for something only the owner can do, and what?
  It reads the full command and description from the transcript, the script the command runs, and
  the session's latest words. In doubt the answer is no. Commands and scripts are redacted as peeks
  are, and values given to key-like names are masked too. Only scripts in the session's folders are
  read, never key, settings or hidden files.
- **Rules.** The fleet rules tell agents to flag anything only the owner can do at once, before
  they start waiting, to settle it after, and never to leave it in a status line. Being told to
  "just do it when it's plugged in" is no reason not to flag it.

### Telling the owner

- A new flag pushes once, under the quiet rules in `docs/push.md`.
- While the session has other work there are no reminders. Once it is blocked (it said so, nothing
  runs, or only a shell does: for a shell's flag, only shells that wait on the owner) the usual
  reminders start. Their clock and their count (three) are the flag's: they go on when the session
  works in between, but none is sent then. Those missed meanwhile are one, and the next follows an
  interval after it.
- A flag is delayed by `min_interval`, a device's limit or a failed send, never lost to one. A session
  with a flag up pushes no "finished", unless it is of a shell that has ended.
- `PushNotification` calls go out as one push with the call's message, and raise no flag. A plugin
  `PostToolUse` hook catches them, only in sessions the fleet lists (not `claude -p` or a terminal's).
- News takes the place of the session's notification, and a finish within 10 minutes is left out
  where the phone still shows it. News held while the owner is at a view goes when they leave
  (it was dropped once they used a view after it came, until #411).
- Lock screen text: `what` and the message show only with `include_names`; otherwise the generic
  "A session needs you" and "A session has news for you".

### Showing it

    Needs input
    ✶ device tests   Plug in your iPhone · still working          laptop   2h

Listed under Needs input. The header says "needs you", so the row doesn't (a pinned row, outside that
group, does); the age is the flag's, in the age column. `opt+d` dismisses, with 5 seconds to take it
back; the phone has Dismiss and Undo. The Assistant's pages list flags as to-dos. Older views and apps
ignore the field.

## Builder's calls

- 10 minutes, one model run per shell, and "in doubt, no" are mine; the first two become settings
  only if they prove wrong.
- The shell check does not depend on the Assistant or its level: it only informs.

## Testing

- Flags: raise, replace, settle, dismiss, restart, move, automated sessions.
- Push: once while working, reminders once blocked, held while the owner is at a view.
- Shell check on real commands: the phone poll and `mocks.py wait` flag; `gh run view` loops, `ssh -N`
  tunnels, builds and dev servers do not.
