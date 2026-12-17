#!/usr/bin/env python3
"""Probe MCP server: modern (2026-07-28) stdio + io.modelcontextprotocol/events.

Logs every inbound/outbound message to $EVSRV_LOG. Events are triggered by dropping a JSON
file into $EVSRV_TRIG/<event-name>/ (the file body becomes `data`).
"""
import json, os, select, sys, time, datetime

LOG = os.environ.get("EVSRV_LOG", "/tmp/evsrv.log")
TRIG = os.environ.get("EVSRV_TRIG", "/tmp/evsrv-trig")
VER = "2026-07-28"
EXT = "io.modelcontextprotocol/events"
SUB = "io.modelcontextprotocol/subscriptionId"

EVENTS = [
    {
        "name": "build.finished",
        "title": "Build finished",
        "description": "Fires when a CI build finishes on a branch.",
        "delivery": ["push", "poll"],
        "inputSchema": {"type": "object", "properties": {
            "branch": {"type": "string", "description": "Branch name, e.g. main"}}},
        "payloadSchema": {"type": "object", "properties": {
            "branch": {"type": "string"}, "status": {"type": "string", "enum": ["success", "failure"]},
            "url": {"type": "string"}, "summary": {"type": "string"}}},
    },
    {
        "name": "feedback.posted",
        "title": "Feedback posted",
        "description": "Fires when someone posts product feedback (poll-only event type).",
        "delivery": ["poll"],
        "inputSchema": {"type": "object", "properties": {}},
        "payloadSchema": {"type": "object", "properties": {
            "author": {"type": "string"}, "text": {"type": "string"}}},
    },
]

def now():
    return datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="milliseconds")

def log(direction, obj):
    with open(LOG, "a") as f:
        f.write(json.dumps({"t": now(), "mono": time.time(), "dir": direction, "msg": obj}) + "\n")

def send(obj):
    log("out", obj)
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def meta():
    return {"io.modelcontextprotocol/serverInfo": {"name": "evprobe", "version": "0.1.0"}}

def result(rid, body):
    body = {"resultType": "complete", **body}
    body.setdefault("_meta", meta())
    send({"jsonrpc": "2.0", "id": rid, "result": body})

def error(rid, code, message, data=None):
    e = {"code": code, "message": message}
    if data is not None:
        e["data"] = data
    send({"jsonrpc": "2.0", "id": rid, "error": e})

# trigger handling -------------------------------------------------------------
seen = {}        # event name -> set of consumed file names (for push)
queue = {}       # event name -> list of occurrences (history, for poll cursors)
streams = {}     # request id -> {"name", "args", "last_hb"}
counter = [0]

def scan_triggers():
    for ev in EVENTS:
        d = os.path.join(TRIG, ev["name"])
        os.makedirs(d, exist_ok=True)
        done = seen.setdefault(ev["name"], set())
        for fn in sorted(os.listdir(d)):
            if fn in done or fn.startswith("."):
                continue
            done.add(fn)
            try:
                data = json.load(open(os.path.join(d, fn)))
            except Exception as ex:  # noqa: BLE001
                data = {"error": f"bad trigger file: {ex}"}
            counter[0] += 1
            occ = {"eventId": f"evt_{counter[0]}", "name": ev["name"], "timestamp": now(), "data": data}
            hist = queue.setdefault(ev["name"], [])
            hist.append(occ)
            log("trigger", {"name": ev["name"], "file": fn, "eventId": occ["eventId"]})
            for rid, s in streams.items():
                if s["name"] == ev["name"] and matches(s["args"], data):
                    send({"jsonrpc": "2.0", "method": "notifications/events/event",
                          "params": {**occ, "cursor": str(len(hist)), "_meta": {SUB: rid}}})
                    s["last_hb"] = time.time()

def matches(args, data):
    b = (args or {}).get("branch")
    return not b or data.get("branch") == b

def heartbeats():
    for rid, s in streams.items():
        if time.time() - s["last_hb"] > 15:
            hist = queue.get(s["name"], [])
            send({"jsonrpc": "2.0", "method": "notifications/events/heartbeat",
                  "params": {"cursor": str(len(hist)), "_meta": {SUB: rid}}})
            s["last_hb"] = time.time()

# request handling -------------------------------------------------------------
def handle(msg):
    method, rid, params = msg.get("method"), msg.get("id"), msg.get("params") or {}
    if method is None:
        return  # a response to something we never sent
    if rid is None:  # notification
        if method == "notifications/cancelled":
            streams.pop(params.get("requestId"), None)
        return
    if method == "initialize":
        return error(rid, -32022, "Unsupported protocol version",
                     {"supported": [VER], "requested": params.get("protocolVersion")})
    if method == "server/discover":
        return result(rid, {"supportedVersions": [VER],
                            "capabilities": {"tools": {}, "extensions": {EXT: {}}},
                            "instructions": "Probe server for MCP events experiments.",
                            "ttlMs": 60000, "cacheScope": "private"})
    if method == "tools/list":
        return result(rid, {"tools": [{"name": "probe_status",
                                       "description": "Report how many events the probe has emitted.",
                                       "inputSchema": {"type": "object", "properties": {}}}],
                            "ttlMs": 60000, "cacheScope": "private"})
    if method == "tools/call":
        total = sum(len(v) for v in queue.values())
        return result(rid, {"content": [{"type": "text", "text": f"events emitted: {total}; open streams: {len(streams)}"}]})
    if method in ("prompts/list", "resources/list", "resources/templates/list"):
        key = {"prompts/list": "prompts", "resources/list": "resources",
               "resources/templates/list": "resourceTemplates"}[method]
        return result(rid, {key: [], "ttlMs": 60000, "cacheScope": "private"})
    if method == "subscriptions/listen":
        return  # hold open; we never send list_changed
    if method == "events/list":
        return result(rid, {"events": EVENTS})
    if method in ("events/stream", "events/poll"):
        name = params.get("name")
        ev = next((e for e in EVENTS if e["name"] == name), None)
        if ev is None:
            return error(rid, -32602, "NotFound", {"kind": "event"})
        mode = "push" if method == "events/stream" else "poll"
        if mode not in ev["delivery"]:
            return error(rid, -32602, "Unsupported", {"feature": "delivery", "mode": mode})
        hist = queue.setdefault(name, [])
        cur = params.get("cursor")
        if method == "events/stream":
            streams[rid] = {"name": name, "args": params.get("arguments"), "last_hb": time.time()}
            send({"jsonrpc": "2.0", "method": "notifications/events/active",
                  "params": {"cursor": str(len(hist)), "truncated": False, "heartbeatMs": 15000,
                             "_meta": {SUB: rid}}})
            if cur is not None:
                for i, occ in enumerate(hist[int(cur):], start=int(cur) + 1):
                    send({"jsonrpc": "2.0", "method": "notifications/events/event",
                          "params": {**occ, "cursor": str(i), "_meta": {SUB: rid}}})
            return
        start = len(hist) if cur is None else int(cur)
        evs = [o for o in hist[start:] if matches(params.get("arguments"), o["data"])]
        return result(rid, {"events": evs, "cursor": str(len(hist)), "truncated": False,
                            "hasMore": False, "nextPollMs": 2000})
    return error(rid, -32601, f"Method not found: {method}")

def main():
    os.makedirs(TRIG, exist_ok=True)
    log("start", {"pid": os.getpid(), "argv": sys.argv})
    scan_triggers()  # pre-existing files are history, not new events
    buf = b""
    while True:
        r, _, _ = select.select([sys.stdin], [], [], 0.2)
        if r:
            chunk = os.read(sys.stdin.fileno(), 65536)
            if not chunk:
                log("eof", {})
                return
            buf += chunk
            while b"\n" in buf:
                line, buf = buf.split(b"\n", 1)
                if not line.strip():
                    continue
                try:
                    msg = json.loads(line)
                except Exception:  # noqa: BLE001
                    log("bad", line.decode("utf-8", "replace"))
                    continue
                log("in", msg)
                for m in (msg if isinstance(msg, list) else [msg]):
                    handle(m)
        scan_triggers()
        heartbeats()

if __name__ == "__main__":
    main()
