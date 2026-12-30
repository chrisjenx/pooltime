---
name: move-local
description: Move this session to a local pooltime fleet machine (the one tagged local, usually the laptop). Typed by the user as /pooltime:move-local.
disable-model-invocation: true
---

Move this Claude Code session to a local pooltime fleet machine.

This session's id is `${CLAUDE_SESSION_ID}`.

1. Call the pooltime-fleet tool `fleet_move` with `to` set to `@local` and `session` set to
   `${CLAUDE_SESSION_ID}`.
2. If it answers that the move started, say in one line where you are with your work, then end
   your turn: the move happens when this turn ends, and you carry on on the other machine as
   the same session. If it can't move, say why in a line and don't retry.
