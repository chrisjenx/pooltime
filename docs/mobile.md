# Phone app (Android and iOS)

`apps/mobile/` is a Kotlin Multiplatform app (Compose Multiplatform UI shared by Android and iOS)
that joins your fleet server as a view: the `pooltime view` session list on a phone. Design and
decisions: [the spec](specs/2026-12-11-mobile-app.md).

| Tab | What | Needs |
|---|---|---|
| Sessions | every Claude Code session on every machine, live; start, stop, remove, pin, rename, mark automated (those list in a folded group of their own) | a view token |
| Session | its whole conversation, streamed live: tool calls as cards (commands and output, edit diffs, todos, subagents), questions and plans answered with taps, a composer with `/` commands, `@` files and photos, linked files opened in place | a view token; the session's machine on pooltime with transcripts (older ones show the peek) |
| Chat | Claude-app style chat through your pool: answers stream in as markdown with code blocks, a model picker, stop, photos, copy and share, regenerate, edit and resend; conversations stay on the phone | an admin token (`add-view --admin`); the fleet server running inside `pooltime serve` |
| Pool | the pool at a glance: will it last the week, what needs you, each account's 5-hour and 7-day use | an admin token; the fleet server running inside `pooltime serve` |

## Join

The phone must reach the fleet server, so run it on an address the phone can use (LAN or VPN; away
from home, see [Remote access](remote-access.md)):

```sh
pooltime server run --bind 0.0.0.0 --advertise fleet.example.lan
```

Then create a code for the phone and scan it (or paste it) in the app:

```sh
pooltime server add-view phone --admin --qr
```

A `pooltime://join/<code>` link opens the app with the code filled in (you still tap **Join**), so
a code can also be sent to the phone as a link.

The code carries the server URL, the SHA-256 fingerprint of the server's self-signed certificate
and a one-time secret (10 minutes). The app trusts exactly that certificate for this server, as
`pooltime view join` does, and keeps the token in the Android Keystore / iOS Keychain. For a server behind a reverse proxy with a public
certificate, make the code with `--trust system --url https://fleet.example.com` (see
[Fleet mode](fleet.md#1-the-server)): the app then checks the proxy's certificate and host name
with the phone's system trust store instead of a pin. To remove a
phone: **Leave this fleet** in its settings (which also deletes its chat history and cached session
list), and `pooltime server revoke phone` on the server.

## Build and run

Requirements: JDK 21, the Android SDK (platform 37.1), Xcode 26+ for iOS.

```sh
cd apps/mobile
./gradlew :androidApp:installDebug          # to a running emulator or a USB device
./gradlew :core:testAndroidHostTest         # unit tests on the JVM
./gradlew :core:iosSimulatorArm64Test       # the same tests on the iOS simulator
./gradlew :ui:testAndroidHostTest           # layout checks at font scale 2.0 (Robolectric)
open iosApp/iosApp.xcodeproj                # run the iOS app from Xcode
```

The Xcode project is generated from `iosApp/project.yml` with XcodeGen (`xcodegen generate`); the
generated project is committed so XcodeGen is only needed to change it.

The protocol fixtures in `apps/mobile/core/src/commonTest/fixtures/` are written by the Rust test
`tests/it/mobile_fixtures.rs` from the server's own types; after a protocol change run
`UPDATE_MOBILE_FIXTURES=1 cargo test mobile_fixtures` and fix what the Kotlin tests then report.

## Trying it without a fleet

The Android emulator reaches the host's `127.0.0.1` as `10.0.2.2`; the iOS simulator shares the
host's network. A throwaway server for the emulator:

```sh
export POOLTIME_HOME=$(mktemp -d)
pooltime server run --port 3470 --advertise 10.0.2.2 &
pooltime server add-view phone --admin --url https://10.0.2.2:3470
```

The list is pushed by the server (`/fleet/v1/events`, no polling) and shown from a cached copy at
launch; the stream pauses while the app is in the background and resumes with a fresh snapshot.

For an end-to-end check on the iOS simulator, `iosApp/iosAppUITests` joins a throwaway server
through the join link and saves screenshots (see the comment at the top of `JoinFlowUITests.swift`).

| | Android | iOS |
|---|---|---|
| Join | ![](img/mobile/android-onboarding.png) | ![](img/mobile/ios-onboarding.png) |
| Sessions | ![](img/mobile/android-sessions.png) | ![](img/mobile/ios-sessions.png) |
| Detail | ![](img/mobile/android-session-detail.png) | ![](img/mobile/ios-session-detail.png) |
| Dark | ![](img/mobile/android-sessions-dark.png) | ![](img/mobile/ios-sessions-dark.png) |

Back always goes one step: a sheet, menu, search or the keyboard closes first, a session or chat
returns to its list, another tab returns to Sessions, and only Sessions leaves the app. With the list and the
session side by side, back clears the session (the placeholder shows beside the list) before it
leaves. That holds for the system back button, the predictive back gesture, the top bar arrow and
the iOS edge swipe. `apps/mobile/tools/back_walk.sh` walks it on a folded foldable; the
`Back*PaneTest` host tests check one and two panes; the iOS UI test checks the swipe.

A session row gives its title the full width and up to two lines; what it needs, its machine and
folder, its PRs and its age sit on the lines under it. A session's Claude Code colour (`/color`) is
a solid bar down the row's leading edge and beside its name in the session's header, in shades that
stay visible on both themes. Swipe a session row right to pin or unpin it. A row has no left swipe:
to stop a session, long-press its row or use the menu on the session's own screen.

### Claude profiles

When the fleet's agents serve more than one Claude Code profile (see
[fleet.md](fleet.md#profiles)), the Sessions title gets a profile chip ("Personal ▾"). Switching is
quick:

- **Tap the chip** to flip between the last two profiles shown (Personal ↔ Work, or a profile ↔
  All). Before there is a previous one, a tap goes to the next along All → each profile → All.
- **Long-press the chip** for the sheet: **All profiles**, then each profile with "N need you · M
  working".
- **Swipe left or right on the header** (the title or the counts row, not the list, whose rows
  swipe right to pin) to step along All → each profile → All, or back.

A short haptic and a snackbar ("Showing Work") confirm each quick switch. Screen readers get the
chip's tap ("Switch profile") and long press ("Choose profile") as actions. The list, and the counts
above it, show the chosen profile; the choice, and the one before it, are remembered per fleet. In
All, each row carries a small profile tag. The chip, the tags and the header swipe are off when the
fleet has one profile or none. Sessions from older agents carry no profile: they show under every filter and count in every profile. The
Sessions tab's badge counts the sessions waiting in every profile, whatever the filter.

New session has a **Claude profile** picker. It defaults to the chosen profile, or with All to the
machine's default. It shows only when the server and the machine's agent both serve profiles; an
older server would drop the choice, so the app never sends one there. With the machine left on
its default, a profile only one machine serves sends the session to that machine. A session's header
shows its profile beside its machine ("laptop · Work").

### Machines

A tap on the title (`Live · 3/3 machines`) lists the machines with how much of each one's
processor, memory and disk is in use. One under strain says why (`CPU busy`,
[`slow to respond`](fleet.md#slow-to-respond), `memory low`, `disk low`) and what takes the most or makes it slow, and comes first; the limits are those of the
machines screen of `pooltime view`. A tap on a machine shows what uses its processor and memory,
averaged over the last minute, with the sessions behind it (a tap opens one), and what nobody needs
any more. With less than half of the disk free it also says what takes the space: what pooltime
clears by itself, and what it keeps and only you can delete. Under a tenth free, the title says so without a tap
(`mini-1 disk low`).

### Where a session goes

In New session, `@machine`, `@repo` and `@repo/sub/folder` in the prompt pick where it runs;
`@remote` and `@local` pick any machine at that location, and the server chooses the least loaded
one (it clones the repo first when it has no copy). A machine counts as `remote` unless its agent was set
with `pooltime agent set --location local` (do that on the laptop). The Machine picker starts
on the fleet's default, "Any remote machine (default)" unless `pooltime view start-on` changed it
([fleet.md](fleet.md#where-new-sessions-start)), then lists the other location while the online
machines sit at both, and each machine. With an older server it starts on "Any machine". A
machine named `remote` or `local` is meant by the word only while no machine is tagged with that
location. The words need a server that knows locations; an older one answers "no machine named
@remote".

### Linked files

A path in a session (markdown, a tool call, command output, a question) is a link: absolute,
`~/…`, `file://…`, relative to the session's folder, quoted or with escaped spaces. The file comes
from the session's machine (`GET /fleet/v1/files/{machine}?session=…`, at most 25 MiB, from a
registered repo, the session's own git work tree, or anywhere in the machine's home outside its
hidden folders and `~/Library` when the session's transcript names it; see
[fleet.md](fleet.md#files-from-remote-sessions)), or from the machine that has it when the path is
another session's; the subtitle says which. One that is nowhere shows **File not found** and the
machines it was looked for on. Keys, credentials and `.env` files
are refused ("refused: sensitive file"), by the agent and by the app before it asks. HTML opens as
a page with its stylesheets, images (`srcset` ones too) and fonts inlined, but only files inside
the page's own folder, or stylesheets, scripts, pictures, fonts and media in a folder up to three
above it that is at least three deep (a sibling folder in its project, `../assets/logo.svg`; for a
page outside the machine's repos the agent sends those only from the page's git work tree, and
under a repo it sends any file there that isn't a secret), never through a dotfile or hidden
folder, not secrets, not absolute paths elsewhere, and nothing loaded from the network.
Scripts stay off by default. A page that has scripts (a `<script>`, an `on…=` handler or a
`javascript:` link) shows a small **Scripts off · Run** pill over the top of the page; it fades
after about 4 seconds and takes no room, and tapping it runs that page's scripts. The ⋮ menu has
**Run scripts** / **Stop scripts** for the page and, while they are off, **Always run scripts on**
*machine* (that machine's pages open with their scripts running from then on). Nothing stays on
screen while scripts run. Settings lists the machines whose pages always run them, each with a
switch to stop, and leaving the fleet forgets them. Running
scripts changes nothing else: nothing is loaded from the network, only inline scripts run, and
while they run, a web link the page opens is shown in full and opens only after you confirm (a
script could write what it read into it). WebRTC is switched off for the page's scripts as far as
the web view allows (a content security policy does not cover it everywhere). On iOS the page's
storage lasts only as long as the view. Source shows the markup. Pages and SVG pinch to zoom in the
web view.

Images fit the space; pinch or double-tap to zoom (double-tap fills the space, the width of a tall
screenshot, or doubles the size) and pan while zoomed, never past the image's edges. Another file
starts fitted. GIFs and animated WebPs play (Android 9 and later through `ImageDecoder`, the first
frame before that; iOS through Skia's codecs, frame by frame); an animated PNG shows where the
platform's decoder animates it and as a still otherwise. Video (`mp4`, `m4v`, `mov`, `webm`, `mkv`,
`3gp`) and audio (`mp3`, `m4a`, `aac`, `wav`, `ogg`, `opus`, `flac`) play with the platform's
controls: Media3's ExoPlayer with its Material 3 controls on Android (play and pause, skips, a
scrubber, mute, full screen for a video), AVKit's player on iOS (which also has picture in
picture; WebM, Ogg and MKV are not AVFoundation formats, so on an iPhone they offer Open with…).
Nothing plays by itself, and playback pauses when the app goes to the background. The fleet API
sends a file's bytes, not a URL a player can fetch with the device's token, so the viewer writes a
copy into the app's private cache (`cache/media`) while its player is on screen and deletes it when
the player goes; copies no player shows are evicted to keep the folder under 80 MiB, and the folder
is emptied at start and when the phone leaves the fleet. A file with no extension is recognised by
its first bytes (PNG, JPEG, GIF, WebP, PDF, MP4/MOV/M4A, WebM, WAV, Ogg, FLAC, MP3). A file over the
agent's 25 MiB cap says so: "Too large to open on the phone (31 MB, limit 25 MB)". PDF, markdown
and code show as themselves; design files and other binaries get a card with **Save to Downloads**,
Open with… and Share. Every file can be saved from the ⋮ menu too: to the phone's Downloads on
Android (before Android 10 you pick the folder), to a folder you pick in Files on iOS. A 429 from a proxy's rate limit is retried after the wait it asks for (up to a minute;
seconds or a date).

A session opens on the copy of its conversation kept from last time (its newest 150 entries, up to
30 sessions), stored unencrypted in the app's private cache like the session list, and removed
with the copies of files handed to other apps when the phone leaves the fleet.

## Updates

When the fleet server's release carries a newer app than the one installed, a line above the session
list says so, such as **pooltime 1.90.0 is ready**. **Update** downloads it (about 11 MB) and opens
Android's own installer, which always asks; you stay joined. The first time, Android also wants
**Allow from this source** switched on for pooltime: the line opens that setting. Google Play Protect may offer to scan an app it hasn't seen (**More
details**, **Install without scanning** goes on without). **✕** puts the line
away until the next version; Settings still has **Update to 1.90.0** beside the app's version.

The app comes from the fleet server, never from elsewhere: the server takes it from its own release,
checks the release's signatures and the app's checksum, and keeps it in its fleet folder (`app/`).
The phone checks that it is pooltime, signed with the release's key and newer, and Android checks the
key again. It is asked for when the app connects, and downloaded only on a tap.

Only an app from a release gets these (`pooltime-<version>-android.apk` on the GitHub release; 64-bit
ARM, Android 8 or later). One built on a machine has that machine's key, and Android updates it only
with the same key: build the next one there too, or move it to the release's key once
([AGENTS.md](../AGENTS.md), "Releasing"). iOS can't install apps this way.

## Updating the Android app from a chat

Ask a session to build the app and link the APK. Tapping the link shows its size; **Download and
install** downloads it (up to 200 MiB, in parts; it goes on when you leave the screen, and a cut
download goes on where it stopped) and opens Android's own installer, which always asks. The first
time, Android also wants **Allow from this source** switched on for pooltime: the app says so and
opens that setting. You stay joined. The session's machine needs a pooltime that sends APKs over
25 MiB. Google Play Protect may offer to scan an app it hasn't seen (**More
details**, **Install without scanning** goes on without); that is Google's screen.

Before anything is offered for installing, the app checks the downloaded file: it must be pooltime,
signed with the same key as the app that runs (or a newer one it handed over to), and not older. Anything else is refused with the
reason, and Android checks the same again. So build on a machine with the same signing key as the
installed app: a debug build is signed with that machine's `~/.android/debug.keystore`.

The app's version is the release it is built from and the commit, `1.86.0 (b24ce4b)`, with a `+`
when it was built with uncommitted changes; Settings shows it at the end. Both come from
the workspace's `Cargo.toml` and git at build time, on iOS too. iOS can't install apps this way.

## Large screens and foldables

On a tablet, an unfolded foldable or a phone in landscape, the list and the open session (or chat)
sit side by side; a linked file opens in a third pane when there is room. There is no rail taking
width from either pane: the Sessions, Chat and Pool switcher sits under the list pane only, as it
sits under the list on a phone, with the number of sessions waiting for you on Sessions.
Panes keep clear of a foldable's hinge. Drag the handle between the list and the
open session to give the conversation more room (or the list); a double tap on the handle resets
it. The width is kept per window size and posture: an unfolded foldable, a tablet and a phone in
landscape each remember their own. Half open and lying flat (tabletop), a session shows the
transcript above the fold and the composer below it. Scroll positions, what you typed and the open
screen survive folding, rotating and the app being killed in the background.

| Unfolded (Android) | Tabletop (Android) |
|---|---|
| ![](img/mobile/android-foldable.png) | ![](img/mobile/android-tabletop.png) |

| Tablet (Android) | iPad |
|---|---|
| ![](img/mobile/android-tablet.png) | ![](img/mobile/ios-ipad.png) |

## Large text and landscape

Every screen is checked at Android font scale 2.0 and iOS accessibility text sizes, in landscape and
with the keyboard up: titles and chips ellipsize or wrap instead of clipping, top bars grow with their
text, and a question or plan card (which takes the composer's place while open) is capped by the
height above the keyboard so the conversation stays in view. In the session list a title gets the row's full width and up to two
lines; content keeps clear of the camera cutout on either side. Wide tables and code blocks scroll sideways.
`./gradlew :ui:testAndroidHostTest -Proborazzi.test.record=true` also writes the checked layouts as
screenshots to `apps/mobile/ui/build/outputs/roborazzi/`.

| Font scale 2.0 (Android) | Landscape (Android) |
|---|---|
| ![](img/mobile/android-large-text.png) | ![](img/mobile/android-landscape.png) |

## Composer and drafts

The text field takes the composer's whole width and grows with what you type; past three lines the
expand button opens a full-screen editor. Attach and the mic sit in a slim row under it on the
left (in chat, while typing, the model too), Send on the right. While typing, the top bar shrinks and the tabs and banners step aside. What you type is kept
per session, per chat and for a new session (attachments too), on the device: leaving the screen,
switching apps, rotating, folding or the app being killed do not lose it. Sending clears it.

Voice input on Android is a setting (Settings, Voice input). **Keyboard** (the default) leaves
dictation to the keyboard's mic key: on Gboard that is where Rambler and its other voice typing
modes are, and no app can start those from outside the keyboard. **Built-in** adds a mic button
(while the field is empty) that opens the system speech recogniser instead. On iOS use the
keyboard's mic key.

### Files and videos

When the session's machine and the fleet server both take uploads, **+** offers **Photo** (sent
inline with your message, as before) and **File**: any file up to 100 MiB, a video say, which goes
to the session's folder on its machine as `.pooltime-uploads/<name>` for Claude to use with its
tools ([fleet.md](fleet.md#uploads-from-the-phone-app)). Otherwise **+** picks a photo straight
away, as before.

Each attachment shows once, as a tag in line with your text where the cursor was, as Claude Code
shows a pasted image: `[Image #1]` for a photo or an image file, `[File #2: notes.pdf]` for another
file, numbered per reply. A tag is drawn as one chip: the cursor can't land inside it and one
backspace removes all of it (and stops its upload). While a file uploads its tag is dimmed and says
how far it is (`[File #2: clip.mp4 · 42%]`, `waiting` while the network is down, `saving…` while
the machine fetches it); a failed one turns red. Tap a tag to see a photo, an upload's progress or
why it failed: **Retry**, **Remove** or **Cancel upload**, and for a finished file **Open** (from the
session's machine). Send waits, with a line saying why, while an upload is going or failed. When
the network drops or the app goes to the background the upload waits and then picks up with the
chunks the server lacks; leaving the session's screen doesn't stop it (its tag is in the session's
saved draft). On sending, each uploaded file's tag names the file where it landed, such as
`[File #2: .pooltime-uploads/clip.mp4 (video/mp4, 42.1 MB)]`, so Claude can read it; a photo's
`[Image #1]` travels with the image as before. A file over 100 MiB is refused before anything is
sent; a machine that can't take uploads, a full server or a file that arrived damaged each say so
when you tap the red tag. A draft keeps its tags across restarts, but an upload still going when
the app is killed stops: its tag turns red and you pick the file again.

| Slash commands | Mentions | Typing | Full-screen editor |
|---|---|---|---|
| ![](img/mobile/android-composer-slash.png) | ![](img/mobile/android-composer-mention.png) | ![](img/mobile/android-composer-typing.png) | ![](img/mobile/android-composer-expanded.png) |

## Model and effort

The composer's row shows what the session runs on, beside `+`: `Opus 5.5 · high ▾` (the effort only
when it was set for this session). Tap it for **Model and effort**: pick an effort (Low to Max, or
**Use the profile's default effort**) and a model (Opus, Sonnet, Haiku, Fable or Default), then
**Switch**. It changes this session only, never the profile's defaults.

- An idle session is restarted on the new choice at once (`Now on Sonnet · low`); its next request
  rereads the conversation without its cache.
- Mid-turn, or while subagents or background shells it started still run, the change waits for
  them to end (`Switches when this turn ends`); the button shows a spinner until then. A session
  running a `/loop` or another scheduled wake-up refuses the change (a restart would lose it).
- A stopped session starts on it with your next message.
- A failed change puts an error icon on the button and says why once; open the sheet to see the
  agent's message and **Try again**.

The Details sheet lists the model and effort of the last answer and what the session restarts with,
the session list shows a model pill when it differs from the profile's default, and **New session**
has **Model** and **Effort** pickers. All of it needs the `session_model` capability on both the
server and the session's machine; otherwise the button is not shown. How the agent does it:
[fleet.md](fleet.md#model-and-effort).

## Rewinding a session

As Claude Code's Esc Esc (`/rewind`): put the conversation, the code or both back to just before one
of your prompts, then edit that prompt and send it again. Open it with **Rewind…** in a session's
menu, or long press one of your messages and pick **Rewind to here** (the long press also has
**Copy**).

1. **Prompts**, newest first: each with its time, how many files Claude Code changed after it, and
   whether images came with it. Prompts from before the last compaction are greyed out with the
   reason (Claude Code can't rewind to them).
2. **What to restore**: **Restore code and conversation**, **Restore conversation**, **Restore
   code** or **Never mind**. One the prompt doesn't allow is greyed with the reason (the session's
   first prompt has no conversation to go back to; a prompt without a file snapshot has no code).
3. **Confirm**: for the code, a dry run lists the files that will be restored and deleted (tap a
   count to show or hide them; until it has, or if it fails, only **Check again** and **Back** work), warns about files the git safety ref won't hold (outside the
   checkout, or no checkout), and says a safety ref (`refs/pooltime/rewind/…`) is made. The
   conversation alone goes at once. When Claude is mid-turn the button is **Stop and rewind**.
4. **Running**: a line under the top bar while the agent stops, restores, cuts and restarts the
   session (up to a few minutes). The session stays usable, no second rewind can start until this
   one ends, and leaving the session does not cancel it (the prompt then waits in its draft). If no
   answer comes back (the connection dropped), the app says the rewind may still be running or done
   and the conversation catches up; that is not a failure.
5. **Done**: the conversation reloads at the cut, the prompt is in the composer with the keyboard
   up (images are not put back; the confirmation says so), and the safety ref can be copied. If you
   typed something while it ran, your text is kept and **Use rewound prompt** puts the prompt in
   instead. On a
   failure the agent's whole message shows: it says what was already changed and where the safety
   ref is.

The session's machine needs an agent with the `rewind` capability and a tested Claude Code version;
otherwise the menu and the long press say why. Behind a reverse proxy, the proxy must wait at least
10 minutes for a response on `/fleet/v1/sessions/{id}/rewind` (nginx: `proxy_read_timeout`), as a
rewind's answer comes only when it is done. How the agent does it, and its limits (files
changed by Bash or subagents are not restored): [fleet.md](fleet.md#rewinding-a-session).

## Moving a session

**Move to…** in a session's menu moves it to another machine with its conversation and uncommitted
work: `@remote` or `@local` (the server picks the machine there), or a machine by name. Only machines
that are online and serve the session's Claude profile are listed, never its own. The session
finishes what it is doing first. The step shows on the session's row and under its bar (`moving →
mini-1 · packing`), with an error in red and a warning (`schedule not restored`) in amber. Until
the move is committed, **Abort move** keeps the session where it was. A push says "Moved to
mini-1", "Move failed", or "Move stuck" when the session can't start on the target after the
commit (repeated every 30 minutes while it lasts). The action is hidden when the fleet server
can't move sessions. A forced move (stop whatever runs, or go to an older Claude Code) is only in the CLI: `pooltime fleet move`.

## Shortcuts and sharing

Long press the app icon for **New session** and **New chat** (Android shortcuts, iOS quick actions);
they are the links `pooltime://new/session` and `pooltime://new/chat`. On Android, share text, a link
or up to four images to pooltime and pick a new chat or a new session: what you shared waits in that
composer, nothing is sent until you send it. Share a video or another file and pooltime lists the
sessions whose machine takes uploads: pick one and it opens with the upload under way (see
[Files and videos](#files-and-videos)).

## Chat

Chat sends ordinary Anthropic Messages requests to the fleet server's pool passthrough
(`/fleet/v1/pool/v1/messages`, streamed; `/fleet/v1/pool/v1/models` for the model list), so the
pool picks the account exactly as it does for Claude Code. Two things must hold:

- the phone joined with an admin code (`pooltime server add-view phone --admin`); a view code
  cannot spend pool quota on free-form requests, and the Chat tab says so;
- the fleet server runs inside the pool (`pooltime serve` with `[fleet] enabled = true`). A
  standalone `pooltime server run` has no pool, and the app says "This fleet server runs without a pool".

Conversations are kept in SQLite on the phone only; long press one to pin it to the top, rename or
delete it, and search finds titles and message text. Long press a message to copy, select text, share
or quote it in your reply; the last answer can be regenerated and the last question edited and
resent. Code blocks scroll sideways and copy; tables render. While an answer streams, scrolling up
stops following it and a button jumps back to the latest.

| List | Streaming | Answer |
|---|---|---|
| ![](img/mobile/ios-chat-list.png) | ![](img/mobile/ios-chat-streaming.png) | ![](img/mobile/ios-chat.png) |

| Pinned (Android) | Search | Answer |
|---|---|---|
| ![](img/mobile/android-chat-list.png) | ![](img/mobile/android-chat-search.png) | ![](img/mobile/android-chat.png) |

## Your assistants

[Assistants](fleet.md#assistants-lists) that are on (or paused) stand on top of the session list, in a group of their own: each
with how many questions it has for you (with what [its sessions wait for](push.md#one-alert-for-an-assistant), as many as the alert says), or else what it has under way ("5 under way, 1 stands still"). Their sessions aren't
listed again below, and the counts take one with questions as waiting for you.

- **Answer 3 questions** leads through what all of them ask, the oldest first, and back to the list after the last one. Over each
  question stands whose it is ("shop · cart cards · 1h"), and the screen's title is the assistant that asks. **1 of 3**
  opens all of them. A choice or your own words answer as [described below](#questions-a-session-keeps-for-you);
  what can't be undone can be taken back for 10 seconds instead of 5. The last answer can be taken back over the list.
- **An assistant's row** opens its page: its questions (three, the others a tap away; a tap goes on through all that wait, and then
  back here), then **What you asked for**: what stands still, what waits for you, and the rest by the project's stages, each
  with a line on what happens with it and since when it is so. What isn't started and what is done are folded. A tap on a thing shows
  your own words, which of its parts are done and left, and the sessions on it, and lets you say something about just that.
- **The field at the bottom** tells the assistant what you want. What you sent shows over it until the assistant has it.
  **Chat** has the session as always. A question dialog or an approval of the assistant's own session takes the field's place on the page.
- **Without a connection** the last lists show with their time, also after the app was closed. What you answer or write is kept
  on the phone and goes out when the connection is back. An answer goes only to the question as you saw it: when that has changed
  meanwhile, it comes back and says so. Words typed for a question that is no longer asked move into the field for its assistant.

Under its questions stands what the sessions it looks after wait for that only you can settle, and you answer it there: a tap opens
the question on the assistant's page, with what the session wrote (under its name, never as your words) and the pictures it named.

- A question in a session's text: tap one of the choices it listed, or reply in your own words. The session gets it with its
  question quoted before it.
- Something only you can do (*Needs you: …*): **Done** tells the session and takes the flag down; a reply in words leaves the flag up.
- A plan: **Yes, do it like this** when all of it is there to read, else you say yes in the session. Words keep it planning.
- A question dialog: its card, as in the session. It goes at once; the other answers can be taken back for 5 seconds.
- A permission prompt: the same buttons as [in the session](#allow-and-deny).

An answer goes only while that session still waits with what you saw; otherwise it comes back and says so. While its machine is
away or the session is moving, the question says why it can't be answered. With a server or a machine older than this, a tap opens
the session instead. The phone [alerts once](push.md#one-alert-for-an-assistant) for all of it, and the alert opens this page.

What other sessions ask by themselves, and their approvals, stay under **Needs input**. What an assistant came across by
itself, how much it decides later on, and its scripts are in `pooltime view` only. On a wide window the page stands beside the open question or the chat.

### Setting one up

**Set up an assistant for shop** stands in the same group, for the repository you worked in last. A tap shows what an assistant is, the
repository (another one from the list, typed, or pasted as a GitHub link), the Mac it would run on, and
[what is missing](fleet.md#setting-up-an-assistant), with what to do about it. **Start reading** starts it. A long press hides the
offer; Settings has a switch for it.

Its row says how far it is, and a notification when its page is ready. A tap on either opens the page: how work gets done, how much it
decides in each area (a tap shows the levels and sets one; it counts with your yes), what it found, and your sessions. **Approve and start**
comes only once how work gets done and all levels were on your screen; until then the button leads there. When the page changes, that starts
over. **Something is wrong…** takes your words, and the assistant corrects the page. What you changed and wrote is kept when you leave. The
menu of the page stops it. Without a connection nothing here is kept to go out later: a yes goes at once, or not at all.

Once it is approved, **⋮** on its screen has **Pause** (**Resume** while it is paused) and **Turn off**, each with what it does, above what
the menu has for every session. **Turn off** asks once more before it does it. The screen keeps what it showed until the server answers, up to a minute, and says so when its machine
couldn't do it. Turned off, you are back on the list. An older fleet server has no such choices.

## Questions a session keeps for you

A session can publish a board: a `board.json` with the questions it keeps for you, each with its
options, pictures, detail and what you said before. Its row then says "3 questions" before
what it is doing (the Sessions badge counts the session once), and it opens on **For you**;
**Chat**, one tap away, is the session as always. A session without a board looks as before.

- One question at a time, with **‹ ›** for its neighbours and **1 of 7** for the whole list (neither with
  only one), where
  each question says what there is to look at ("6 pictures", "12 tickets"). Questions another
  session asks by itself come last and say so.
- A question's text is markdown, as in the chat, with only the sentence that asks in bold. A tap on a link in
  it or in its detail opens the page or the file. A file is looked for on the machine of the session
  that asks, or on the one of the session that keeps the board when it is in that one's own folder.
- The choices follow the question in the same scroll, as numbered rows with what each means in grey. The
  session's pick has its number filled, and **why** under it opens the reason. An option that sends
  anything but its label or number says what it sends. **In my own words** is the last of them, with a number
  too: a tap on it types there, and its text is kept per question. **Chat** stays in reach while you type.
- One tap answers. The next question shows at once, and for 5 seconds a bar says "“Yes” goes to shop
  in 4 s" with **Undo**. Answering the next one, or leaving the questions, sends it at once; leaving the
  app too, which stays connected for up to 9 seconds for that. What can't go by then goes when you
  open the app again, and the questions say so. For half a second after a question came to stand
  there by itself, taps on its answers don't count: they were meant for what stood there before. Nor do
  they while a choice moves on screen and for a moment after. A tap on a choice that was cut, or before
  the end of the question was on screen, shows the rest instead, and one while you type closes the keyboard.
- An answer is a message to the session and goes [as every message
  does](#messages-the-session-doesnt-show-yet): kept on the phone until the session has it. Then its
  question says "shop has “Yes” since 17:00" until a newer list comes without the question, and
  "reads it at its next step" while the session is in a turn (or after its own question, or an
  approval) and hasn't read it. What its machine keeps until the session runs says so. The session
  has read an answer once the app saw it quiet for 15 seconds since (in no turn, with no question of
  its own). When it has read it, has had it for 5 minutes and its newest list still asks, the
  question is shown again with what you answered, and stays, whatever the session does then.
  **Send again** is there only for an answer that may not have arrived, and one that didn't go
  brings its question back with the reason, **Try again** and your words. Both have their 5 seconds
  to take back. When the app is closed in those, an answer given before that may have arrived stands
  there again, and a line says that the new one wasn't sent.
- An answer goes only to the question you read: the app holds it until the newest list is read (also
  after a lost connection, and with the screen closed) and still has that question, word for word, with
  that answer. Otherwise nothing is sent, and a line says so until you close it. When only the
  detail or the pictures have changed, the question comes back with what you chose, to look again.
  When the session takes its whole list back, the answer stays in the chat as not delivered.
- Words typed for a question that is no longer asked, or that changed, stay in the list as "Not sent",
  to put in the chat or discard.
- A question the app can't read is counted under the list ("1 question can't be shown here"), with
  **Open chat**.
- Pictures open full screen, to swipe and zoom, with the answers under them. One that can't be opened
  (its session ended, say) says so in its place and offers the session it comes from.
- When nothing waits, the message field is back under "Nothing waits for you".
- Offline, the last list shows with its time, the answers are off and what you type is kept. Pictures
  need the connection.

On a wide window the list stands beside the question (or the chat), over the whole window; a picture
takes the list's place, so the answers stay beside it. While the session has a question or plan of
its own open, that comes first; a tap on a question of the list opens it all the same.

A session with open questions on its board is listed under **Needs input**, once, while someone keeps
the board. A session whose own question stands on another one's board isn't: it is under Idle, isn't
counted and gives no alert, and its row says `→ shop lead` before the question (`shop lead first` while
that is on its way there). It can still be answered in its own chat; a tap on it in the session's
details opens the session that has it. The fleet server decides which those are.

The app tells of a board as the server's pushes do: once when its questions go from none to some
(`3 questions`), not for each one more, nor when a board comes back that nobody kept for less than five
minutes, or that is unchanged. A flag has an alert of its own, but one that comes within two minutes
of the board's first question shares that one's. The notification stays while questions stand on the
board. A question you were told of is no news when it comes back from another session's board, or
when its session was away for less than an hour.

While someone keeps its board, a session is there only for the questions on it, an open question
dialog or permission prompt of its own, or a [flag](#sessions-that-need-you). What Claude Code reads as
a question in its text doesn't count then: it is listed by what it is doing.

The app fetches the file when the version on the session changes, and never polls. What you typed and
answered belongs to the session's job, so it stays when the session gets another id.

## Allow and Deny

When Claude Code asks for a permission, its session stands still until somebody answers. Where the session's
machine and the fleet server both offer it ([Allow and Deny from a
view](fleet.md#allow-and-deny-from-a-view)), you can answer on the phone. The panel takes the message field's
place in the session, under "Stands still 12m":

- It shows the call whole: every field, with its lines numbered, and what the session says it is for. Its folder
  is left out only where it is the one in the bar and the session is still in it; `~` stands for the session's own
  home alone. "Same as you allowed 4m ago" shows where that is so. Asked for more often than once in the last 10
  minutes, it may have been denied since. The server doesn't say, so the app says nothing.
- What is easily overlooked is marked: characters that may be look-alikes, long blanks and many empty lines (said
  in words, such as `⟨212 spaces⟩`), and characters that show as nothing or melt into the one before them
  (`<U+0338>`). The server names the first 200 odd characters of a text; past that it says "and more, not marked".
  Lines that seem to delete something are red, a long text says at its top which they are, and Allow names them.
  That is a help for the eye: a line that isn't red may delete too, and the app never calls a command safe.
- **Hold to allow once** is held for half a second, while a bar fills it. A tap does nothing. It is there only
  once all of it was on screen. What a message covers was not, and while one covers the call Allow is off. The
  banners over the app (another session's news, or that it needs you) wait until no prompt is open.
- Of a call that can't be shown whole (too long, say) only the first lines show, with why, and what else there is:
  "Lines 1–8 of 60" ("at least 60" where the server cut it), which lines seem to delete something, the names of the
  other fields, the subagent and the folder. The server looks for such lines only in the part it sends, so of a cut
  call it says "At least 1 line deletes". It can be denied, or allowed at a terminal.
- **Deny** is a tap. **Deny with a few words…** opens a field for up to 2000 characters, and while that is
  open there is no Allow. The words are kept until the session has them.
- With a screen reader Allow takes two steps: the first says what it lets through (the tool, what deletes, the
  start of the call, and the subagent and the folder where they are on screen), and a second one within 20 seconds allows it.
- Both are off for half a second after a prompt appears or changes, and while the phone or the machine is
  offline. An answer goes at once or not at all: none is kept for later.
- An answer is for exactly the prompt on screen, and goes once. "Allowed, it runs" means that the session took it
  and goes on, not that the command worked. When no reply comes, the app asks what waits there now, and says
  "Allow sent, not confirmed" or "It was answered already, maybe by you". It keeps in mind that such an answer
  went out, and which, also when you leave the screen or the app is stopped.
- Of a prompt that was answered elsewhere one line stays until you close it, so that the next one never takes its
  place under your finger.

A session that looks after others (`manages` in its board) has their prompts first on its **For you**, the
oldest first, one per session, and they count there. The app answers them itself, as you, and not through that
session. A session listed there is one of the same profile, whether the board is still kept or not.

Where the window is low or the text large, the flag, the news and the tabs over a prompt give way, so that some of the
command always shows. On **For you** a pull down brings them back; over a session's own prompt they scroll, and **Hide** folds the prompt.

Where a prompt can't be answered from the phone, the same place says so, with the way to the session.

What a call says is only in the app's memory, while a screen that shows it is open (also with the app in the
background) and for a second after. The list of sessions also has the first characters of some, as every view
gets them. It is in no log, no notification and no file on the phone; a notification and the list kept on the
phone name the tool alone. Android's picture of the app among the recent ones does show the screen as you left
it.

## Sessions that need you

A session can need something only you can do while it works on
([Sessions that need you while they work](fleet.md#sessions-that-need-you-while-they-work)). It lists under
Needs input with what you have to do, and ` · still working` while it has other work.

Its screen has a bar under the title: `Needs you: Plug in your iPhone`, for how long, `read from a waiting script`
when nobody but a script says so, and **Dismiss**. The bar hides while you type. Do what it says and the bar goes by
itself. Dismiss takes it down when it stays or was wrong, also from the list (long-press the session). It asks
nothing: **Undo** shows for 5 seconds, and leaving the screen or the app sends it at once.

## News

What a session last told you ([news](push.md#flags-and-news)) is its row's line: bright, on up to two lines, until you
have seen it, then grey on one. A question, a permission prompt, a flag, a move or an offline machine keeps its own line, with unseen news under it. The counts
over the list say how many sessions have news you have not seen (`2 news`).

With another screen open, news shows as a banner: the session's name, what it told and **Open**; none while the
session's row is listed beside it. On the session's own screen it is a strip under the bar, left out while the
conversation in view says it, and low while a permission prompt is open: long news scrolls there. What the prompt's
panel covers doesn't count as seen.

News counts as seen when you open its session (also with the banner's Open), or when all of it was on screen and you
touch the app 5 seconds or more later. Text that is cut doesn't count, nor does a banner that goes by itself. Once seen
it goes to no phone, and it is grey in every view. A new prompt, or something newer from the session, takes its place.

## Pool and notifications

The Pool tab is fetched when you open it and on pull to refresh (the pool does not push its
status). With **Notifications** on (Settings), a session that starts asking a
question or puts a [flag](#sessions-that-need-you) up is announced without getting in the way: while the app is in the foreground (any screen,
split screen too) there is no system notification, only a haptic tick and a short "… needs you"
banner (with what for, when it is a flag) with Open (nothing for the session on screen). The live list only runs while the app is
open, so notifications on a closed app or a locked phone come from remote push
([push.md](push.md)): the fleet server notifies the phone, a push that arrives while the app is
open is not shown (an agent's [news](#news) is a banner then), and coming back to the app clears the notifications of sessions that no longer
wait. Settings shows whether push is registered.

**Settings > Notifications** (under the main Notifications switch) chooses what reaches the phone,
and the fleet server keeps the choice with the phone's push registration, so it only sends that:

- **Needs you** (a question, an approval, something only you can do, or an agent's news) and **Finished** on or off. Finished is quiet: no
  sound, no banner, in the notification shade only.
- **Reminders**: while a session still waits, a reminder every Off / 5 / 10 / 15 (default) / 30 /
  60 minutes, at most three per wait; answering stops them. A session that needs you but still has other work
  gets none until it has nothing else to do, and no more than three though it works now and then. The server sends them, so they come
  with the app closed. They remind of what Needs you announces, so the row is off while Needs you
  is.
- **Sound & priority…** opens the system's notification settings for the app, where each category
  (Needs you, Reminders, Finished, System) is its own channel (Android) with its own sound,
  vibration and importance.

Each session has one notification, whatever its kind: a reminder or its finish replaces the
question before it, and it is removed from the phone once the session no longer waits (answered, settled
or dismissed anywhere; on iOS best effort, as iOS throttles background pushes). Notifications stack per profile
when the fleet spans two or more (the profile label shown under the title), otherwise in one
`pooltime` stack, under a summary ("3 sessions need you") on Android and in one thread on iOS. The
Android app draws the server's pushes itself (it registers as one that does), so the app's own
notifications and the server's share one entry per session and one stack. While you are at a
pooltime view on a computer, the phone stays quiet: the server holds its pushes and the app posts
none of its own ([push.md](push.md)). A fleet server from before these settings ignores them and
keeps sending everything to the Needs you channel.

| Pool (iOS) | Accounts (iOS) | Pool (Android) | A session starts waiting (Android) | The notification |
|---|---|---|---|---|
| ![](img/mobile/ios-pool.png) | ![](img/mobile/ios-pool-accounts.png) | ![](img/mobile/android-pool.png) | ![](img/mobile/android-pool-notification.png) | ![](img/mobile/android-notification.png) |

Settings (dark), with the push line (the fleet server card is cut from the shot):

![](img/mobile/android-settings-dark.png)

A question Claude asks with `AskUserQuestion` is answered on a card like Claude Code's own dialog:
radio buttons (one choice) or checkboxes (several), an "Other" choice with its own text, then
**Submit**; several questions in one call go one at a time behind tabs. The answer goes to that
question, choice by choice, where the session's machine can put it in the dialog; otherwise as the
session's next message (the chosen labels; with several questions one `Header: answer` line each).
A question that isn't in the conversation yet has its card too, from what the session's machine knows of it. Several
such questions at once that nothing there can answer are only shown, and the card says to answer them in the session,
on a computer. A message you write while a card with several such questions is there is no answer: it is kept on the
phone until they are answered.
When Claude instead lists a few options in plain text
and ends by asking which, they show as chips over the composer; a tap puts the option in the reply
to send as it is or with more words. Code blocks, diffs and command output keep their lines whole
and scroll sideways.

A message sent while Claude works is queued by Claude Code and handed over mid-turn, usually with
the next tool result, not as a turn of its own. The phone shows it as your message where Claude
got it, with a small "queued" under it (the same for a message typed in the terminal). A queued
message is not a rewind point.

### Messages the session doesn't show yet

The app keeps every message and answer you send, on the device, until the session's conversation
shows it, also across an app restart. Until then it stands at the end of the conversation, lighter
and outlined, and the line under it says where it is; what it says first is whether it arrived:

| Line | Meaning |
| --- | --- |
| Sending… | on its way |
| Not sent yet · … | no connection, the session's machine is offline or can't be reached, or an earlier message goes first: it goes by itself |
| Not sent yet · sends once this conversation shows its question is still open | an answer that waited, where the machine can't say itself which question or plan is open: open the session and it goes, or says that it is too late |
| Not confirmed yet · … | it may have arrived; the app asks again by itself, which delivers it only once |
| Not sent yet · sends after you answer “…” | a question is open that it would have answered: it goes after your answer, or with **Send now** ([below](#a-message-that-waits-for-a-question)) |
| Not sent yet · Claude would take it as your answer to “…” | it was sent as no answer and the session's machine found a question open: **Send as my answer** |
| Not delivered yet · … | the session's machine keeps it, as the session could not be started: it gets the message when it starts. Open it in `pooltime view` to see why it doesn't |
| Sent · … | the session has it, and reads it at its next step, or after you answered its question or an approval in a terminal |
| Not delivered · … | it can't be delivered, and why: **Send again**, **Edit** or **Delete** (**Copy** where the session is gone) |
| Can't tell if it arrived · … | the connection broke while it was sent, or the machine reported an error, and nothing can say whether it got there: **Send again** or **Delete** |
| Sent, but it never showed up here · … | the session took it 30 seconds ago, does nothing else and doesn't show it: **Send again** or **Delete**. A slash command may leave nothing to show |
| Sent · this session was removed before it showed up here | **Delete** or **Copy** |

#### A message that waits for a question

A message never answers a question by accident, and you can always get it out. Where the line names the
question, a tap shows its card, where the conversation has one.

- **Send now** asks the session's machine to take the message as no answer to anything. With no question
  open there it goes. With one open nothing is sent: the button says **Checking…** meanwhile, then the
  line says that Claude would take it as your answer, and the app tries again by itself, less and less
  often, so it goes once the question is over.
- **Send as my answer** sends it as the answer to the question. It takes no tap for its first second, as
  it comes where **Send now** was. If it fails, the button has to be pressed again.
- The button under several messages sends them in order; as your answer, only the first is one.
- A message that waited (for a question, a machine that was away, the phone's connection, or after a
  try that did not go) is sent as no answer from then on.
  So is one to a session that is marked as waiting with no question the app can show: it goes at once.
- A try that may have arrived and did not say that it answers nothing is repeated that same way, or the
  machine could deliver it twice. While the session asks, its only button is then **Send as my answer**,
  and what you wrote after it waits behind it. Once no question shows, it goes by itself; one the app has
  not heard of yet could take it as the answer.
- With an older server or machine the app can't say that a message is no answer: it stays while the session
  asks, and the only button is **Send as my answer**. One kept for an away machine goes when that is back
  and shows no question.

A long press offers what else can be done, such as **Send now** or **Edit** for one that waits;
Edit puts it back in the composer, and a deletion can be undone (one the session has only goes from the app). Messages to one session go one at a
time, in order. Each carries an id, so one that is tried again is delivered once; where the server
or the machine is too old to know the id (`reply_once`), one that may have arrived is not tried
again by itself. Nothing goes before the server has said how the session is doing now: an answer whose
question is over, or whose session asks something else by then, is not sent and says so, and a message
is held while a question is open that it wasn't written for. (On a machine whose pooltime plugin
doesn't report open questions the app goes by the session's state, which can miss one.) The app
sends only while it runs: what still waits when it is closed goes when you
open it again. A message its session took is forgotten a week after the app saw that session gone. You can write to a session whose machine is offline, too. The session list marks the
rows of sessions with such messages, and a bar on top says when one needs you, also for a session
that was removed; should that session come back, its messages go after all.

A compaction (`/compact` or automatic) is one row like a tool call, as in the terminal: "Conversation
compacted", auto or manual and the tokens before and after (`auto · 167.8k → 12.4k`). Tap it for
the summary Claude Code wrote, as markdown; it never shows as your message.

Background work a session starts (a Bash command run in the background, a background subagent, a
`Monitor`, a workflow, or an MCP call Claude Code moved to the background after it ran long) shows
as the call's row with its state: a spinner while it runs, then done, failed or stopped with how
long it took. Claude Code's `<task-notification>` for it never shows as your message: it updates
the row that started the work, or, when that row is on an older page, is a compact row of its own
with the kind's icon and the summary ("MCP task … (server/tool) completed."). Tap a row for what the
work reported: an MCP task's JSON result pretty-printed, its `tail` of output lines as a monospace
block, paths in either opening as files. A notification about no one task (a goal check-in) is a
dim one-line note. `TaskStop` marks the work stopped, a subagent resumed with `SendMessage` runs
again until its next report, and the last output read with `BashOutput`/`TaskOutput` is kept.

While any of it runs, a **Background · N running** row sits over the composer; tap it for a sheet
listing each piece of work in the loaded conversation: kind, what it is (description, command or
MCP tool), running, done, failed or stopped, how long it ran (ticking while it runs) and, once
finished, its summary; tap one for its result and output. All of it is read from the transcript
(no extra reads on the machine): work started before the oldest loaded page shows only once it
reports, and work that never reported shows as "no report" once the session stops (Claude Code's
background work does not outlive its process). The session list already says "waiting on N
background tasks" for a session whose turn ended while its work runs.

A session (Android): a waiting question, back-to-back tool calls folded into one row (tap to
expand), a linked file, a new session, and in dark; and on iOS, streaming in:

![](img/mobile/ios-session-transcript.png)


| | | | | |
|---|---|---|---|---|
| ![](img/mobile/android-session-question.png) | ![](img/mobile/android-session-tools.png) | ![](img/mobile/android-file-markdown.png) | ![](img/mobile/android-new-session.png) | ![](img/mobile/android-session-detail-dark.png) |

Options listed in text, as chips (Android):

![](img/mobile/android-session-choices.png)

## A session's ports

When a session runs a dev server, its ports show under the session's title bar (`5173 · node`).
A tap opens the page in an in-app browser headed "laptop · localhost:5173 via pooltime", with a
reload button; the page is at `http://127.0.0.1:5173/` on the phone and reaches the machine through
the fleet server (see [Port tunnels](fleet.md#port-tunnels)). Cookies, forms and hot reload work as
on the machine. While the screen is open the phone listens on loopback (`127.0.0.1` and `::1`) on
that port alone; a page that calls its API on another port needs it opened from the browser's menu
(**Open 3000 · node** for the machine's other session ports, **Open another port…** for any other,
only for machines whose agent allows any port, `[tunnel] any_port = true`). A port already taken on
the phone is shown as unavailable rather than moved. Closing the screen closes the listeners, as do
10 minutes in the background. Opening a different machine than last time clears the browser's
cookies, storage and cache first, so one machine's cookies never reach another's pages. The app
allows plain `http://` only to `127.0.0.1` and `localhost`. Android only for now; the ports need the
server and the agent on a release with tunnels, and show nowhere otherwise.

## The messages

The app and the fleet server hold together by example messages in
`apps/mobile/core/src/commonTest/fixtures/`. The server's tests write what the server says
(`UPDATE_MOBILE_FIXTURES=1 cargo test mobile_fixtures`, and `… cargo test --lib the_phone_app_reads`
for the assistants' lists); the app's tests write what the app sends, in `sent/requests.json`
(`UPDATE_MOBILE_FIXTURES=1 ./gradlew :core:testAndroidHostTest --rerun` in `apps/mobile`).

- **A field added to what the server says:** add it to the Rust type, set it in one example, and read
  it in the app. A field that the app leaves out goes on the list in `ContractTest.kt`.
- **A field added to what the app sends:** set it in a call in `RequestsTest.kt`. The routes of the
  lists, assistants, prompts and closing a question refuse a field they don't know, so an older
  server refuses a newer app that sends it there.
- **A field removed, or its type changed:** older apps and servers stay in use. `scripts/check-examples.py`
  compares the examples with those of the newest release and fails; if it is meant, add the line
  that it prints to `docs/removed-fields.txt`. Lines of past releases can go.

## Known gaps

- **Remote push needs your own Firebase project** ([push.md](push.md)); without it the app notices
  sessions that start waiting only while it is open, and then with an in-app banner, not a
  notification.
- iOS doesn't open a session's ports yet (a loopback listener and in-app browser there are to come).
- No live terminal attach (the terminal view's `Enter`): reply covers answering a waiting session.
- Uploading files (**File** in the composer) is Android only for now; on iOS **+** offers photos.
  An upload in progress is lost if the app is killed (pick the file again).
- Video and audio are fetched whole (up to the agent's 25 MiB cap) before they play; there is no
  streaming with range requests yet.
