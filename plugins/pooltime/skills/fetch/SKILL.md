---
name: fetch
description: Copy a file from another pooltime fleet machine into this session's folder.
argument-hint: "<machine> <absolute path there>"
disable-model-invocation: true
---

Copy a file from another fleet machine to here. The request: `$ARGUMENTS`

1. The first word is the machine (see the pooltime-fleet tool `fleet_machines`), the rest the
   file's absolute path on it. If either is missing, ask for it and stop.
2. Call the pooltime-fleet tool `fleet_fetch` with that `machine` and `path`, and `to` set to
   this session's working directory (absolute).
3. If it answers `in progress (<id>)`, call `fleet_action_status` with the id until it is done
   or failed. Then say where the file landed (or why it could not be copied) in one line.
