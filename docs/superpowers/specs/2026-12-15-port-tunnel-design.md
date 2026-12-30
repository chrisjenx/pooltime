# Port tunnels: open a machine's localhost dev server on the phone

Status: design (approach chosen by the owner: a real tunnel). Builder-check questions answered
below as calls (multi-port, agent-side enforcement, no byte-idle timeout, Android first).

## Intent

Sessions often start a dev server on their machine (`npm run dev` → `http://localhost:5173`) and
ask the owner to try it. From the phone that address means the phone itself, so it can't be
opened. The owner wants to open it in the app's in-app browser from anywhere, through pooltime,
with the page working as it does on the machine: assets, forms, logins/cookies, and live reload.

## Goals

- From a session in the app, see the ports its processes listen on and open one in the in-app
  browser; it behaves as if the phone were the machine (`http://127.0.0.1:<port>/` at the root).
- Any TCP protocol over the tunnel, so HTTP/1.1, websockets (HMR) and server-sent events work.
- Works anywhere the app reaches the fleet server (through a reverse proxy too), with no new
  inbound ports on machines and no VPN.
- Owner-controlled: per-machine switch, only authenticated views, only loopback ports.

## Non-goals

- Exposing ports publicly or to anyone without a view token; sharing links.
- Ports on other hosts (only `127.0.0.1`/`::1` on the agent's machine).
- UDP; HTTP/2 or HTTP/3 to the dev server (browsers speak HTTP/1.1 to `http://` localhost).
- A desktop/`pooltime view` client (later; the same server protocol serves it).

## Anti-goals

- A tunnel opened to a port no session started (e.g. a database the owner runs) without the owner
  explicitly asking for that port.
- Tunnel bytes logged or stored anywhere.
- One slow or stuck tunnel degrading the fleet's command or snapshot traffic.

## Approaches considered

1. **Per-request relay over today's command link** (like the file viewer): GET-only, no
   websockets/HMR, one long-poll round trip per asset; and pages served under a path break on
   absolute URLs. Rejected.
2. **Byte tunnel per TCP connection, app-side loopback listener (chosen).** The app listens on the
   phone's `127.0.0.1:<port>`; each accepted connection becomes a websocket pair (app ↔ server ↔
   agent) and the agent connects to the machine's `127.0.0.1:<port>`. Protocol-agnostic; the
   page sits at its expected origin.
3. **Per-port subdomains on the fleet server** (`5173.laptop.pooltime.example`): needs wildcard DNS
   and certificates and makes the dev server internet-reachable behind auth. Rejected (infra
   change, larger exposure).

## Design

### Discovering ports

- The agent finds TCP listeners on loopback owned by its user: macOS `lsof -nP -iTCP
  -sTCP:LISTEN`, Linux `/proc/net/tcp{,6}` + `/proc/<pid>/fd` (or `ss -ltnp`). Only `127.0.0.1`,
  `::1`, `0.0.0.0`/`::` binds. Each listener keeps the loopback address of its own family
  (`127.0.0.1` for `127.0.0.1`/`0.0.0.0`, `::1` for `::1`/`::`; a wildcard covers only its family).
- A listener belongs to a session when its pid is a descendant of the session's Claude process
  (process tree from `ps -axo pid,ppid`), or its cwd is inside the session's working folder.
  Never owned: the session's Claude Code process itself, the agent's own process, any process
  named `claude` or `pooltime`; and nothing is owned by folder when the session's folder is the
  home folder or above it.
- Each session in the report gets `ports: [{ port, process }]` (process = executable basename,
  e.g. `node`). Refreshed with the normal report cadence; cheap (one `lsof` per tick, only when
  the machine has sessions and tunnels are enabled).

### Wire protocol

- New capability `tunnel` (agent) and server capability `tunnel` in `Snapshot.server_capabilities`.
- `POST /fleet/v1/tunnels` (a joined view's token; the daemon's internal tokens are refused)
  `{ machine, port, session_id? }` → `{ id, expires_in }`.
  The server checks the machine advertises `tunnel` and that `port` is listed on one of that
  machine's sessions, unless the request has `any_port: true` and the machine allows it (below).
  `id` is random (128-bit), single-use, valid 30 s to pair.
- `GET /fleet/v1/tunnels/{id}/view` (view token) → websocket upgrade, the app side.
- The server then queues `Command::OpenTunnel { id, port }` to the machine (existing command
  channel, so it reuses acked delivery). The agent connects TCP only to a loopback address the
  owning process itself listens on and no other process shares (for `any_port`: `127.0.0.1`,
  then `[::1]`), and on success dials `GET /fleet/v1/tunnels/{id}/agent` (machine token) → websocket upgrade.
  On a refused connection it posts the command result `ok: false` and the server closes the view
  side with a reason ("nothing is listening on 5173 on laptop").
- The server splices the two websockets: binary frames are copied both ways, unmodified; a close
  on either side closes the other. No buffering beyond a small bounded channel (backpressure:
  a slow side slows the other). Nothing is logged except open/close with machine, port, bytes.
- Keepalive: websocket ping every 20 s from the server to both sides (reverse proxy idle timeouts).
- Limits: per view at most 32 concurrent tunnels; per machine 64. There is no byte-idle timeout
  on the server (a quiet HMR websocket must survive); websocket pings keep both halves alive, and
  the app owns the lifetime (screen closed, or 10 min in the background). A half whose pings go
  unanswered for 60 s is closed; time a half isn't read because its frame waits for the other
  side (backpressure) doesn't count as its silence.

### Agent

- `[tunnel] enabled = true` (default on), `any_port = false` (allow ports no session owns, only
  when requested explicitly by a view with `any_port`). The agent advertises `tunnel` and, when
  allowed, `tunnel_any_port` in its capabilities, so the server and views know.
- **The agent enforces too** (defence in depth): `Command::OpenTunnel { id, port, any_port }`; on
  arrival the agent re-checks that a current session owns `port` (a discovery at most 2 s old,
  shared by tunnels opened together), or that
  `any_port` is both requested and allowed in its own config, and otherwise refuses without
  connecting. A compromised server or view token alone can't reach arbitrary loopback ports.
- Websocket client: `tokio-tungstenite` with the agent's existing rustls config (pinned trust),
  so tunnels use the same TLS verification as everything else.
- Each tunnel is its own task; a failure never touches the command or report loops. At most 64
  are open at once (the server's per-machine limit); more are refused with a clear error. A
  local port that takes nothing written to it for 60 s ends its tunnel.

### Server

- axum `ws` feature. Routes behind the existing auth (view token for `/view`, machine token for
  `/agent`, matching the tunnel's machine).
- Pairing table in memory: id → (machine, port, view half, deadline). Unpaired after 30 s → the
  view side is closed with "the machine didn't answer".
- A reverse proxy that forwards `/fleet/v1/*` must pass websockets too (Traefik does by default).
  The deployment doc gets a note on idle timeouts.

### App

- Session detail → a "Ports" row/chip listing `5173 · node`; tap opens the in-app browser at
  `http://127.0.0.1:<port>/`.
- **Only what was opened, same numbers.** The browser screen forwards the tapped port, plus any
  the user opens from the screen ("Open another port…"), each on the same number on the phone
  (a page that calls a second local port, an API on 3000, needs it opened that way; HMR on the
  page's own port just works). A port number already taken on the phone (on `127.0.0.1` or
  `::1`) is not remapped (the page would hardcode the original); it is shown as unavailable.
- Each accepted connection: `POST /fleet/v1/tunnels` then the `/view` websocket, then pipe bytes.
  The listeners close when the browser screen closes (and after 10 min in the background).
- **Another port:** an "Open another port…" entry (a number field) appears only for machines
  that report `any_port` allowed; it sends `any_port: true`.
- Android: `ServerSocket`s bound to `127.0.0.1` and, where the phone has it, `::1` (so a page's
  `localhost:<port>` can't reach another app on `::1`); WebView with cleartext allowed for
  `127.0.0.1`/`localhost` only (network security config). The WebView's cookies, storage and
  cache are cleared when it opens a different machine than the last one it showed (the same
  `127.0.0.1:<port>` origin must not share cookies across machines). iOS: `NWListener` on loopback;
  `NSAllowsLocalNetworking` for WKWebView.
- The browser screen shows "laptop · localhost:5173 via pooltime", reload, open-in-system-browser
  is not offered (the tunnel lives in the app).
- Websocket client: Ktor websockets on the existing OkHttp engine with the fleet's pinned trust.

## Security

- Only authenticated views; tunnel ids single-use and short-lived; machine tokens bind the agent
  side to the machine the tunnel names.
- Only loopback targets on the agent's machine; only ports a session owns unless `any_port` is
  enabled on that machine and asked for.
- The phone listener binds loopback only, so other apps on the phone could reach it while it is
  open; it is open only while the browser screen is, and the tunnel only reaches what the owner
  chose to open. (Documented.)
- No content logging; byte counts only.

## Phasing and base

- Built on `main` after the profiles work (#84) merges: it reuses `Snapshot.server_capabilities`
  from there. Ports belong to sessions, so they follow the session's profile with no extra work.
- **Android first.** iOS (`NWListener`, `NSAllowsLocalNetworking`, a pinned Darwin websocket and a
  general in-app browser) is a second phase; the server and agent are platform-neutral.
- Neither platform has a general in-app browser yet (links use `openUri`; WebViews exist only in
  the HTML file preview): Android gets one for this, reusing the file preview's WebView setup.

## Compatibility

Additive: old agents don't advertise `tunnel` (no Ports row), old servers don't list it in
`server_capabilities` (no Ports row), old apps ignore `ports`.

## Testing

- Rust: splice unit tests (both directions, close propagation, backpressure, idle close); route
  tests (auth, unknown/expired id, port not owned → 403, machine without capability → 409);
  agent end-to-end against a local echo server and a local HTTP+websocket server through a
  scratch fleet server (no network).
- Discovery: parsing `lsof`/`/proc` fixtures; process-tree ownership.
- App: listener ↔ fake tunnel tests; emulator check against a scratch server, fake agent and a
  real Vite-like dev server (HMR websocket) on the host.

## Left to the builder

- Exact Rust module layout (`src/fleet/tunnel/` suggested: discovery, splice, routes, agent side).
- Frame sizes and channel bounds.
- Whether the agent pre-connects TCP before dialing the websocket (suggested, for the clear error).
- App UI styling for the Ports chip and browser header.
