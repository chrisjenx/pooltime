---
name: show-app
description: Install and launch this project's Android app in another pooltime fleet machine's emulator.
argument-hint: "[machine]"
disable-model-invocation: true
---

Show this project's Android app on another fleet machine. The machine: `$ARGUMENTS` (empty means
ask).

1. If no machine was given, call the pooltime-fleet tool `fleet_machines`, show the machines and
   ask which one should show the app; stop until the user answers.
2. Find the app's debug `.apk` in this session's repo or worktree (for Gradle,
   `**/build/outputs/apk/debug/*.apk`). If there is none, or it is older than the latest source
   change, build it first (`./gradlew assembleDebug`, or this project's own build command).
3. Call the pooltime-fleet tool `fleet_show_app` with `machine` and `artifact` (the `.apk`'s
   absolute path). If it answers `in progress (<id>)`, call `fleet_action_status` with the id
   until it is done or failed.
4. Say in one line what runs where (or why it could not).
