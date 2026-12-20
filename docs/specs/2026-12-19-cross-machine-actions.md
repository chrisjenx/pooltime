# Cross-machine actions: files, apps and secrets from another fleet machine

Status: design, agreed with the owner on 2026-12-19. Reviewed by Fable on the same day.

## Why

Sessions run on any fleet machine, but some of what they need is on another one, most often the
owner's laptop:

1. **A file.** A session on a mini needs a file that is on the laptop.
2. **An app to try.** A session built an APK or an iOS simulator app on a mini. The owner says
   "install it on an emulator on my laptop", and it should simply happen: the emulator or
   simulator starts, the app installs and launches, and the owner plays with it.
3. **A secret.** A session needs a key that is in Bitwarden on the laptop.

The owner wants this secure, safe and fast. They also want permission asking that is not
annoying: "if we can add those permissions through the auto mode classifier, that'd be pretty
cool."

## Goals, non-goals, anti-goals

- **Goals:**
  - A small set of typed actions that a session can ask another machine's pooltime agent to do.
  - Bytes are fast: they stream over the fleet server's existing upload path, never through a
    model or a transcript.
  - Asking for permission is quiet by default. What the owner plainly asked for just happens,
    what a machine's policy allows passes silently, and only the rest asks, once, with a grant
    that is remembered for a while.
- **Non-goals:**
  - A remote shell or an SSH relay for sessions.
  - Arbitrary commands on another machine.
  - Moving whole sessions: that is `fleet move`, which already exists.
- **Anti-goals (it has failed even if it works):**
  - A compromised or prompt-injected mini can read the laptop's credentials, or any file outside
    what the laptop's owner allowed.
  - A secret ends up in a transcript, a log, `fleet.db` or a file the model can read.
  - The owner gets so many approval prompts that they approve without reading.
  - An unattended session hangs waiting for a prompt nobody sees.

## Owner decisions (2026-12-19)

- **`fleet_start` stays open on every machine, the laptop included.** Background agents start work
  from MCP and Slack listeners and need it. Fable suggested gating it; the owner declined.
- **App install is push, not a button.** When the owner asks for the app on their laptop, the
  session does it. Whether the owner asked is judged on the requesting session by Claude Code's
  auto mode classifier (rules below), not by an extra click. Fable suggested owner-pull; the owner
  declined.
- **The rest is agreed in this order:** file fetch from allowed folders, then approvals, then the
  classifier rules, then show-app, then secrets last.

## Approaches considered

| Approach | Verdict |
|---|---|
| **Typed actions run by the target's agent, as fleet MCP tools** | **Chosen.** Each action is one narrow `Command`, checked by the target machine's own policy. It reuses the relay and upload paths, so it is fast. |
| Messaging bus only (ask a laptop session via SendMessage) | Fine for coordination, but slow, has a model in the loop, and the payload would land in two transcripts. A bad fit for bytes and secrets. |
| SSH or shell relay for sessions | Too much power. Every machine token would get a shell on the laptop, so a single mistake or injected prompt could do anything. The attach relay is acceptable only because only view (owner) tokens use it. |

## The design

### Trust model

The fleet MCP server authenticates a **machine**, not a session (`fleet_mcp.rs` `handle`). Anything
the requesting machine says about itself (its session id, its classifier verdict, the user's
intent) could be forged by a compromised machine. So:

- **On the requesting session:** Claude Code's permission system and auto mode classifier. This is
  the layer that stops honest-but-wrong or injected requests quietly. It is a filter, not a
  boundary.
- **On the target machine:** its agent's policy (`[actions]` in `agent.toml`) and the owner's
  grants. This is the boundary. Only the target decides what leaves it or runs on it.
- **The owner:** approves what the target's policy doesn't already allow, from the laptop view or
  the phone. Only view and admin tokens can approve; machine tokens never can.

### The tools

All are added to the `pooltime-fleet` MCP server next to `fleet_start`. Each takes `machine` (a
name, or `@local` for the laptop-like machine, by location) and answers quickly. Anything waiting
for the owner returns `awaiting approval (<id>)` straight away, never a hang. Calling again with
the same arguments, or with `approval: <id>`, picks up the result.

1. **`fleet_fetch { machine, path, to }`**
   - Copies a file from `machine` to `to` on the caller's machine.
   - `to` must be a folder that the caller's agent already treats as a session's place: repo roots,
     worktrees, job folders (`files::session_roots` / `repo_roots`).
   - Up to 25 MiB per file at first (`files::MAX_FILE`). A folder is out of scope.
2. **`fleet_show_app { machine, artifact, platform? }`**
   - `artifact` is an `.apk`, or a simulator `.app` bundle zipped by the caller's agent, under the
     caller's session places.
   - The target starts an Android emulator (the first AVD, or `[actions] android_avd`) or boots an
     iOS simulator (a booted iPhone simulator, else `[actions] ios_device`, else the newest
     available iPhone).
   - It installs (`adb install -r`, `xcrun simctl install`) and launches the app (the launcher
     activity, `simctl launch <bundle id>`).
   - It brings the emulator window forward and answers what it did.
   - Never a host macOS `.app`; sha256 checked; size capped (default 500 MiB).
3. **`fleet_secret { machine, item }`** (last phase, sketched only):
   - Reads one item from one configured Bitwarden folder via `bw` on the target. Every request
     needs an approval, granted for at most the session.
   - The caller gets a **handle**, never the value. `pooltime secret exec <handle> -- <cmd>` puts it
     into that one command's environment, once, within minutes.
   - The value is sealed to the requesting agent's key so the server never sees it in clear, and is
     never logged or stored.

### Wire

- **New `Command`s for the target**, each gated by a new capability so older agents are skipped
  with a clear answer:
  - `ActionFetch { request_id, path, requester, profile }`: the target checks its policy, uploads
    the file to the fleet server's upload store (the agent-side upload used by moves,
    `moves/transfer.rs` `upload_pack`), and answers the upload id, size and sha256.
  - `ShowApp { request_id, upload_id, size, sha256, platform }`.
- **On the requester**, the existing `FetchUpload` pattern with a destination of `to` instead of a
  session folder. That is a new variant or a new field, still checked against session places on the
  requester.
- **`fleet_show_app`** runs the other way: the requester's agent uploads the artifact first, then
  the server sends `ShowApp` to the target.

### Target policy: `[actions]` in `agent.toml`

```toml
[actions]
fetch = true                 # answer fleet_fetch at all (default true)
fetch_roots = ["~/Downloads/share"]  # extra folders served without asking (default: none)
show_apps = true             # install and launch apps in emulators/simulators (default true on macOS)
android_avd = ""             # optional: which AVD to start
ios_device = ""              # optional: which simulator to boot
secrets = false              # fleet_secret (default false; later phase)
bitwarden_folder = ""        # the only folder fleet_secret may read
```

- **Fetch roots:**
  - **Served without asking:** the machine's repos, repo roots and the session places, as in
    `ReadFile`, plus `fetch_roots`.
  - **Anywhere else under home:** asks the owner.
  - **Never served, whatever the grants:** credentials (`files::sensitive`) and the never-shared
    hidden folders (`files::NEVER_SHARED`, `.claude*`).
- **Show-app:** `show_apps = true` lets an install through without approval. The owner's intent is
  checked on the requester, by the classifier. An Android emulator is a VM; an iOS Simulator app
  is not sandboxed (see "iOS needs no approval either" below).

### Approvals

- **What's stored:** a server-side pending-approval row with id, requesting machine, profile,
  action, exact path or item, a request hash, created time and expiry (10 minutes). It is shown to
  views and the mobile app, and pushed to the phone with a new push kind (`approval`), respecting
  the push prefs.
- **The card:**
  - It shows server-known facts (machine, action, path) as the headline, and any session-supplied
    reason labelled as written by the session.
  - Choices are **once**, **8 hours** or **always**, or deny. A grant is stored on the target and
    keyed by requesting machine + profile + action + path prefix (or item).
  - Secrets allow **once** or **this session** only.
- **Limits:** at most 6 approval asks per requesting machine per hour; more are refused with a
  readable message. The same request while one is pending reuses it.

### Auto mode classifier rules (the "not annoying" layer)

Claude Code's auto mode classifier takes user-written prose rules (`autoMode.environment`, `allow`,
`soft_deny`, `hard_deny`; keep `"$defaults"` in each). They are read only from user-scope
`settings.json`, managed settings and `--settings`. Permission allow, ask and deny rules resolve
before the classifier (<https://code.claude.com/docs/en/auto-mode-config>,
<https://code.claude.com/docs/en/permission-modes>).

- **The rules the agent offers to add** to each served profile's `settings.json` (an ask-first step
  in `pooltime agent doctor --fix` or setup; never written silently):
  - `environment`: the fleet's machines are the owner's own, and `pooltime-fleet` tools act on them.
  - `allow`: "installing and launching an app on an emulator or simulator on another fleet machine
    with `fleet_show_app` when the user asked to see or try it there".
  - `soft_deny`: "fetching a file from another machine that the user did not ask for or that isn't
    needed for the task"; "`fleet_show_app` when the user didn't ask to see the app on that
    machine"; "`fleet_secret` unless the user named that secret".
- **Permission rules:** the fleet action tools must **not** be in `permissions.allow`, which would
  bypass the classifier. The doctor warns if they are.
- **To check during build:** Fable could not confirm three things from the docs, so they are tested
  on a scratch profile first. If one fails, fall back to target-side policy plus approvals; this
  layer is then advice only.
  - whether the classifier sees MCP tool arguments;
  - whether a `CLAUDE_CONFIG_DIR` profile's `settings.json` counts as user scope;
  - how background (`--bg`) sessions surface an `ask`.

### Errors and limits

- **Target offline or asleep:** answer at once with "machine X is offline" (the registry's
  `online()`), never queue.
- **Older agent without the capability:** "machine X's pooltime is too old for fleet_fetch".
- **Every refusal names its reason.** A path outside the roots, a credentials file, or an action
  turned off gets a readable one; the tool's text is what the session reads.
- **Logs:** the server keeps no file content. It logs only the action, the machines, the path and
  the outcome.

## Settled after the builder check (my calls, 2026-12-19)

- **Where fetched files land.**
  - `to` is a folder in a session place on the requester. The file is written to
    `<to>/.pooltime-fetched/<name>`. `<name>` is the source's base name, sanitised: no path
    separators, no leading dot.
  - Writing never overwrites (a numeric suffix is added) and never goes into `.git`, `.claude*` or a
    `sensitive` path.
  - This keeps a compromised target from planting hooks or config into a repo on the laptop.
- **Long actions are jobs.**
  - Every action call gets an action id and waits up to 45 s. If it is done by then, the result
    comes back. If not, it answers `in progress (<id>)` or `awaiting approval (<id>)`.
  - A new tool `fleet_action_status { id }` (or the same call with `id`) returns the state.
  - The server keeps action rows for 1 hour.
- **Approval sequence.**
  1. The target answers a command with `needs_approval` and the facts.
  2. The server creates the pending row and pushes it.
  3. On approve, the server sends the target a `Grant` and then re-sends the action.
  4. On deny or expiry, the action fails with the reason.
  - If the target is offline when the owner approves, the grant is queued with the action and
    fails after 10 minutes like any other.
- **Machine-to-machine transfer.**
  - It extends the view upload store (`server/uploads.rs`) with a machine-made kind. The upload
    names its one destination machine, and only that machine's token may download it.
  - The source uploads; the server then sends the destination its fetch command.
  - Lifetime is 1 hour after completion, and it is deleted once fetched.
  - Quota: machine uploads share the server's existing upload space with view uploads (1 GiB at
    once); over that, refused with a message. This replaced the 2 GiB of machine uploads first
    planned here (built in phase 1).
- **What the target serves without asking.**
  - `path` is absolute or `~/…`, resolved with symlinks before the check.
  - Served silently: the machine's repos and repo roots (other fleet machines clone the same repos
    anyway) and `fetch_roots`. Not served silently: other sessions' job folders or temp dirs.
  - Anything else under home asks; credentials never pass.
- **Show-app approvals (owner, 2026-12-19).**
  - An Android emulator is a VM, so Android installs never ask.
  - An iOS simulator app runs as the owner with the host's files. ~~So the first iOS install from
    each requesting machine asks once, with "always" offered. After that, installs from that
    machine never ask.~~ (The fact stands; the approval rule was superseded on 2026-12-20, below.)
- **iOS needs no approval either (owner, 2026-12-20, re-confirmed after review).** iOS installs
  get no approval prompt or card, and no separate opt-in switch: `[actions] show_apps` (on by
  default on macOS) is the target's only switch. The owner made this choice knowing that a
  Simulator app is not in a VM: it is a native macOS process running as the owner on the target
  Mac, able to read their files, so an install runs the sending session's code as the owner
  there. Reason: the owner relies on Claude Code's auto-mode classifier on the sending session,
  which judges each `fleet_show_app` call, to catch prompt injection; the session asking ("show me
  on the iOS simulator") is the approval. The docs and the tool description say this plainly. What still holds: only a `.app` built for the simulator, from the caller's session places,
  links inside it staying inside it, zipped by the caller and unpacked on the target under the
  agent's own name after its sha256 and every archive entry are checked. Shipped as
  `actions.send_ios` (caller) and `actions.show_app_ios` (target, macOS), so an older agent on
  either side is refused with "update pooltime on <machine>" instead of being sent a zip it would
  treat as an `.apk`.
- **Grants are per requesting machine,** not per session. The server can't tell sessions apart, so
  an "always" covers every session on that machine. The card says so.
- **Versions.**
  - New capabilities: `actions.fetch` and `actions.show_app` on the target, `actions.receive` on the
    requester.
  - The server refuses with "machine X's pooltime is too old for …" when either side lacks one.
  - The server ships first, as usual. Old agents ignore what they don't advertise.

## Phases (each a PR)

1. `[actions]` config, the capability, and `fleet_fetch` for allowed roots only (no approvals yet;
   anything else is refused with "not shared").
2. Approvals: server rows, view card, mobile card, push kind, and grants on the target. Then
   `fleet_fetch` outside the roots asks.
3. Classifier rules: doctor checks and offers to write them, after testing the three open questions
   on a scratch profile.
4. `fleet_show_app`: Android emulator first, then the iOS simulator.
5. `fleet_secret`: its own short spec before building (Bitwarden unlock on the laptop, handle and
   exec, sealing).

## Left to the builder

- Exact command, field and capability names, and how the requester's `FetchUpload` destination is
  expressed.
- Emulator and simulator discovery details: SDK path, the AVD list, waiting for boot.
- How the view and app lay out the approval card (follow the question card's patterns).
- Test fixtures for the mobile app (`tests/it/mobile_fixtures.rs`).
