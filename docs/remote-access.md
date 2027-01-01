# Remote access

How to reach your pool, your fleet and the phone app when you are away from home. By default
nothing listens on the network: the pool is on `http://127.0.0.1:3460` and the fleet server (if you
run one) on `https://127.0.0.1:3470`.

There are two good ways to open them up:

| | Mesh VPN (recommended) | Reverse proxy with a domain |
|---|---|---|
| Examples | Tailscale, Headscale, ZeroTier, NetBird, WireGuard | Traefik, Caddy, nginx |
| Ports opened to the internet | none | 443 (and 80 for Let's Encrypt) |
| Who can connect | only devices you added to your network | anyone on the internet; tokens and keys keep them out |
| Join codes | the default pinned codes | pinned codes with TLS passthrough, or `--trust system` codes when the proxy terminates TLS |
| Phone | needs the VPN app on | works on any network |

Use a mesh VPN unless you need to reach pooltime from devices you can't put on one. The rest of this
page covers both, then [what is safe to expose](#what-is-safe-to-expose),
[verifying](#verify) and [rolling back](#roll-back). Coding agents: see
[For coding agents](#for-coding-agents).

Placeholders used here: `mini-1` is the host that runs the pool and the fleet server,
`example-tailnet.ts.net` your tailnet, `100.64.0.10` its Tailscale IP, `fleet.example.com` and
`pool.example.com` your domain names.

## What each part serves

| Listener | Default | Paths | Auth |
|---|---|---|---|
| pool (`pooltime serve`) | `http://127.0.0.1:3460` | `/v1/messages`, `/v1/messages/count_tokens`, `/v1/models`: inference for Claude Code | `proxy_key`, a machine's own key from the fleet, or a [client key](#client-keys-for-ci-and-scripts) (`/v1/models` is open) |
| | | `/`, `/assets/*`, `/api/*`, `/mcp`: dashboard, management API, MCP | local key, and only with a `127.0.0.1` / `localhost` `Host`; `/api/*` also takes the [remote admin key](#manage-a-pool-on-another-machine) under any `Host` |
| | | `/health` | none |
| fleet server (`pooltime server run`, or `[fleet]` in the pool) | `https://127.0.0.1:3470` | `/fleet/v1/*`: agents, views, the phone app, (admin tokens) the pool through `/fleet/v1/pool/*`, and (machine tokens and [client keys](#client-keys-for-ci-and-scripts)) inference through `/fleet/v1/inference/*` | join codes, then bearer tokens per machine / view; TLS with the server's own self-signed certificate |
| a fleet machine's inference relay (`pooltime agent run`) | `http://127.0.0.1:3466` | `/v1/*`, `/health`: its own Claude Code's inference, passed on to the fleet server | loopback only (loopback `Host`, no `Origin`); the pool checks the key Claude Code sends |

The phone app needs only the fleet server: its chat and pool tabs go through
`/fleet/v1/pool/*` with an admin token. Remote fleet machines need only the fleet server too: when
it runs inside the pool, or as `pooltime server run` beside a pool on the same host, each
machine's agent carries its Claude Code's inference to the pool through `/fleet/v1/inference/*`,
over the server's TLS (a standalone server passes it to the pool over loopback), so
inference never crosses the network as plain HTTP (an intrusion prevention system inspecting
plain HTTP can mistake code in a request for an attack and reset the connection). See
[Inference over the fleet server's TLS](fleet.md#inference-over-the-fleet-servers-tls). The
pool's own inference port is needed on the network only by machines outside the fleet, and by
agents older than the relay.

## Path 1: Tailscale or another mesh VPN

Every device gets a private address; traffic between them is end-to-end encrypted (WireGuard).
Nothing is opened on your router, and the fleet's pinned certificate works unchanged.

### 1. Put the devices on the tailnet (you, in a browser)

Install Tailscale on the host (`mini-1`), on every machine that will join the fleet, and on your
phone, and sign each in to the same tailnet. Turn on MagicDNS in the admin console (it is on by
default for new tailnets) so devices have names like `mini-1.example-tailnet.ts.net`.

On `mini-1`, find its name and address:

```sh
tailscale status --json | jq -r '.Self.DNSName'    # mini-1.example-tailnet.ts.net. (drop the final dot)
tailscale ip -4                                    # 100.64.0.10
```

### 2. The fleet server on the tailnet

The server's certificate must list the name clients use, so advertise the MagicDNS name (and the
IP, if anyone will use it). Pick one way to listen:

**a. Keep it on loopback and let Tailscale forward it** (nothing new listens on your LAN):

```sh
pooltime server service install --advertise mini-1.example-tailnet.ts.net
tailscale serve --bg --tcp=3470 tcp://localhost:3470
```

`tailscale serve --tcp` forwards raw TCP, so TLS stays end to end and pinning works. It only
answers on the tailnet.

**b. Bind the Tailscale address:**

```sh
pooltime server service install --bind 100.64.0.10 \
    --advertise mini-1.example-tailnet.ts.net --advertise 100.64.0.10
```

If Tailscale is not up yet when the service starts, the bind fails and the service restarts until it
works. `--bind 0.0.0.0` also works but listens on every network the host is on.

**Inside `pooltime serve`** (the fleet server in the pool's daemon, which the phone's chat and pool
tabs need), the same in `~/.pooltime/config.toml`, then `pooltime service restart`:

```toml
[fleet]
enabled = true
bind = "127.0.0.1"                               # with `tailscale serve --tcp=3470 ...`; or "100.64.0.10"
advertise = ["mini-1.example-tailnet.ts.net"]
```

A changed `--advertise` list makes a new certificate: every machine and view must join again.

### 3. The pool's inference on the tailnet (only for machines outside the fleet)

Fleet machines don't need this: their inference goes through the fleet server (step 2), over its
TLS. Set `[fleet] inference_url` to the pool's tailnet URL anyway (below): it gives each joining
machine its pool key and tells it which profiles use this pool. Open the pool's own port only for
machines that aren't in the fleet, or run a pooltime older than the relay.

Such machines' Claude Code talks to the pool directly over HTTP. Inside the tailnet that
traffic is already encrypted. The pool checks that a loopback-bound pool is called with a loopback
`Host`, so `tailscale serve --tcp` does not work for it: bind the Tailscale address instead. A
non-loopback `host` needs a `proxy_key` (`pooltime connect` creates one; the daemon refuses to start
without it):

```toml
host = "100.64.0.10"                                         # or "0.0.0.0"
[fleet]
inference_url = "http://mini-1.example-tailnet.ts.net:3460"   # what joining machines are pointed at
```

A changed `host` needs `pooltime service install` (the supervisor keeps the socket it bound).
With `host` set to the Tailscale address alone, the `pooltime` commands on that machine reach the
daemon at that address, and its management API (which accepts only a `127.0.0.1` / `localhost`
`Host`) refuses them: `status`, `accounts login` and the dashboard stop working there. On a
machine where you manage the pool, use `"0.0.0.0"` and let only `tailscale0` reach port 3460 in
its firewall. To manage it from another machine, see
[Manage a pool on another machine](#manage-a-pool-on-another-machine). Moving a whole pool to such a host: [pool move runbook](pool-move-runbook.md).
With `inference_url` set, each machine that joins gets its own key, written into its Claude Code
`settings.json` by `agent join`; its agent then moves that profile to its relay, so inference goes
over the fleet server's TLS. With only fleet machines using the pool, keep `host` on loopback and
set just `inference_url`.

### 4. Join over the tailnet

Join codes default to `https://<first advertised host>:3470`, here the MagicDNS name:

```sh
pooltime server add-machine mini-2            # on mini-1; run `pooltime agent join <code>` on mini-2
pooltime server add-view laptop               # then `pooltime view join <code>` on the laptop
pooltime server add-view phone --admin --qr   # scan in the app, with Tailscale on on the phone
```

### 5. Tailnet access rules (optional, recommended)

By default every device in a personal tailnet can reach every other. To let only your own devices
reach pooltime, tag the host and grant the two ports. In the tailnet policy file:

```json
{
  "tagOwners": { "tag:pooltime": ["autogroup:admin"] },
  "grants": [
    { "src": ["autogroup:member"], "dst": ["tag:pooltime"], "ip": ["tcp:3470", "tcp:3460"] }
  ]
}
```

Then tag the host (`tailscale up --advertise-tags=tag:pooltime`, or in the admin console). Leave
out `tcp:3460` if no machine outside the fleet uses the pool's inference (fleet machines use
3470). Rules add up: this restricts access
only once the default allow-everything rule is gone, so replace it with rules for what else you use
(SSH to the minis, for example).

### Other mesh VPNs

Headscale, ZeroTier, NetBird and plain WireGuard work the same way: bind (or forward) to the overlay
address, advertise the overlay name or IP, and join with the default pinned codes. What matters is
whether the tool carries raw TCP (pinned codes work) or terminates HTTPS at an edge (Cloudflare
Tunnel public hostnames, ngrok HTTP endpoints, `tailscale funnel` / `serve --https`): the latter is
a reverse proxy for pooltime's purposes, so use [path 2b](#2b-terminate-tls-at-the-proxy-lets-encrypt-and---trust-system).
Cloudflare's WARP Connector and private-network routing carry raw IP traffic, so they behave like
a mesh VPN.

## Path 2: a reverse proxy with a domain

Use this when devices can't be on a VPN. The proxy listens on 443 on the internet and forwards to
pooltime on loopback.

> **Security.** This puts pooltime on the public internet. Expose only `/fleet/v1/*` (and,
> if machines outside the fleet use your pool, the inference paths `/v1/*` behind a key). **Never expose the
> dashboard, management API or MCP** (`/`, `/api/*`, `/assets/*`, `/mcp`): they are for loopback
> only. Keep pooltime updated, rate limit at the proxy, and revoke lost devices at once
> (`pooltime server revoke NAME`). Anyone with a valid join code within its 10 minutes can join:
> send codes over a private channel. An admin token can spend your pool's quota on chat.

What the human must do (an agent can't): buy or pick a domain and create DNS records
(`fleet.example.com`, optionally `pool.example.com`, pointing at the host's public IP), forward TCP
443 (and 80 for the Let's Encrypt HTTP challenge) on the router or cloud firewall to the host, and
choose the email address for Let's Encrypt.

There are two ways to proxy the fleet server:

- **2a. TLS passthrough** (SNI routing): the proxy reads only the requested host name and forwards
  the encrypted connection. The server's own certificate reaches the client, so the default pinned
  join codes keep working. No Let's Encrypt certificate is needed for the fleet, and the proxy
  can't see or filter requests.
- **2b. TLS termination**: the proxy holds a public (Let's Encrypt) certificate, decrypts, and
  forwards to the fleet server over HTTPS. Clients then see the proxy's certificate, so make join
  codes with `--trust system`: they verify the system's certificate authorities and the host name
  instead of a pin. The proxy can rate limit and filter paths. The trade-off: system trust also honours root
  certificates installed locally on each device, so a corporate TLS-inspection proxy (or anyone
  who got a root onto the device) could read the token; a pinned code trusts only the server's own
  certificate. Prefer 2a or a mesh VPN where you can.

Fleet machines' inference goes through `/fleet/v1/inference/*` like the rest of the fleet API, so
it takes whichever way the fleet server is proxied. The pool's own inference paths (for machines
outside the fleet) are plain HTTP behind the proxy, so they always use termination (2b).

### 2a. TLS passthrough (pinned codes keep working)

Advertise the public name so it is in the certificate, and keep the server on loopback:

```sh
pooltime server service install --advertise fleet.example.com
```

Traefik, dynamic configuration (file provider):

```yaml
tcp:
  routers:
    pooltime-fleet:
      entryPoints: [websecure]
      rule: "HostSNI(`fleet.example.com`)"
      service: pooltime-fleet
      tls:
        passthrough: true
  services:
    pooltime-fleet:
      loadBalancer:
        servers:
          - address: "127.0.0.1:3470"
```

nginx (`stream` block, which owns port 443; send other names to your HTTPS sites on another port):

```nginx
stream {
    map $ssl_preread_server_name $tls_backend {
        fleet.example.com 127.0.0.1:3470;
        default           127.0.0.1:8443;
    }
    server {
        listen 443;
        ssl_preread on;
        proxy_pass $tls_backend;
        proxy_timeout 1h;
    }
}
```

Caddy needs the `caddy-l4` plugin for passthrough; use Traefik or nginx, or path 2b.

Join codes name the public URL (port 443) and stay pinned:

```sh
pooltime server add-machine mini-2 --url https://fleet.example.com
pooltime server add-view phone --admin --qr --url https://fleet.example.com
```

### 2b. Terminate TLS at the proxy (Let's Encrypt) and `--trust system`

The proxy forwards to `https://127.0.0.1:3470` and must trust the fleet server's self-signed
certificate. Copy the certificate (public, not the key) where the proxy can read it, and copy it
again if you ever change `--advertise`:

```sh
cp ~/.pooltime/fleet/tls/cert.pem /etc/traefik/pooltime-fleet.pem
```

The certificate always names `localhost` and `127.0.0.1`, so the proxy verifies it with server name
`localhost`. Settings the fleet needs from any proxy:

- **Streaming:** `/fleet/v1/events` and `/fleet/v1/sessions/*/transcript` are server-sent events
  (keepalive every 15 s), and agents long-poll `/fleet/v1/commands` for 25 s. Turn response
  buffering off and allow reads of at least a few minutes. Don't compress `text/event-stream`:
  the server compresses `/fleet/v1/events` itself for the clients that ask for it, far better than
  a proxy can ([A view](fleet.md#3-a-view)). Pass its `Content-Encoding: zstd` through as it is.
- **Uploads:** pasted images and command results are up to 64 MiB; allow that request body size
  and enough time to read it. Files uploaded from the phone app (up to 100 MiB) travel in 4 MiB
  chunks, one request each, and the agent fetches them with resumable range requests, so a proxy
  that cuts requests after 60 s is fine as long as a 4 MiB body gets through in that time.
- **Chat:** an admin's chat goes through `/fleet/v1/pool/v1/messages`, a stream that can last up to
  the pool's `request_timeout` (15 minutes by default).
- **Port tunnels:** `/fleet/v1/tunnels/{id}/view` and `/fleet/v1/tunnels/{id}/agent` are
  websockets (an HTTP/1.1 `Upgrade`) that stay open as long as the page's connection does; both
  ends ping every 20 s. Traefik and Caddy pass websockets through as they are; nginx needs the
  upgrade headers (below). Any idle timeout over 60 s works. Each connection a page opens costs a
  grant request and two websockets, which the rate limit below leaves room for
  ([Port tunnels](fleet.md#port-tunnels)).
- **Rate limit:** limit per client IP, but leave room for bursts. A view and the agent on the same
  machine (and every machine behind one NAT) share an IP, and each change made in a view costs the
  agent a poll, a result and a report; opening a session or reading a transcript adds a burst of
  requests. Allow an average of at least 30 requests a second with a burst of at least 100. A
  limit that is too tight shows as "the fleet server is busy (rate limited)" in the view; agents
  wait out the proxy's `Retry-After` and send a command's result again, so nothing runs twice.

**In the server's own network**, have your DNS give the proxy's internal address for the name (split
DNS: a record on your router, Pi-hole or the like). With only the public address, every machine there
goes out to the router and back, and loses the server with the internet line or when the public address
changes. `[fleet] direct = true` takes the proxy out of the way there as well
([The direct path](fleet.md#the-direct-path)).

Join codes:

```sh
pooltime server add-machine mini-2 --trust system --url https://fleet.example.com
pooltime server add-view laptop --trust system --url https://fleet.example.com
pooltime server add-view phone --admin --qr --trust system --url https://fleet.example.com
```

These codes start with `ptj2.`. `--trust system` is new after pooltime 1.6.0; agents, views and
phone app builds from before it refuse these codes, so upgrade them first.

#### Traefik

pooltime runs on the host, not in a container, so its routes go in Traefik's file provider (alongside
the Docker provider, if you use it for other services). Docker Compose on Linux, with host
networking so Traefik reaches `127.0.0.1`:

```yaml
# compose.yaml
services:
  traefik:
    image: traefik:v3
    network_mode: host
    restart: unless-stopped
    command:
      - --entrypoints.web.address=:80
      - --entrypoints.web.http.redirections.entrypoint.to=websecure
      - --entrypoints.websecure.address=:443
      - --entrypoints.websecure.transport.respondingTimeouts.readTimeout=300s
      - --providers.file.filename=/etc/traefik/dynamic.yml
      - --certificatesresolvers.letsencrypt.acme.email=user@example.com
      - --certificatesresolvers.letsencrypt.acme.storage=/letsencrypt/acme.json
      - --certificatesresolvers.letsencrypt.acme.httpchallenge.entrypoint=web
    volumes:
      - ./dynamic.yml:/etc/traefik/dynamic.yml:ro
      - ./pooltime-fleet.pem:/etc/traefik/pooltime-fleet.pem:ro
      - ./letsencrypt:/letsencrypt
```

On macOS, run the Traefik binary instead (`brew install traefik`) with the same options in a static
`traefik.yml`:

```yaml
# traefik.yml
entryPoints:
  web:
    address: ":80"
    http:
      redirections:
        entryPoint:
          to: websecure
  websecure:
    address: ":443"
    transport:
      respondingTimeouts:
        readTimeout: 300s
providers:
  file:
    filename: /etc/traefik/dynamic.yml
certificatesResolvers:
  letsencrypt:
    acme:
      email: user@example.com
      storage: /etc/traefik/acme.json
      httpChallenge:
        entryPoint: web
```

The routes (`dynamic.yml`):

```yaml
http:
  routers:
    pooltime-fleet:
      entryPoints: [websecure]
      rule: "Host(`fleet.example.com`) && PathPrefix(`/fleet/v1/`)"
      service: pooltime-fleet
      middlewares: [pooltime-ratelimit]
      tls:
        certResolver: letsencrypt
    # Only if remote machines use the pool's inference (see below).
    pooltime-pool:
      entryPoints: [websecure]
      rule: "Host(`pool.example.com`) && PathPrefix(`/v1/`)"
      service: pooltime-pool
      middlewares: [pooltime-ratelimit]
      tls:
        certResolver: letsencrypt
  middlewares:
    pooltime-ratelimit:
      rateLimit:
        average: 30     # requests per second per client IP; a view and agents behind one NAT share it
        burst: 100
  services:
    pooltime-fleet:
      loadBalancer:
        serversTransport: pooltime-fleet
        servers:
          - url: "https://127.0.0.1:3470"
    pooltime-pool:
      loadBalancer:
        passHostHeader: false    # the pool on loopback accepts only a loopback Host
        servers:
          - url: "http://127.0.0.1:3460"
  serversTransports:
    pooltime-fleet:
      serverName: "localhost"
      rootCAs:
        - /etc/traefik/pooltime-fleet.pem
```

Requests for any other path on these names get Traefik's 404, so the dashboard and management API
stay unreachable. Traefik flushes server-sent events as they arrive; don't add the `buffering` or
`compress` middleware to these routers.

#### Caddy

Caddy gets Let's Encrypt certificates on its own:

```caddyfile
fleet.example.com {
	handle /fleet/v1/* {
		reverse_proxy https://127.0.0.1:3470 {
			transport http {
				tls_trust_pool file /etc/caddy/pooltime-fleet.pem
				tls_server_name localhost
			}
			flush_interval -1
		}
	}
	handle {
		respond 404
	}
}

# Only if remote machines use the pool's inference.
pool.example.com {
	handle /v1/* {
		reverse_proxy 127.0.0.1:3460 {
			header_up Host {upstream_hostport}
			flush_interval -1
		}
	}
	handle {
		respond 404
	}
}
```

#### nginx

With certificates from certbot:

```nginx
server {
    listen 443 ssl;
    http2 on;
    server_name fleet.example.com;
    ssl_certificate     /etc/letsencrypt/live/fleet.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/fleet.example.com/privkey.pem;
    client_max_body_size 64m;

    # Port tunnels: websockets.
    location /fleet/v1/tunnels/ {
        limit_req zone=pooltime burst=100 nodelay;
        proxy_pass https://127.0.0.1:3470;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_ssl_verify on;
        proxy_ssl_trusted_certificate /etc/nginx/pooltime-fleet.pem;
        proxy_ssl_name localhost;
        proxy_ssl_server_name on;
        proxy_buffering off;
        proxy_read_timeout 20m;
        proxy_send_timeout 20m;
    }
    location /fleet/v1/ {
        limit_req zone=pooltime burst=100 nodelay;
        proxy_pass https://127.0.0.1:3470;
        proxy_http_version 1.1;
        proxy_set_header Connection "";
        proxy_ssl_verify on;
        proxy_ssl_trusted_certificate /etc/nginx/pooltime-fleet.pem;
        proxy_ssl_name localhost;
        proxy_ssl_server_name on;
        proxy_buffering off;
        proxy_request_buffering off;
        proxy_read_timeout 20m;
        proxy_send_timeout 20m;
    }
    location / {
        return 404;
    }
}

# Only if remote machines use the pool's inference.
server {
    listen 443 ssl;
    http2 on;
    server_name pool.example.com;
    ssl_certificate     /etc/letsencrypt/live/pool.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/pool.example.com/privkey.pem;
    client_max_body_size 64m;

    location /v1/ {
        limit_req zone=pooltime burst=100 nodelay;
        proxy_pass http://127.0.0.1:3460;
        proxy_http_version 1.1;
        proxy_set_header Host 127.0.0.1:3460;
        proxy_set_header Connection "";
        proxy_buffering off;
        proxy_request_buffering off;
        proxy_read_timeout 20m;
    }
    location / {
        return 404;
    }
}
```

and in the `http` block:

```nginx
limit_req_zone $binary_remote_addr zone=pooltime:10m rate=30r/s;
map $http_upgrade $connection_upgrade {
    default upgrade;
    ''      close;
}
```

nginx's default `client_max_body_size` (1 MiB) and `proxy_read_timeout` (60 s) are too small for
the fleet.

#### The pool's inference behind the proxy

Only needed when machines outside the fleet should use your pool; fleet machines go through
`/fleet/v1/inference/*` (just set `[fleet] inference_url`, step 2 below, so they get their keys),
and the phone doesn't need it. The pool stays on loopback; the proxy sends it a loopback `Host`
(above). Then:

1. **Make sure the pool has a `proxy_key`.** A loopback pool without one accepts any request,
   and behind a proxy that means anyone on the internet. `pooltime connect` creates the key; check
   without printing it: `grep -c '^proxy_key' ~/.pooltime/config.toml` must print `1`.
2. Point joining machines at it, then `pooltime service restart`:

   ```toml
   [fleet]
   inference_url = "https://pool.example.com"
   ```

   Each machine that joins gets its own key, which `pooltime server revoke NAME` takes away.

The pool refuses any request with an `Origin` header on `/v1/*`, so browsers can't use it; don't
strip that header at the proxy.

## What is safe to expose

| Path | On a mesh VPN | On the public internet |
|---|---|---|
| fleet `/fleet/v1/*` (inference of fleet machines and [client keys](#client-keys-for-ci-and-scripts) included) | yes | yes, behind a proxy with rate limiting, pooltime kept up to date |
| pool `/v1/messages`, `/v1/messages/count_tokens`, `/v1/models` | yes, with `proxy_key` | only behind TLS, with `proxy_key` set, rate limited |
| pool `/health` | harmless | no need: leave it off the proxy |
| pool `/api/*` with the remote admin key | yes, from your own machines | **never** |
| pool `/`, `/assets/*`, `/mcp` | no | **never** |

The dashboard and management API answer only to a `127.0.0.1` / `localhost` `Host` (the
DNS-rebinding guard), except a management call carrying the remote admin key (below). To use the
dashboard of a remote pool, tunnel it over SSH and unlock it with a one-time code:

```sh
ssh -N -L 3460:127.0.0.1:3460 me@mini-1   # then open http://127.0.0.1:3460/ on this machine
pooltime unlock                           # on mini-1, or here once remote management is set up
```

## Client keys for CI and scripts

Something outside the fleet, such as a CI job that runs Claude Code, uses the pool with a **client
key**: it buys inference and nothing else (no management, no fleet), has its own name and usage, and
ends the moment it is removed. For Claude models the client has to run Claude Code: a
program that calls the Messages API by itself gets through the pool, but Anthropic refuses it.

```sh
pooltime keys add ci-app | gh secret set POOLTIME_KEY --repo me/app   # the key goes only to the pipe
pooltime keys list                                                    # last use, requests, errors, share of a subscription
pooltime keys remove ci-app                                           # stops working at once
```

These run on the pool's machine, on one that
[manages it](#manage-a-pool-on-another-machine), and on one with an admin view of the fleet server
the pool runs in, unless Claude Code there uses a pool of that machine's own. The dashboard's **Keys** view does the
same. The key is shown once: pooltime keeps only its hash
(`~/.pooltime/client-keys.json`). In the journal its requests are the client `key:ci-app`.

The client reaches the pool through the fleet server's public URL, over TLS, at
`/fleet/v1/inference`; nothing more has to be exposed for it. `keys add` prints the whole base URL
when the server has a [certificate every system trusts](#2b-terminate-tls-at-the-proxy-lets-encrypt-and---trust-system)
(`pooltime server join-url URL --trust system`). Claude Code takes both from its environment:

```sh
ANTHROPIC_BASE_URL=https://fleet.example.com/fleet/v1/inference
ANTHROPIC_API_KEY=ptc_...
```

In GitHub Actions, with `anthropics/claude-code-action`:

```yaml
- uses: anthropics/claude-code-action@v1
  env:
    ANTHROPIC_BASE_URL: https://fleet.example.com/fleet/v1/inference
  with:
    anthropic_api_key: ${{ secrets.POOLTIME_KEY }}
```

- Give each repository its own key, so each can be watched and removed by itself.
- To replace a key without a gap, add a second one, change the secret, then remove the first. A
  leaked key: remove it first.
- Whoever holds a key can spend the pool's quota from anywhere the fleet server is reachable. A
  workflow that runs code from forks must not get it.
- The keys live with the pool: moving it to another host without `client-keys.json` ends them. A
  standalone `pooltime server run` takes the keys of the pool that shares its pooltime home only.
- A client that gets `401` with "unknown or was removed" has a wrong or removed key. A rejected key
  belongs to no name, so it doesn't show in `keys list`.
- A client that gets `429` with the header `x-pool-upstream-rejected: 1` has a good key, but
  Anthropic refused the request itself, mostly because it doesn't come from Claude Code. It counts
  as an error of the key; no account is short of quota, and trying again doesn't help.

### What a key uses

The **Keys** view and `pooltime keys list` say how much of one subscription's weekly allowance each
key used in the last 7 days (100% is all one account may use in a week), and how many Claude Code
sessions that was. The view adds the average per session and the weekly average over 30 days.

- It is an estimate. Anthropic reports only what an account used in all; pooltime splits that
  between the requests the account served by their weighted tokens, as
  [the Projects view does](dashboard.md). It is good for comparing keys, not a bill.
- A key younger than 7 days counts from when it was added; its numbers are not scaled up. Nor are
  they when the pool keeps its requests for less than 7 or 30 days (`journal_days`,
  `journal_max_requests`, `journal_max_mb`): they count from its oldest one, `recorded_since` in the JSON, and the average
  is over that time.
- *Unknown* means no account that served the key was measured using more in that time.
- Tokens, 24 hours and 30 days are in `pooltime keys list --json`: `est_subs` is in subscriptions
  (0.12 = 12% of one account's week).

## Manage a pool on another machine

**Does the pool run in your fleet server** (`pooltime serve` with `[fleet]`)? Then a machine with an
admin view of that server needs none of the setup below to sign accounts in:

```sh
pooltime view login NAME      # sign an account in (a new name makes a Claude account)
pooltime view status          # the pool's accounts
```

A view that isn't an admin's becomes one with `pooltime server promote VIEW-NAME` on the server. On a
fleet machine whose pooled profiles all go through its agent's relay (`http://127.0.0.1:3466`; none
is on a pool of its own), with the agent and the admin view on the same fleet server, `pooltime
accounts login NAME` and `pooltime accounts relogin` go to that pool by themselves (and say so) when
no pool here takes this machine's key.
Removing accounts and changing weights still need the remote admin key below, or a shell on the
pool's machine.

When the pool runs on an always-on host and your laptop's profiles use it
(`pooltime connect --remote`), the laptop has no key for the pool's management API: its own
`run/mgmt.key` belongs to a pool that no longer runs there. A **remote admin key** fixes that. It
is separate from the `proxy_key` (every client machine holds that one; it only buys inference) and
it is **full admin**: whoever has it can add, remove and sign in accounts, change weights and
unlock the dashboard. Give it only to machines you trust.

On the pool's machine:

```sh
pooltime remote-admin enable                    # creates ~/.pooltime/remote-admin.toml (0600)
pooltime remote-admin enable --allow-from 192.168.1.0/24,tailnet   # narrow who may use it
pooltime remote-admin status
```

`--allow-from` takes `private` (the LAN ranges 10/8, 172.16/12, 192.168/16, link-local and IPv6
unique-local), `tailnet` (Tailscale's 100.64.0.0/10 and its IPv6 prefix), addresses, networks and
`any`. The default is `private,tailnet`; loopback (an SSH tunnel) is always allowed. That means
anything on the pool's machine that forwards connections to the pool (a reverse proxy, an SSH or
fleet tunnel, a TCP relay) makes `--allow-from` moot for its clients: they arrive from loopback.
They still need the key. The pool reads the file on each management call, so `enable`,
`enable --rotate` and `disable` apply without a restart; `enable` refuses to touch a file it
cannot read (fix it, or `disable` and `enable` again), so it never replaces the key or widens
`--allow-from` behind your back. The pool must listen where the other machine reaches it (`host = "0.0.0.0"` or its
tailnet address, see [step 3](#3-the-pools-inference-on-the-tailnet-only-for-machines-outside-the-fleet)).

On the machine to manage from, fetch the key over SSH (it never appears on screen):

```sh
pooltime pool use-remote http://mini-1:3460 --ssh mini-1
pooltime pool show                      # which pool management commands act on
```

`--ssh` runs `pooltime remote-admin key` on that host and reads its output (`--remote-bin PATH`
when a non-interactive SSH session has no `pooltime` on its `PATH`). `--key-file PATH` (`-`:
standard input) reads it from a file instead. `pooltime remote-admin key` refuses to write the key
to a terminal, but over a plain `ssh mini-1 pooltime remote-admin key` its output is a pipe and
lands on your screen: only ever pipe it straight into `pooltime pool use-remote URL --key-file -`.

`pool use-remote` checks that the pool answers and takes the key, then saves both in
`~/.pooltime/remote-pool.toml` (0600). From then on, whenever no pool on this machine takes this
machine's own key, `pooltime status`, `pooltime accounts ...` (`login` signs in with a pasted
code: the sign-in callback listens on the pool's machine), `pooltime models`, `pooltime unlock`,
`pooltime open` and `pooltime logs --request ID` go to that pool. `pooltime open` prints a
dashboard URL with a one-time code (never the key) on this machine's loopback: it opens directly
when a tunnel or relay listens here, and otherwise prints the `ssh -N -L` command to start one.
`pooltime pool forget-remote` deletes the saved key; `pooltime remote-admin enable --rotate` on
the pool's machine makes a new one (every managing machine must then run `pool use-remote` again).

Management commands reach the pool by the name in that setting only. When the name can't be resolved
(a VPN's DNS answering first, say), they say so and name the setting, also on a computer whose fleet agent
reaches the same machine [directly](fleet.md#the-direct-path): that way is checked by the fleet
server's certificate and takes only fleet tokens, and nothing at the pool's own port shows who
answers, so the remote admin key is never sent to an address the name didn't give. Have the DNS in
use know the name, or, for an `http` URL, run `pool use-remote` again with the pool's tailnet address
or one that stays the same (the key goes to whatever holds that address later).

When that pool runs in your fleet server and this computer has an admin view, the view does go the
direct way: `pooltime view login NAME` signs accounts in, and after `pooltime pool forget-remote`,
`pooltime keys` manages the pool's client keys through it.

Commands that change something check first that the pool takes this machine's key, before they
ask anything, name the pool they act on in every question ("… from the pool at
http://mini-1:3460?"), and say how to fix it when the key is refused. A pool here that does not
answer the key check is retried once; if management then goes to the remote pool, the command
says so. A broken `remote-pool.toml` is ignored with a warning (this machine's pool stays
manageable). `pooltime doctor` reports the remote pool this machine manages and whether it takes
the key.

Dashboard sessions:

- A one-time code minted with the remote key (`pooltime open` or `pooltime unlock` on the managing
  machine) opens a **remote session**: its cookie is bound to the current remote key and counts
  only from an address `--allow-from` admits. `enable --rotate` or `disable` ends every such
  session at once.
- This machine's own key and the sessions opened with it (`pooltime open` on the pool's machine)
  count from loopback. From another machine they count only when remote admin is on and
  `--allow-from` admits that address: a non-browser client can send any `Host`, and a pool bound
  to `0.0.0.0` must not let a copied cookie manage it from the LAN. `enable --rotate` does not
  end such a local session opened from an allowed LAN address; only `disable` does (or a new
  `run/mgmt.key`, see [Dashboard](dashboard.md)). From an address where it does not count, the
  API and the dashboard say "this machine's key counts only from loopback; enable remote admin
  or use an SSH tunnel". With `--allow-from any`, this machine's own key and cookie count from
  any address that reaches the pool (`enable` warns).
- A `/?code=` link is redeemed only on a navigation you started (typed, a bookmark, or opened by
  `pooltime open`); another site's page can neither use nor burn the code.

The key travels as `Authorization: Bearer` over plain HTTP, like the `proxy_key`: a tailnet
encrypts it; on a LAN, anyone who can watch the traffic could read it. A browser cannot use it:
the pool still refuses any call with an `Origin` under a foreign `Host`, and never serves the
dashboard or `/mcp` to it.

An admin view can also check the remote pool from the terminal: `pooltime view status`.

## Verify

From a device that is **not** the host (on the tailnet for path 1, anywhere for path 2):

```sh
# Fleet server reachable: 401 means it answered and wants a token.
curl -sk -o /dev/null -w '%{http_code}\n' -H 'x-pooltime-fleet: 1' https://mini-1.example-tailnet.ts.net:3470/fleet/v1/sessions
# Path 2b: no -k, so curl also checks the public certificate.
curl -s -o /dev/null -w '%{http_code}\n' -H 'x-pooltime-fleet: 1' https://fleet.example.com/fleet/v1/sessions
# The dashboard must not be reachable through the proxy: expect 404.
curl -s -o /dev/null -w '%{http_code}\n' https://fleet.example.com/
curl -s -o /dev/null -w '%{http_code}\n' https://pool.example.com/api/v1/status
# Inference needs a key: 401 without one.
curl -s -o /dev/null -w '%{http_code}\n' -X POST https://pool.example.com/v1/messages
```

Then join for real and look:

- a machine: `pooltime agent join <code>`, `pooltime agent run`, and it shows up in
  `pooltime view` on another machine;
- a view: `pooltime view join <code>`, then `pooltime view --json` prints the fleet's machines and
  sessions;
- the phone: scan the code (`--qr`), and the Sessions tab fills in, on mobile data too (Wi-Fi off).

## Roll back

- **Tailscale:** `tailscale serve --tcp=3470 off` (or `tailscale serve reset`); reinstall the
  server service without `--bind`; set `host` back to `"127.0.0.1"` and remove `inference_url`,
  then `pooltime service install`.
- **Reverse proxy:** remove the routers / server blocks (or stop the proxy), close 443/80 on the
  router, delete the DNS records.
- **Devices:** `pooltime server revoke NAME` for every machine, view and phone that joined through
  the old address. If they should stay, join them again with codes for the new address: a changed
  `--advertise` list makes a new certificate.
- On a device that should leave: `pooltime agent service uninstall` and delete
  `~/.pooltime/fleet/agent.toml`, or delete `view.toml`; in the app, **Leave this fleet**.

## For coding agents

Setting this up for a user? Follow this decision tree, and stop to ask the human where it says so.
Never print tokens, join codes meant for other devices, `~/.pooltime/run/*.key`, `proxy_key`,
`remote-admin.toml`, `remote-pool.toml` or `config.toml` contents.

1. **Ask what they want reachable:** only the fleet and phone (most people; fleet machines'
   inference goes through the fleet server, so `[fleet] inference_url` is all they need), or also
   the pool's inference for machines outside the fleet.
2. **Detect Tailscale:** `tailscale status --json`. If it succeeds and `.BackendState` is
   `"Running"`, use path 1: read `.Self.DNSName` (drop the final dot) and
   `tailscale ip -4`. If Tailscale is installed but not running or logged out, ask the human to
   sign in (`tailscale up` opens a browser). If it is not installed, ask whether they want it
   (recommended) or a reverse proxy with a domain.
3. **Path 1 commands:** `pooltime server service install --advertise <dnsname>` and
   `tailscale serve --bg --tcp=3470 tcp://localhost:3470`; or the `[fleet]` keys in config.toml
   with `pooltime service restart` when the fleet server runs inside the pool (needed for the
   phone's chat and pool tabs, and fleet machines' inference). For fleet machines' inference:
   `[fleet] inference_url = "http://<dnsname>:3460"` and `pooltime service restart`; only for
   machines outside the fleet also `host = "<tailscale ip>"`, then `pooltime service install`. Offer the ACL snippet; the human applies it in the admin
   console.
4. **Path 2:** ask for the domain, the Let's Encrypt email, and whether they already run Traefik,
   Caddy or nginx (use theirs). Ask the human to create the DNS records and forward ports 443/80;
   you can't. Prefer Traefik with Docker Compose on Linux (`network_mode: host`) or the Traefik
   binary on macOS. Offer 2a (passthrough, pinned codes) or 2b (termination, `--trust system`);
   tell them 2b trusts every root installed on their devices, including a TLS-inspection proxy's. For inference, first check `grep -c '^proxy_key' ~/.pooltime/config.toml`
   prints `1`.
5. **Verify** with the `curl` checks above from another device (ask the human for one if you only
   have the host), then a real join. Have the human scan the phone code themselves.
6. **Roll back** with the steps above if any check fails and they don't want to debug it.
