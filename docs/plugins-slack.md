# Claude Jobs: Slack for waiting sessions

Claude Jobs is pooltime's built-in `slack` plugin. It sends you a Slack DM when a Claude Code
session on any of your machines is waiting on you, and lets you answer, watch, stop and start
sessions from Slack. It covers every machine of your fleet and every Claude config dir their
agents report; without a fleet it covers this machine alone.

It runs inside the pooltime daemon like any other plugin (see [plugins.md](plugins.md)) and talks
to Slack directly: the Web API over HTTPS and Socket Mode over a websocket. Nothing has to be
reachable from the internet.

## Setup (about 10 minutes)

### 1. Create your Slack app

Everyone needs **their own app**. Socket Mode hands each click and message to just one of an
app's connections, so a shared app would lose about half of each person's clicks, and its bot
token could read everyone's DMs with it.

1. Open <https://api.slack.com/apps> → **Create New App** → **From a manifest**, pick your
   workspace.
2. Paste [`crates/pooltime-plugin-slack/slack-app-manifest.yaml`](../crates/pooltime-plugin-slack/slack-app-manifest.yaml).
   Rename it if you like ("Claude Jobs (Sam)") so colleagues' apps are told apart.
3. **Install to Workspace** and allow.

### 2. Get the tokens

| Secret | Where in the app settings | Looks like | Needed |
|---|---|---|---|
| `bot_token` | OAuth & Permissions → Bot User OAuth Token | `xoxb-…` | yes |
| `app_token` | Basic Information → App-Level Tokens → Generate, scope `connections:write` | `xapp-…` | for buttons, modals and thread replies |
| `user_token` | OAuth & Permissions → User OAuth Token | `xoxp-…` | optional: deletes your own thread replies with their card, and reads a manual Do Not Disturb pause |

Store them in the macOS Keychain (each command prompts for the value, so it never lands in your
shell history):

```sh
security add-generic-password -s pooltime-slack -a bot-token -w
security add-generic-password -s pooltime-slack -a app-token -w
security add-generic-password -s pooltime-slack -a user-token -w   # optional
```

On Linux, or if you prefer files, put each token alone in a file only you can read
(`chmod 600`), for example `~/.config/pooltime/slack-bot-token`.

### 3. Your Slack member id

In Slack, open your profile → **⋮** → **Copy member ID** (`U0123456789`). Or give your Slack
email instead (`user_email`); the bot then looks the id up (scope `users:read.email`).

### 4. Configure and enable

Add to pooltime's `config.toml`:

```toml
[plugins.slack]
user = "U0123456789"              # or: user_email = "user@example.com"
# Optional, with their defaults:
# grace = "15s"                   # blocked this long before a card
# remind_after = "3h"             # "0s" turns reminders off
# quiet_hours = "slack"           # "slack" (your Do Not Disturb, else 22:00-08:00), "22:00-08:00", or "off"
# presence = true                 # no card while you're in the session
# defer_to_app = true             # no card when the pooltime app already gets the push (below)
# escalate_after = "off"          # or e.g. "15m": post the card anyway once still waiting this long
# self_check = "1h"
# models = ["opus", "sonnet", "haiku"]
# linear_workspace = "acme"       # both set: ACME-123 links to Linear
# linear_prefix = "ACME"

[plugins.slack.secrets]
bot_token = { keychain = { service = "pooltime-slack", account = "bot-token" } }
app_token = { keychain = { service = "pooltime-slack", account = "app-token" } }
user_token = { keychain = { service = "pooltime-slack", account = "user-token" } }   # optional
# Files instead: bot_token = { file = "~/.config/pooltime/slack-bot-token" }
```

Then:

```sh
pooltime plugin enable slack      # grants what it asks for (below) and starts it
pooltime plugin list              # state, restarts
pooltime plugin logs slack -f     # what it did, and why not
```

The daemon picks the change up within a few seconds; no restart needed. Run it on the machine
whose daemon sees your whole fleet (the fleet server, or a machine that joined as a view). Run it
on **one** machine only: two copies on one Slack app would split clicks and double-post cards.

Capabilities it asks for: `sessions:read`, `sessions:peek` (open question, latest text, tool
calls), `sessions:reply`, `sessions:control` (Stop), `sessions:start` (Start a job…),
`files:read` (images a session points at) and `presence:read` (keyboard/mouse idle on this
machine, and whether your phone gets pooltime's push notifications).

## When you get a card

- A session gets a card when it has been waiting on you (`blocked`) for `grace` (15 s), unless
  you're in it. "In it" means this machine had keyboard or mouse input in the last 3 min **and**
  either the session is attached somewhere (`claude attach`, which is also how fleet views open
  sessions) or you typed into it in the last 5 min. Where idle time is unknown (Linux, a
  headless host) only "attached and typed into" counts. While you're in it, it looks again every
  30 s.
- **The DM only shows what needs you.** One card per waiting session, posted at the bottom of
  the DM (that post is what notifies you). It is deleted once the session has stopped waiting for
  60 s, or at once when you answer from Slack. A session that asks again within those 60 s keeps
  its card, edited in place. History stays in the Home tab and the session itself.
- Your own thread replies are deleted with their card when the user token is set; without it,
  Slack leaves a "message deleted" stub.
- Cards are remembered when the plugin restarts: cards whose session still waits are kept, the
  rest are deleted. When pooltime itself restarts they may be posted again.

## With the pooltime app on your phone

If the fleet server sends push notifications ([docs/push.md](push.md)) and your phone is
registered for them, you'd hear about a waiting session twice: a push and a Slack card. By
default Slack steps back:

- When a card is due, the plugin asks the fleet (`host.push`) whether it pushes `needs_input` to
  at least one device of any of your views. If it does, **no card**. The answer is cached for a
  minute.
- **Escalation** (off by default): with `escalate_after` set, say `"15m"`, a session still
  waiting that long after it started waiting gets its card once, as usual (quiet hours and
  "you're in it" still apply), so nothing sits unnoticed for long. That card gets no
  `remind_after` reminder; it is the reminder. Once the session stops waiting (you answered on
  the phone), nothing is posted. Unset or `"off"`, Slack leaves those sessions to the app.
- **Fails open:** push off on the server, `needs_input` not among its `events`, no registered
  device, or the fleet can't be reached (or the daemon is older than this feature): cards post
  exactly as before.
- `defer_to_app = false` always posts cards.

Only the cards duplicate a push. Everything else is unchanged: watch messages, thread replies and
notes, answers and launch confirmations, the Home tab and the self-check message. The plugin never
posts for finished sessions, which the app may also push.

Escalation timers live in memory: after a plugin restart, a session that still waits starts a new
`escalate_after` from then.

## What a card shows

- The header: session name, repo, the **machine** it runs on, how long it has waited. When your
  fleet's sessions span more than one Claude Code profile ([docs/fleet.md](fleet.md#profiles)),
  the header and the notification text also name the session's profile ("Work · Fix login needs
  you on mini-1").
- The session's latest message since your last one: what it posted right before asking, such as
  a summary, mocks or links. Long messages keep their end, where the ask usually is. Markdown is
  converted for Slack. `#1234` links to the PR in the session's GitHub repo; ticket ids like
  `ACME-123` link to Linear when `linear_workspace` and `linear_prefix` are set. Local file links
  show as names.
- Local images the session pointed at since your last message (mocks, screenshots;
  png/jpg/gif/webp, up to 4, 6 MB each) are read from its machine and uploaded into the card's
  thread, and deleted with it. This needs the `files:write` scope; without it the thread says so
  once.
- Then the ask: each question, or the session's "needs" line in bold.
- **Reminders:** a card still unanswered after `remind_after` (3 h) is re-posted at the bottom
  once, which notifies you again; after that it stays quiet until the session asks something new.
- **Quiet hours follow your Slack Do Not Disturb**: its schedule, plus a manual pause when the
  user token is set. New cards and reminders wait until it ends, then post together; cards
  already up are still edited. The status is re-read at most every 10 min (scope `dnd:read`). If
  Slack can't be read, quiet hours are 22:00-08:00 and the self-check says why. Set
  `quiet_hours = "22:00-08:00"` for a fixed window, or `"off"`.

## Answering from Slack

- **Question prompts:** each question is listed once on the card.
  - One question with one answer: a button per option, plus **Other…**. The "(Recommended)" option comes first
    and is highlighted.
  - Several questions, or one that takes several answers: **Answer…**, plus **Go with recommended** when every question has a
    recommended option.
  - **Answer…** opens a form mirroring the terminal dialog: each question's options (radio
    buttons, or checkboxes for pick-any questions), plus "Or answer in your own words". A
    question left blank is flagged before sending. Several answers go as one line,
    "Question = Answer; …": Claude Code files one reply under the dialog's first question and closes
    the dialog, so each answer has to say which question it is for.
- **Suggested reply** button when Claude Code offers one, and **Stop job** (asks to confirm).
- **Dismiss** hides a card without answering. The session keeps waiting (still in the Home
  tab); you get a fresh card when it asks something new.
- **Thread reply:** any text in a card's thread goes to that session, as your next message
  (of a message with a file, only the text).
- Every form opens at once with "Loading…" and fills in a moment later, so a slow machine never
  makes Slack reject the click.

## Watching and starting jobs

- **Watch** posts a temporary live message: the session's latest text plus its last 12 tool
  calls (⏳ running, ✓ done, ✗ failed), updated at most every 2 s. It ends after 30 min, when the
  session finishes, or on **Stop watching**, and is then deleted. Tool output is never posted;
  summaries are short, and anything after `Bearer `, `xoxb-`, `ghp_`, `sk-`, `token=` and the
  like is masked.
- **Home tab:** a live list of sessions on all machines (30 at most), waiting ones first, each with
  **Reply…**, **Watch** and **Stop**. It refreshes when a session's state changes; activity
  changes at most every 15 s.
- **Start a job…** on the Home tab: prompt, repo, model and an optional name. The repo picker
  lists `machine · repo` for every machine, plus "the fleet picks" entries that start it where the
  fleet's `start_on` says (a remote machine unless you changed it). A confirmation only you can see says where it started.

## Self-check

Hourly (the first a minute after start) Claude Jobs checks that the bot and user tokens pass
`auth.test`, that Socket Mode hasn't been down for more than 5 min, that pooltime can see your
sessions, and that Do Not Disturb can be read. Problems go to the DM as one message, deleted once
everything works again. When Slack itself is unreachable it can't tell you there: look at
`pooltime plugin logs slack`.

## Migrating from a standalone Slack notifier

If you ran a standalone tool that DMed you about waiting Claude Code jobs (a launchd job with
its own Slack app and Keychain tokens), Claude Jobs replaces it. To switch:

1. **Stop the old tool first** (two copies on one Slack app split your clicks and double-post):

   ```sh
   launchctl bootout gui/$(id -u)/<old-launchd-label>
   ```

   Its label is in `~/Library/LaunchAgents/<old-launchd-label>.plist`; remove that plist too so
   it doesn't come back at login. Keep `<old-tool-dir>` until you're happy, then delete it.
2. **Reuse your Slack app**: open it at <https://api.slack.com/apps> → **App Manifest**, paste the
   new manifest, save, and reinstall if Slack asks. Or create a fresh one as above.
3. **Keep your tokens** by copying them from the old Keychain items into the new ones (or point
   the `[plugins.slack.secrets]` references at the old service and accounts directly):

   ```sh
   security find-generic-password -s <old-service> -a bot-token -w   # copy the value…
   security add-generic-password -s pooltime-slack -a bot-token -w   # …and paste it here
   ```

   Same for `app-token` and `user-token`.
4. Copy your settings into `[plugins.slack]` (your Slack user id → `user`, the wait before a
   ping → `grace = "15s"`, reminders → `remind_after = "3h"`, quiet hours →
   `"22:00-08:00"` / `"off"` / `"slack"`, Linear links → `linear_workspace` / `linear_prefix`).
5. `pooltime plugin enable slack`, then answer a test question from Slack.

What changed:

- **Every machine and config dir**: the fleet's sessions, not one machine's `config_dirs`; the
  card shows the machine. No kqueue on job files: pooltime's session events drive it.
- **Config** lives in pooltime's `config.toml`; tokens are secret references there, not fixed
  Keychain items.
- **Answers** go through pooltime (`sessions.reply`) to the session's own machine, not the
  local Claude daemon's control socket.
- **Start a job…** asks pooltime to start the session (on a machine you pick, or wherever the
  fleet places it) instead of running `claude --bg` in a login shell; repos come from the fleet
  agents, not `launch_root`.
- **Linear links** need both `linear_workspace` and `linear_prefix`; there is no default prefix.
- **Forms open at once** with a loading view (reading the session before opening a form can
  outlast Slack's 3-second trigger and fail with `expired_trigger_id`).

What's gone:

- `--cleanup`: cards are tracked in the plugin's store and cleaned up on start.
- `--dry-run`, `--peek`, `--check`: use `pooltime plugin logs slack`, the self-check DM and
  pooltime's own session views.
- The macOS notification when Slack is down: a daemon (possibly on a headless server) must not
  pop notifications; it's in the plugin log and `pooltime plugin list`.
