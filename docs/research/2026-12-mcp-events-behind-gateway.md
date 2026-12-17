# MCP Events behind pooltime (Claude Code 2.1.351), research notes, 2026-12-17

**Bottom line:** pooltime can't turn MCP Events on. Claude Code turns Events off for any session with a custom
`ANTHROPIC_BASE_URL`. With a custom base URL it doesn't fetch the organization policy, managed settings, bootstrap or
feature flags from Anthropic. The Events gate needs that policy ("…the organization's policy does not allow them **or
could not be checked**"). Claude Code never asks the gateway for any of these, so pooltime has nothing it could proxy
or answer. Only Anthropic can change this
([issue tracker](https://github.com/anthropics/claude-code/issues)). One untested workaround keeps the base URL
first-party (§4). It needs a real claude.ai sign-in per machine. The owner declined that, since the goal is to use the
pool, so I didn't measure it.

## 1. Method

- Probe server `research/mcp-events/evsrv.py`: modern MCP (2026-07-28), stdio, advertises
  `io.modelcontextprotocol/events`. The signal is the **client** capabilities Claude Code sends in its first
  `server/discover`. When Events are on, the client declares `io.modelcontextprotocol/events` and later calls
  `events/list`. No inference is needed to read this.
- `research/mcp-events/tools/case.sh <name> "<env>"`: one interactive `claude` in tmux with `env -i`, a fresh
  scratch `CLAUDE_CONFIG_DIR` (no credentials), the Events flags (`CLAUDE_CODE_EXPERIMENTAL_MCP_EVENTS=1`,
  `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=0`), `--permission-mode default` and `--debug-file`. It accepts folder trust,
  then prints the client extensions and the hosts reached.
- `tools/rproxy.py`: a logging reverse proxy in front of the live pool. It logs every path Claude Code sends to the
  gateway. `tools/cproxy.py`: a CONNECT logger that records the hosts Claude Code reaches directly.
  `tools/mitm.py`: an HTTPS proxy, for research only, with a local CA (`NODE_EXTRA_CA_CERTS`). It passes
  api.anthropic.com through and logs only method, path and status. Optionally it reroutes `/v1/messages` to the pool.
- The live pool service, its accounts and the live profiles weren't changed. Tokens were passed by env only, never
  printed or logged.

Pitfall: a profile's `settings.json` `env` block overrides the process env. Every live profile sets
`ANTHROPIC_BASE_URL`, so a test that wants a different base URL must use a scratch config dir. (Run A/B against
`~/.claude-personal` silently used the pool URL from settings.)

## 2. Results: what flips it off

| Case (scratch config dir) | `/status` org policy | Client extensions |
|---|---|---|
| No auth, no base URL | – | `tasks` only |
| Dummy `ANTHROPIC_API_KEY` | (stops at "custom API key" prompt) | – |
| Fake `CLAUDE_CODE_OAUTH_TOKEN`, no base URL | "Couldn't load … features that must check it first (Remote Control, cloud sessions, /feedback, web fetch, design sync, **Channels** and others) stay off" (401) | `tasks` only |
| Fake OAuth token **+ base URL = pool** | "**not fetched with a custom ANTHROPIC_BASE_URL**"; managed settings "not available with a custom ANTHROPIC_BASE_URL" | `tasks` only |
| Pool token (`ANTHROPIC_AUTH_TOKEN`) + base URL = pool (today's setup) | "not fetched with a custom ANTHROPIC_BASE_URL"; Auto mode server: Disabled; banner "API Usage Billing" | `tasks` only |
| Dummy token + base URL = `https://api.anthropic.com` | (no policy line) Auto mode server: Disabled | `tasks` only |

What Claude Code requests at startup:

- **To the gateway (pooltime): nothing.** rproxy logged zero requests until the first `/v1/messages`. There are no
  profile, role, flag or bootstrap calls that pooltime could answer.
- **To api.anthropic.com with no custom base URL** (seen through mitm, fake OAuth token):
  `GET /api/claude_code/policy_limits`, `GET /api/claude_code/settings`, `GET /api/claude_cli/bootstrap`,
  `POST /api/eval/sdk-…` (feature flags), then `/api/event_logging/v2/batch`. All returned 401 with the fake token.
- **To api.anthropic.com with base URL = pool:** only `POST /api/event_logging/v2/batch`. No policy, settings,
  bootstrap or feature-flag fetch.

How the brief's candidate causes come out:

- **(a) Custom `ANTHROPIC_BASE_URL`: the deciding cause.** It suppresses the policy fetch by itself. The OAuth-token
  case shows this: the same token without a base URL *tries* the policy, with a base URL it skips it. The official
  docs say the same: "the `Organization policy` line in `/status` reads `not fetched with a custom
  ANTHROPIC_BASE_URL`" (code.claude.com/docs/en/llm-gateway), and the Events requirements list "no LLM gateway".
- **(b) Auth type** also matters on its own: the policy and flag endpoints need a claude.ai OAuth credential. A pool
  token or API key gives "API Usage Billing" and nothing to fetch with. Fixing (b) alone doesn't help while (a)
  holds.
- **(c) Feature-flag fetching** is effectively off behind a gateway: no `/api/eval/sdk-…` call is made. This is a
  consequence of (a). The client gets no plan-aware flags.
- **(d) Model / auto mode:** "Auto mode server: Disabled" in every gateway case. That's another failed requirement,
  also downstream of (a)/(b).

Binary strings (2.1.351) agree. There's an eligibility-reason enum `custom_base_url`, `third_party_provider`,
`no_auth`, `oauth_no_inference_scope`, `unsupported_subscription`, `profile_base_url_mismatch`, `unpinned_gateway`,
`host_gateway_not_accepted`, and `allow_mcp_events` sits beside `anthropic.custom_base_url` in the policy key table.
`unpinned_gateway` / `host_gateway_not_accepted` look like the enterprise **Claude apps gateway** path (Anthropic's own
self-hosted gateway with SSO and managed settings). That isn't something a third-party proxy can claim to be.

**Positive control: not run.** I couldn't confirm that Events actually switch on for this account with a direct
claude.ai sign-in. That needs a real sign-in, which the owner declined. Everything else above holds without it.

## 3. What pooltime can and can't do

Can't do:
- **Proxy profile/flag/policy endpoints.** Claude Code never sends them to the base URL, so pooltime never sees them.
- **Accept OAuth-style auth at the gateway.** The OAuth-token + pool-URL case still reads "not fetched with a custom
  ANTHROPIC_BASE_URL". The base URL alone is enough to turn it off.
- **Pretend to be Anthropic's Claude apps gateway**, or forge policy/flag responses. That would be faking
  Anthropic's entitlement checks; out of scope and not recommended.

Could do (untested, see §4): stop being a base-URL gateway and become an HTTPS proxy instead.

## 4. The one possible path: pooltime as an HTTPS proxy (untested end to end)

Claude Code keeps the first-party base URL and a **real claude.ai sign-in**. It runs with
`HTTPS_PROXY=pooltime` and `NODE_EXTRA_CA_CERTS=<pooltime CA>`. pooltime terminates TLS for api.anthropic.com only:
- `/v1/messages*` (and `count_tokens`): the auth is swapped and the request is routed through the pool, as today.
- Everything else (`policy_limits`, `settings`, `bootstrap`, `eval/sdk`, telemetry, profile): passed through
  untouched, with the user's own token, so Anthropic answers the policy and flag checks itself.

Verified so far with `tools/mitm.py`: Claude Code 2.1.351 trusts the CA through `NODE_EXTRA_CA_CERTS` and sends all
api.anthropic.com traffic through the proxy. `/status` shows only a `Proxy:` row (no custom base URL). Startup
`/v1/messages` was rerouted to the pool and returned 200. Not verified: whether Events actually turn on (blocked on a
real sign-in).

Costs and risks:
- **One real claude.ai login per machine**, used for identity, policy and flags. The owner's answer (2026-12-17):
  "I'm not going to use a single account. We still want to use the pool." With this design inference still goes
  through the pool, but it does need one account signed in to Claude Code itself. That's the part the owner rejected.
- TLS interception: a local CA in Claude Code's trust store, a much bigger trust surface than a localhost HTTP
  endpoint. It's brittle across Claude Code releases (any new first-party endpoint that should be rerouted is missed
  until it's added) and may conflict with Anthropic's terms for subscription traffic. Ask Anthropic before shipping
  anything like this.
- Auto-mode server checks and the usage limits Claude Code shows would describe the signed-in account, not the pool.

Recommendation: don't build it. File a Claude Code feature request: "MCP Events (and Channels) behind an
`ANTHROPIC_BASE_URL` gateway when a claude.ai sign-in is present", i.e. fetch the org policy with the saved claude.ai
login even when inference goes elsewhere.

## 5. Measurements

Not possible: no working path was available (see §4), so there are no subscribe/approval, latency, push vs poll,
`/clear`, restart, `--bg` or auto-mode numbers. The probe kit is ready for this if Anthropic lifts the gate:
`case.sh` plus `evsrv.py` trigger files (`$R/trig/<event>/x.json`), and `evsrv.log` timestamps (`mono`) give
trigger→`notifications/events/event` latency directly.

## 6. Events pooltime itself should publish (for when the gate opens)

The pooltime MCP server (`pool_health`, `pool_usage`, …) is the natural publisher:

| Event | Delivery | Payload | Filter args |
|---|---|---|---|
| `account.login_expiring` | push + poll | account label, expires_at, relogin hint | `within_hours` |
| `account.relogin_finished` | push | account label, ok/failed | – |
| `account.rate_limited` | push | account label, window (5h/7d), resets_at | `account` |
| `pool.headroom_low` | push + poll | weekly used/left, runway forecast | `threshold_pct` |
| `pool.all_accounts_unavailable` | push | reason, earliest_recovery_at | – |
| `routing.fallback_engaged` | poll | from/to provider, request count | – |

Until then, the same signals can reach sessions through hooks or the fleet's acked commands, which work behind the
pool today.

## 7. Side findings

- **Channels** (`claude/channel` capability) are also listed among "features that must check [org policy] first", so
  they are off behind pooltime for the same reason.
- The only non-inference gateway surface documented (llm-gateway-protocol) is a startup `HEAD /api/hello` probe,
  skipped when an HTTP proxy is set, as in these runs, plus optional `/v1/models` discovery. Neither carries
  entitlements.
