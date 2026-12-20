# Owner-approved `fleet_fetch`

Status: built. Builds on [Fetching files from another machine](../../fleet.md#fetching-files-from-another-machine-fleet_fetch)
and the earlier sketch in [cross-machine actions](../../specs/2026-12-19-cross-machine-actions.md#approvals);
the owner's decision below replaces that sketch where they differ.

## Problem

`fleet_fetch` refuses anything outside the target's served folders (repos, repo roots,
`[actions] fetch_roots`) and anything in a hidden folder of home or a Claude Code folder
(`not shared: … is a credentials or settings file`). A session moved to another machine needed its
own plain state files from `~/.claude-<profile>/product-feedback/` and could not get them.

Owner's decision (2026-12-19): "Yes, approval per request". A fetch refused only because the file is
in a hidden or profile folder, or outside the served roots, becomes a request the owner approves or
denies from the phone app or the fleet view. Credentials can never be approved.

## Decisions

- **What can be asked for.** A fetch `served_file` refuses with `not shared:` is checked again by
  `approvable_file`: it must resolve (links followed) to a regular file of at most 25 MiB, and
  neither the path given nor the resolved one may be a credentials path (`never_approvable`). Missing,
  too big, not a regular file, `[actions] fetch = false` and credentials keep today's refusal, and no
  request is made.
- **Credentials: never.** `never_approvable` is `files::sensitive` (tightened, below), `/dev`,
  `/proc`, `/sys`, the whole of `~/.pooltime` (pool and fleet tokens, `agent.toml`), and
  credential files that hidden folders hold: `.claude.json`, a profile's `settings.json` and
  `settings.local.json` (their `env` and `apiKeyHelper` can hold keys), `auth.json` (Codex),
  `hosts.yml`/`hosts.json` (gh, Copilot), `~/.config/gcloud`, `~/.config/op`,
  `~/.config/rclone`, `~/.config/gh`, `~/.config/hub`, `~/.local/share/keyrings`, password stores
  and browsers' profile folders. `files::sensitive` gains Java/Android keystores (`.jks`,
  `.keystore`), Safari's `.binarycookies`, `credentials`, `credentials.toml`, `credentials.db`,
  `access_tokens.db`, `application_default_credentials.json`, `.vault-token`, `.boto`, `.s3cfg`,
  `.dockercfg`, `.htpasswd`, `secrets.json`/`.yml`/`.yaml`, `web data`, `local state`; these apply
  to every reader (the file browser too), since none is ever a file to show.
- **One request per fetch, for that exact file, once.** The request names the resolved path, its
  size and why it isn't shared, plus the asking machine, its profile and (when the session passed
  its id) the session's name. Approving lets that one fetch through; nothing is remembered, so the
  next fetch of the same file asks again. Deny or no answer fails the fetch with the reason.
- **Expiry: 30 minutes** (`Settings::approval_wait`), then the fetch fails `the owner didn't answer
  within 30 min`.
- **Same file, approved file.** The target hashes the file when it asks (SHA-256, size, mtime,
  resolved path). On approval the server sends the fetch again with those facts; the target resolves
  the path again, refuses if it resolves elsewhere, opens it without following links, checks size and
  mtime on the open file, hashes it and compares, then uploads that same open file. The server also
  checks the upload's SHA-256 against the approved one before the asking machine downloads it.
- **Tool shape.** `fleet_fetch` answers at once when the owner is asked:
  `awaiting owner approval (<id>): …` with what was asked and when it expires. `fleet_action_status`
  with that id waits up to 45 s while the request is open (so polling is not a busy loop), then
  answers the state: fetched, failed (denied, expired, changed) or still awaiting. `fleet_fetch`
  takes an optional `session` (`$CLAUDE_CODE_SESSION_ID`) so the owner sees which session asks;
  only a session the calling machine lists counts.
- **Limits.** The asks count as running fetches (at most 4 per machine at once), at most 6 asks
  per asking machine per hour, and a second ask for the same file from the same machine while one
  is open is refused, pointing at the open one.
- **Who answers.** Only a view or admin token that was joined (the phone app, `pooltime
  view`): never a machine token, never one of the server's internal tokens (plugins).
  `POST /fleet/v1/approvals/{id}` with `{"approve": true|false}`.
- **Protocol and capabilities.** The agent lists `actions.fetch_approval` (with fetch on and
  `[actions] fetch_approvals = true`, the default). Only to such an agent does the server send
  `ActionFetch { ask: true }`; the agent answers a refusal with `approval: {path, size, mtime_ms,
  sha256, reason}`, and takes `ActionFetch { approved: {…} }`. Older agents keep today's refusal; an
  older server never sends `ask`, so a new agent refuses as before. The server lists
  `fetch_approvals` in `server_capabilities` and the open requests in `Snapshot::approvals` (left
  out when empty), so views and the app show them live.
- **Notifications.** One push per request through the existing sender (category "needs you",
  following each device's settings): "File request". With `include_names`, the body names the
  session, the machines and the file's base name; never the full path on a lock screen.
- **UI.** The view shows a line above the list while requests are open; ctrl+n opens a picker
  (approve / deny) on the oldest. The app shows a card at the top of the sessions list with the
  session, machines, each file (path, size), the reason, the expiry, and Approve / Deny.
- **Audit.** The server logs each request, decision (and who made it), expiry and refusal with the
  action id, machines, paths and sizes; never content.
- **In memory.** As actions are: a server restart forgets open requests (their fetches fail when
  the session checks).

## Not done

- No standing grants ("always", "8 hours"): the owner asked for per request.
- No folder fetches; one file per request (the request's file list has one entry).
