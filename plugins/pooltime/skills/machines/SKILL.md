---
name: machines
description: List the pooltime fleet machines serving this Claude Code profile, with their role, load and whether they take new sessions.
disable-model-invocation: true
---

Call the pooltime-fleet tool `fleet_machines` and show its answer as a short table: machine,
location tag if it says one, load, sessions, and whether it takes new sessions. Mark the machine
this session runs on. Nothing else.
