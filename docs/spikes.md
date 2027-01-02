# OAuth spikes (S1, S2)

Recorded for plan Task 2. Spec reference: design spec §16 "Sequencing inside M1". No product code depends on a guess here:
later tasks should build from the values below, and where a value is marked **pending** the dependent task must make it
configurable and not hard-code an assumption.

Nothing in this document is a token, secret or credential. The OAuth `client_id` is a public client identifier.

---

## S1 — Claude Code's real authorize / token / profile flow

**Question.** Which authorize URL, query parameters, scopes, redirect, token-exchange and refresh bodies does Claude Code
use to sign in a claude.ai subscription, so pooltime can run the same PKCE flow itself? Does `login_hint` work when
claude.ai is already signed in as a different user?

### S1 static (done)

**Method.** Newest installed binary `~/.local/share/claude/versions/2.1.319` (Mach-O arm64, Bun-compiled; the JS ships
as readable source inside the binary, header `// Version: 2.1.319`, build `2026-11-05T18:14:18Z`). Read-only. Ran
`strings -a -n 8` into `$TMPDIR/s1/strings.txt`, then a small Python script (`python3 -I`) that prints a window of
characters around a pattern. Identifiers below (`sEo`, `Dfe`, ...) are minified names valid for 2.1.319 only. Cross-checked
against bro's `pool/src/config.ts` and `pool/src/upstream/oauth-token.ts` (read-only).

#### Authorize URL builder (`sEo`, contains `searchParams.append("code","true")`)

```js
function sEo({codeChallenge:e,state:n,port:r,isManual:s,loginWithClaudeAi:h,inferenceOnly:y,orgUUID:b,loginHint:w,loginMethod:R,oauthClient:O,alsoRequestScope:M}){
  let U=h?nn().CLAUDE_AI_AUTHORIZE_URL:nn().CONSOLE_AUTHORIZE_URL,H=new URL(U);
  H.searchParams.append("code","true"),
  H.searchParams.append("client_id",O?.clientId??nn().CLIENT_ID),
  H.searchParams.append("response_type","code"),
  H.searchParams.append("redirect_uri",s?nn().MANUAL_REDIRECT_URL:`http://localhost:${r}/callback`);
  let j=O?O.scopes:y?[IT]:M?[...sOo(),M]:sOo();
  if(H.searchParams.append("scope",j.join(" ")),
     H.searchParams.append("code_challenge",e),
     H.searchParams.append("code_challenge_method","S256"),
     H.searchParams.append("state",n),
     b)H.searchParams.append("orgUUID",b);
  if(w)H.searchParams.append("login_hint",w);
  if(R)H.searchParams.append("login_method",R);
  return H.toString()}
```

Production endpoint table (`nn()` resolves to this object when not overridden by `CLAUDE_CODE_CUSTOM_OAUTH_URL` /
`CLAUDE_CODE_OAUTH_CLIENT_ID`):

```js
{BASE_API_URL:"https://api.anthropic.com",
 CONSOLE_AUTHORIZE_URL:"https://platform.claude.com/oauth/authorize",
 CLAUDE_AI_AUTHORIZE_URL:"https://claude.com/cai/oauth/authorize",
 CLAUDE_AI_ORIGIN:"https://claude.ai",
 TOKEN_URL:"https://platform.claude.com/v1/oauth/token",
 API_KEY_URL:"https://api.anthropic.com/api/oauth/claude_cli/create_api_key",
 ROLES_URL:"https://api.anthropic.com/api/oauth/claude_cli/roles",
 CLAUDEAI_SUCCESS_URL:"https://platform.claude.com/oauth/code/success?app=claude-code",
 MANUAL_REDIRECT_URL:"https://platform.claude.com/oauth/code/callback",
 CLIENT_ID:"9d1c250a-e61b-44d9-88ed-5944d1962f5e", ...}
```

**Recorded values for pooltime (subscription sign-in):**

| Item | Value |
|---|---|
| Authorize host (`loginWithClaudeAi` true, the default) | `https://claude.com/cai/oauth/authorize` |
| Authorize host (`loginWithClaudeAi` false, `--console`) | `https://platform.claude.com/oauth/authorize` (not used by pooltime) |
| How `loginWithClaudeAi` is chosen | `claude auth login`: `H = forcedMethod ? forcedMethod==="claudeai" : !consoleFlag`; default is claude.ai. CLI help: `--claudeai` "Use Claude subscription (default)", `--console` "Use Anthropic Console (API usage billing)", `--email <email>` "Pre-populate email address on the login page" (maps to `login_hint`), `--sso` "Force SSO login flow" (maps to `login_method=sso`) |
| `client_id` | `9d1c250a-e61b-44d9-88ed-5944d1962f5e` (matches bro `oauthClientId`) |
| Token URL | `https://platform.claude.com/v1/oauth/token` (matches bro `oauthTokenUrl`) |
| Manual redirect URL | `https://platform.claude.com/oauth/code/callback` |
| Automatic redirect URL | `http://localhost:<port>/callback` (note `localhost`, not `127.0.0.1`; the listener binds `127.0.0.1` on an ephemeral port, `listen(0,"127.0.0.1")`, and only serves path `/callback`) |

**Authorize query parameters, in the order Claude Code appends them:**

1. `code=true`
2. `client_id=9d1c250a-e61b-44d9-88ed-5944d1962f5e`
3. `response_type=code`
4. `redirect_uri=<localhost callback or manual redirect, URL-encoded by URLSearchParams>`
5. `scope=<space-separated scopes>`
6. `code_challenge=<S256 of verifier, base64url>`
7. `code_challenge_method=S256`
8. `state=<random>`
9. `orgUUID=<uuid>` (only when set, e.g. `forceLoginOrgUUID` setting)
10. `login_hint=<email>` (only when set)
11. `login_method=<value>` (only when set; Claude Code only ever sets `"sso"`)

**Scope list for the claude.ai login.** Derived from the constants in the same chunk
(`IT="user:inference"`, `_4="user:profile"`, `DVn="user:sessions:claude_code"`, `c="org:create_api_key"`,
`Ajt="user:plugins"`, `PLUGINS_SCOPE_REGISTERED:!0` in prod, dedupe via `[...new Set(e)]`):

```js
var c="org:create_api_key", n=[c,_4], r=[_4,IT,DVn,"user:mcp_servers","user:file_upload"];
function Rjt(){let t=nn(),e=[...r]; if(t.PLUGINS_SCOPE_REGISTERED)e.push(Ajt); return e}
function sOo(){return L([...n,...Rjt()])}   // authorize scope
```

Authorize `scope` (default login), in order:

```
org:create_api_key user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload user:plugins
```

- `inferenceOnly` (the `setup-token` path) sends only `user:inference`.
- Refresh default scope (`Rjt()`, no `org:create_api_key`): `user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload user:plugins`.
- There are further optional scopes (`user:projects:read`, `user:projects:write`, `user:design:*`) used only by
  separate scope-expansion flows; pooltime does not need them.
- The scope set is a moving target between Claude Code versions (the `user:plugins` scope is gated by a registered flag, and
  scopes were added over time). Task 24 should keep the scope string in config with the above as the default, and treat an
  `invalid_scope` response on refresh as "retry once with the scopes stored on the credential" (what Claude Code does; see
  "Refresh error classes").

**PKCE / state.** `code_challenge_method=S256`; verifier is random, challenge = base64url(SHA-256(verifier)); `state` is a
random string. The callback listener rejects a mismatched `state` (`rejectOnStateMismatch`) and also reports an `error`
callback param (`error`, `error_description`, `error_uri`); an `error_description` of `account_on_hold` is a distinct case.

**Manual (paste-code) mode.** When the localhost listener cannot start (or the user is on another host), the user opens the
manual URL (`redirect_uri=https://platform.claude.com/oauth/code/callback`) and pastes `"<code>#<state>"` (Claude Code
splits the pasted line on `#` into `authorizationCode` and `state`). Claude Code builds BOTH URLs (manual `isManual:true`
and automatic `isManual:false`) from the same verifier/state, shows/opens the automatic one, and chooses which
`redirect_uri` to send in the token exchange based on whether the automatic callback actually delivered the code
(`useManualRedirect: !p`, where `p` = a pending localhost response exists). **The token-exchange `redirect_uri` must equal the
one that was in the authorize URL the user actually used.**

#### Token exchange (`HPs`)

```js
let w={grant_type:"authorization_code",code:e,
       redirect_uri:h?nn().MANUAL_REDIRECT_URL:`http://localhost:${s}/callback`,
       client_id:b??nn().CLIENT_ID,code_verifier:r,state:n};
if(y!==void 0)w.expires_in=y;
await Wt.post(nn().TOKEN_URL,w,{headers:{"Content-Type":"application/json"},timeout:30000,...});
// non-200 => error; 401 => "Authentication failed: Invalid authorization code"
```

- Request: `POST https://platform.claude.com/v1/oauth/token`, `Content-Type: application/json`, JSON body fields
  `grant_type="authorization_code"`, `code`, `redirect_uri`, `client_id`, `code_verifier`, `state` (plus optional
  `expires_in`, used for 1-year `setup-token`: `31536000`). Timeout 30 s. No `User-Agent` is set explicitly on this call
  (axios default).
- Response (read by `formatTokens`): `access_token`, `refresh_token`, `expires_in` (seconds), `refresh_token_expires_in`
  (optional seconds), `scope` (space-separated), `account: {uuid, email_address}`, `organization: {uuid, name}`,
  optional `workspace: {id, name}`. So the **token response itself carries the account email and org uuid**, which is
  enough for pooltime's identity check without a profile call (but the profile call is cheap, see below).

#### Refresh (`Dfe`)

```js
M={grant_type:"refresh_token",refresh_token:e,client_id:s??nn().CLIENT_ID,scope:O.join(" ")};
if(r!==void 0)M.expires_in=r;
let U=await Wt.post(nn().TOKEN_URL,M,{headers:{"Content-Type":"application/json"},timeout:30000,signal:y,...});
if(U.status!==200)throw Error(`Token refresh failed: ${U.statusText}`);
let{access_token:j,refresh_token:z=e,expires_in:te}=U.data, Y=Date.now()+te*1000, Z=oEo(H.refresh_token_expires_in,!1), ne=yOr(H.scope);
```

- Request JSON: `{"grant_type":"refresh_token","refresh_token":"<rt>","client_id":"9d1c250a-...","scope":"<space-separated>"}`
  (+ optional `expires_in`). `Content-Type: application/json`. **Timeout 30 000 ms** (bro uses 20 s,
  `TOKEN_REFRESH_TIMEOUT_MS`, and omits `scope`; omitting `scope` works in production today, so `scope` is optional, but
  sending the same scope set Claude Code sends is the safest match).
- Response fields consumed: `access_token`, `refresh_token` (**defaults to the old token if absent**, see S2 static
  evidence), `expires_in`, `refresh_token_expires_in`, `scope`, and `account.{uuid,email_address}` / `organization.uuid`.
- After a successful refresh Claude Code also GETs `/api/oauth/profile` (unless it already has a fresh cached profile or
  `skipProfileFetch`).
- Revoke (used on logout / lost races): `POST {TOKEN_URL}/revoke` JSON `{token, token_type_hint, client_id}`, timeout
  5 000 ms. Pooltime should call this when an account is removed, if it wants to be a good citizen.

#### Refresh error classes

`Dfe` failure handling (`Ji` parses `{error, error_description}`; `error` may be a string or `{type: "..."}`):

| Class (Claude Code metric) | Condition |
|---|---|
| `oauth_refresh_account_on_hold` | HTTP 400/401/403 and the body matches an "account on hold" schema (marker string `account_on_hold`, the same value the authorize callback reports as `error_description`; carries an `error_uri`, default `https://claude.ai/restricted`). The exact body schema was not extracted; match on the `account_on_hold` marker |
| `oauth_refresh_invalid_grant` | HTTP 400/401 and `error == "invalid_grant"` (and not on-hold). Known `error_description` values: `Refresh token expired`, `Refresh token not found or invalid`, `No organization associated with this token`, `No account associated with this token`, `account_on_hold` |
| `invalid_scope` (retry class) | HTTP 400 and `error == "invalid_scope"`: Claude Code retries once with the scopes stored on the credential |
| terminal client errors | HTTP 400 and `error` in `{invalid_client, invalid_scope, unauthorized_client}` |
| `oauth_refresh_request_failed` | anything else (network, timeout, 5xx) |

Mapping for pooltime: `invalid_grant` → `needs_login` (terminal, stop retrying that token); `account_on_hold` →
`access_denied` with the restricted-page link; the rest are transient (`network`, backoff). bro's matcher also accepts the
nested `{"error":{"type":"invalid_grant"}}` envelope; keep both shapes.

#### Profile (`/api/oauth/profile`)

```js
let n=`${nn().BASE_API_URL}/api/oauth/profile`;   // https://api.anthropic.com/api/oauth/profile
await Wt.get(n,{headers:{"User-Agent":ui(),Authorization:`Bearer ${e}`,"Content-Type":"application/json","Cache-Control":"no-cache"},timeout:1e4,...})
```

- `GET https://api.anthropic.com/api/oauth/profile`; headers `User-Agent: claude-code/<VERSION>`,
  `Authorization: Bearer <access_token>`, `Content-Type: application/json`, `Cache-Control: no-cache`; timeout 10 s. (No
  `anthropic-beta` header here; the usage endpoint needs `anthropic-beta: oauth-2025-04-20`, const `Qc`.) Needs the
  `user:profile` scope.
- Response validated with a passthrough schema requiring only `account: {uuid, email}` and `organization: {uuid}`. Other
  fields read by name: `account.display_name`, `account.full_name`, `account.created_at`;
  `organization.organization_type` (maps `claude_max→max`, `claude_pro→pro`, `claude_enterprise→enterprise`,
  `claude_team→team`), `organization.rate_limit_tier`, `organization.seat_tier`, `organization.has_extra_usage_enabled`,
  `organization.billing_type`, `organization.cc_onboarding_flags`, `organization.claude_code_trial_ends_at`,
  `organization.claude_code_trial_duration_days`, `organization.subscription_created_at`, `organization.name`.
- Note the field is `account.email` in the profile response but `account.email_address` in the token response.
- The response `request-id` header is used as an "Anthropic-stamped" signal (a 2xx without it is not trusted).

#### User-Agent / version

`ui()` returns `` `claude-code/${VERSION}` `` with `VERSION:"2.1.319"` → **UA string `claude-code/2.1.319`**. This is the UA
Claude Code sends to the profile, roles, create_api_key and (per bro lessons) usage endpoints. bro's configured
`usageUserAgent` is stale (`claude-code/2.1.207`), so the UA default must be updated, and kept configurable.

### S1 live (Step 2): login_hint behavior — **pending, needs user**

- **Question:** does claude.ai honor `login_hint` (pre-select/pre-fill the account) while the browser is already signed in
  as a different user? If not, the spec's mismatch fallback (§"Re-login flow": refuse, explain, retry) is the primary path.
- **Method (later):** after Tasks 24 and 30 land, the user runs
  `pooltime accounts login --spike-login-hint <email>` while signed into claude.ai as a different account, and records
  (a) whether the email field is pre-filled / the right account chosen, (b) what happens when the signed-in user differs.
- **Status:** pending — needs user; run `pooltime accounts login --spike-login-hint <email>` after Tasks 24+30. Static
  evidence only confirms the parameter is emitted and that `claude auth login --email` documents it as "Pre-populate email
  address on the login page"; nothing static says what claude.ai does with a different signed-in session.

### S1: tasks this changes

- **Task 3 (config / UA string):** default UA `claude-code/2.1.319`; make it configurable (`POOLTIME_...` / config) since it
  goes stale; also default OAuth `client_id`, token URL, authorize URL, manual redirect URL, profile URL are config values
  with the constants above.
- **Task 15 (OAuth refresh):** JSON body `grant_type`, `refresh_token`, `client_id` (+ `scope` recommended), JSON content
  type, 30 s timeout, parse `access_token`/`refresh_token`/`expires_in`/`refresh_token_expires_in`/`scope`, keep the old
  refresh token if the response omits one, error classification per the table above (400/401 `invalid_grant`, nested error
  envelope, `account_on_hold`).
- **Task 24 (Claude sign-in):** authorize host `claude.com/cai/oauth/authorize`, exact param order, scope string, S256 PKCE,
  `state` check, localhost `/callback` redirect (ephemeral port) vs manual redirect with `code#state` paste, token exchange
  JSON with `redirect_uri` matching the URL used; capture `account.email_address` + `organization.uuid` from the token
  response for the identity check; `login_hint` param (value pending live check, include it anyway).
- **Task 30 (`accounts login --spike-login-hint`):** carries the pending S1-live check.
- **Identity/profile tasks (email capture, plan type):** profile endpoint path/headers/fields above; fetch is optional because
  the token response already carries email and org uuid.

---

## S2 — Does Anthropic rotate the refresh token on refresh?

**Question.** When bro refreshes an account, does the stored refresh token change (rotation)? If yes, two processes that
refresh the same account (bro and pooltime during the shadow run) would invalidate each other, so the shadow run must keep
account sets disjoint (spec §16 already requires disjointness; this spike only confirms the reason).

### Method

- Read-only fingerprinting by the controller (not this task), no credential file was read by the implementer. For each
  `~/.claude-max-pool/accounts/*/.credentials.json`: record `sha256(refreshToken)` truncated to 16 hex chars, plus the file
  mtime. The script was `python3 -I <job tmp>/s2.py` (re-run it unchanged to re-check; it never prints a token).
- Re-check about 6 h later, or earlier if bro's next refresh has bumped an mtime.
- Interpretation rules:
  - mtime advanced and fingerprint changed → refresh token **rotates**.
  - mtime advanced and fingerprint identical → **no rotation** (bro rewrites the file with `refresh_token ?? current` on every
    refresh: `pool/src/upstream/oauth-token.ts`, `mgr.updateOAuthCreds`, so an advanced mtime proves a write happened).
  - mtime not advanced → no information for that account (compare only accounts whose mtime advanced). Accounts
    whose mtime is days old look dormant or dead and are not usable as evidence.

### Baseline

For each account of a running bro pool, the script recorded a truncated `sha256(refreshToken)` and the mtime of its credentials
file. The files are rewritten as each access token nears its expiry, so the next refresh lands about one access-token lifetime
later.

### Static evidence from the Claude Code 2.1.319 binary (inconclusive on its own, strongly suggestive)

1. Refresh persists whatever `refresh_token` the response carries and falls back to the old one only if absent:
   `let{access_token:j,refresh_token:z=e,expires_in:te}=U.data` (`Dfe`), then `ako` writes
   `refreshToken:r.refreshToken` into the credentials store.
2. The write is a **compare-and-swap on the old refresh token**: `ako` mutates only if
   `j.claudeAiOauth.refreshToken === postedRefreshToken` (or empty), retries 3 times, and otherwise "adopts the sibling's
   newer write" (`tengu_oauth_refresh_save_adopted_newer_write`). It also takes a cross-process lock
   (`.oauth_refresh.lock`, owner file `.oauth_refresh.lock.owner`, "another process is refreshing"). This machinery only makes
   sense if refresh tokens are single-use.
3. When a refresh result is raced out (CAS lost) Claude Code **revokes the newly minted refresh token**:
   `if(f.raced){await Cw(n.refreshToken,o.clientId); ...}` and
   `if(n.refreshToken&&n.refreshToken!==u)await Cw(n.refreshToken,o.clientId)` (`Cw` calls `/revoke`). Revoking a token
   that differs from the one sent implies the server hands out a **new** refresh token on refresh.
4. A "known dead refresh token" set is kept (`cs.has(se.refreshToken)` → `known_dead_refresh_token`), i.e. after an
   `invalid_grant` that token is never tried again.
5. bro's own header comment says "a rotating refresh_token is never spent twice in parallel" and its refresh falls back to
   `current.refreshToken` if the response omits one, the same defensive shape.

### Conclusion

**Confirmed: Anthropic rotates the refresh token on every refresh.** Re-check about 6 hours later (same
script): every account whose mtime had advanced had a new fingerprint, and none was rewritten with the same token. Accounts
whose mtime had not advanced had not been refreshed and prove nothing. The
writes landed ~7h56m–7h58m after the previous ones (an ~8 h access-token lifetime, refreshed on use). Refresh tokens are
single-use. Design consequences (all already implemented or required):

- Persist the new refresh token atomically (temp + fsync + rename) **before** using the new access token, and use
  compare-and-swap semantics against the old value (Claude Code does exactly this), serialising refreshes per account
  in-process (bro's per-account in-flight lock) and across processes when the credential file is shared.
- Never let bro and pooltime refresh the same account concurrently: shadow-run disjointness (spec §16) is **mandatory**
  (it already is); do not relax it even if S2 returns "no rotation", because Anthropic can change this server side.
- A pooltime-imported copy of a bro account must be treated as a fork of the refresh-token chain: after the first refresh
  by either side, the other side's copy may be dead (`invalid_grant`). Import must therefore either move the account
  (stop bro using it) or run a fresh pooltime login for it.

### S2: tasks this changes

- **Task 15 (OAuth refresh):** store returned `refresh_token`; CAS write; per-account refresh lock; fall back to the old token
  only if the response omits one; classify `invalid_grant` as terminal.
- **Import task(s) (bro import) and shadow-run tasks:** disjoint account sets, no shared refresh chain; document that
  imported accounts are moved, not mirrored.
- **Credential store task(s):** atomic write ordering as above.

---

## Cross-check with bro (read-only)

| Value | Claude Code 2.1.319 binary | bro `pool/src/config.ts` |
|---|---|---|
| client_id | `9d1c250a-e61b-44d9-88ed-5944d1962f5e` | `9d1c250a-e61b-44d9-88ed-5944d1962f5e` (`oauthClientId`, line 171) |
| token URL | `https://platform.claude.com/v1/oauth/token` | same (`oauthTokenUrl`, line 170) |
| refresh timeout | 30 000 ms | 20 000 ms (`tokenRefreshTimeoutMs`, line 173) |
| refresh body | `grant_type, refresh_token, client_id, scope` | `grant_type, refresh_token, client_id` (no scope) |
| UA | `claude-code/2.1.319` | `claude-code/2.1.207` (stale, line 198) |

---

## Fleet peers: Claude Code 2.1.353 (2026-12-18 to 20)

Recorded for the fleet peers feature (`docs/fleet.md`, "Sessions talking across machines"). Every
fact was checked against Claude Code 2.1.353 on macOS with a sandbox `CLAUDE_CONFIG_DIR`, never a
live profile (fact 16 on 2026-12-20, the rest 2026-12-18/19). `mini-1` and `uds:<sock>` are
placeholders. These are Claude Code internals and may change in a release; the agent turns a
profile off when it sees a peer protocol other than 1 or a version older than 2.1.353
(`pooltime agent doctor` says why).

1. Peers come from `<config>/sessions/<pid>.json` plus `<pid>.<sha256 hex of procStart>.key`
   (`{peerToken: 32 hex, procStart, pidDomain: "darwin"}`, mode 0600). Only `<pid>.json` is read,
   so each stand-in needs its own live process.
2. An entry is listed when its pid is alive and `procStart` equals `ps -o lstart= -p PID` run with
   `TZ=UTC`. The process name doesn't matter. No `jobs/` folder is needed.
3. Entry fields: `pid`, `sessionId`, `cwd`, `startedAt`, `procStart`, `version`, `peerProtocol`
   (1), `peerFeatures` (`["notify_idle","reply_across_default_dirs","artifact_yield"]`), `kind`,
   `entrypoint`, `pidDomain`, `messagingSocketPath` (under `/tmp/cc-socks/` or
   `/tmp/cc-socks-N/`), `name`, `nameSince`, `jobId`, `nameSource`, `updatedAt`, `status`
   ("idle", "busy", ...), `statusUpdatedAt` and `unwatched`. A name may contain spaces and
   brackets (`remote helper (mini-1)` was listed fine).
4. `ListAgents` connects to `messagingSocketPath` and closes without sending anything: a liveness
   probe.
5. `SendMessage` writes one newline-terminated JSON line, then closes, with no auth token:
   `{"msgV":1,"msg_id":"<uuid>","type":"user","message":{"role":"user","content":"<cross-session-message from=\"uds:<sock>\" [hop-chain=\"<24 hex>\"] from-name=\"<name>\" from-mode=\"<mode>\">\n<text>\n</cross-session-message>"},"priority":"next","from":"uds:<sock>","config_dir_id":"<64 hex>"}`.
6. The receiver holds (does not deliver) a message whose `from-mode` class differs from its own
   permission mode, unless the profile's `settings.json` has `"crossSessionInbound": "accept"`.
   The class comes from the attribute. With `accept`, a message from a prompting session reached a
   bypass session, which woke and answered.
7. The receiver records the connecting process's pid (the "verified pid") next to the claimed
   `from`.
8. Replies carry `hop-chain="..."`, Claude Code's own loop guard. Relays keep it byte for byte.
9. A foreign `config_dir_id` and unknown top-level JSON fields are accepted. `config_dir_id` is
   opaque (not a hash of the path).
10. `claude agents --json --all` does not list a stand-in.
11. A stopped background session's `sessions/<pid>.json` is removed, and it drops out of
    `ListAgents`.
12. There is no native session-spawn tool (`Agent` starts subagents or cloud sessions only), which
    is why `fleet_start` exists.
13. A delivered peer message is a transcript `user` row with `isMeta: true` and
    `origin: {kind: "peer", from, verifiedPeerPid, msg_id, name, fromMode, body}`, never
    `kind: "human"`.
14. Claude replies first to the `uds:` address in `from`. If that socket is gone the send fails and
    Claude retries by name, which reaches a restarted stand-in with a new pid.
15. A stand-in advertising `peerFeatures: []` receives messages and its replies work. With the
    full feature set, no other line types arrived during a session's life.
16. A stand-in whose `cwd` doesn't exist locally (and `peerFeatures: []`) is listed and takes
    `SendMessage`.

Sleeping sessions, checked against Claude Code 2.1.358 (2026-12-24), same setup:

17. A stand-in for a stopped job of the same config dir is listed and takes `SendMessage`. With the
    job's own `jobId` in its entry, `claude agents` shows its pid on the job and `claude respawn`
    kills it; with the job's own `sessionId`, `claude respawn` refuses ("This conversation is
    already open in another running Claude session"). With ids of its own, neither happens.
18. After `claude respawn` of a stopped job, a peer line written to the new process's socket is
    delivered (0.4 s after the send) to the session with its conversation, as fact 13 says.
19. An entry whose `status` Claude Code doesn't know (`asleep`) is listed without a state and is
    messageable.

## Changing a running session's model and effort: Claude Code 2.1.358 (2026-12-27)

For `fleet_tune` (docs/fleet.md, "Model and effort"): can a plugin's `turn.step` hook send a
session's requests on another model and effort, with no restart? Yes. Checked with background
sessions on a throwaway `CLAUDE_CONFIG_DIR`, reading the model and effort of each request in the
transcripts. The hook is `plugins/pooltime/hooks/tune.js`; it reads a file in the job's folder
(`$CLAUDE_JOB_DIR`) at each step.

1. `next({ ...e, model, effort })` changes the next request, also in the middle of a turn. Aliases
   work, so do ids with `[1m]`. `respawnFlags`, `/model` and the profile's settings keep what they
   had.
2. **An effort changes only with a turn's first request.** On the requests after tool results the
   effort the turn began with stays in force, whatever the hook asks for and also when the model
   changes there (as the types say of models that take an effort per message: all three tried). A
   row added with `$.session.append` doesn't help.
3. Subagents' steps carry `agentId`; left alone, they ran on the model they were given. One given no
   model runs on the session's own, not on the tuned one.
4. A background shell ran on through every change. The file, and with it the choice, holds after
   `claude respawn` (same job folder) and `/clear`.
5. Thinking blocks of one model in a conversation that goes on with another are no problem: one turn
   went Sonnet, Haiku, Opus between its tool calls. The first request on another model reads the
   conversation without its cache; back on the earlier one, its cache was still used.
6. When the hook throws, the request goes out as Claude Code made it. When it takes too long, the
   same after 40 s; when it hangs its worker, after 20 s, and it is off until the session's process
   restarts.
7. **A model that can't answer ends the turn**: one that doesn't exist, and one whose window the
   conversation outgrew. The step's result then has `stopReason: null` and nothing but `engine`
   chunks came. Calling `next(e)` again from the hook gets the answer from the session's own model,
   and the error isn't recorded when its chunks weren't passed on (a conversation of 317k tokens,
   tuned to a model of 200k).
8. **Compaction knows nothing of the hook.** The window it goes by is that of the model Claude Code
   takes for the session's own (`$.session.usage({ breakdown })` names it), so a conversation can
   outgrow a smaller tuned model without being compacted. That model writes the summary too.
9. Claude Code's own fallback (`--fallback-model`) is a step of its own whose `e.model` differs from
   `$.session.model()`.
10. **`$CLAUDE_JOB_DIR` doesn't say whose process it is**: a `claude -p` in a session's Bash has it
    too. Claude Code's record of the process does (`sessions/<pid>.json` in the config folder, there
    at `session.start`): `jobId` names the job, and is missing for such a `claude -p`.
    `sh -c 'echo $PPID'` from the hook gives the pid, the one that `claude agents` lists.
11. What the owner picks: `/model`, `/effort` and their pickers print `Set model to …`, `Set effort
    level to …`, `Effort level set to auto` or `Effort set to auto for this session` through the
    `session.append` door `command`, also when the pick is what the session had. The row is a `user` one,
    or a `system` one while a turn runs or a dialog is open. Without a pick they print something else
    (`Kept model as …`, `Usage: …`, `… not found`). `classic.PostModelSwitch` fires only when the
    model differs. The pick is in `respawnFlags` right after; `auto` and `default` take the flag out.
12. An installed plugin's hooks module loads in background sessions (`modules` in `hooks.json`),
    behind a switch Anthropic can turn off (`tengu_plugin_hooks_modules` in the debug log). So the
    hook leaves its pid in the job's folder, and the agent refuses a session whose process didn't.
13. Claude Code 2.0.76, which has no function hooks, loads the plugin as before: its four shell hooks
    and its skills, no error. 2.1.353 loads the module too.
14. **A session without `--model` in its `respawnFlags` can wake up on the tuned model as its own.**
    Claude Code takes the model of the transcript's last answer: `$.session.model()` at
    `session.start` is then the tuned one, from the second wake after the tune, and calling `next(e)`
    again goes to the same dead model. Seen with an endpoint of our own and an API key; not in six
    wakes through the pool. So the hook writes down what the session had before, and the models it was
    set to, ahead of the first tuned request: a session that wakes up on one of those, with no flag
    that names it, goes on with what it had before.
    Checked: tuned asleep, two wakes, then the model dead for two wakes: each time the session's own
    model answered, the tune ended after the second, and the next wake was on its own model again.
    With `model` in the profile's settings, Claude Code puts `--model` into the flags by itself; a
    session that had none still runs on its last answer's model at that wake, on the flag's at the next.
15. `claude --bg --resume <id>` starts the job in a folder that is there already and leaves the files
    in it, so a move can bring the tune's files before the process starts.
16. **`default` is no model for the hook**: `next({ ...e, model: "default" })` sends the word as it is.
    As a flag it works: a start or `claude respawn` with `--model default` turns it into
    `--launch-model-request default --model <id>`, Claude Code's default, passing over the profile's
    `model` setting. Taking the flag out does not give the default: the session wakes up on its last
    answer's model. After `/model default` in the session, `$.session.model()` is the resolved one, and
    the flag is gone.
17. **What the hook costs.** Loading any hooks module, an empty one too: 15 MB more memory in `claude -p`,
    35 MB in a background session. A `turn.step` hook: about 0.1 ms of CPU for each streamed piece
    (3000 pieces: 250 ms, against 70 ms without), also when it only passes the stream on, throws or
    returns at once. It must be an async generator (a function that returns `next(e)` isn't loaded),
    and `on` works only in `register` and during `session.start`. So the hook asks for `turn.step` at
    `session.start`, and only in a process that is a job's own: other processes pay nothing per piece.
    A job pays it always, else a running session couldn't be tuned.

## The PermissionRequest hook: Claude Code 2.1.358 (2026-12-27)

Recorded for answers to permission prompts (`docs/fleet.md`, "Entering a worktree without asking" and "Allow and Deny
from a view"). Checked on macOS with `claude --bg` sessions of a small model in a scratch repository, with a sandbox
`CLAUDE_CONFIG_DIR` and test plugins loaded with `--plugin-dir`, never a live profile. These are Claude Code internals
and may change in a release.

1. The input has `session_id`, `transcript_path`, `cwd`, `prompt_id`, `permission_mode` (`default` for manual, `auto`),
   `effort`, `model`, `context_window`, `hook_event_name`, `tool_name` and `tool_input` (the whole call, `description`
   included). Most calls have `permission_suggestions` too (`EnterWorktree` had none).
2. A subagent's hook has the same, with the session's own `session_id` and `transcript_path`, and `agent_id` and
   `agent_type` beside them. `cwd` is the folder of whoever asks. The subagent's own rows are in
   `<transcript without .jsonl>/subagents/agent-<agent_id>.jsonl`.
3. There is no `tool_use_id`, and nothing of the reason that the prompt shows ("permission-root relocation to … that
   this session can't confirm as its own"). `prompt_id` is the user's message, the same for every prompt of a turn.
4. A hook's output goes to the prompt it was started for. `{"behavior": "allow"}` alone is enough for `EnterWorktree`
   and `Bash`, for a subagent in auto mode too, and after a wait of 50 s.
5. `EnterWorktree` asks for a worktree nested in another one (`.claude/worktrees/a/.claude/worktrees/b`) when the
   session was started neither in `a` nor in the main checkout, and for one outside `.claude/worktrees/`. It doesn't
   ask for one right in the project's `.claude/worktrees/`, nor for one nested in the session's own.
6. While the hook of the session's own call waits, the prompt is there and usable. The hook hears nothing when it is
   answered there: no signal, and its input stays as it was.
7. **While the hooks of a background subagent's call wait, the prompt is not shown.** The session is `busy` all the
   time, and `claude agents` lists it as `working`. The prompt comes up as soon as the hooks are done with no decision.
8. Stopping such a subagent ends its waiting hook with SIGTERM.
9. Two calls that ask at once each start their hooks (two `WebFetch` in one message, two subagents), and the prompts
   come one after the other (`1 of 2`). Two `Bash` calls in one message asked one by one.
10. `sessions/<pid>.json` has `status: "waiting"` and `waitingFor: "permission prompt"` while a prompt is shown, also
    between two of them, and `busy` right after the last answer.
11. The same file has `unwatched: true` while nobody has the session open. The field is gone within a second of
    `claude attach`, and of opening it from `claude agents`, which runs no `attach`; the list alone changes nothing.
12. The call's row is in the transcript while its prompt is open only sometimes (seen for `Bash` and `WebFetch`, not
    for `Write` or two `Bash` calls at once). A `PreToolUse` hook for the tool makes sure of it (see the note on
    question dialogs in `docs/fleet.md`).
13. The matcher is a JavaScript regular expression once it has other characters than letters, digits, `_` and `|`:
    `^(?!AskUserQuestion$|ExitPlanMode$)` leaves those two out.
14. Of two hooks beside one prompt the first yes counts, at once: with one that allows an `EnterWorktree` and another
    that sleeps 40 s, the worktree was entered within 2 s, for the session's own call and for a subagent's. The second
    hook isn't stopped. It runs to its end, and nobody waits for it.
15. After a No at the terminal the session is `idle` within 0.1 s, or `busy` when words go with it, as after a Yes. The
    refused row ("The user doesn't want to proceed with this tool use. …") is in the transcript 0.1 s later still. After a Yes there
    is no row until the call is done.
16. A session that enters a worktree of another folder has its transcript moved there, to
    `projects/<that folder>/<session>.jsonl`, within 0.1 s of the Yes and before the call's result, which comes 0.1 s later.
    The old file is gone. After a No it stays where it was.
17. With two prompts open at once (two calls of a read-only MCP tool in one message) a hook's Allow of the first can't
    be told from none until that call has its result: the second prompt is shown at once, `sessions/<pid>.json` doesn't
    change at all (`waiting`, the same times), and the calls' own rows may come at any time, also when only the second
    was answered and the first still stands. A No at the terminal, in the same moment too, ends both: `idle` within
    0.1 s, both rows refused 0.1 s later. `Bash` and `Write` in one message ask one after the other, the
    second when the first is done, so an Allow of the first shows as `busy`.

18. (2026-12-30, with the end-to-end tests' scripted model.) `waitingFor` is `input needed` at a question dialog and
    `permission prompt` at a plan too, where the job's `needs` is `approve plan` (`approve Bash: …` at a prompt).
    Words sent through the background service answer the question. At a prompt and at a plan this version queues them
    (`queue-operation`, `enqueue`), and the prompt stays, also words that approve or refuse the plan, while the
    service answers `ok`. The program has other values for `waitingFor` as well:
    `worker request`, `sandbox request`, `dialog open`.
19. (2026-12-30, #617; an approval and a refusal with 2.1.353 too.) `ExitPlanMode` starts `PermissionRequest` hooks too, with `plan` and
    `planFilePath` in `tool_input` and `permission_mode: "plan"`. A bare `{"behavior": "allow"}` does nothing there:
    the plan stays open. With `updatedInput`, the call's own `tool_input` as it came, it is approved ("User has
    approved your plan. …"), and the session is back in the mode it was in before it planned (seen for `default`,
    `acceptEdits`, `auto` and `bypassPermissions`). `{"behavior": "deny", "message": …}` ends the call with that
    message as its error, and the session goes on in plan mode.
20. (2026-12-31, with the end-to-end tests' scripted model.) A message for an idle session is a `queue-operation` row
    `enqueue` within 5 ms of the request, then `dequeue`, then the `user` row. `status` was `busy` when it was looked at
    next. One sent during a turn is an `enqueue` too, and leaves the queue by a `dequeue`, or by a `remove` where the turn takes it
    along. The job's `inFlight.queued` stayed 0 all the time. Once a turn is over `status` is `idle`, or `shell` while a
    command it left in the background runs.
21. (2026-12-31, 2.1.358, with the end-to-end tests' scripted model, for #757.) What says that a turn is over and nothing
    of the session runs. After an answer the session stays `state: working`. No one source is enough:

    | Meanwhile | `claude agents` | `state.json` | Transcript |
    |---|---|---|---|
    | a background shell runs | `busy` (`shell` in `sessions/`) | `tempo` `idle`, `local_bash` in `inFlight` | looks over |
    | a subagent runs | `busy` | `tempo` `active`, `local_agent` in `inFlight` | looks over |
    | one of them ended and wakes the session | `busy` (`idle` for a few ms in `sessions/`) | `queued` 1, then `tempo` `active` | `enqueue` |
    | a Stop hook runs | `busy` | `idle`, nothing in flight | looks over |
    | a message waits for the end of the turn | `busy` until the turn ends | `queued` stays 0 | `enqueue` without its `dequeue` |

    What a turn started is in `inFlight` before the turn ends. A shell that was taken over after the process had ended
    was in it too here, unlike in 3. of the next part.
22. (2027-01-01, 2.1.358, with a scripted model, for #871.) The end of a turn is in `state.json` only once the model has
    answered a request of Claude Code's own, which asks what to call the session (`done`, `working`, `blocked` or
    `failed`; asked again once if the answer isn't JSON). With that answer held back, `claude agents` says `busy` for
    60 s, then `idle`, and `state.json` keeps `tempo` `active` until the next turn. Where a command that ended had woken
    the session, `queued` is 1 from the start of that turn and would stay so, too. What a turn starts is in `inFlight` all
    the same: with a `Monitor`, `kinds` was `["monitor"]` at once, and the session stayed `busy` (looked at for 90 s).
    Nothing else says that the answer is missing.
23. (2027-01-01, 2.1.358, in a sandbox profile, for #860.) The process of a session killed right after its start, by `claude --bg
    --resume <id> -- <message>` or by `claude respawn` with a `queuedPrompt`:

    | After | `state` in `state.json` | `claude agents` |
    |---|---|---|
    | the start | `working` (`--bg`), or `starting`, then `running` for some ms, then `working` (`respawn`) | its process |
    | the kill | `crashed` at once, for 10 s | no process |
    | 10 s | `resuming`, then `running` | another process, `idle` |

    The new process doesn't get the message: it is in no file and no request, and `daemon.log` has no line about any of
    this. A message that the first process had written to the conversation (within 0.1 s of reading it) is not lost. A session
    whose conversation ends in the middle of a turn goes on by itself, as in 6. of "What a power cut leaves": that one needs no message.

## When Claude Code ends a waiting session's process: 2.1.358 (2026-12-29)

Recorded for #605: an answer to a question dialog was refused an hour after it opened. From the background service's
log (`<config>/daemon.log`) and the transcripts of one busy machine, and a sandbox `CLAUDE_CONFIG_DIR` with background
sessions of a small model. These are Claude Code internals and may change in a release.

1. The service ends the process of a session that did nothing for 60 minutes: `bg retire <job>: settled, idle 61m` for a
   finished one, `idle-prompt` for one that asked something in its text. The session wakes up with its next message.
2. Its documentation says that one at a permission prompt or a dialog is left alone. In the sandbox that held: a dialog
   and a permission prompt, in a new session and in one that had finished a turn before, were all there after 67 minutes.
3. **It doesn't always hold.** Of the dialogs on that machine that were open for over an hour, two of more than
   twenty were ended after 60 and 61 minutes, as `idle-prompt`. What those two had in common isn't known.
4. The dialog doesn't come back. The transcript still has the call as open, the job's file still says `needs`, and
   `claude agents --json --all` lists the job with no `pid` and no `status`; the service answers a reply with `ENOJOB`. The
   next message starts the session with that call as `[Tool call interrupted: the session ended before …]`.
5. A pinned session (`jobs/pins.json`, read while the service runs) is left alone: of two finished ones, the one with
   the pin was there after 67 minutes, the other was ended after 61. Of four that asked something in their text, the two
   with a pin were there after 69 minutes, the other two were ended after 61 as `idle-prompt`.

## What a power cut leaves of Claude Code's sessions: 2.1.358 (2026-12-30)

Recorded for #613, in temporary profiles with a fake model: background sessions in a turn, with a background command,
at a dialog, with schedules, finished and stopped; then every process of the profile killed at once. Also the agent's
log of a machine that was shut down and came back. These are Claude Code internals and may change in a release.

1. Nothing comes back by itself: no process, no request. `claude agents --json --all` lists every session that had a
   process as `failed`, also one that had finished, and starts nothing.
2. `jobs/<id>/state.json` stays as it was at that moment (`tempo`, `needs`, `inFlight`). As soon as the service starts
   again, for any one session, it writes `failed` into the file of every job whose process is gone and clears `needs` and
   `inFlight` (`bg adopt: adopted=0 respawned=0 dead=7` in `daemon.log`). Also into that of the session it is started
   for, which is up a moment later: `failed` before `claude respawn` answered is no failed start.
3. When the processes are asked to end first (SIGTERM, as in a shutdown), a session at a dialog also clears its `needs`
   and `blocked` before it goes, and all remove their `sessions/<pid>.json`. The rest is as in 2.
4. `claude respawn` brings the conversation back and no turn. With a `queuedPrompt` in the job's file that is sent, also by
   the respawn that starts the service. A call that was cut off is in the conversation as `[Tool call interrupted: …
   its outcome is unknown …]`, a background command as a notification that it didn't finish.
5. Session crons and a `ScheduleWakeup` whose time is still to come are armed again by the respawn and fire on time. One
   whose time passed is dropped without a word; a recurring one goes on with its next slot. A durable one-shot
   that was missed is raised by Claude Code in a turn of its own, which asks the user first; a durable recurring one isn't.
6. With the service alive, a session whose process is killed is started again by it within half a minute, and with a turn
   when it was in one or at a dialog: `Continue from where you left off. Note: this session was automatically restarted
   after its process exited unexpectedly …`.
7. After the boot the agent was up within 14 s, and names resolved 25 s later.

## Which waiting sessions Claude Code ends, and what becomes of their commands: 2.1.358 (2026-12-31)

Recorded for #718, in a temporary profile with a fake model: background sessions that ended their turn in different
ways and were left alone for over an hour. These are Claude Code internals and may change in a release.

1. What the session's job file says decides, once it was idle for an hour. All of these were 61 minutes old when the
   service looked:

   | `state` | what it had left running | after an hour |
   |---|---|---|
   | `done` | a background command | **ended** (`bg retire <job>: settled, idle 61m`) |
   | `working` | a background command | there |
   | `blocked` (it asked something in its text) | a background command | there |
   | `done` | a schedule (`CronCreate`), alone or with a background command | there |
   | `done` | nothing | ended (`settled`) |
   | `working` | nothing | ended (`idle-prompt`), and its file says `done` from then on |

   A session is `done` when its answer says so (`result: …`), whatever `inFlight` names. A `ScheduleWakeup` in an hour
   fired in time. A `Monitor` didn't come that far: it ran out after 30 minutes, also with `persistent`, and that woke
   its session. One with a background subagent stays `working` and `active`. pooltime's `waiting_on` is known to
   its server only: it changes nothing here.
2. The process of a background command is not ended with the session's. As the process exits it writes
   `jobs/<id>/adopt.json`: `writtenAtMs` and, per command, `pid`, `procStart` and the output file. `state.json` stays as it
   was, `inFlight` too. The next start takes the commands over and removes the file. The session is told of each that ends
   (`<task-notification>`, `completed`, exit code -1) with a turn, also of one that ended before that start.
   Until then nothing wakes it. A `Monitor` is not in that file: it is `stopped` in a notification without a turn.
3. While a command that was taken over runs, `inFlight` doesn't name it. The next `adopt.json` does.
4. `claude stop` leaves the same behind: a session that was `done` stays `done`, with `inFlight` and `adopt.json`. Only the
   log differs: `bg settled <job> (killed)`, and after a `retire` `(done)`. For a session that sleeps it is noted nowhere.
5. The process of a `done` session that is killed is not started again (`bg settled <job> (done)` without a `retire`), and
   there is no `adopt.json`.

## How Claude Code locks the files it saves: 2.1.358 (2027-01-01)

Recorded for #983 on macOS arm64, in temporary profiles, by listing the folder without a pause while Claude Code saved,
and by making, ageing and keeping locks by hand. These are Claude Code internals and may change in a release. What
pooltime does with it: `src/fsutil/claude_lock.rs`.

1. The lock on a file is the empty folder `<file>.lock` beside it, made with `mkdir`. Under it Claude Code writes
   `<file>.tmp.<pid>.<random>`, renames that over the file and removes the folder. It was there for 0.5 to 20 ms, and for
   90 ms once on a busy machine.
2. The folder's modification time is its age. At times Claude Code sets it right after the `mkdir`, to a full second
   and 5 ms that can be up to a second ahead.
3. Which files:

   | File | Lock |
   |---|---|
   | `.claude.json` | yes; the very first save, which makes the file, without |
   | the profile's `settings.json` | yes |
   | `jobs/pins.json` (a pin in `claude agents`) | yes; as the service starts it writes the file without |
   | a project's `.claude/settings.json` and `settings.local.json` | no |
   | `jobs/<id>/state.json` | no |

   Where the file is a link, the lock lies beside the link and the new file beside its target.
4. A lock is stale 10 s after its modification time: then whoever wants it removes it and makes its own. Locks of 9, 8
   and 3 s were left alone, and gone at 10.2, 11.0 and 12.3 s (it looks now and then); those of 11 and 30 s at once. So
   after a `kill -9` in the middle of a save the next one worked by itself.
5. While another keeps the lock:

   | Who saves | Waits | Then |
   |---|---|---|
   | `claude mcp add` | 18 s | says that the server was not saved, exit code 1 (`CLAUDE_CODE_CONFIG_LOCK_WAIT_MS` makes it longer) |
   | a session (`claude -p`), `.claude.json` | about 1.5 s | **writes without the lock**, and says nothing |
   | `claude plugin enable`, `settings.json` | about 0.5 s | writes without the lock, and says nothing |

   It leaves the other's lock where it is.
6. A process stopped for 13 s inside its lock went on and saved when nobody had taken the lock meanwhile. When another
   `claude` had, it noticed: it did not save (`claude mcp add` said so), and what the other wrote stayed.
7. Not seen: a lock renewed by its holder (none was held long enough), an open terminal session that waits for one, and Linux.
