---
name: start
description: Start a new Claude Code session on a pooltime fleet machine, in this project, doing a task.
argument-hint: "[machine | @remote | @local] <what it should do>"
disable-model-invocation: true
---

Start a new session on the pooltime fleet. The request: `$ARGUMENTS`

1. If the request's first word is a machine name from `fleet_machines`, `@remote` or `@local`,
   that is where it runs; the rest is the task. Otherwise the whole request is the task and it
   starts where the user's setting says (a remote machine unless they changed it). If there is no task, ask what the new session should do and
   stop.
2. The project is this session's repo, as `owner/repo` from `git remote get-url origin` (with a
   subfolder after it, `owner/repo/sub`, when this session works in one). Outside a repo, start
   it with `folder: true` instead.
3. Call the pooltime-fleet tool `fleet_start` with that `project` (or `folder`), the task as
   `prompt` (written out so it stands on its own: the new session sees nothing of this
   conversation), a short `name`, `model` and `effort` (both, as the tool says which), and `machine`
   when one was given.
4. Say in one line where it started and the name it shows under in ListAgents.
