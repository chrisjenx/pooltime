---
name: move-remote
description: Move this session to a remote pooltime fleet machine (the fleet picks the least loaded one tagged remote). Typed by the user as /pooltime:move-remote.
disable-model-invocation: true
---

Move this Claude Code session to a remote pooltime fleet machine.

This session's id is `${CLAUDE_SESSION_ID}`.

1. Call the pooltime-fleet tool `fleet_move` with `to` set to `@remote` and `session` set to
   `${CLAUDE_SESSION_ID}`.
2. If it answers that the move started, say in one line where you are with your work, then end
   your turn: the move happens when this turn ends, and you carry on on the other machine as
   the same session. If it can't move, say why in a line and don't retry.
