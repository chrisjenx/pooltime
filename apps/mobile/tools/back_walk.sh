#!/bin/bash
# Usage: start a throwaway server with tools/fake_agent.py (see its header), join the app on a
# phone-sized emulator, then `S=emulator-5560 tools/back_walk.sh`. Coordinates are for a
# 1080x2424 display (Pixel 9 Pro Fold folded); the app logs its visible stack ("nav: ...").
# Back walk on the folded (phone-size) display. Checks the nav stack the app logs after each step.
S=${S:-emulator-5560}
back() { adb -s $S shell input keyevent 4; sleep 1.5; }
tap() { adb -s $S shell input tap $1 $2; sleep 2; }
nav() { adb -s $S logcat -d -s pooltime:D | grep "nav:" | tail -1 | sed 's/.*nav: //'; }
ime() { adb -s $S shell dumpsys input_method | grep -q "mInputShown=true" && echo up || echo down; }
# Back with the keyboard up must only close the keyboard.
kb() { if [ "$(ime)" = up ]; then before="$(nav)"; back; [ "$(nav)" = "$before" ] && [ "$(ime)" = down ] && echo "ok   keyboard closed first, still $before" || echo "FAIL keyboard: back left $before"; fi; }
top() { adb -s $S shell dumpsys activity activities | grep -m1 topResumedActivity | grep -q pooltime && echo app || echo OUT; }
expect() { got="$(nav)"; app=$(top); if [ "$got" = "$1" ] && [ "$app" = "${2:-app}" ]; then echo "ok   $3: $got"; else echo "FAIL $3: got '$got' ($app), want '$1' (${2:-app})"; fi; }
adb -s $S logcat -c
adb -s $S shell am start -n dev.pooltime.app/.MainActivity >/dev/null; sleep 6
tap 538 2300; expect "Sessions > Chats" app "Chat tab"
back; expect "Sessions" app "back from Chat root -> Sessions"
tap 905 2300; expect "Sessions > Pool" app "Pool tab"
back; expect "Sessions" app "back from Pool -> Sessions"
tap 1010 230; expect "Sessions > Settings" app "Settings"
back; expect "Sessions" app "back from Settings"
tap 860 2060; expect "Sessions > NewSession" app "New session"
kb; back; expect "Sessions" app "back from New session"
adb -s $S shell am start -a android.intent.action.VIEW -d "pooltime://session/e219450f-adf8-5c72-be5a-b0a45dae600c" dev.pooltime.app >/dev/null; sleep 3
expect "Sessions > Session" app "deep link opens session over the list"
back; expect "Sessions" app "back from deep-linked session -> list"
tap 538 2300; tap 860 2060; expect "Sessions > Chats > Chat" app "new chat"
kb; back; expect "Sessions > Chats" app "back from chat -> chat list"
adb -s $S shell input tap 300 500; sleep 2; expect "Sessions > Chats > Chat" app "reopen the chat"
kb; back; tap 905 2300; expect "Sessions > Pool" app "switch to Pool from the chat list"
tap 538 2300; expect "Sessions > Chats" app "Chat tab keeps its stack"
back; expect "Sessions" app "-> Sessions"
link() { adb -s $S shell am start -a android.intent.action.VIEW -d "pooltime://session/e219450f-adf8-5c72-be5a-b0a45dae600c" dev.pooltime.app >/dev/null 2>&1; sleep 3; }
link; adb -s $S shell input swipe 1 1300 700 1300 250; sleep 2; expect "Sessions" app "edge-swipe (predictive) back from a session"
link; tap 66 230; expect "Sessions" app "top bar back arrow"
link; tap 1010 230; back; expect "Sessions > Session" app "back closes the actions menu first"
back; expect "Sessions" app "then leaves the session"
link; tap 900 230; sleep 1; back; expect "Sessions > Session" app "back closes the details sheet first"
back; expect "Sessions" app "then leaves the session"
tap 538 2300; tap 1010 230; kb; back; expect "Sessions > Chats" app "back closes the chat search first"
back; expect "Sessions" app "then leaves the chat list"
adb -s $S shell am start -a android.intent.action.SEND -t text/plain --es android.intent.extra.TEXT "https://example.com/a" -n dev.pooltime.app/.MainActivity >/dev/null 2>&1; sleep 3
back; expect "Sessions" app "back closes the share chooser, nothing opened"
tap 890 230; kb; back; expect "Sessions" app "back closes the search first (still on Sessions)"
back; sleep 1; expect "Sessions" OUT "back at the start exits"
