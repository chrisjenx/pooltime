# MCP sign-in broker on the fleet server

Status: built. This replaces the "MCP gateway" proposal in
[the config sync design](2026-12-18-fleet-config-sync-design.md#proposed-not-built-an-mcp-gateway-on-the-pool-host):
it proxies the remote HTTP servers and does not run stdio clients. User docs:
[fleet.md, the MCP broker](../../fleet.md#one-sign-in-for-every-machine-the-mcp-broker).

## Problem

MCP servers that use OAuth (remote HTTP servers such as the Slack and Linear plugins' servers, or a
self-hosted MCP server at an https URL) need a browser sign-in on every machine. Signing in on each
machine by hand is too much work. Copying tokens doesn't work: refresh tokens rotate, so two
holders of one refresh token revoke each other, the same failure the pool's accounts avoid
(`accounts export --transfer`).

## Decision

The fleet server (always on, at a public HTTPS URL) is the only holder of each upstream's refresh
token. It proxies every machine's MCP traffic to the upstream with its own access token.
Machines authenticate to it with their existing fleet machine token.

```
Claude Code (mini) --[fleet token via headersHelper]--> fleet server /fleet/v1/mcp/<profile>/<name>
                                                          | broker's access token
                                                          v
                                                        upstream MCP server
```

The laptop keeps its own direct sign-ins. Each is a separate client registration with the
authorization server, so the two never share a refresh token.

## Server

- **Store.** `<fleet dir>/mcp.db` (SQLite, 0600) holds two tables.
  - `mcp_grants(profile, name, url, client…, access_token, refresh_token, expires_ms, status,
    error, updated_ms)`.
  - `mcp_logins(state_hash, profile, name, url, verifier, redirect_uri, client…, expires_ms)`.

  The tables are separate from `sync.db`. `pooltime server mcp …` works on the file directly,
  like `server secret`: a CLI process writes a pending sign-in and the running server's callback
  completes it.
- **Sign-in** (`start_login`):
  1. Send an unauthenticated `initialize` POST. Its 401 `WWW-Authenticate` gives
     `resource_metadata` and `scope`. Otherwise use `/.well-known/oauth-protected-resource{path}`,
     then the root form.
  2. From that metadata take `authorization_servers[0]`, `resource` and `scopes_supported`.
  3. Fetch the authorization server's metadata: `oauth-authorization-server{path}`, then
     `openid-configuration{path}`, then `{issuer}/.well-known/openid-configuration`. With no
     resource metadata at all, fall back to the 2025-03-26 defaults (`/authorize`, `/token`,
     `/register` on the MCP server's origin).
  4. If the server advertises PKCE methods, refuse it unless they include S256.
  5. Register by dynamic client registration (public client, `token_endpoint_auth_method: none`,
     redirect `<public URL>/fleet/v1/mcp-callback`), or use the given `--client-id` (and secret).
  6. Use PKCE S256, a random `state` (32 bytes, stored only as a SHA-256), the `resource`
     parameter on every authorize, token and refresh request, and the scope given or advertised.
  7. The link expires after 10 minutes, long enough to open it on a phone.
- **Callback** `GET /fleet/v1/mcp-callback` takes no protocol header and no token, because a
  browser calls it.
  - It takes the pending row out in one transaction, so a `state` works once.
  - An unknown, replayed or expired `state` gets 400 and changes nothing.
  - It exchanges the code and stores the grant.
  - Error pages carry an OAuth error code at most, never a body.
- **Refresh** (`Broker::access_token`) runs when the token expires within min(60 s, lifetime/2),
  or when the upstream refused the current token.
  - Locks: one `tokio::Mutex` per (profile, name), then a `flock` on
    `mcp-locks/<sha256>.lock`, because a seamless restart runs two processes for a moment. After
    each lock the grant is re-read, so the callers that queued up behind a refresh take its
    result: one refresh for any number of concurrent requests.
  - A rotated refresh token replaces the old one, and an answer without one keeps the old one.
  - `invalid_grant`, `invalid_client` or `unauthorized_client` means `needs_login`. Network
    errors and 5xx mean `error`, and the refresh token is kept, following the pool's invariant
    that network errors never mean `needs_login`.
- **Proxy** `/fleet/v1/mcp/{profile}/{name}` (any method) sits outside the protocol-version gate,
  because Claude Code doesn't send that header.
  - Machine tokens only: no token gets 401, another role gets 403.
  - The request body is held (up to 16 MiB) so a request the upstream refused with 401 can be
    sent once more after a forced refresh.
  - Allow-listed request headers: `accept`, `content-type`, `mcp-session-id`,
    `mcp-protocol-version`, `last-event-id`.
  - Allow-listed response headers: `content-type`, `mcp-session-id`, `mcp-protocol-version`,
    `cache-control`, plus `x-accel-buffering: no` for reverse proxies.
  - The body is re-streamed as it arrives. There is no total timeout, only a 120 s wait for
    headers.
  - An upstream that refuses a fresh token gets 502 with "sign in again".
- **Management** (behind the protocol gate):
  - `GET /fleet/v1/mcp-broker[?profile=]` works with any token and never returns tokens.
  - `POST /fleet/v1/mcp-broker/{profile}/{name}/login` needs a machine or admin token, and
    `DELETE …/{profile}/{name}` an admin token (see "After review").
  - The capability `mcp_broker` is advertised in the snapshot.
- **Logs** carry profile, server name, the principal's name and an OAuth error code at most. A
  test captures the server's logs and answers through a whole flow (sign-in, proxy, stream,
  forced refresh, sign-out) and finds no token, code, `state` or fleet token.

## Agent

- Every minute (with secrets), `GET /fleet/v1/mcp-broker?profile=<default profile>`. Each name
  not skipped gets an entry:
  `{"type":"http","url":"<server>/fleet/v1/mcp/<profile>/<name>","headersHelper":"<pooltime> agent mcp header --fleet-dir <dir>"}`.
  The entry is written into the default profile's `.claude.json` (`patch_json_keys(["mcpServers"])`).
  - The helper prints `{"Authorization":"Bearer <machine token>"}`. It does so only when
    `CLAUDE_CODE_MCP_SERVER_URL` starts with its own server's proxy prefix, and never to a
    terminal.
  - The token never lands in `.claude.json`.
  - An `Authorization` header from a helper makes Claude Code skip its own OAuth.
- The name's previous entry is saved in `mcp-broker-<profile>.json` before anything is written,
  and restored when the name stops being brokered. An entry the owner changed in the meantime is
  left alone.
- Revoked token (401): the entries are taken out. Older server (404) or a network error: nothing
  changes.
- **Opt-out:** `[mcp_broker] use = auto|on|off`, `skip = [names]`
  (`pooltime agent mcp use …`). With `auto`, every role but `light` uses the broker, so the
  laptop keeps its own sign-ins by default.
- **Pinned fleets:** Node's TLS checks the system's authorities, so Claude Code can't reach a
  server with a self-signed certificate. The agent writes no entries under pinned trust and logs
  why. A loopback relay in the agent would lift this. It wasn't built: a public server doesn't need
  it.

### Plugin servers

These are the Claude Code docs as of 2026-12. From `/docs/en/mcp`, *installation scopes*:

- A server defined in several places is connected once, from the highest-precedence source:
  local, project, user, plugin, then claude.ai connectors.
- The three scopes are matched by name; plugins and connectors are matched by endpoint (URL or
  command).
- Plugin servers are registered as `plugin:<plugin>:<server>`.

So a user-scope `linear` pointing at the broker doesn't replace the plugin's server: their URLs
differ, and so do their names. Options:

| Option | Verdict |
|---|---|
| Same name in user scope | No effect on a plugin; both load |
| Same URL in user scope | Would dedupe, but the URL must be the broker's |
| `/mcp` disable toggle (`disabledMcpServers` in `~/.claude.json`) | Per project; not for every session |
| `enabledPlugins: false` | Drops the plugin's skills and commands too |
| `deniedMcpServers: [{"serverUrl": U}]` in the profile's `settings.json` | **Chosen**: honoured from user settings ("Users can still block servers with `deniedMcpServers` entries in their user settings"); blocks whatever talks to the upstream directly, plugin copy included, and nothing else |

The agent adds the upstream URL (as given, and with and without a trailing slash) and removes
only the entries it added. While it has entries there, `deniedMcpServers` is a machine-local key
for config sync, so the laptop's plugin servers are never blocked. Broker entries themselves are
machine-local in sync (`local_entry`): their URL names the proxy. The fleet's entry with the same
name (the laptop's direct one) is carried through the shared copy and never applied on top of the
broker entry.

## After review (overrides the sections above where they differ)

- **Giving a name back follows the fleet.** With config sync through the server on, a name the
  broker gives back takes the agreed shared entry (`sync::agreed_mcp_servers`), merged over the
  saved prior's local-only fields (`sync::unbroker_entry`, the same as applying the shared copy).
  If the fleet has no entry, a local prior comes back, or nothing. Without sync the prior comes
  back, or nothing. So a mini un-brokering after the laptop added or edited the name neither
  pushes a deletion nor rolls the edit back (two-engine test).
- **Owner edits.** The agent records the entry it last wrote for each name. A current entry that
  is neither that nor the entry it would write now is the owner's: never overwritten. The name is
  *released* on this machine (its denial goes) until `pooltime agent mcp use`, which re-brokers
  it with the owner's entry as the prior.
- **Deny entries** are the normalised upstream URL (lower-case scheme and host, no default port,
  query, fragment or trailing slash), the same with a trailing slash, and the URL exactly as
  signed in when it differs (`deny_urls`). The plugin match in `agent mcp list` and the runner's
  warning use the same comparison (`denied_by`). A URL with `*` (Claude Code's deny wildcard) or a fragment
  is never brokered. An identical deny entry the owner already had is not taken over, so it is
  never removed. Agents warn when no installed plugin's `.mcp.json` uses the URL.
- **Discovery checks** (RFC 9728 §3.3, RFC 8414 §3.3):
  - the `resource_metadata` from `WWW-Authenticate` must be on the MCP server's origin;
  - the metadata's `resource` must equal the URL or be a path prefix or the origin of it;
  - the authorization server's `issuer` must equal the URL it was derived from.
- **Addresses.** Every connection goes through a resolver that drops private, link-local, CGNAT,
  unspecified, multicast, broadcast, reserved (240/4), benchmarking (198.18/15), site-local
  (fec0::/10), NAT64 (64:ff9b::/96, 64:ff9b:1::/48) and 6to4 (2002::/16) addresses (IPv4-mapped IPv6 included).
  The clients ignore proxy environment variables (`no_proxy`), so the resolver sees every host. Loopback is
  dropped too, unless the MCP URL itself is loopback. Literal IPs are checked the same way.
  Login preflights DNS for a clear error; transport errors stay coarse classes.
- **Refresh.**
  - The refresh and its save run in a detached task holding both locks, so a dropped request
    can't lose a rotated refresh token.
  - The save is an `UPDATE` (a sign-out meanwhile isn't undone), retried 5 times, then logged as
    an error.
  - A non-refused failure backs off for 5 s, doubling to 5 min. Meanwhile callers fail at once,
    or keep a still-valid token.
  - The callback saves under the same locks.
- **Authority.** Adding a name, re-signing it to a different URL (`same_url`: the whole URL,
  query included) and signing it out need an admin token; a machine token may only sign an
  existing name in again at the same URL. (Admin-only sign-out closes "sign out, then add it
  again at another URL".) There is no `agent mcp logout`; `agent mcp login NAME` takes the URL
  from the server's list.
- **A `.claude.json` that doesn't parse** aborts the agent's pass before anything is written or
  saved, so a half-written file can't release every name; a missing one means no entries. State
  is saved before the write (names, priors, the entries about to be written, but only releases
  already on record) so a crash can't lose a prior, and the pass's new releases are saved only
  after the write succeeds. `written` also changes only after the write: a name saved in
  `names` without a `written` entry was never written, so what is there is still its prior,
  not an owner's edit, and the next pass brokers it.
- **Stale sign-ins.** A pending sign-in records the name's URL when it started
  (`replaces_url`); the callback, under the server's lock, saves only if the name still has that
  URL (or still has none), so a machine's sign-in can't undo an admin's change or sign-out.
- **Helper visibility.** Refusals go to `<fleet dir>/mcp-helper.log` (capped, no tokens).
  `agent mcp list` runs each entry's helper as Claude Code would and reports `helper OK` or the
  reason.
- **Uninstall.** `pooltime agent service uninstall` runs the same give-back path.
- **Ownership.** The CLI chowns `mcp.db` and `mcp-locks` back to the fleet dir's owner when run
  as root, and warns otherwise.

## Trade-offs

- **Availability.** While the fleet server is down, brokered MCP servers are down on every machine
  using them. Inference is unaffected (the pool doesn't go through the broker), and so are
  machines that opted out.
- **Visibility.** The server sees every brokered tool call and result. It already holds machine
  tokens that can push hooks to every machine, so this adds no new trust boundary. It is
  documented in the security model.
- **Scope.** Only streamable-HTTP servers are supported: no stdio, and not the older HTTP+SSE
  transport with its relative `endpoint` event. The pooltime MCP is proxied separately: see
  [Per-repo grants and the pool's MCP](#per-repo-grants-and-the-pools-mcp).

## Per-repo grants and the pool's MCP

Added after the first release (overrides the sections above where they differ).

### Repo-bound grants

- **Why.** Some servers are signed in per project (one Sentry organisation per project, say). A
  user-scope entry can't tell repos apart.
- **Key.** A grant is keyed by `(profile, name, repo)`, `repo` being `''` for the user-wide grant
  or the repo key config sync uses (`git__<host>__<owner>__<repo>`, every byte outside
  `[A-Za-z0-9.-]` as `%XX`; `path__<dir>` for a folder with no origin). `server mcp login --repo`
  takes that key or a remote URL, normalised by the same code as sync. One name can hold a
  user-wide grant and any number of repo-bound ones, each with its own client, tokens, lock and
  backoff. The file lock's hash for `repo = ''` is unchanged, so an upgrade overlapping an older
  process still shares its lock.
- **Schema.** `mcp_grants` gains `repo TEXT NOT NULL DEFAULT ''` and the primary key
  `(profile, name, repo)`; `mcp_logins` gains `repo`. An older database is migrated on open, in
  one `BEGIN IMMEDIATE` transaction (SQLite can't change a primary key in place: a new table,
  copy, drop, rename). The migration logs a warning: an older process still running in a
  restart's overlap saves with `ON CONFLICT (profile, name)`, which no longer matches a key, so
  its sign-ins and refreshes fail until it exits.
- **Routes.** The proxy for a repo-bound grant is `/fleet/v1/mcp/{profile}/{name}/repo/{repo}`
  (`%` in the key written `%25`); the user-wide URL is unchanged. `GET /fleet/v1/mcp-broker`
  lists repo-bound grants only with `?repos=1`, so an older agent never writes one at user scope.
  Login, logout and the admin-only rules take an optional `repo`.
- **Where Claude Code reads local scope** (verified live on Claude Code 2.1.353): `projects[key]`
  is keyed, and trusted, by the main worktree's git root. A session in a linked worktree or a
  subfolder uses the root's key; keys for their own paths are never read. Outside git the key is
  the session's exact folder, with no walk-up.
- **Agent.** The agent maps repo keys to its checkouts (`sync::repo_key` over the same folders as
  project memory) and each checkout to its local-scope key (`local_scope_root`: the main
  worktree's root from `git rev-parse --git-common-dir`, canonicalised: symlinks resolved, case
  as on disk; for a linked worktree whose common dir isn't named `.git`, a bare repo's, the
  common dir itself, as Claude Code keys it). A git-bound grant goes into that one key, and so
  does a `path__` grant of a repo with no origin when its folder is the repo's top. A plain folder's grant (`path__…`) also
  goes into the project keys Claude Code has below it, except those in a git repo of their own
  (a `.git` between them and the folder); never below the repo roots folder (`path__.`); and a
  `path__` key for a folder inside a git repo is skipped (it would bind the whole repo). Where two
  grants of one name reach a key, the one bound deepest wins. Each project path has its own
  written/prior/released state in `mcp-broker-<profile>.json` (`projects`), with the same rules
  as user scope: names and priors are saved before the write and `written` only after it, an
  owner edit releases the name there, a `.claude.json` that doesn't parse aborts the pass, and a
  project key Claude Code dropped is forgotten. A `projects[key]` or `mcpServers` the agent had
  to make (`made_project`, `made_servers`) goes again with its last entry. Only the
  `mcpServers` and `projects` top-level keys are rewritten.
- **Give-back** mirrors user scope through `Agreed { user, projects }`: `projects` looks up the
  fleet's agreed `mcpServers` of a project path, and a name given back takes that entry (this
  machine's own fields kept) when there is one, else what it held before. With config sync on,
  the agent passes `sync::agreed_project_servers`: the repo's agreed
  `repos/<key>/claude-project.json`, found by the main checkout config sync recorded for it.
- **Deny.** The upstream URL goes into `deniedMcpServers` as for user-wide grants. Verified live:
  an exact-URL deny silently drops a same-URL `.mcp.json` server, while a local-scope server of
  the same name at another URL (the broker's) connects. So it also drops a same-URL `.mcp.json`
  server in other repos on the machine: documented as a limit, and `agent doctor` names the ones
  in this machine's repos.
- **Trust.** Verified live: in an untrusted folder Claude Code lists a local-scope server but
  never runs its `headersHelper`. Fleet repos are trusted by setup (`agent trust`).
- **Sync.** Repo-bound entries live in `projects`, which config sync never shares; the
  per-project sync another change adds uses `is_broker_entry` / `local_entry`, which already
  keep broker entries local.

### The pool's MCP

- **Route.** `/fleet/v1/pool-mcp` (machine tokens only; views 403, no token 401) passes the
  request in-process to the pool's `POST /mcp` with the pool's MCP key and loopback `Host`,
  forwarding the same request and response headers as the broker proxy. Only a fleet server
  running inside `pooltime serve` has a pool; `[fleet] pool_mcp = false` turns it off. The
  broker list says `pool_mcp: true`, or why not (`pool_mcp_off`).
- **Tools.** An allow-list at the proxy: `[fleet] pool_mcp = "read"` (the default) lets through
  `pool_health`, `pool_usage`, `usage_by_project`, `recent_errors`, `explain_request` and
  `explain_routing`; `"full"` adds `set_weight`. `start_relogin` never (its callback is the pool
  host's loopback). `tools/list` answers are filtered, other `tools/call`s get a JSON-RPC error
  without reaching the pool, and the message passed on is the one parsed (so the pool sees the
  name checked); a batch is refused. The read tools cover the whole pool, every machine's
  projects and errors included: acceptable in one owner's fleet, and documented.
- **Agent.** When offered and the broker is used here (and `pooltime` isn't in `--skip`), the
  agent writes a user-scope `pooltime` entry pointing there with the usual `headersHelper` (the
  helper answers for exactly that URL too). It never touches a `pooltime` entry it didn't write
  (a local pool's, from `connect`), and an owner edit or delete releases it. Its state is
  `mcp-pool-<profile>.json`, whose `written` is saved only after the write (a failed write
  then isn't taken for the owner's deletion; after a crash, an entry at the wanted URL counts as
  the agent's). A pinned fleet server, a standalone one, or the opt-out leaves it
  off; `agent mcp list` and `agent doctor` say why.
- **Sync.** The `pooltime` entry is already machine-local for config sync.

## Testing

All of these run with no external network. The fake MCP and authorization server is axum on
`127.0.0.1:0`.

- Sign-in through the API:
  - discovery via `WWW-Authenticate`;
  - dynamic registration;
  - the link's `redirect_uri`, S256, `resource` and scope;
  - the callback;
  - a replayed `state` and an unknown `state` both get 400.
- The proxy:
  - 401 without a token, 403 for a view, 404 for an unknown name;
  - `Mcp-Session-Id` passes both ways;
  - cookies and `set-cookie` are dropped;
  - the upstream sees only the broker's token;
  - SSE events arrive one by one while the upstream is still sending.
- Refresh:
  - twelve concurrent requests on an expiring token lead to exactly one refresh. The fake rotates
    and refuses the old refresh token, so a second refresh would fail (checked by removing the
    locks);
  - a 401 forces a refresh and a retry;
  - `invalid_grant` leads to `needs_login` and 503;
  - an unreachable token endpoint leads to `error`, and the refresh token is kept.
- Logs and answers never contain a token, code, `state` or fleet token.
- Agent:
  - entries replace and restore earlier ones;
  - denials are added and removed;
  - an owner-changed entry is kept;
  - the helper refuses another URL;
  - `light` opts out by default.
- Sync: a broker entry never reaches the shared copy, and the fleet's entry of that name doesn't
  replace it.
- Repo-bound grants: their own grant, route and listing (`?repos=1` only); an older `mcp.db` is
  migrated; a `--repo` remote URL gives the same key as sync. On the agent: entries go into each
  checkout's root key only and come back out; a plain folder's reach its subfolders but not a
  repo inside, the deepest grant wins, the roots folder's reaches only itself; made entries go
  again; give-back takes a project's agreed entry; a user-scope name and a repo-bound one live
  side by side; the local-scope root of a checkout, a linked worktree, a subfolder and a symlink
  is the main checkout's physical root.
- The pool's MCP: a machine reaches `tools/list` through the fleet (401 without a token, 403 for a
  view) and sees only the read tools; `set_weight`, `start_relogin` and an unknown tool are
  refused, a batch gets 400; the agent's entry is written unless a pool here has one; the helper
  answers for it.
- Doctor: `.mcp.json` servers the deny drops are named; project entries held for a credential
  are named without the `${VAR}` advice.
- Over real TLS (`tests/it/fleet_sync.rs`): the proxy needs no protocol header, gets 401 without a
  token and 404 for an unknown name, and the callback is reachable.

## Not verified live

- Slack's and Linear's real authorization servers. Linear is expected to register dynamically.
  Slack's MCP takes pre-registered apps only (its plugin ships a fixed client id with a localhost
  callback), so it needs the owner's own Slack app and `--client-id`.
- Claude Code honouring `deniedMcpServers` for a plugin server in user settings, and
  `headersHelper` on the installed version. Both come from the docs; see the docs gaps in the PR.
- A real Sentry sign-in per organisation through a repo-bound grant end to end. (Where Claude Code
  reads local scope, the deny and trust behaviour were checked live on 2.1.353: see
  [Repo-bound grants](#repo-bound-grants).)
