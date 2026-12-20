---
name: show-app
description: Install and launch this project's Android or iOS app in another pooltime fleet machine's emulator or iOS Simulator.
argument-hint: "[machine]"
disable-model-invocation: true
---

Show this project's Android or iOS app on another fleet machine. The machine: `$ARGUMENTS`
(empty means ask).

1. If no machine was given, call the pooltime-fleet tool `fleet_machines`, show the machines and
   ask which one should show the app; stop until the user answers.
2. Find the app in this session's repo or worktree. If there is none, or it is older than the
   latest source change, build it first, inside the repo or worktree (this project's own build
   command if it has one):
   - Android: the debug `.apk` (for Gradle, `**/build/outputs/apk/debug/*.apk`;
     `./gradlew assembleDebug`).
   - iOS (or when the user said "iOS simulator"): the `.app` built for the simulator, for example
     `xcodebuild -scheme <scheme> -sdk iphonesimulator -configuration Debug -derivedDataPath build`,
     then `build/Build/Products/Debug-iphonesimulator/<App>.app`. A device build is refused.
3. Call the pooltime-fleet tool `fleet_show_app` with `machine` and `artifact` (the `.apk`'s, or
   the `.app` folder's, absolute path). If it answers `in progress (<id>)`, call `fleet_action_status` with the id
   until it is done or failed.
4. Say in one line what runs where (or why it could not).
