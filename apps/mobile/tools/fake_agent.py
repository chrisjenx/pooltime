#!/usr/bin/env python3
"""A fake pooltime fleet machine with made-up sessions, for phone-app screenshots and end-to-end
checks without any real Claude Code sessions. Python 3 stdlib only.

It speaks the agent protocol the way `src/fleet/agent/` does (see `src/fleet/proto.rs`,
`src/fleet/server/routes.rs`, `src/fleet/server/routes/transcript.rs`): it redeems a machine join
code, posts `MachineReport`s with every capability, long-polls commands with acks, answers them, and
pushes transcript entries while a view watches a session. Everything it reports is synthetic.

TLS: the fleet server's certificate is self-signed. Like the real agent, this pins it: every
connection's certificate must match the SHA-256 fingerprint in the join code (stored in the state
file afterwards); the CA chain and host name are not checked.

Usage (a throwaway server; never point this at a real fleet):

    export POOLTIME_HOME=$(mktemp -d)           # a scratch server home, not ~/.pooltime
    PORT=34700
    pooltime server run --port $PORT --advertise 127.0.0.1 --advertise 10.0.2.2 &
    CODE1=$(pooltime server add-machine mini-1   --url https://127.0.0.1:$PORT)
    CODE2=$(pooltime server add-machine studio-2 --url https://127.0.0.1:$PORT)
    python3 apps/mobile/tools/fake_agent.py --code "$CODE1" --name mini-1 --scenario live &
    python3 apps/mobile/tools/fake_agent.py --code "$CODE2" --name studio-2 --set secondary &
    pooltime server add-view phone --admin --url https://10.0.2.2:$PORT --qr   # Android emulator
    pooltime server add-view sim   --admin --url https://127.0.0.1:$PORT --qr  # iOS simulator

  --code       a machine join code (`ptj1.…`); only needed the first time per --state-file
  --name       expected machine name (the join code decides it; default mini-1)
  --state-file where the machine token and pinned fingerprint are kept
               (default: $TMPDIR/pooltime-fake-agent-<name>.json, mode 0600)
  --scenario   static: sessions stay put (screenshots); live: the working session streams new
               transcript entries every few seconds and one session flips between working and
               needs-input every ~45 s
  --set        primary (6 sessions, the default) or secondary (2 sessions), so two fake machines
               do not report the same sessions; choices (1 session: Claude listed options in text
               and asks which, for the phone's choice chips and a long code line); big (a session
               with a long transcript (--big-entries, default 4000) for measuring how fast a session
               opens, and one linking files of every kind: an HTML mock with its own stylesheet and
               images, SVG, design files, paths with spaces, relative and ~/ paths, background tasks
               and the harness's own messages); questions (sessions waiting on three questions at
               once, on one question, and on a plan, for the phone's question and plan cards);
               queued (a working session that was compacted, with a message handed over mid-turn;
               with --scenario live, a reply sent while it works waits in the queue for at least
               10 s and arrives with the next tool result, marked queued)
  --link FILE  a session whose last message links this file (repeatable; an APK, say), served from
               this disk in parts as the real agent does
  --profiles   serve these Claude Code profiles (comma-separated ids, the first the default, e.g.
               claude-personal,claude-work): reports the `profiles` capability and each profile,
               spreads the sessions over them, and starts a dispatch in the profile it names
"""

import argparse
import base64
import hashlib
import http.client
import json
import os
import random
import ssl
import struct
import sys
import tempfile
import threading
import time
import traceback
import uuid
import zlib
from datetime import datetime, timezone
from urllib.parse import urlsplit

PROTOCOL_VERSION = 1
VERSION_HEADER = "x-pooltime-fleet"
ACKS_HEADER = "x-pooltime-fleet-acks"
POLL_WAIT = 25
REPORT_EVERY = 4.0
# How long a reply sent to a working live session waits in the queue at least.
QUEUE_HOLD = 10.0
HOME = "/Users/me"
REPOS = {
    "app": (HOME + "/src/app", "example/app"),
    "api": (HOME + "/src/api", "example/api"),
    "site": (HOME + "/src/site", "example/site"),
}
CAPABILITIES = [
    "dispatch", "stop", "remove", "pin", "rename", "order", "reply", "files", "images", "peek",
    "model", "transcript", "list_files",
]
NS = uuid.UUID("6f1d2b1e-0000-4000-8000-00000000f00d")


def log(msg):
    print(time.strftime("%H:%M:%S"), msg, flush=True)


def now_ms():
    return int(time.time() * 1000)


def iso(ms):
    return datetime.fromtimestamp(ms / 1000, timezone.utc).isoformat(timespec="milliseconds").replace(
        "+00:00", "Z")


# --------------------------------------------------------------------------------------------
# Join code, TLS pinning and HTTP
# --------------------------------------------------------------------------------------------

def decode_join_code(code):
    code = code.strip()
    if not code.startswith("ptj1."):
        raise SystemExit("not a join code (expected ptj1.…)")
    body = code[len("ptj1."):]
    body += "=" * (-len(body) % 4)
    jc = json.loads(base64.urlsafe_b64decode(body))
    return jc["url"], jc["fingerprint"].lower(), jc["code"]


class Link:
    """HTTPS to the fleet server, pinned to the certificate fingerprint."""

    def __init__(self, url, fingerprint, token=None):
        u = urlsplit(url)
        self.host, self.port = u.hostname, u.port or 443
        self.fingerprint = fingerprint
        self.token = token
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        # Trust comes from the pinned fingerprint below, not from a CA or the host name.
        ctx.check_hostname = False
        ctx.verify_mode = ssl.CERT_NONE
        self.ctx = ctx

    def call(self, method, path, body=None, timeout=15):
        conn = http.client.HTTPSConnection(self.host, self.port, context=self.ctx, timeout=timeout)
        try:
            conn.connect()
            der = conn.sock.getpeercert(binary_form=True)
            if hashlib.sha256(der).hexdigest() != self.fingerprint:
                raise ConnectionError("server certificate does not match the pinned fingerprint")
            headers = {VERSION_HEADER: str(PROTOCOL_VERSION)}
            if self.token:
                headers["authorization"] = "Bearer " + self.token
            data = None
            if body is not None:
                data = json.dumps(body).encode()
                headers["content-type"] = "application/json"
            conn.request(method, path, body=data, headers=headers)
            resp = conn.getresponse()
            return resp.status, {k.lower(): v for k, v in resp.getheaders()}, resp.read()
        finally:
            conn.close()


def load_or_join(args):
    path = args.state_file
    if os.path.exists(path) and not args.rejoin:
        with open(path) as f:
            st = json.load(f)
        log(f"using saved machine {st['machine']} from {path}")
        return st
    if not args.code:
        raise SystemExit(f"no state in {path}: pass --code with a machine join code")
    url, fp, code = decode_join_code(args.code)
    status, _, data = Link(url, fp).call("POST", "/fleet/v1/join", {"code": code})
    if status != 200:
        try:
            msg = json.loads(data).get("error")
        except Exception:
            msg = status
        raise SystemExit(f"the server refused the join code: {msg}")
    j = json.loads(data)
    if j.get("role") != "machine":
        raise SystemExit(f"this join code is for a {j.get('role')}, not a machine "
                         "(create one with `pooltime server add-machine`)")
    st = {"server": url, "fingerprint": fp, "token": j["token"], "machine": j["name"]}
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        json.dump(st, f)
    log(f"joined as machine {st['machine']}; token saved to {path}")
    return st


# --------------------------------------------------------------------------------------------
# Synthetic files
# --------------------------------------------------------------------------------------------

def solid_png(w, h, rgb):
    """A plain w x h PNG of one colour."""
    raw = b"".join(b"\x00" + bytes(rgb) * w for _ in range(h))

    def chunk(kind, data):
        c = kind + data
        return struct.pack(">I", len(data)) + c + struct.pack(">I", zlib.crc32(c) & 0xFFFFFFFF)

    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))


def make_png(w=360, h=720):
    """A phone login screen mock, drawn pixel by pixel."""
    px = bytearray(b"\xf5\xf3\xee" * (w * h))

    def rect(x0, y0, x1, y1, rgb):
        row = bytes(rgb) * (x1 - x0)
        for y in range(max(0, y0), min(h, y1)):
            i = (y * w + x0) * 3
            px[i:i + len(row)] = row

    def circle(cx, cy, r, rgb):
        for y in range(cy - r, cy + r + 1):
            dx = int((r * r - (y - cy) ** 2) ** 0.5)
            rect(cx - dx, y, cx + dx + 1, y + 1, rgb)

    rect(0, 0, w, 56, (31, 41, 55))
    rect(20, 22, 120, 34, (229, 231, 235))
    circle(w // 2, 150, 44, (106, 155, 204))
    circle(w // 2, 150, 20, (245, 243, 238))
    rect(90, 220, 270, 236, (55, 65, 81))
    rect(110, 248, 250, 258, (156, 163, 175))
    for y in (300, 370):
        rect(32, y, w - 32, y + 48, (209, 213, 219))
        rect(34, y + 2, w - 34, y + 46, (255, 255, 255))
        rect(48, y + 18, 150, y + 30, (209, 213, 219))
    rect(32, 450, w - 32, 498, (106, 155, 204))
    rect(140, 468, 220, 480, (255, 255, 255))
    rect(120, 530, 240, 540, (106, 155, 204))
    rect(0, h - 60, w, h, (229, 231, 235))
    raw = bytearray()
    stride = w * 3
    for y in range(h):
        raw.append(0)
        raw += px[y * stride:(y + 1) * stride]

    def chunk(kind, data):
        c = kind + data
        return struct.pack(">I", len(data)) + c + struct.pack(">I", zlib.crc32(c) & 0xFFFFFFFF)

    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(bytes(raw), 9)) + chunk(b"IEND", b""))


README = """# app

The example web app: sign-in, onboarding and the dashboard.

## Getting started

```sh
npm install
npm run dev        # http://localhost:5173
npm test
```

## Layout

| Folder         | What lives there                 |
|----------------|----------------------------------|
| `src/auth`     | sign-in, sessions, redirects     |
| `src/routes`   | pages and the router             |
| `docs/screens` | screenshots used in reviews      |

![Login screen](docs/screens/login.png)

See [the redirect notes](docs/redirects.md) for how `next` is handled.
"""

REDIRECT_TS = """import { isSafePath } from "./paths";

/** Where to send a user after they sign in. */
export function redirectAfterLogin(next: string | null): string {
  if (next && isSafePath(next)) {
    return next;
  }
  return "/";
}

export function loginUrl(from: string): string {
  return `/login?next=${encodeURIComponent(from)}`;
}
"""

LIMITER_RS = """use std::time::{Duration, Instant};

/// A token bucket: `burst` requests at once, refilled at `per_sec`.
pub struct Limiter {
    tokens: f64,
    burst: f64,
    per_sec: f64,
    last: Instant,
}

impl Limiter {
    pub fn new(burst: u32, per_sec: u32) -> Self {
        Limiter { tokens: burst as f64, burst: burst as f64, per_sec: per_sec as f64, last: Instant::now() }
    }

    pub fn allow(&mut self) -> bool {
        let now = Instant::now();
        self.tokens = (self.tokens + now.duration_since(self.last).as_secs_f64() * self.per_sec).min(self.burst);
        self.last = now;
        if self.tokens >= 1.0 { self.tokens -= 1.0; true } else { false }
    }
}
"""

INDEX_HTML = """<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Welcome</title>
  <style>
    body { font-family: system-ui, sans-serif; margin: 0; background: #f5f3ee; color: #1f2937; }
    main { max-width: 32rem; margin: 3rem auto; padding: 0 1.25rem; }
    h1 { font-size: 1.75rem; }
    .cta { display: inline-block; background: #6a9bcc; color: white; padding: .75rem 1.25rem;
           border-radius: .5rem; text-decoration: none; }
  </style>
</head>
<body>
  <main>
    <h1>Welcome aboard</h1>
    <p>Set up your workspace in three short steps. You can change anything later.</p>
    <ol>
      <li>Name your workspace</li>
      <li>Invite a teammate</li>
      <li>Connect a repository</li>
    </ol>
    <a class="cta" href="/start">Get started</a>
  </main>
</body>
</html>
"""

ONBOARDING_MD = """# Onboarding copy

- **Step 1:** Name your workspace
- **Step 2:** Invite a teammate
- **Step 3:** Connect a repository

Tone: short, friendly, no jargon.
"""


MOCK_CSS = """body { font-family: system-ui, sans-serif; margin: 0; background: url(../img/paper.png); color: #1f2937; }
.card { max-width: 30rem; margin: 2rem auto; padding: 1.5rem; background: white; border-radius: 1rem;
        box-shadow: 0 8px 24px rgba(0,0,0,.12); }
.hero { width: 100%; border-radius: .75rem; }
.cta { display: inline-block; background: #c96442; color: white; padding: .75rem 1.25rem; border-radius: .5rem; }
"""

MOCK_HTML = """<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>Checkout mock</title>
  <link rel="stylesheet" href="styles/mock.css">
  <script src="https://cdn.example.com/tailwind.js"></script>
</head>
<body>
  <div class="card">
    <img class="hero" src="img/hero.png" alt="hero">
    <h1>Checkout</h1>
    <p>Two steps. <img src="img/logo.svg" width="24" alt="logo"> Secure by default.</p>
    <a class="cta" href="confirm.html">Pay now</a>
    <p><a href="https://example.com/terms">Terms</a></p>
  </div>
</body>
</html>
"""

CONFIRM_HTML = """<!doctype html><html><head><link rel="stylesheet" href="styles/mock.css"></head>
<body><div class="card"><h1>Paid</h1><p>Back to <a href="checkout.html">checkout</a>.</p></div></body></html>
"""

LOGO_SVG = """<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><circle cx="32" cy="32" r="28" fill="#c96442"/>
<path d="M18 34l9 9 19-21" stroke="white" stroke-width="6" fill="none"/></svg>
"""

PEN_JSON = json.dumps({"version": "2.1", "children": [{"type": "frame", "name": "Checkout", "width": 390, "height": 844,
                       "children": [{"type": "text", "content": "Checkout"}, {"type": "rectangle", "fill": "#c96442"}]}]}, indent=2)


LINKED_DIR = HOME + "/src/app/build/"


class Files:
    def __init__(self, linked=()):
        # Files on this disk, by the made-up path a session links them at.
        self.linked = {LINKED_DIR + os.path.basename(f): f for f in linked}
        self._png = None
        self.binary = {}
        self.text = {
            HOME + "/src/app/README.md": README,
            HOME + "/src/app/src/auth/redirect.ts": REDIRECT_TS,
            HOME + "/src/app/docs/redirects.md": "# Redirects\n\n`next` must be a same-site path.\n",
            HOME + "/src/api/src/limiter.rs": LIMITER_RS,
            HOME + "/src/site/public/index.html": INDEX_HTML,
            HOME + "/src/site/docs/onboarding.md": ONBOARDING_MD,
            HOME + "/src/site/design/checkout.html": MOCK_HTML,
            HOME + "/src/site/design/confirm.html": CONFIRM_HTML,
            HOME + "/src/site/design/styles/mock.css": MOCK_CSS,
            HOME + "/src/site/design/img/logo.svg": LOGO_SVG,
            HOME + "/src/site/design/Checkout flow.pen": PEN_JSON,
            HOME + "/src/site/design/notes with spaces.md": "# Notes\n\nSee [the mock](checkout.html) and the board `Checkout flow.pen`.\n",
        }
        self.listing = {
            "app": ["README.md", "package.json", "tsconfig.json", "docs/redirects.md",
                    "docs/screens/login.png", "src/main.ts", "src/auth/redirect.ts",
                    "src/auth/login.ts", "src/auth/paths.ts", "src/auth/session.ts",
                    "src/routes/index.ts", "src/routes/dashboard.ts", "src/router/routes.ts",
                    "tests/auth/redirect.test.ts", "tests/e2e/login.spec.ts"],
            "api": ["Cargo.toml", "README.md", "src/main.rs", "src/server.rs", "src/limiter.rs",
                    "src/routes/mod.rs", "src/routes/users.rs", "tests/limiter.rs"],
            "site": ["package.json", "README.md", "public/index.html", "docs/onboarding.md",
                     "src/pages/welcome.astro", "src/components/Hero.astro"],
        }

    def png(self):
        if self._png is None:
            self._png = make_png()
        return self._png

    def read(self, path, roots):
        # The agent expands `~/` to its home, as the real one does.
        if path == "~" or path.startswith("~/"):
            path = HOME + path[1:]
        if not any(path == r or path.startswith(r.rstrip("/") + "/") for r in roots):
            return None, f"{path} is not under this machine's repos, temp folders or session job folders"
        if path == HOME + "/src/app/docs/screens/login.png":
            return self.png(), None
        if path in (HOME + "/src/site/design/img/hero.png", HOME + "/src/site/design/img/paper.png"):
            return make_png(360, 160) if path.endswith("hero.png") else solid_png(32, 32, (238, 232, 220)), None
        if path == HOME + "/src/site/design/hero.psd":
            # Not a real PSD: a binary blob with its signature, as a stand-in.
            return b"8BPS\x00\x01" + bytes(range(256)) * 64, None
        if path in self.linked:
            with open(self.linked[path], "rb") as f:
                return f.read(), None
        if path in self.text:
            return self.text[path].encode(), None
        return None, f"no file at {path}"

    def list(self, dir_, query, repos):
        for name, (root, _) in repos.items():
            if dir_ == root or dir_.startswith(root + "/"):
                rel = dir_[len(root):].strip("/")
                files = self.listing.get(name, [])
                if rel and not rel.startswith(".claude/worktrees/"):
                    files = [f[len(rel) + 1:] for f in files if f.startswith(rel + "/")]
                q = query.lower()
                hits = sorted((f for f in files if q in f.lower()), key=lambda f: (len(f), f))
                return hits[:50], None
        return None, f"{dir_} is not under this machine's repos"


# --------------------------------------------------------------------------------------------
# Transcripts
# --------------------------------------------------------------------------------------------

def text(t):
    return {"type": "text", "text": t}


def thinking(t):
    return {"type": "thinking", "text": t}


def tool_use(id_, name, input_):
    return {"type": "tool_use", "id": id_, "name": name, "input": input_}


def tool_result(id_, t, is_error=False, agent_id=None):
    b = {"type": "tool_result", "tool_use_id": id_, "text": t}
    if is_error:
        b["is_error"] = True
    if agent_id:
        b["agent_id"] = agent_id
    return b


class Transcript:
    """Entries with byte-offset positions, as if read from a JSONL file."""

    def __init__(self, seed, agent_id=None, start_ms=None):
        self.seed = seed
        self.agent_id = agent_id
        self.entries = []
        self.end = 0
        self.clock = start_ms or now_ms()
        self.n = 0
        self.subs = {}

    def add(self, role, blocks, gap=8, at=None, origin=None, meta=False, **extra):
        if at is None:
            self.clock += gap * 1000
            at = self.clock
        e = {"offset": self.end, "uuid": str(uuid.uuid5(NS, f"{self.seed}/{self.n}")), "at": iso(at),
             "role": role, "blocks": blocks}
        if self.agent_id:
            e["agent_id"] = self.agent_id
        # Who wrote a user row (Claude Code's origin.kind): the harness's rows say so.
        if origin:
            e["origin"] = origin
        if meta:
            e["meta"] = True
        # queued (a message handed over mid-turn), compact_summary, compact (a compaction).
        e.update({k: v for k, v in extra.items() if v})
        self.n += 1
        self.entries.append(e)
        # Roughly the size of Claude Code's line for it (they carry far more fields).
        self.end += len(json.dumps(e)) + 380
        return e

    def tid(self):
        return "toolu_" + hashlib.sha1(f"{self.seed}/t{self.n}".encode()).hexdigest()[:20]

    def user(self, t, gap=30):
        return self.add("user", [text(t)], gap)

    def say(self, *blocks, gap=6):
        return self.add("assistant", list(blocks), gap)

    def tool(self, name, input_, result, error=False, agent_id=None, gap=4):
        id_ = self.tid()
        self.add("assistant", [tool_use(id_, name, input_)], gap)
        self.add("user", [tool_result(id_, result, error, agent_id)], gap)
        return id_

    def open_tool(self, name, input_, gap=4):
        id_ = self.tid()
        self.add("assistant", [tool_use(id_, name, input_)], gap)
        return id_

    def open_tool_ids(self):
        results = {b["tool_use_id"] for e in self.entries for b in e["blocks"] if b["type"] == "tool_result"}
        return [(b["id"], b["name"], b["input"]) for e in self.entries for b in e["blocks"]
                if b["type"] == "tool_use" and b["id"] not in results]

    def sub(self, agent_id):
        t = Transcript(f"{self.seed}/{agent_id}", agent_id, self.clock)
        self.subs[agent_id] = t
        return t

    # Pages, as `claude::transcript::page_before` / `page_after` build them.
    def page_before(self, before, limit):
        end = self.end if before is None else min(before, self.end)
        older = [e for e in self.entries if e["offset"] < end]
        keep = older[-limit:] if limit else older
        # Like the real agent: a page stops growing past 256 KiB of entries.
        size, cut = 0, len(keep)
        for k in range(len(keep) - 1, -1, -1):
            size += len(json.dumps(keep[k]))
            if size > 256 * 1024 and k < len(keep) - 1:
                break
            cut = k
        keep = keep[cut:]
        page = {"entries": keep, "after": end}
        if len(keep) < len(older):
            page["before"] = keep[0]["offset"] if keep else end
        if self.agent_id:
            page["agent_id"] = self.agent_id
        return page

    def page_after(self, after, limit):
        reset = after > self.end
        start = 0 if reset else after
        newer = [e for e in self.entries if e["offset"] >= start]
        keep = newer[:limit]
        nxt = newer[len(keep)]["offset"] if len(newer) > len(keep) else self.end
        page = {"entries": keep, "after": nxt}
        if len(newer) > len(keep):
            page["more"] = True
        if reset:
            page["reset"] = True
        if self.agent_id:
            page["agent_id"] = self.agent_id
        return page


def cat_n(src, start=1):
    return "\n".join(f"{i:>6}\t{line}" for i, line in enumerate(src.splitlines(), start))


ASK_REDIRECT = {"questions": [{
    "question": "Which redirect should win when both `next` and a saved return path are set?",
    "header": "Redirect",
    "multiSelect": False,
    "options": [
        {"label": "The next parameter (Recommended)",
         "description": "Keeps deep links from emails and bookmarks working"},
        {"label": "The saved return path", "description": "What the old login page did"},
        {"label": "Always the dashboard", "description": "Simplest, but drops deep links"},
    ],
}]}

ASK_ROUTER = {"questions": [{
    "question": "Keep the old /settings/* URLs as redirects, or drop them?",
    "header": "Old URLs",
    "multiSelect": False,
    "options": [
        {"label": "Keep redirects for a release (Recommended)",
         "description": "Bookmarks keep working; remove them next release"},
        {"label": "Drop them now", "description": "Less code, but old links 404"},
    ],
}]}


def transcript_login(seed, start):
    """The richest one: every block kind the app renders, ending on an open question."""
    t = Transcript(seed, start_ms=start)
    # Earlier history, long enough to need a second page.
    t.user("Before we start: run the auth tests so we know the baseline.")
    for i, f in enumerate(["login.ts", "session.ts", "paths.ts", "redirect.ts", "index.ts",
                           "dashboard.ts", "routes.ts", "main.ts", "session.ts", "login.ts"]):
        folder = "routes" if f in ("index.ts", "dashboard.ts") else "auth"
        t.tool("Read", {"file_path": f"{HOME}/src/app/src/{folder}/{f}"},
               cat_n(f"// {f}\nexport {{}};\n"), gap=3)
        t.tool("Grep", {"pattern": f"from \"./{f[:-3]}\"", "path": "src", "output_mode": "count"},
               f"src/auth/login.ts:{i % 3 + 1}", gap=2)
    t.tool("Bash", {"command": "npm test -- auth", "description": "Run the auth tests"},
           "> app@1.0.0 test\n> vitest run auth\n\n ✓ tests/auth/session.test.ts (6)\n ✓ tests/auth/paths.test.ts (9)\n\n Test Files  2 passed (2)\n      Tests  15 passed (15)\n   Duration  1.42s")
    t.say(text("Baseline is green: **15 tests pass** in 2 files."))
    # The task.
    t.user("Users land on the home page after signing in instead of the page they came from. "
           "Fix the login redirect so `next` is honoured. Here's what they see: "
           f"{HOME}/src/app/docs/screens/login.png", gap=600)
    t.say(thinking("The redirect probably ignores the `next` query parameter, or it's dropped "
                   "when the login form posts. I should find every caller of the redirect helper "
                   "before changing it, and check how paths are validated so this doesn't become "
                   "an open redirect."),
          text("I'll find where the post-login redirect happens and who calls it."))
    t.tool("Grep", {"pattern": "redirectAfterLogin\\(", "path": "src", "output_mode": "files_with_matches"},
           "src/auth/login.ts\nsrc/auth/redirect.ts\nsrc/routes/index.ts")
    t.tool("Glob", {"pattern": "src/auth/**/*.ts"},
           f"{HOME}/src/app/src/auth/login.ts\n{HOME}/src/app/src/auth/paths.ts\n"
           f"{HOME}/src/app/src/auth/redirect.ts\n{HOME}/src/app/src/auth/session.ts")
    t.tool("Read", {"file_path": f"{HOME}/src/app/src/auth/redirect.ts"}, cat_n(REDIRECT_TS))
    agent = "a7f3c0e1b2d4f5a6"
    t.tool("Agent", {"description": "Find callers of the login redirect",
                     "prompt": "Find every place that sends a user to /login or reads `next` after "
                               "sign-in. Report file and line for each.",
                     "subagent_type": "Explore"},
           "Found 3 places:\n- `src/auth/login.ts:41` reads `next` but passes `null` on form posts\n"
           "- `src/routes/index.ts:12` builds the login URL\n- `src/auth/session.ts:88` redirects on expiry",
           agent_id=agent)
    s = t.sub(agent)
    s.user("Find every place that sends a user to /login or reads `next` after sign-in. Report "
           "file and line for each.")
    s.tool("Grep", {"pattern": "/login|next", "path": "src", "output_mode": "content", "-n": True},
           "src/auth/login.ts:41:  const next = form.method === \"POST\" ? null : params.get(\"next\");\n"
           "src/routes/index.ts:12:  return loginUrl(location.pathname);\n"
           "src/auth/session.ts:88:    window.location.assign(loginUrl(current));")
    s.tool("Read", {"file_path": f"{HOME}/src/app/src/auth/login.ts", "offset": 35, "limit": 12},
           cat_n("export async function submit(form: HTMLFormElement) {\n"
                 "  const params = new URLSearchParams(location.search);\n"
                 "  const next = form.method === \"POST\" ? null : params.get(\"next\");\n"
                 "  await signIn(new FormData(form));\n"
                 "  location.assign(redirectAfterLogin(next));\n}", start=39))
    s.say(text("Found 3 places:\n- `src/auth/login.ts:41` reads `next` but passes `null` on form "
               "posts\n- `src/routes/index.ts:12` builds the login URL\n- `src/auth/session.ts:88` "
               "redirects on expiry"))
    t.tool("TodoWrite", {"todos": [
        {"content": "Find where `next` is dropped", "status": "completed",
         "activeForm": "Finding where `next` is dropped"},
        {"content": "Keep `next` on form posts", "status": "in_progress",
         "activeForm": "Keeping `next` on form posts"},
        {"content": "Add redirect tests", "status": "pending", "activeForm": "Adding redirect tests"},
        {"content": "Run lint and the test suite", "status": "pending",
         "activeForm": "Running lint and tests"},
    ]}, "Todos have been modified successfully. Ensure that you continue to use the todo list to "
        "track your progress.")
    t.tool("ExitPlanMode", {"plan": "## Plan\n\n1. Read `next` from the query string on **every** "
                                    "submit, not only GETs\n2. Keep `isSafePath` so only same-site "
                                    "paths are allowed\n3. Add tests for deep links and unsafe "
                                    "values\n4. Run lint and the full suite"},
           "User has approved your plan. You can now start coding.")
    # A run of back-to-back tool calls.
    t.tool("Edit", {"file_path": f"{HOME}/src/app/src/auth/login.ts",
                    "old_string": "  const next = form.method === \"POST\" ? null : params.get(\"next\");",
                    "new_string": "  const next = params.get(\"next\");"},
           f"The file {HOME}/src/app/src/auth/login.ts has been updated.", gap=3)
    t.tool("Edit", {"file_path": f"{HOME}/src/app/src/auth/redirect.ts",
                    "old_string": "  if (next && isSafePath(next)) {\n    return next;\n  }\n  return \"/\";",
                    "new_string": "  if (next && isSafePath(next)) {\n    return next;\n  }\n"
                                  "  // Unsafe or missing: the dashboard, never another site.\n  return \"/dashboard\";"},
           f"The file {HOME}/src/app/src/auth/redirect.ts has been updated.", gap=3)
    t.tool("Write", {"file_path": f"{HOME}/src/app/tests/auth/redirect.test.ts",
                     "content": "import { describe, expect, it } from \"vitest\";\n"
                                "import { redirectAfterLogin } from \"../../src/auth/redirect\";\n\n"
                                "describe(\"redirectAfterLogin\", () => {\n"
                                "  it(\"keeps a deep link\", () => {\n"
                                "    expect(redirectAfterLogin(\"/projects/42\")).toBe(\"/projects/42\");\n"
                                "  });\n\n"
                                "  it(\"refuses another site\", () => {\n"
                                "    expect(redirectAfterLogin(\"https://evil.example\")).toBe(\"/dashboard\");\n"
                                "  });\n});\n"},
           f"File created successfully at: {HOME}/src/app/tests/auth/redirect.test.ts", gap=3)
    t.tool("Bash", {"command": "npm run lint", "description": "Lint the sources"},
           "Exit code 1\n\n/Users/me/src/app/src/auth/login.ts\n  38:9  error  'form' is defined "
           "but never used  @typescript-eslint/no-unused-vars\n\n✖ 1 problem (1 error, 0 warnings)",
           error=True, gap=3)
    t.tool("Edit", {"file_path": f"{HOME}/src/app/src/auth/login.ts",
                    "old_string": "  await signIn(new FormData(form));",
                    "new_string": "  await signIn(new FormData(form as HTMLFormElement));"},
           f"The file {HOME}/src/app/src/auth/login.ts has been updated.", gap=3)
    t.tool("Bash", {"command": "npm run lint && npm test", "description": "Lint and run all tests"},
           "> app@1.0.0 lint\n> eslint src\n\n> app@1.0.0 test\n> vitest run\n\n"
           " ✓ tests/auth/redirect.test.ts (2)\n ✓ tests/auth/session.test.ts (6)\n"
           " ✓ tests/auth/paths.test.ts (9)\n ✓ tests/routes/index.test.ts (4)\n\n"
           " Test Files  4 passed (4)\n      Tests  21 passed (21)\n   Duration  2.07s", gap=3)
    t.say(text(
        "## Login redirect fixed\n\n"
        "The login form dropped `next` on **POST** submits, so everyone went to `/`. Now:\n\n"
        "- `next` is read on every submit\n"
        "- unsafe values (other sites, `//host`) fall back to `/dashboard`\n"
        "- two new tests cover both cases\n\n"
        "```ts\nexport function redirectAfterLogin(next: string | null): string {\n"
        "  if (next && isSafePath(next)) {\n    return next;\n  }\n  return \"/dashboard\";\n}\n```\n\n"
        "| Case | Before | After |\n|---|---|---|\n"
        "| `/login?next=/projects/42` | `/` | `/projects/42` |\n"
        "| `/login?next=https://evil.example` | `/` | `/dashboard` |\n"
        "| `/login` | `/` | `/dashboard` |\n\n"
        f"Screenshot of the form: {HOME}/src/app/docs/screens/login.png · setup notes in "
        f"{HOME}/src/app/README.md · PR: https://github.com/example/app/pull/42"))
    t.say(text("One decision before I push the last commit:"))
    t.open_tool("AskUserQuestion", ASK_REDIRECT)
    return t


ASK_EXPORT = {"questions": [
    {"question": "Which format should the usage export write by default?", "header": "Format", "multiSelect": False,
     "options": [
         {"label": "CSV (Recommended)",
          "description": "Opens in any spreadsheet; one row per request with the account, model, tokens and cost. "
                         "Large months stay small because numbers are not quoted."},
         {"label": "JSON lines", "description": "One object per line; easy to pipe into `jq`, harder to read by eye"},
         {"label": "Parquet", "description": "Smallest and fastest for analytics tools, but needs a reader"},
     ]},
    {"question": "Which columns should it include?", "header": "Columns", "multiSelect": True,
     "options": [
         {"label": "Cost", "description": "Estimated from the published prices at the time of the request"},
         {"label": "Project", "description": "The folder the session ran in"},
         {"label": "Latency", "description": "Time to first token and total time"},
     ]},
    {"question": "Where should the file go?", "header": "Folder", "multiSelect": False,
     "options": [
         {"label": "Downloads", "description": "~/Downloads/usage-YYYY-MM.csv"},
         {"label": "Next to the database", "description": "Inside the pooltime home folder"},
     ]},
]}


def transcript_export(seed, start):
    """A session waiting on three questions at once (tabs on the phone)."""
    return _ask_after(seed, start, "Add a usage export to the dashboard.", ASK_EXPORT,
                      "The export button is wired up. Three choices before I write the file:")


def transcript_plan_open(seed, start):
    """A session waiting on its plan (ExitPlanMode still open)."""
    t = transcript_short(seed, start, "Plan how to split the settings screen into tabs.", [
        ("Grep", {"pattern": "SettingsSection", "path": "src", "output_mode": "count"}, "src/settings/index.tsx:14"),
    ], "I read the settings screen; here is the plan.")
    t.open_tool("ExitPlanMode", {"plan": "## Split settings into tabs\n\n"
                                          "1. Move each `SettingsSection` into its own route under `/settings/*`\n"
                                          "2. Add a tab bar component with **General**, **Accounts**, **Notifications**\n"
                                          "3. Keep the old anchors (`#accounts`) as redirects for a release\n"
                                          "4. Update the e2e tests in `tests/e2e/settings.spec.ts`\n"
                                          "5. Screenshot both themes for the PR"})
    return t


def _ask_after(seed, start, prompt, ask, lead):
    t = transcript_short(seed, start, prompt, [
        ("Read", {"file_path": f"{HOME}/src/app/src/routes/dashboard.ts"}, cat_n("export {};\n")),
    ], "Read the dashboard routes.")
    t.say(text(lead))
    t.open_tool("AskUserQuestion", ask)
    return t


def transcript_limiter(seed, start):
    t = Transcript(seed, start_ms=start)
    t.user("Add a rate limiter to the API: 20 requests burst, 5/s per API key. Return 429 with a "
           "Retry-After header when it trips.")
    t.say(thinking("A token bucket per key is enough. I need to see how middleware is wired in "
                   "server.rs and whether there's already a key extractor."),
          text("Let me look at how requests flow through the server first."))
    t.tool("Read", {"file_path": f"{HOME}/src/api/src/server.rs"},
           cat_n("use axum::Router;\n\npub fn app() -> Router {\n    Router::new()\n"
                 "        .merge(routes::users())\n        .layer(auth::layer())\n}"))
    t.tool("Grep", {"pattern": "fn api_key", "path": "src", "output_mode": "content", "-n": True},
           "src/auth.rs:17:pub fn api_key(req: &Request) -> Option<&str> {")
    t.tool("WebFetch", {"url": "https://docs.example.com/http/429",
                        "prompt": "What should Retry-After contain?"},
           "Retry-After holds the number of seconds to wait, or an HTTP date.")
    t.tool("ExitPlanMode", {"plan": "1. `Limiter` token bucket in `src/limiter.rs`\n"
                                    "2. A `DashMap<ApiKey, Limiter>` in the app state\n"
                                    "3. Middleware returning **429** + `Retry-After`\n4. Tests"},
           "User has approved your plan. You can now start coding.")
    t.tool("TodoWrite", {"todos": [
        {"content": "Token bucket", "status": "completed", "activeForm": "Writing the token bucket"},
        {"content": "Middleware and 429", "status": "in_progress",
         "activeForm": "Adding the middleware"},
        {"content": "Tests", "status": "pending", "activeForm": "Writing tests"},
    ]}, "Todos have been modified successfully.")
    t.tool("Write", {"file_path": f"{HOME}/src/api/src/limiter.rs", "content": LIMITER_RS},
           f"File created successfully at: {HOME}/src/api/src/limiter.rs", gap=3)
    t.tool("Edit", {"file_path": f"{HOME}/src/api/src/server.rs",
                    "old_string": "        .layer(auth::layer())",
                    "new_string": "        .layer(limit::layer(state.limits.clone()))\n        .layer(auth::layer())"},
           f"The file {HOME}/src/api/src/server.rs has been updated.", gap=3)
    t.tool("Bash", {"command": "cargo build", "description": "Build the API"},
           "error[E0425]: cannot find value `state` in this scope\n --> src/server.rs:6:28\n"
           "  |\n6 |         .layer(limit::layer(state.limits.clone()))\n"
           "  |                            ^^^^^ not found in this scope", error=True, gap=3)
    t.tool("Edit", {"file_path": f"{HOME}/src/api/src/server.rs",
                    "old_string": "pub fn app() -> Router {",
                    "new_string": "pub fn app(state: AppState) -> Router {"},
           f"The file {HOME}/src/api/src/server.rs has been updated.", gap=3)
    t.tool("Bash", {"command": "cargo test limiter", "description": "Run the limiter tests"},
           "running 4 tests\ntest limiter::allows_a_burst ... ok\ntest limiter::refills ... ok\n"
           "test limiter::trips_after_burst ... ok\ntest limiter::retry_after_is_whole_seconds ... ok\n\n"
           "test result: ok. 4 passed; 0 failed; 0 ignored", gap=3)
    t.say(text("The bucket works. Current numbers:\n\n| Setting | Value |\n|---|---|\n"
               "| burst | 20 |\n| refill | 5/s |\n| key | `x-api-key` |\n\n"
               "```rust\nif !limiter.allow() {\n    return (StatusCode::TOO_MANY_REQUESTS, "
               "[(\"retry-after\", \"1\")]).into_response();\n}\n```\n\nNow wiring it per key."))
    return t


def transcript_router(seed, start):
    t = Transcript(seed, start_ms=start)
    t.user("Migrate the app to the new router. Keep URLs the same where we can.")
    t.say(text("I'll map every current route to the new router's config first."))
    t.tool("Glob", {"pattern": "src/routes/*.ts"},
           f"{HOME}/src/app/src/routes/index.ts\n{HOME}/src/app/src/routes/dashboard.ts")
    t.tool("Read", {"file_path": f"{HOME}/src/app/src/routes/index.ts"},
           cat_n("export const routes = [\n  { path: \"/\", page: Home },\n"
                 "  { path: \"/settings/profile\", page: Profile },\n];"))
    t.tool("Write", {"file_path": f"{HOME}/src/app/src/router/routes.ts",
                     "content": "export default defineRoutes([\n  route(\"/\", Home),\n"
                                "  route(\"/account/profile\", Profile),\n]);\n"},
           f"File created successfully at: {HOME}/src/app/src/router/routes.ts")
    t.tool("Bash", {"command": "npm test -- router", "description": "Run router tests"},
           " ✓ tests/router/routes.test.ts (7)\n\n Tests  7 passed (7)")
    t.say(text("Routes are migrated; `/settings/*` moved to `/account/*`."))
    return t


COMPACT_SUMMARY = """This session is being continued from a previous conversation that ran out of context. The summary below covers the earlier portion of the conversation.

## Summary

1. **Primary request**: split the settings screen into tabs (General, Notifications, Billing) and keep every deep link working.
2. **Key decisions**:
   - Tabs are routes (`/settings/:tab`), so the back button and links work.
   - The old `/settings#billing` anchors redirect to the new tab routes.
3. **Files changed**:
   - `src/settings/SettingsScreen.tsx`: the tab bar and the tab outlet.
   - `src/router/routes.ts`: the `/settings/:tab` route and redirects.
4. **Next**: move the billing form into its own tab and run the settings tests."""


def transcript_compacted(seed, start):
    """A long settings refactor that was compacted (auto) and goes on after it, with a message the
    user sent while Claude worked, handed over mid-turn (queued)."""
    t = Transcript(seed, start_ms=start)
    t.user("Split the settings screen into tabs: General, Notifications, Billing. Keep deep links working.")
    t.say(text("I'll look at how the settings screen and its routes are built first."))
    t.tool("Read", {"file_path": f"{HOME}/src/app/src/settings/SettingsScreen.tsx"},
           cat_n("export function SettingsScreen() {\n  return <Page>{sections}</Page>;\n}"))
    t.tool("Grep", {"pattern": "/settings#", "path": "src"}, "src/nav/links.ts:4:  billing: \"/settings#billing\",")
    t.say(text("Settings is one long page with anchors. Tabs as routes keep links and the back button working."))
    t.add("system", [], gap=120, compact={"trigger": "auto", "pre_tokens": 167_800, "post_tokens": 12_400})
    t.add("user", [text(COMPACT_SUMMARY)], gap=1, compact_summary=True)
    t.say(text("Picking up where I left off: the billing form moves into its own tab."))
    t.tool("Edit", {"file_path": f"{HOME}/src/app/src/settings/BillingTab.tsx",
                    "old_string": "<BillingForm />", "new_string": "<Tab id=\"billing\"><BillingForm /></Tab>"},
           f"The file {HOME}/src/app/src/settings/BillingTab.tsx has been updated.")
    id_ = t.open_tool("Bash", {"command": "npm test -- settings", "description": "Run the settings tests"})
    t.add("user", [tool_result(id_, " ✓ tests/settings/tabs.test.ts (9)\n\n Tests  9 passed (9)")], gap=5)
    t.add("user", [text("Also rename the General tab to Preferences")], gap=0, origin="human", queued=True)
    t.say(text("Will do: renaming the General tab to Preferences as well."))
    return t


def transcript_short(seed, start, prompt, steps, outcome, error=None):
    t = Transcript(seed, start_ms=start)
    t.user(prompt)
    for name, input_, result in steps:
        t.tool(name, input_, result)
    if error:
        t.tool("Bash", {"command": error[0], "description": "Run the checks"}, error[1], error=True)
    t.say(text(outcome))
    return t


BIG_ENTRIES = 4000

LOREM = ("The limiter keeps one bucket per API key and refills it on every call, so a quiet key "
         "never pays for a busy one. ")


def transcript_big(seed, start):
    """A long session (for measuring how fast one opens): BIG_ENTRIES entries of long markdown
    answers with tables and code, tool calls with large results, background shells and subagents
    with their notifications, and the harness's own user-turn messages. All made up."""
    rnd = random.Random(seed)
    t = Transcript(seed, start_ms=start - BIG_ENTRIES * 20_000)
    i = 0
    while t.n < BIG_ENTRIES:
        i += 1
        t.user(f"Step {i}: tighten the limiter for route group {i % 17} and show me what changed.", gap=20)
        t.add("user", [text("<system-reminder>The task tools have not been used recently.</system-reminder>")], 1, origin="system")
        t.say(thinking("Look at the route table first, then the bucket sizes."), gap=3)
        body = "\n\n".join([
            f"## Round {i}",
            LOREM * rnd.randint(3, 12),
            "| Route | Burst | Per second |\n|---|---|---|\n" + "\n".join(f"| /v1/r{k} | {k * 3} | {k} |" for k in range(1, 9)),
            "```rust\n" + LIMITER_RS[: rnd.randint(300, len(LIMITER_RS))] + "\n```",
            f"- updated `src/routes/r{i % 17}.rs`\n- see {HOME}/src/api/docs/limits.md and docs/limits/r{i % 17}.md",
        ])
        t.say(text(body), gap=5)
        t.tool("Read", {"file_path": f"{HOME}/src/api/src/routes/r{i % 17}.rs"}, cat_n(LIMITER_RS * rnd.randint(4, 20))[:16000])
        t.tool("Bash", {"command": "cargo test -q", "description": "Run the tests"},
               "\n".join(f"test limiter::case_{k} ... ok" for k in range(rnd.randint(20, 300)))[:16000])
        if i % 9 == 0:
            tid = t.tid()
            task = f"bg{i:05d}x"
            t.add("assistant", [tool_use(tid, "Bash", {"command": "cargo bench", "description": "Benchmark", "run_in_background": True})], 2)
            t.add("user", [tool_result(tid, f"Command running in background with ID: {task}. Output is being written to: /tmp/claude-1000/tasks/{task}.output")], 1)
            t.add("user", [text(f"<task-notification>\n<task-id>{task}</task-id>\n<tool-use-id>{tid}</tool-use-id>\n<status>completed</status>\n"
                                f"<summary>Background command \"Benchmark\" completed (exit code 0)</summary>\n</task-notification>")], 40,
                  origin="task-notification")
    return t


def transcript_files(seed, start):
    """Files of every kind the phone should open: an HTML mock with its own stylesheet, images and
    links, SVG, a design board with a space in its name, a Photoshop file, relative and ~/ paths,
    a background shell with its notification and the harness's own messages."""
    t = Transcript(seed, start_ms=start)
    t.user("Make a checkout mock and export the hero for the design review.")
    t.add("user", [text("<command-name>/design-review</command-name>\n<command-message>design-review</command-message>\n<command-args>checkout</command-args>")], 2, origin="command")
    t.tool("Write", {"file_path": f"{HOME}/src/site/design/checkout.html", "content": MOCK_HTML},
           f"File created successfully at: {HOME}/src/site/design/checkout.html")
    t.tool("Write", {"file_path": f"{HOME}/src/site/design/styles/mock.css", "content": MOCK_CSS},
           f"File created successfully at: {HOME}/src/site/design/styles/mock.css")
    t.tool("Bash", {"command": f"ls -la \"{HOME}/src/site/design\"", "description": "List the design folder"},
           "checkout.html\nconfirm.html\nstyles/mock.css\nimg/hero.png\nimg/logo.svg\nhero.psd\nCheckout flow.pen\nnotes with spaces.md")
    tid = t.tid()
    t.add("assistant", [tool_use(tid, "Bash", {"command": "npm run export-hero", "description": "Export the hero image", "run_in_background": True})], 3)
    t.add("user", [tool_result(tid, "Command running in background with ID: bexp4k2. Output is being written to: /tmp/claude-1000/tasks/bexp4k2.output")], 1)
    t.tool("mcp__designs__export_board", {"board": "Checkout flow"},
           json.dumps({"ok": True, "files": [f"{HOME}/src/site/design/img/hero.png", f"{HOME}/src/site/design/img/logo.svg"], "pages": 2}))
    t.add("user", [text("<task-notification>\n<task-id>bexp4k2</task-id>\n<tool-use-id>" + tid + "</tool-use-id>\n<status>completed</status>\n"
                        "<summary>Background command \"Export the hero image\" completed (exit code 0)</summary>\n</task-notification>")], 25,
          origin="task-notification")
    t.say(text(
        "The mock is ready:\n\n"
        "- Page: design/checkout.html (relative to the repo), also `design/confirm.html`\n"
        f"- Stylesheet: {HOME}/src/site/design/styles/mock.css\n"
        "- Logo: ~/src/site/design/img/logo.svg and the hero `design/img/hero.png`\n"
        f"- Board: \"{HOME}/src/site/design/Checkout flow.pen\" and the Photoshop file {HOME}/src/site/design/hero.psd\n"
        "- Notes: [notes with spaces](design/notes%20with%20spaces.md)\n"))
    qid = t.open_tool("AskUserQuestion", {"questions": [{
        "question": "Which **checkout** layout should ship? Compare `design/checkout.html` with [the confirm page](design/confirm.html).",
        "header": "Layout", "multiSelect": False,
        "options": [
            {"label": "Single page (Recommended)", "description": "Everything on `checkout.html`; fewer taps"},
            {"label": "Two steps", "description": f"Split like {HOME}/src/site/design/confirm.html"},
            {"label": "Keep the current flow", "description": "No change; see **docs/onboarding.md**"},
        ]}]})
    return t


# --------------------------------------------------------------------------------------------
# Sessions
# --------------------------------------------------------------------------------------------

def sid(machine, key):
    return str(uuid.uuid5(NS, f"{machine}/{key}"))


def profile_label(pid):
    """As the agent labels a profile: `claude-work` is "Work", `default` "Default"."""
    base = pid[len("claude-"):] if pid.startswith("claude-") and len(pid) > len("claude-") else pid
    return base[:1].upper() + base[1:]


def catalogue(machine, which, linked=()):
    """The sessions this fake machine reports."""
    now = now_ms()
    m, h = 60_000, 3_600_000
    out = []

    def add(key, name, repo, state, age, color, transcript, **kw):
        id_ = sid(machine, key)
        root, project = REPOS[repo]
        branch = kw.pop("branch", None)
        cwd = f"{root}/.claude/worktrees/{key}" if branch else root
        s = {
            "key": key, "session_id": id_, "job_id": id_[:8], "name": name, "cwd": cwd,
            "project_dir": root, "project": project, "kind": "background", "state": state,
            "status": {"working": "busy", "blocked": "waiting"}.get(state, "idle"),
            "waiting_for": None, "detail": None, "needs": None, "pr": None, "prs": [],
            "created_at": now - age, "started_at": now - age, "pinned": False, "order": now - age,
            "finished_at": None, "color": color, "worktree_branch": branch, "live": False,
        }
        s.update(kw)
        s["transcript"] = transcript(id_, now - age)
        out.append(s)

    if linked:
        links = "\n".join(f"- `build/{os.path.basename(f)}`" for f in linked)
        add("app-build", "build the phone app", "app", "done", 4 * m, "cyan",
            lambda i, st: transcript_short(i, st, "Build the phone app so I can put it on my phone.", [
                ("Bash", {"command": "./gradlew :androidApp:assembleDebug", "description": "Build the app"},
                 "BUILD SUCCESSFUL in 59s"),
            ], f"The build is ready. Open it on your phone to install it:\n\n{links}"),
            finished_at=now - m, detail="Built the phone app")
    if which == "primary":
        add("fix-login-redirect", "fix login redirect", "app", "blocked", 52 * m, "blue",
            transcript_login, branch="fix/login-redirect", waiting_for="input",
            needs="Which redirect should win when both `next` and a saved return path are set?",
            detail="Asking which redirect should win",
            prs=[pr("app", 42, "Fix login redirect so next is honoured", "open", 5, 0, 1)])
        add("add-rate-limiter", "add rate limiter", "api", "working", 18 * m, "green",
            transcript_limiter, branch="feat/rate-limiter", detail="Wiring the limiter per API key",
            live=True)
        add("migrate-router", "migrate to new router", "app", "working", 3 * h, "purple",
            transcript_router, branch="chore/new-router", detail="Moving settings routes")
        add("update-onboarding-copy", "update onboarding copy", "site", "done", 5 * h, "pink",
            lambda i, st: transcript_short(i, st, "Make the onboarding copy shorter and friendlier.", [
                ("Read", {"file_path": f"{HOME}/src/site/docs/onboarding.md"}, cat_n(ONBOARDING_MD)),
                ("Edit", {"file_path": f"{HOME}/src/site/public/index.html",
                          "old_string": "<h1>Welcome to your new workspace</h1>",
                          "new_string": "<h1>Welcome aboard</h1>"},
                 f"The file {HOME}/src/site/public/index.html has been updated."),
            ], "Done: the welcome page is now three short steps. Preview: "
               f"{HOME}/src/site/public/index.html · PR https://github.com/example/site/pull/57"),
            finished_at=now - 4 * h, pinned=True,
            detail="Shortened the welcome page copy",
            prs=[pr("site", 57, "Friendlier onboarding copy", "merged", 8, 0, 0)])
        add("bump-deps", "bump deps and fix lint", "api", "failed", 2 * h + 10 * m, "red",
            lambda i, st: transcript_short(i, st, "Bump all dependencies and fix whatever breaks.", [
                ("Bash", {"command": "cargo update", "description": "Update dependencies"},
                 "    Updating crates.io index\n     Locking 14 packages to latest compatible versions"),
            ], "Three tests fail after the update; `tokio` changed how timers are paused.",
               error=("cargo test", "test result: FAILED. 41 passed; 3 failed; 0 ignored\n\nfailures:\n"
                                    "    limiter::refills\n    users::list_pages\n    users::rate_limited")),
            finished_at=now - 2 * h, detail="Tests failed: 3 failing")
        add("flaky-e2e", "investigate flaky e2e test", "app", "stopped", 26 * h, "yellow",
            lambda i, st: transcript_short(i, st, "tests/e2e/login.spec.ts fails about 1 in 5 runs. Why?", [
                ("Bash", {"command": "for i in $(seq 10); do npx playwright test login; done | grep -c failed",
                          "description": "Run the e2e test 10 times"}, "2"),
            ], "It races the redirect: the test clicks before the session cookie is set."),
            finished_at=now - 25 * h, detail="Stopped while re-running the test")
    elif which == "big":
        add("big-transcript", "long running limiter work", "api", "working", 6 * h, "green",
            transcript_big, branch="feat/limiter-v2", detail="Round after round of limiter changes", live=True)
        add("design-files", "checkout mock for review", "site", "blocked", 30 * m, "orange",
            transcript_files, waiting_for="input", needs="Which checkout layout should ship?",
            detail="Asking which layout should ship")
    elif which == "questions":
        # Open questions and an open plan, for the phone's question and plan cards.
        add("usage-export", "add usage export", "app", "blocked", 6 * m, "blue",
            transcript_export, waiting_for="input", needs=ASK_EXPORT["questions"][0]["question"],
            detail="Asking about the export format")
        add("redirect-choice", "fix login redirect", "app", "blocked", 12 * m, "purple",
            lambda i, st: _ask_after(i, st, "Fix the login redirect.", ASK_REDIRECT,
                                     "One decision before I push the last commit:"),
            waiting_for="input", needs=ASK_REDIRECT["questions"][0]["question"], detail="Asking which redirect should win")
        add("settings-tabs", "split settings into tabs", "app", "blocked", 20 * m, "green",
            transcript_plan_open, waiting_for="input", needs="Plan ready for review", detail="Waiting on the plan")
    elif which == "queued":
        # A compacted session still working: a reply sent now is queued and handed to Claude
        # with the next tool result (live scenario).
        add("settings-tabs-v2", "split settings into tabs", "app", "working", 2 * h, "green",
            transcript_compacted, branch="feat/settings-tabs", detail="Moving billing into its own tab",
            live=True)
    elif which == "choices":
        # Options written as text, ending in a question (the phone shows them as chips), and a
        # code block with a line too long for a phone (it scrolls sideways, never wraps).
        add("cache-strategy", "speed up cold start", "app", "blocked", 9 * m, "green",
            lambda i, st: transcript_short(i, st, "Cold start is slow. Find out why and fix it.", [
                ("Bash", {"command": "npm run profile:start", "description": "Profile a cold start"},
                 "boot 1840 ms\n  config 120 ms\n  cache warm 1310 ms\n  first render 410 ms"),
            ], "Most of the cold start is the cache warming up before the first screen:\n\n"
               "```ts\nawait cache.warm({ routes: allRoutes, images: true, translations: allLocales, prefetchUserData: true });\n```\n\n"
               "There are three ways to go:\n\n"
               "1. **Warm it after the first render.** The first screen shows at once; the rest warms in the background.\n"
               "2. **Warm only the first screen's routes.** Smaller change, about half the gain.\n"
               "3. **Leave it.** Nothing changes.\n\n"
               "Which one should I do?"),
            waiting_for="input", needs="Which one should I do?", detail="Asking how to warm the cache")
    else:
        add("write-release-notes", "write release notes", "site", "done", 7 * h, "cyan",
            lambda i, st: transcript_short(i, st, "Draft release notes for 2.4 from the merged PRs.", [
                ("Bash", {"command": "gh pr list --state merged --limit 20", "description": "List merged PRs"},
                 "57  Friendlier onboarding copy\n55  Faster dashboard load\n53  Fix avatar upload"),
            ], "## 2.4\n\n- Friendlier onboarding\n- Faster dashboard\n- Avatar upload fix"),
            finished_at=now - 6 * h, detail="Release notes drafted")
        add("dark-mode", "add dark mode toggle", "app", "working", 40 * m, "orange",
            lambda i, st: transcript_short(i, st, "Add a dark mode toggle to settings.", [
                ("Grep", {"pattern": "prefers-color-scheme", "path": "src"}, "No matches found"),
                ("Edit", {"file_path": f"{HOME}/src/app/src/main.ts",
                          "old_string": "applyTheme(\"light\");",
                          "new_string": "applyTheme(savedTheme() ?? systemTheme());"},
                 f"The file {HOME}/src/app/src/main.ts has been updated."),
            ], "Toggle added; now checking contrast in dark mode."),
            branch="feat/dark-mode", detail="Checking contrast in dark mode",
            prs=[pr("app", 61, "Dark mode toggle", "draft", 3, 1, 2)])
    return out


def pr(repo, n, title, state, passed, failed, pending):
    return {"number": n, "url": f"https://github.com/example/{repo}/pull/{n}", "title": title,
            "state": state, "checks_passed": passed, "checks_failed": failed, "checks_pending": pending}


LIVE_STEPS_TS = [
    ("Read", lambda r: {"file_path": f"{r}/src/auth/session.ts"},
     lambda r: cat_n("export function current(): Session | null {\n  return store.get(\"session\");\n}")),
    ("Grep", lambda r: {"pattern": "loginUrl\\(", "path": "src", "output_mode": "content"},
     lambda r: "src/routes/index.ts:12:  return loginUrl(location.pathname);\n"
               "src/auth/session.ts:88:    window.location.assign(loginUrl(current));"),
    ("Edit", lambda r: {"file_path": f"{r}/src/auth/session.ts",
                        "old_string": "    window.location.assign(loginUrl(current));",
                        "new_string": "    window.location.assign(loginUrl(location.pathname + location.search));"},
     lambda r: f"The file {r}/src/auth/session.ts has been updated."),
    ("Bash", lambda r: {"command": "npm test", "description": "Run all tests"},
     lambda r: " ✓ tests/auth/redirect.test.ts (2)\n ✓ tests/auth/session.test.ts (7)\n"
               " ✓ tests/routes/index.test.ts (4)\n\n Test Files  3 passed (3)\n      Tests  13 passed (13)"),
    (None, None, lambda r: "Session expiry now keeps the query string too, so `next` survives a "
                           "timeout. Checking the e2e flow next."),
    ("Glob", lambda r: {"pattern": "tests/e2e/*.spec.ts"}, lambda r: f"{r}/tests/e2e/login.spec.ts"),
    ("Bash", lambda r: {"command": "npx playwright test login", "description": "Run the login e2e test"},
     lambda r: "Running 3 tests using 3 workers\n  3 passed (8.1s)"),
]

LIVE_STEPS = [
    ("Read", lambda r: {"file_path": f"{r}/src/limiter.rs"}, lambda r: cat_n(LIMITER_RS)[:400]),
    ("Grep", lambda r: {"pattern": "Limiter::new", "path": "src", "output_mode": "content"},
     lambda r: "src/server.rs:9:    let limits = Limiter::new(20, 5);"),
    ("Edit", lambda r: {"file_path": f"{r}/src/limiter.rs", "old_string": "    last: Instant,",
                        "new_string": "    last: Instant,\n    /// Requests refused since start.\n    refused: u64,"},
     lambda r: f"The file {r}/src/limiter.rs has been updated."),
    ("Bash", lambda r: {"command": "cargo test", "description": "Run all tests"},
     lambda r: "running 48 tests\n" + "".join(f"test case_{i} ... ok\n" for i in range(6))
     + "...\ntest result: ok. 48 passed; 0 failed"),
    (None, None, lambda r: "Tests pass. Next I'll tighten the burst window and add a metric for "
                           "refused requests:\n\n```rust\nmetrics::counter!(\"api.limited\").increment(1);\n```"),
    ("Glob", lambda r: {"pattern": "tests/*.rs"}, lambda r: f"{r}/tests/limiter.rs\n{r}/tests/users.rs"),
    ("Bash", lambda r: {"command": "cargo clippy -- -D warnings", "description": "Lint"},
     lambda r: "    Checking api v0.3.0\n    Finished dev profile in 2.31s"),
]


class Machine:
    def __init__(self, st, args):
        self.name = st["machine"]
        self.link = Link(st["server"], st["fingerprint"], st["token"])
        self.args = args
        self.lock = threading.RLock()
        self.wake = threading.Event()
        self.files = Files(args.link)
        self.repos = REPOS if args.set == "primary" else {k: REPOS[k] for k in ("app", "site")}
        self.sessions = {s["session_id"]: s for s in catalogue(self.name, args.set, args.link)}
        self.profiles = [p for p in (args.profiles or "").split(",") if p]
        for i, s in enumerate(self.sessions.values()):
            if self.profiles:
                s["profile"] = self.profiles[i % len(self.profiles)]
        self.pins = [s["session_id"] for s in self.sessions.values() if s["pinned"]]
        self.leases = {}  # session id -> [deadline, main cursor, {agent id: cursor}]
        self.step = {}  # session id -> live step index
        self.stop = threading.Event()

    # ---- report ----
    def report(self):
        with self.lock:
            sessions = []
            for s in self.sessions.values():
                info = {k: s[k] for k in (
                    "session_id", "job_id", "name", "cwd", "project_dir", "project", "kind", "state",
                    "status", "waiting_for", "detail", "needs", "pr", "prs", "created_at",
                    "started_at", "pinned", "order", "finished_at", "color", "worktree_branch")}
                info["pin_order"] = self.pins.index(s["session_id"]) if s["session_id"] in self.pins else None
                info["degraded"] = False
                if s.get("profile"):
                    p = s["profile"]
                    info.update(profile=p, profile_label=profile_label(p),
                                attach_cmd=f"env CLAUDE_CONFIG_DIR={HOME}/.{p} claude --resume {s['session_id']}")
                sessions.append(info)
            gb = 1 << 30
            return {
                "protocol": PROTOCOL_VERSION, "machine": self.name, "host": f"{self.name}.local",
                "user": "me", "cc_version": "2.1.40", "ssh": f"me@{self.name}.local",
                "claude_cmd": "claude", "capabilities": CAPABILITIES + (["profiles"] if self.profiles else []),
                "profiles": [{"id": p, "label": profile_label(p), "default": i == 0, "pooled": i == 0,
                              "missing": False, "claude_version": "2.1.40", "commands": []}
                             for i, p in enumerate(self.profiles)],
                "repos": [{"name": n, "path": p, "project": pj} for n, (p, pj) in self.repos.items()],
                "load": {"cores": 10, "load1": round(1.2 + random.random(), 2), "mem_free": 0.41,
                         "swap_used_mb": 0.0},
                "sessions": sessions,
                "resources": {
                    "disk_free_bytes": 212 * gb, "disk_total_bytes": 494 * gb, "mem_total_bytes": 32 * gb,
                    "worktrees": [{"repo": "app", "path": f"{HOME}/src/app/.claude/worktrees/fix-login-redirect",
                                   "branch": "fix/login-redirect", "bytes": 182 << 20, "in_use": True,
                                   "idle_secs": 120}],
                    "cleaned": [], "reclaimable_bytes": 0,
                    "commands": [
                        {"name": "review", "kind": "command", "description": "Review the current diff"},
                        {"name": "ship", "kind": "skill", "description": "Commit, push and open a PR"},
                        {"name": "deploy", "kind": "skill", "description": "Deploy to staging", "repo": "app"},
                    ],
                },
                "pooltime_version": "1.6.0",
                "max_sessions": 6,
            }

    def report_loop(self):
        failing = False
        while not self.stop.is_set():
            try:
                status, _, data = self.link.call("POST", "/fleet/v1/report", self.report())
                if status >= 300:
                    raise ConnectionError(f"server answered {status}: {data[:200]!r}")
                if failing:
                    log("server reachable again")
                failing = False
            except Exception as e:
                if not failing:
                    log(f"report failed: {e}")
                failing = True
            self.wake.wait(REPORT_EVERY)
            self.wake.clear()

    # ---- commands ----
    def command_loop(self):
        acks, seen = [], set()
        while not self.stop.is_set():
            try:
                path = f"/fleet/v1/commands?wait={POLL_WAIT}&ack={','.join(acks)}"
                status, headers, data = self.link.call("GET", path, timeout=POLL_WAIT + 15)
                if status == 409:  # the server has no report of ours yet
                    self.wake.set()
                    time.sleep(1)
                    continue
                if status != 200:
                    raise ConnectionError(f"server answered {status}")
                acks = []
                server_acks = ACKS_HEADER in headers
                for q in json.loads(data):
                    if server_acks:
                        acks.append(q["id"])
                        if q["id"] in seen:
                            continue
                        seen.add(q["id"])
                    threading.Thread(target=self.execute, args=(q,), daemon=True).start()
            except Exception as e:
                log(f"command poll failed: {e}")
                time.sleep(2)

    def execute(self, q):
        cmd = q["command"]
        kind = cmd.get("kind", "")
        if kind == "transcript" and self.args.page_delay_ms:
            # How long a real agent takes to read a page of a big transcript off its disk.
            time.sleep(self.args.page_delay_ms / 1000)
        try:
            result = self.handle(kind, cmd)
        except Exception as e:
            traceback.print_exc()
            result = {"ok": False, "error": str(e)}
        if kind not in ("transcript", "transcript_watch", "list_files", "peek"):
            target = cmd.get("session_id") or cmd.get("path") or cmd.get("repo") or ""
            name = self.sessions.get(target, {}).get("name") if target in self.sessions else None
            log(f"{kind} {name or target}: " + ("ok" if result.get("ok") else f"error: {result.get('error')}"))
        try:
            status, _, data = self.link.call("POST", f"/fleet/v1/commands/{q['id']}/result", result)
            if status >= 300:
                log(f"result of {kind} refused: {status} {data[:200]!r}")
        except Exception as e:
            log(f"could not return result of {kind}: {e}")
        if kind not in ("transcript", "transcript_watch", "list_files", "peek", "read_file"):
            self.wake.set()

    def session(self, cmd):
        s = self.sessions.get(cmd.get("session_id", ""))
        if s is None:
            raise LookupError(f"no session {cmd.get('session_id')} on {self.name}")
        return s

    def roots(self):
        return [p for p, _ in self.repos.values()] + ["/tmp", "/private/tmp"]

    def handle(self, kind, cmd):
        ok = lambda **kw: dict({"ok": True}, **kw)  # noqa: E731
        with self.lock:
            if kind == "transcript":
                s = self.session(cmd)
                t = s["transcript"]
                agent = cmd.get("agent_id")
                if agent:
                    t = t.subs.get(agent)
                    if t is None:
                        return {"ok": False, "error": f"no transcript for subagent {agent}"}
                limit = max(1, min(cmd.get("limit") or 60, 200))
                page = t.page_after(cmd["after"], limit) if cmd.get("after") is not None \
                    else t.page_before(cmd.get("before"), limit)
                return ok(session_id=s["session_id"], transcript=page)
            if kind == "transcript_watch":
                s = self.session(cmd)
                deadline = time.time() + max(5, min(cmd.get("lease_secs", 60), 300))
                lease = self.leases.get(s["session_id"])
                if lease and lease[0] > time.time():
                    lease[0] = max(lease[0], deadline)
                else:
                    subs = {a: t.end for a, t in s["transcript"].subs.items()}
                    self.leases[s["session_id"]] = [deadline, min(cmd.get("after", 0), s["transcript"].end), subs]
                return ok(session_id=s["session_id"])
            if kind == "read_file":
                data, err = self.files.read(cmd.get("path", ""), self.roots())
                if err:
                    return {"ok": False, "error": err}
                if cmd.get("offset") is not None:
                    at = cmd["offset"]
                    part = data[at:at + min(cmd.get("len", 8 << 20), 8 << 20)]
                    return ok(data=base64.b64encode(part).decode(), size=len(data))
                return ok(data=base64.b64encode(data).decode())
            if kind == "list_files":
                files, err = self.files.list(cmd.get("dir", ""), cmd.get("query", ""), self.repos)
                return {"ok": False, "error": err} if err else ok(files=files)
            if kind == "peek":
                return ok(session_id=cmd["session_id"], peek=self.peek(self.session(cmd), cmd.get("tools") or 12))
            if kind == "reply":
                s = self.session(cmd)
                self.reply(s, cmd.get("text", ""), len(cmd.get("images") or []))
                return ok(session_id=s["session_id"])
            if kind == "stop":
                s = self.session(cmd)
                s.update(state="stopped", status="idle", needs=None, waiting_for=None,
                         finished_at=now_ms(), detail="Stopped", live=False)
                return ok(session_id=s["session_id"])
            if kind == "remove":
                s = self.session(cmd)
                del self.sessions[s["session_id"]]
                if s["session_id"] in self.pins:
                    self.pins.remove(s["session_id"])
                return ok(session_id=s["session_id"])
            if kind == "pin":
                s = self.session(cmd)
                s["pinned"] = bool(cmd.get("pinned"))
                if s["pinned"] and s["session_id"] not in self.pins:
                    self.pins.append(s["session_id"])
                if not s["pinned"] and s["session_id"] in self.pins:
                    self.pins.remove(s["session_id"])
                return ok(session_id=s["session_id"])
            if kind == "move_pin":
                s = self.session(cmd)
                if s["session_id"] in self.pins:
                    self.pins.remove(s["session_id"])
                    self.pins.insert(min(cmd.get("to", 0), len(self.pins)), s["session_id"])
                return ok(session_id=s["session_id"])
            if kind == "rename":
                s = self.session(cmd)
                s["name"] = cmd.get("name", s["name"])
                return ok(session_id=s["session_id"])
            if kind == "set_order":
                s = self.session(cmd)
                s["order"] = cmd.get("order")
                return ok(session_id=s["session_id"])
            if kind == "dispatch":
                return self.dispatch(cmd)
        return {"ok": False, "error": "this agent does not know that command; update pooltime on this machine"}

    def reply(self, s, reply_text, images):
        t = s["transcript"]
        opened = [o for o in t.open_tool_ids() if o[1] in ("AskUserQuestion", "ExitPlanMode")]
        for id_, name, input_ in opened:
            if name == "AskUserQuestion":
                q = input_["questions"][0]["question"]
                answer = f"User has answered your questions: \"{q}\"=\"{reply_text}\". You can now continue."
            else:
                answer = "User has approved your plan. You can now start coding."
            t.add("user", [tool_result(id_, answer)], gap=2, at=now_ms())
        if not opened and self.args.scenario == "live" and s["state"] == "working" and s["live"]:
            # Like Claude Code: a message sent while it works waits in the queue and is handed
            # over with a later tool result (see advance), not as a turn of its own.
            s.setdefault("_queue", []).append((reply_text, images, time.time()))
            return
        if not opened:
            blocks = [{"type": "image", "media_type": "image/png"} for _ in range(images)] + [text(reply_text)]
            t.add("user", blocks, at=now_ms())
        if self.args.scenario == "live" and s["state"] in ("blocked", "done", "stopped", "failed"):
            s.update(state="working", status="busy", needs=None, waiting_for=None, finished_at=None,
                     detail="Working on your reply", live=True)
            t.add("assistant", [text("Got it, carrying on with that.")], at=now_ms() + 800)

    def dispatch(self, cmd):
        profile = cmd.get("profile")
        if profile and profile not in self.profiles:
            return {"ok": False, "error": f"unknown profile {profile} on {self.name}"}
        repo = cmd.get("repo", "")
        if repo not in self.repos:
            return {"ok": False, "error": f"unknown repo {repo} on {self.name}"}
        root, project = self.repos[repo]
        id_ = str(uuid.uuid4())
        now = now_ms()
        name = cmd.get("name") or cmd.get("prompt", "")[:40]
        t = Transcript(id_, start_ms=now - 2000)
        blocks = [{"type": "image", "media_type": "image/png"} for _ in cmd.get("images") or []]
        t.add("user", blocks + [text(cmd.get("prompt", ""))], at=now)
        t.add("assistant", [thinking("Start by reading the relevant code."), text("On it. Reading the code first.")],
              at=now + 1500)
        cwd = root + ("/" + cmd["subdir"] if cmd.get("subdir") else "")
        self.sessions[id_] = {
            "key": id_, "session_id": id_, "job_id": id_[:8], "name": name, "cwd": cwd,
            "project_dir": cwd, "project": project, "kind": "background", "state": "working",
            "status": "busy", "waiting_for": None, "detail": "Reading the code", "needs": None,
            "pr": None, "prs": [], "created_at": now, "started_at": now, "pinned": False,
            "order": now, "finished_at": None, "color": random.choice(["blue", "green", "cyan", "orange"]),
            "worktree_branch": None, "live": self.args.scenario == "live", "transcript": t,
        }
        if self.profiles:
            self.sessions[id_]["profile"] = profile or self.profiles[0]
        log(f"dispatch {name!r} in profile {self.sessions[id_].get('profile')}")
        return {"ok": True, "session_id": id_, "job_id": id_[:8]}

    def peek(self, s, tools):
        t = s["transcript"]
        items = [(e, b) for e in t.entries for b in e["blocks"]]
        results = {b["tool_use_id"]: b for _, b in items if b["type"] == "tool_result"}
        last_user = max((i for i, (e, b) in enumerate(items) if e["role"] == "user" and b["type"] == "text"),
                        default=-1)
        said = [b["text"] for e, b in items[last_user + 1:] if e["role"] == "assistant" and b["type"] == "text"]
        texts = [b["text"] for e, b in items if e["role"] == "assistant" and b["type"] == "text"]
        calls = []
        question = None
        for e, b in items:
            if b["type"] != "tool_use":
                continue
            r = results.get(b["id"])
            status = "running" if r is None else ("error" if r.get("is_error") else "ok")
            inp = b["input"]
            summary = inp.get("description") or inp.get("file_path") or inp.get("pattern") or inp.get("command") or ""
            calls.append({"name": b["name"], "summary": summary, "status": status})
            if b["name"] == "AskUserQuestion" and r is None:
                question = {"tool_use_id": b["id"], "questions": [
                    {"question": q["question"], "header": q.get("header"), "multi_select": q.get("multiSelect", False),
                     "options": q["options"]} for q in inp["questions"]]}
        return {"session_id": s["session_id"], "machine": self.name, "question": question, "said": said,
                "last_text": texts[-1] if texts else None, "tools": calls[-tools:], "images": [],
                "last_user_at": None, "attached": False, "suggested_reply": None, "transcript": True}

    # ---- live transcript pushes ----
    def push_loop(self):
        while not self.stop.is_set():
            time.sleep(0.25)
            batches = []
            with self.lock:
                for sid_, lease in list(self.leases.items()):
                    deadline, cursor, subs = lease
                    s = self.sessions.get(sid_)
                    if s is None or deadline < time.time():
                        del self.leases[sid_]
                        continue
                    t = s["transcript"]
                    entries = [e for e in t.entries if e["offset"] >= cursor]
                    for a, st in t.subs.items():
                        entries += [e for e in st.entries if e["offset"] >= subs.get(a, 0)]
                        subs[a] = st.end
                    if entries:
                        lease[1] = t.end
                        batches.append((sid_, {"entries": entries, "after": t.end}))
            for sid_, push in batches:
                try:
                    status, _, data = self.link.call("POST", f"/fleet/v1/transcript/{sid_}", push)
                    if status >= 300:
                        log(f"transcript push refused: {status} {data[:200]!r}")
                except Exception as e:
                    log(f"transcript push failed: {e}")

    def live_loop(self):
        flip_key, last_flip = "migrate-router", time.time()
        while not self.stop.is_set():
            time.sleep(3)
            try:
                changed = self.live_tick(flip_key, last_flip)
            except Exception:
                traceback.print_exc()
                continue
            if changed:
                flip_key, last_flip = changed
                self.wake.set()

    def live_tick(self, flip_key, last_flip):
        """One live step; returns the (flip key, last flip) to keep, or None if nothing changed."""
        changed = False
        with self.lock:
            for s in self.sessions.values():
                if s["live"] and s["state"] == "working":
                    self.advance(s)
                    changed = True
            if time.time() - last_flip >= 45:
                last_flip = time.time()
                s = next((x for x in self.sessions.values() if x["key"] == flip_key), None)
                if s is None or s["state"] not in ("working", "blocked"):
                    s = next((x for x in self.sessions.values()
                              if x["state"] == "working" and not x["live"]), None)
                if s is not None:
                    flip_key = s["key"]
                    self.flip(s)
                    changed = True
        return (flip_key, last_flip) if changed else None

    def advance(self, s):
        t = s["transcript"]
        i = self.step.get(s["session_id"], 0)
        steps = LIVE_STEPS if s["project"] == "example/api" else LIVE_STEPS_TS
        name, inp, out = steps[(i // 2) % len(steps)]
        root = s["project_dir"]
        if name is None:
            t.add("assistant", [text(out(root))], at=now_ms())
            self.step[s["session_id"]] = i + 2
            return
        if i % 2 == 0:
            id_ = t.tid()
            s["_live_tool"] = id_
            t.add("assistant", [tool_use(id_, name, inp(root))], at=now_ms())
            args = inp(root)
            s["detail"] = args.get("description") or f"{name} {args.get('file_path') or args.get('pattern', '')}"
        else:
            t.add("user", [tool_result(s.pop("_live_tool"), out(root))], at=now_ms())
            # Queued replies at least QUEUE_HOLD old go to Claude with this result.
            due = [q for q in s.get("_queue", []) if time.time() - q[2] >= QUEUE_HOLD]
            for reply_text, images, _ in due:
                blocks = [{"type": "image", "media_type": "image/png"} for _ in range(images)] + [text(reply_text)]
                t.add("user", blocks, at=now_ms(), origin="human", queued=True)
            s["_queue"] = [q for q in s.get("_queue", []) if q not in due]
        self.step[s["session_id"]] = i + 1

    def flip(self, s):
        t = s["transcript"]
        if s["state"] == "working":
            t.add("assistant", [text("Before I remove the old routes:")], at=now_ms())
            t.add("assistant", [tool_use(t.tid(), "AskUserQuestion", ASK_ROUTER)], at=now_ms() + 300)
            s.update(state="blocked", status="waiting", waiting_for="input",
                     needs=ASK_ROUTER["questions"][0]["question"], detail="Asking about old URLs",
                     order=now_ms())
            log(f"live: {s['name']!r} working -> needs input")
        else:
            for id_, name, _ in t.open_tool_ids():
                if name == "AskUserQuestion":
                    t.add("user", [tool_result(id_, "User has answered your questions: \"Keep the old "
                                                    "/settings/* URLs as redirects, or drop them?\"=\"Keep "
                                                    "redirects for a release (Recommended)\".")], at=now_ms())
            t.add("assistant", [text("Keeping redirects for one release.")], at=now_ms() + 500)
            s.update(state="working", status="busy", waiting_for=None, needs=None,
                     detail="Adding redirects for old URLs", order=now_ms())
            log(f"live: {s['name']!r} needs input -> working")

    def run(self):
        loops = [self.report_loop, self.command_loop, self.push_loop]
        if self.args.scenario == "live":
            loops.append(self.live_loop)
        for f in loops:
            threading.Thread(target=f, daemon=True).start()
        with self.lock:
            log(f"{self.name}: reporting {len(self.sessions)} sessions ({self.args.scenario})")
            for s in self.sessions.values():
                log(f"  {s['session_id']}  {s['state']:<8} {s['name']}")
        try:
            while True:
                time.sleep(3600)
        except KeyboardInterrupt:
            self.stop.set()


def main():
    p = argparse.ArgumentParser(description="A fake pooltime fleet machine with synthetic sessions.")
    p.add_argument("--code", help="machine join code from `pooltime server add-machine NAME --url …`")
    p.add_argument("--name", default="mini-1", help="expected machine name (default mini-1)")
    p.add_argument("--state-file", help="where the machine token is kept")
    p.add_argument("--scenario", choices=["static", "live"], default="static")
    p.add_argument("--big-entries", type=int, default=4000, help="entries in the big set's long transcript")
    p.add_argument("--page-delay-ms", type=int, default=0,
                   help="answer each transcript page this much later (a real agent reading a big transcript, a slow link)")
    p.add_argument("--set", choices=["primary", "secondary", "choices", "big", "questions", "queued"], default=None,
                   help="session set (default: primary, or secondary for a name with 'studio')")
    p.add_argument("--link", action="append", default=[], metavar="FILE", help="a file a session links, served from this disk")
    p.add_argument("--profiles", help="Claude Code profile ids to serve, comma-separated, the default first")
    p.add_argument("--rejoin", action="store_true", help="redeem --code even if the state file exists")
    args = p.parse_args()
    global BIG_ENTRIES
    BIG_ENTRIES = args.big_entries
    if args.set is None:
        args.set = "secondary" if "studio" in args.name else "primary"
    if not args.state_file:
        args.state_file = os.path.join(tempfile.gettempdir(), f"pooltime-fake-agent-{args.name}.json")
    st = load_or_join(args)
    if st["machine"] != args.name:
        log(f"note: the join code is for machine {st['machine']}, not {args.name}; using {st['machine']}")
    Machine(st, args).run()


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        sys.exit(130)
