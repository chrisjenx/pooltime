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
- It moves with the session and outlasts a server restart, without a second push.

### Raising it

- **Tool** `fleet_needs_you { session, what, blocked, settled }` on the `pooltime-fleet` MCP.
  `what` is one line that starts with a verb ("Plug in your iPhone").
- **Shell check.** `fan` in a job's `state.json` lists its shells with id, command (cut short) and
  start; one without `doneAt` runs. The machine's agent takes shells older than 10 minutes and
  asks a small model once per shell: does this wait for something only the owner can do, and what?
  It reads the full command and description from the transcript, the script the command runs, and
  the session's latest words. In doubt the answer is no. Commands are redacted as peeks are.
- **Rules.** The fleet rules tell agents to flag anything only the owner can do at once, before
  they start waiting, to settle it after, and never to leave it in a status line. Being told to
  "just do it when it's plugged in" is no reason not to flag it.

### Telling the owner

- A new flag pushes once, under the quiet rules in `docs/push.md`.
- While the session has other work there are no reminders. Once it is blocked (it said so, or
  nothing else runs) the usual reminders start.
- `PushNotification` calls go out as one push with the call's message, and raise no flag. How they
  are caught (a plugin `PostToolUse` hook, or the transcript) is settled by a trial first.
- Lock screen text: `what` and the message show only with `include_names`; otherwise the generic
  "A session needs you".

### Showing it

    RV:ios-app   needs you: plug in your iPhone · 2h   (still working)

Listed under Needs input, with a dismiss action. Older views and apps ignore the field.

## Builder's calls

- 10 minutes, one model run per shell, and "in doubt, no" are mine; the first two become settings
  only if they prove wrong.
- The shell check does not depend on the Assistant or its level: it only informs.

## Testing

- Flags: raise, replace, settle, dismiss, restart, move, automated sessions.
- Push: once while working, reminders once blocked, held while the owner is at a view.
- Shell check on real commands: the phone poll and `mocks.py wait` flag; `gh run view` loops, `ssh -N`
  tunnels, builds and dev servers do not.
