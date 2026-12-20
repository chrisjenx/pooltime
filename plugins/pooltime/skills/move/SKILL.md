---
name: move
description: Move this session to another pooltime fleet machine, with its conversation, uncommitted work, ignored notes and schedules. Use when the user asks to move this session (or "you") to another machine, @remote or @local.
argument-hint: "[machine | @remote | @local]"
---

Move this Claude Code session to another pooltime fleet machine.

This session's id is `${CLAUDE_SESSION_ID}`. Where to: `$ARGUMENTS` (empty means ask).

1. If no destination was given, call the pooltime-fleet tool `fleet_machines`, then ask the user
   with the AskUserQuestion tool (a picker, so they don't have to type a name): one option per
   machine that could take this session (its name, with its location and load as the
   description), plus `@remote` and `@local` when such machines exist; at most 4 options, the
   least loaded first. A typed destination that matches no machine (and isn't `@remote` or
   `@local`) gets the same picker. Stop there until they answer.
2. Call the pooltime-fleet tool `fleet_move` with `to` set to the destination and `session` set
   to `${CLAUDE_SESSION_ID}`.
3. If it answers that the move started, say in one line where you are with your work, then end
   your turn: the move happens when this turn ends, and you carry on on the other machine as
   the same session. If it can't move, say why in a line and don't retry.
