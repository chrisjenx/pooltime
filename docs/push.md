# Push notifications with your own Firebase project

The phone app can be told "a session needs your input" (or that one needs you to do something, has
news for you, or finished) while it is closed. Your fleet server sends these pushes through **Firebase Cloud Messaging (FCM)** with **your
own** Firebase project: there are no shared keys and no pooltime relay. Without this setup
everything else works; the app then notices waiting sessions only while it is open.

What you end up with:

| Piece | Where it lives | Secret? |
|---|---|---|
| Firebase project | your Google account | |
| Android app config `google-services.json` | `apps/mobile/androidApp/` when you build the app (git-ignored), or its identifiers in the server config | no (public client identifiers) |
| iOS app config `GoogleService-Info.plist` | `apps/mobile/iosApp/iosApp/` (git-ignored) | no |
| APNs key (`.p8`) | uploaded to Firebase only | yes: keep it out of git |
| Service account JSON | on the fleet server, referenced by path in `config.toml` | **yes**: mode 0600, never commit or paste it |

Server reference (keys, routes, behaviour): [fleet.md, Push notifications](fleet.md#push-notifications).

## 1. Create the Firebase project

1. Open <https://console.firebase.google.com>, **Add project**, any name (for example
   `pooltime-<you>`). Google Analytics is not needed; turn it off.
2. In the project, **Build > Cloud Messaging** needs nothing to enable: the FCM HTTP v1 API is on for
   new projects. (If you reuse an old project, enable "Firebase Cloud Messaging API" in the Google
   Cloud console under APIs & Services.)

## 2. Android

1. **Project settings > General > Your apps > Add app > Android**. Package name:
   `dev.pooltime.app` (the app's id; change both if you build under your own id). Nickname: anything.
   No SHA-1 is needed for messaging.
2. Download **`google-services.json`**. Either:
   - **build the app with it**: put it at `apps/mobile/androidApp/google-services.json` (git-ignored)
     and run `./gradlew :androidApp:installDebug`. The Google services Gradle plugin is applied only
     when this file exists, so builds without it keep working; or
   - **keep one APK for any server**: leave the file out and copy four values from it into the
     server config instead (step 5): `client[0].client_info.mobilesdk_app_id` → `app_id`,
     `client[0].api_key[0].current_key` → `api_key`, `project_info.project_id` → `project_id`,
     `project_info.project_number` → `sender_id`. The app reads them from `GET /fleet/v1/push` and
     starts Firebase itself.
3. On Android 13 and later the app asks for the notification permission when notifications are on
   in its Settings.

## 3. iOS

iOS pushes need an Apple Developer account (paid), because FCM delivers through Apple's APNs.

1. **APNs key**: at <https://developer.apple.com/account/resources/authkeys/list> create a key with
   **Apple Push Notifications service (APNs)** enabled. Download the `.p8` (only once) and note the
   **Key ID** and your **Team ID**.
2. In Firebase: **Project settings > General > Add app > Apple**, bundle id `dev.pooltime.app` (or
   your own). Download **`GoogleService-Info.plist`** and put it in `apps/mobile/iosApp/iosApp/`
   (git-ignored).
3. **Project settings > Cloud Messaging > Apple app configuration > APNs Authentication Key >
   Upload**: the `.p8`, Key ID and Team ID.
4. Generate the Xcode project with Firebase (the committed project has none, so CI and other
   builders need no Firebase):

   ```sh
   cd apps/mobile/iosApp
   POOLTIME_FIREBASE=YES xcodegen generate
   open iosApp.xcodeproj
   ```

   This adds the `FirebaseMessaging` Swift package, the **Push Notifications** capability
   (`aps-environment` in `iosApp.entitlements`) and the `remote-notification` background mode.
   In Xcode, **Signing & Capabilities**: pick your team (push needs a real signing identity and a
   real device; the simulator does not get remote pushes), then add `GoogleService-Info.plist` to
   the iosApp target if Xcode did not pick it up. Build and run on your iPhone.
5. Don't commit the regenerated project with Firebase in it: `git checkout iosApp.xcodeproj` (or
   `xcodegen generate` without the variable) puts the default back.

## 4. Service account for the fleet server

1. **Project settings > Service accounts > Firebase Admin SDK > Generate new private key**. This
   downloads a JSON with a private key: it lets anyone send pushes as your project.
2. Put it on the machine that runs the fleet server, readable only by you:

   ```sh
   mv ~/Downloads/pooltime-*-firebase-adminsdk-*.json ~/.pooltime/firebase-service-account.json
   chmod 600 ~/.pooltime/firebase-service-account.json
   ```

## 5. Configure the fleet server

In the fleet server's `config.toml` (`~/.pooltime/config.toml`, or `$POOLTIME_HOME/config.toml`):

```toml
[fleet.push]
enabled = true
service_account = "~/.pooltime/firebase-service-account.json"
events = ["needs_input", "finished"]   # or just ["needs_input"]
include_names = false                  # true: the session's name as the title instead of "pooltime",
                                       # and what it needs, or came to, as the text
min_interval = "60s"
idle_after = "5m"                      # hold pushes while you are at a pooltime view; "0s": never

# Only for the "one APK for any server" option in step 2:
[fleet.push.android]
app_id = "1:123456789012:android:0123456789abcdef"
api_key = "your-firebase-web-api-key"
project_id = "pooltime-you"
sender_id = "123456789012"
```

A list from before that names `held` needs no change: `held` counts as `needs_input`.

Restart the fleet server (`pooltime service restart`, or restart `pooltime server run`). A missing or
broken service account is logged once and the server runs on without pushes.

## 6. Register the phone and test

1. In the app: **Settings > Notifications** on. The line under it says
   "Pushed by your fleet server" once the phone's token is registered (it registers on every start,
   when Firebase rotates the token, and unregisters when you turn notifications off or leave the
   fleet).
2. On the server, with the view's name (the one you gave `add-view`):

   ```sh
   pooltime server push-test phone
   # sent 1
   ```

3. Lock the phone and let a session ask a question: the lock screen shows "A session needs your
   input", or with `include_names` the session's name and [its question](#what-a-push-says); tapping it opens that
   session.
4. **Settings > Notifications** chooses what reaches this phone: Needs you, Finished and
   Reminders (and how often: off, 5, 10, 15, 30 or 60 minutes, at most three per wait). The
   server keeps these with the phone's registration and sends only what it asked for. "Sound &
   priority…" opens the system settings of the app's notification categories (Needs you,
   Reminders, Finished, System), where each one's importance and sound can be changed.

Troubleshooting:

| Symptom | Fix |
|---|---|
| Settings says "This build has no Firebase configuration" | Android: add `google-services.json` and rebuild, or set `[fleet.push.android]`. iOS: steps 3.2–3.4 |
| Settings says "enable [fleet.push] on the fleet server" | `enabled = true` and a readable `service_account`, then restart the server |
| `push-test` says VIEW has no registered devices | open the app once with notifications on (and allowed by the OS) |
| `push-test`: "dropped 1 unregistered token" | the app was reinstalled or its data cleared; open it again to register a fresh token |
| `push-test` says sent, but nothing shows | the app hides notifications while it is open on screen: put it in the background and test again |
| Nothing arrives on iOS | a real device, signed with your team, the APNs key uploaded in Firebase, notifications allowed |
| Revoked a phone | `pooltime server revoke phone` also drops its push tokens |
| Settings says the server is "too old for remote push" | upgrade pooltime on the fleet server |
| The server log says FCM answered 404 | `project_id` in the service account does not match the Firebase project; no tokens are dropped |
| A burst of sessions waited but fewer pushes came | while FCM asks the server to back off (429/5xx) finishes are dropped, not queued (questions, flags and news wait) |
| `PushNotification` says "Mobile push not sent", and nothing comes | the session needs an up-to-date pooltime plugin, with an up-to-date pooltime on its machine and the server, and the fleet must list it: `claude` in a terminal and `claude -p` runs are not listed |

## Flags and news

Two pushes come from sessions that go on working. Both follow the **Needs you** setting and
`needs_input` in `events`, and neither comes from an automated session.

**A flag** says what only you can do: "Needs you: Plug in your iPhone" (without `include_names`: "A session
needs you"). The session's agent raises it, or a script of its that waits for you does
([fleet.md](fleet.md#sessions-that-need-you-while-they-work)).

- It is pushed once, and after a restart of the fleet server if it had not gone by then. While the session has
  other work there are no reminders.
- Reminders ("Still needs you: Plug in your iPhone", or "A session still needs you") come once the session can
  only wait for you. With its agent's flag that is when it says it is blocked, when its turn is over and nothing
  runs, when one background shell is all that runs (whatever that does), or when it stopped mid-turn and has
  been silent for 90 seconds. With a script's flag it is when nothing runs but scripts that wait for you.
- There are at most three per flag, counted from when it first came to that. If the session works now and then
  (to start its script over, say), the count goes on and one that falls due meanwhile comes after. Several due
  meanwhile are one, and the next comes an interval later. After a question you answered, they count afresh.
- `min_interval`, a device's limit and an FCM backoff delay it and never drop it. A send that fails is
  tried again after a minute, then at longer and longer intervals, up to 15 minutes, while the flag stands.
- A flag that is settled or dismissed takes its notification with it, and one gone before its push went is
  not pushed. If the session also asks a question, that notification stays.
- A session that already waits for you when it raises a flag pushes no second time, once you were told of
  the question.
- An agent and its script often ask for the same thing. In the same words it is one flag. In other words, when
  the agent's flag is settled, replaced or dismissed, that of a script behind it is pushed only if the script
  runs 2 minutes later, also when it had just ended and was started again, and you were not told of it before.
  If you dismissed the agent's, one whose script had ended goes with it for good.
- No "finished" comes from a session while its flag stands. A script's that has ended keeps none back.

**News** is what an agent tells you with Claude Code's `PushNotification` tool: "The build is on the test
phone" (without `include_names`: "A session has news for you"). It raises no flag and gets no reminders. The
view and the open app show it until you have seen it ([in the view](fleet.md#what-a-session-last-told-you), [in the
app](mobile.md#news)), and the phone gets a push only for what you did not see there. The
pooltime plugin hands it over with a hook, and the agent is told that pooltime shows it, as Claude
Code's own answer says "Mobile push not sent" unless Remote Control is on, or "Not sent" when it takes you for
active in the session's terminal, which an open `pooltime view` is to it. Only sessions the fleet lists can
send it.

- It takes the place of the session's notification on the phone, and stays there, also when a question it
  replaced is answered or the session is removed. At most 200 characters are kept.
- It is delayed, never dropped, until each phone has it or you have seen it. While you are at a view it waits, and
  goes once you have been away `idle_after`, unless a view or the app says you saw it.
  `min_interval` and the limits delay it too. A send that fails is tried again, at longer and longer intervals.
  Only what no phone took for a week is forgotten, also while the app's notifications are off: turn them on
  within the week and it comes.
- What a phone has not got yet of a session's news comes as one, the newest first ("and 2 more" for what there is
  no room for: read those in the session). The newest 100 are kept.
- When the session asks a question or raises a flag while news waits, that goes first, and the news once it is
  over, or 10 minutes later in its place. News told after the question goes at once, with what waited.
- It outlasts a restart of the fleet server, and goes also when its session has been removed. Tagging the session
  automated drops it.
- A reminder waits until it has been there for 10 minutes, counted from the first of several news. A finish within 10 minutes after it is left out on a phone that still shows the news: it would replace what you
  should read. A phone where the news was replaced or removed, or never came, gets the finish.

`min_interval` counts per phone and session. A question, flag or news within it waits. A finish that repeats within
it is dropped.

A question that the interval, a device's limit, an FCM backoff or a failed send holds back goes later, while the
session still waits (after a failed send: a minute later, then at longer and longer intervals).

## While you are at a view: quiet

The phone is where you hear from your sessions when you are away, so pushes wait while you use
`pooltime view`. Each view tells the fleet server (`POST /fleet/v1/presence`, every 30 seconds and
on changes) whether its terminal has focus and how long since your last key or mouse input,
there or in a session you attached to, with a random id of that view process (so two views on
one token are told apart); nothing else (no keystrokes, no window titles). A pointer only
passing over the window is not input; clicks, drags and scrolls are. You count
as active while some view saw input less than `idle_after` ago (default 5 minutes); leaving the
window starts that cool-off at once, and a view that stops reporting (lid closed, view quit) ages
out on it too.

- While active, nothing is pushed and reminders wait. Once you have been away `idle_after`, the
  server catches up: one push for each session that still needs input or has a flag up (never dropped, only
  delayed; one past a device's limit goes on a later tick; one whose machine is offline waits
  for it to come back, for up to an hour), and each finish or "Moved to" you did
  not see at a view (no input there since), and all [news](#flags-and-news) you have not seen. A session you answered meanwhile gets nothing. Only
  the first push of a catch-up sounds. A wait's reminders count from the catch-up.
- **An update that failed** on a machine of the fleet ([one machine at a
  time](fleet.md#one-machine-first)) waits in the same way, then goes once for each machine and
  version: `mini-2: update to 1.71.0 failed`, with what to do. It names the machine and versions, not why
  it failed, and goes to every device, whatever `events` says; one that reached none is tried again. When it is put right before you
  leave the view, nothing is sent.
- `pooltime server push-test` is never held. Views older than this feature report nothing: pushes
  go at once, as before (as they do right after a server restart, which forgets presence).
- `idle_after = "0s"` turns this off.

## One alert for an assistant

What waits for you at an [assistant](fleet.md#assistants-lists) is one alert: the open questions of its list, and what the
sessions it looks after wait for that only you can settle (a question dialog, a permission prompt, a flag, questions on
their board). *3 questions for you*; with `include_names` its title is the list's, and a single question shows its words. It is the
notification of the assistant's session, so a tap opens the assistant's page.

- **Those sessions send nothing themselves:** no question, flag, news, finish or "Moved to" (a move that failed or got stuck still
  pushes). An assistant looks after the sessions on an open request of its list, and those it started that are still tagged
  [automated](fleet.md#automated-sessions-fleet_tag). A question such a session only wrote in its text is the assistant's to answer, and counts
  for nothing. What the assistant proposes to change about how it works, and its scripts, don't alert either, nor
  does a finished request that only waits for your press to close it: nothing stands still for that. At a step of yours in the middle of a request the assistant asks, and that question alerts.
- **Each thing once.** An alert goes `min_interval` (1 minute) after the last question came, so several close together are one; at most
  three times that after the first. Two alerts are at least `idle_after` apart. There is no reminder. Answering some of them leaves it as it
  is; once all it told of is settled it is removed. While a session's machine is offline nobody knows, so it stays. What was told of, by an alert or
  by a session itself, outlasts a restart of the server (`fleet.db` keeps which questions, never their words).
- **News and moves of the assistant's own session** take its place, as they share its notification. They say what is open too (*The build is
  green · 1 question for you*), and go with it once that is settled.
- **It waits while you look**, as [any push](#while-you-are-at-a-view-quiet), and also while the phone app is open on its screen and for
  `idle_after` after you leave it. An app that was killed or is offline counts as left. Pushes of other sessions don't wait for the app. While it is open, what those sessions
  wait for shows on the assistant's page, without a banner.
- **Without push** (no `[fleet.push]`, no `needs_input` in its `events`, or an app that isn't registered) there is no such alert, and the app alerts of these
  sessions as of any other while it runs.
- **Paused, turned off, stopped** or with its machine away for 10 minutes, the assistant speaks for nobody: its sessions push what they still
  ask themselves, but not what its alert told of already: that alert stays until it is settled. Only one that is tagged automated, which never pushes, stays among the questions
  while the list is on.

## One notification per session

Every push for a session replaces the one before it (needs input, flag, news, reminder and finished share one
entry), and the shade groups them in one stack (one per profile when the title names sessions).
When a session no longer needs input (answered anywhere, or [on another session's
board](fleet.md#a-sessions-board)) and has no flag up, or is gone, the server sends the phone a
silent message that removes its notification (never news); when you come to a view it removes the "finished" ones, which
the view shows. A removal held back by an FCM backoff or a failure is tried again on a later tick. A restart or
update of the server changes none of this: `fleet.db` keeps which session's notification each phone shows, and why, never its words. What
ends while the server is down goes once the session's machine has reported to the new one; that of a session no machine lists any more, after
10 minutes. The Android app draws these notifications itself
(it registers `draws` and `clears`): grouped with a summary, the profile under the title. On
iOS the removal is a background push, which iOS may delay or drop when the phone is low on power
or the app has not run lately: best effort. Older apps get the notifications as before and no
removals.

## What a push says

| | `include_names = false` (default) | `include_names = true` |
|---|---|---|
| Title | pooltime | the session's name, at most 60 characters |
| A question | A session needs your input | the question: "Which database should the import use?", with several "… +2 more" |
| A permission prompt | A session needs your input | what for: "Wants to run git push", "Wants to edit app.rs", "Wants to open example.com" |
| A [board](fleet.md#a-sessions-board) | A session needs your input | its first open question, "+6 more" for the others |
| A [flag](#flags-and-news) | A session needs you | Needs you: Plug in your iPhone |
| A flag and a question at once | A session needs you | Needs you: Plug in your iPhone · Which database should the import use? |
| News | A session has news for you | the agent's words |
| A reminder | A session still needs your input / needs you | "Still waiting: " and the question / "Still needs you: " and the flag |
| A move | Moved to mini-2 / Move failed / Move stuck, "A session …" | the same with the session's name, and why it is stuck |
| Finished | A session finished | "Finished: " (or "Failed: ") and the line Claude Code sums the turn up in |

**With `include_names` your lock screen shows words from your sessions**, so turn it on only if whoever sees your
phone may read them; without it none of them leaves the server for Firebase. What is kept out of them:

- Credentials are masked (`token=•••`), as in the views, and folders in a home directory are left out of paths. That is
  best effort: a secret in a shape nobody knows, in a question an agent wrote, would show.
- Of a permission prompt only the tool is named, and of a command only the program and its verb ("and more" when others
  may follow in it): its arguments may hold anything. Of a page only the host. What isn't sure is "Needs your approval".
- A question or result is one line of at most 200 characters. Of a question too long for a folded notification the
  sentence that asks comes first, then what fits of what came before it; a longer result keeps its first sentences. A flag has up to 120, and news 200, more when several waited.

Where a session doesn't say what it needs, or its machine's pooltime is older than the server's, a push falls back on "Needs your
input" and "Finished"; an older one still sends a dialog's first question, but not how many more there are, nor a board's.

The phone also gets the data `{session, event, url, group}`. With `include_names`, when the fleet's sessions span more
than one Claude Code profile ([fleet.md](fleet.md#profiles)), each notification shows the session's profile label (an
iOS subtitle, the Android app's sub-text; older Android apps show "Work · fix-login: Which database should the import
use?") and the profile is the group; generic wording never names it, and the group is then `pooltime`.

On Android a push shows on a locked phone as it is, also where the system hides private notifications: the server's
words are meant for that. To hide them there, set "Lock screen" for the app's categories (Settings > Notifications >
Sound & priority…). iOS follows its own "Show Previews". While the app is open on screen no push is drawn.

What else talks to Firebase: only messaging. The Android app turns off Firebase Analytics, FCM
auto-init (no token is created until the app is joined with notifications on) and the BigQuery
export of delivery metrics. On iOS the Firebase SDK is linked only in a `POOLTIME_FIREBASE=YES`
build, without Analytics; it creates its token at start-up in that build.

## For a Claude Code agent doing this setup

An agent can do most of the work with the Firebase CLI and `gcloud`; a human has to log in, click
through Apple's site, and sign the iOS app. Do the steps below in order, stop at each **Human**
step and tell the person exactly what to do (and what to paste back), never print key material,
and keep every downloaded file out of git (`apps/mobile/.gitignore` already ignores the two app
config files).

1. **Human**: sign the CLIs in (interactive browser sign-in). Keep the credentials to this project
   when the machine's global `gcloud`/`firebase` logins belong to other work: both tools take a
   config folder from the environment.

   ```sh
   export XDG_CONFIG_HOME=~/.config/pooltime-cloud/firebase   # firebase-tools' login
   export CLOUDSDK_CONFIG=~/.config/pooltime-cloud/gcloud      # gcloud's login
   firebase login --interactive
   gcloud auth login
   ```

   firebase-tools notices it runs under an AI agent (such as Claude Code) and then offers only a
   copy-the-code sign-in; `--interactive`, in a terminal, gives the usual browser sign-in instead.
   Check with `firebase projects:list`.
2. Create the project and apps (pick a unique id):

   ```sh
   firebase projects:create pooltime-<suffix> --display-name pooltime
   firebase apps:create android pooltime -a dev.pooltime.app --project pooltime-<suffix>
   firebase apps:create ios pooltime -b dev.pooltime.app --project pooltime-<suffix>
   firebase apps:sdkconfig android --project pooltime-<suffix> -o apps/mobile/androidApp/google-services.json
   firebase apps:sdkconfig ios --project pooltime-<suffix> -o apps/mobile/iosApp/iosApp/GoogleService-Info.plist
   ```

   If `projects:create` is refused (organisation policy, terms not accepted), hand step 1 of the
   console guide above to the human and continue from `apps:create`.
3. Service account key, straight to its final place with mode 0600. A dedicated account that can
   only send messages is enough (a new project may not have the Firebase Admin SDK account until
   its console page is opened):

   ```sh
   gcloud services enable iam.googleapis.com --project pooltime-<suffix>
   gcloud iam service-accounts create pooltime-push --project pooltime-<suffix>
   gcloud projects add-iam-policy-binding pooltime-<suffix> --condition=None \
     --member serviceAccount:pooltime-push@pooltime-<suffix>.iam.gserviceaccount.com \
     --role roles/firebasecloudmessaging.admin
   umask 077
   gcloud iam service-accounts keys create ~/.pooltime/firebase-service-account.json \
     --iam-account pooltime-push@pooltime-<suffix>.iam.gserviceaccount.com
   ```

   A role just granted can take a minute to apply: the first `push-test` may report a failure.
   If key creation is disabled by policy: **Human** downloads it from the console (step 4) and
   moves it there.
4. Write the `[fleet.push]` block (step 5) into the fleet server's `config.toml`, restart the
   server, and confirm `GET /fleet/v1/push` (as the phone would) or the server log reports push on.
5. **Human** (iOS only): create the APNs key on developer.apple.com and upload it in the Firebase
   console (step 3.1 and 3.3); choose the signing team in Xcode and run on a device. The agent can
   run `POOLTIME_FIREBASE=YES xcodegen generate` and the builds.
6. Build and install the Android app (`./gradlew :androidApp:installDebug`); **Human** turns on
   notifications in the app and allows them when Android asks.
7. Run `pooltime server push-test <view>` and report the result line. Afterwards make sure
   `git status` shows no config files or keys, and restore the default Xcode project.
