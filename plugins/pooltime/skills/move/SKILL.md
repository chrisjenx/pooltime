---
name: move
description: Move this session to another pooltime fleet machine, with its conversation, uncommitted work, ignored notes and schedules. Use when the user asks to move this session (or "you") to another machine, @remote or @local.
argument-hint: "[machine | @remote | @local]"
---

Move this Claude Code session to another pooltime fleet machine.

This session's id is `${CLAUDE_SESSION_ID}`. Where to: `$ARGUMENTS` (empty means ask).

1. If no destination was given, or it is not a machine name from `fleet_machines`, `@remote` or
   `@local`, call the pooltime-fleet tool `fleet_machines` and ask the user with the
   AskUserQuestion tool (a picker, so they don't have to type a name). Offer `@remote` and
   `@local` first, each only if a machine with that location can take this session, then fill
   the remaining slots with the least loaded machines that can (name as the label, location and
   load as the description), 4 options in total. With fewer than 2 options, ask in plain text
   instead. If they pick "Other", pass what they typed as `to`. Stop there until they answer.
2. Call the pooltime-fleet tool `fleet_move` with `to` set to the destination and `session` set
   to `${CLAUDE_SESSION_ID}`.
3. It answers once the machines have checked the move (a minute and a half at most). If it answers that
   the move started, say in one line where you are with your work, then end your turn: the move happens when this turn ends, and you carry on on the other machine as
   the same session. If it can't move, say why in a line and don't retry.

If the user only asks whether this session could move (not to move it), and the `fleet_move`
tool lists a `check` parameter, call it with `check: true`: it only checks, moves nothing, and
answers what the machines found. Pass that on and carry on with your turn. If the tool has no
`check` parameter, say the fleet server is too old to check a move; never call `fleet_move`
without it for this, since that would move the session.
