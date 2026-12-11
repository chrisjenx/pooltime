#!/usr/bin/env python3
"""A minimal pooltime plugin (protocol 1): JSON-RPC 2.0, one JSON message per line on stdio."""
import json, os, sys, time

backlog, next_id = [], 0

def send(msg):
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", **msg}) + "\n")
    sys.stdout.flush()

def call(method, params=None):
    """Call the host and wait for the answer; messages arriving meanwhile wait in the backlog."""
    global next_id
    next_id += 1
    send({"id": next_id, "method": method, "params": params or {}})
    for line in sys.stdin:
        msg = json.loads(line)
        if msg.get("id") == next_id and "method" not in msg:
            if "error" in msg:
                raise RuntimeError(msg["error"]["message"])
            return msg.get("result")
        backlog.append(msg)
    sys.exit(0)

def messages():
    while True:
        if backlog:
            yield backlog.pop(0)
            continue
        line = sys.stdin.readline()
        if not line:
            return
        yield json.loads(line)

def log(level, message):
    send({"method": "log", "params": {"level": level, "message": message}})

out = None
for msg in messages():
    method, params = msg.get("method"), msg.get("params") or {}
    if method == "initialize":
        data_dir = params["plugin"]["data_dir"]
        os.makedirs(data_dir, exist_ok=True)
        out = open(os.path.join(data_dir, "events.jsonl"), "a")
        send({"id": msg["id"], "result": {"protocol": 1, "name": "session-log", "version": "0.1.0"}})
        baseline = call("events.subscribe", {"events": ["session.waiting", "session.finished"]})
        log("info", f"watching {len(baseline['sessions'])} sessions")
    elif method == "event":
        s = params.get("session") or {}
        peek = params.get("peek") or {}
        question = (peek.get("question") or {}).get("questions") or [{}]
        what = question[0].get("question") or s.get("needs") or ""
        seen = (call("kv.get", {"key": "seen"})["value"] or 0) + 1
        call("kv.set", {"key": "seen", "value": seen})
        line = {"at": time.time(), "type": params["type"], "machine": s.get("machine"),
                "session": s.get("name"), "asks": what, "seen": seen}
        out.write(json.dumps(line) + "\n")
        out.flush()
        log("info", f"{params['type']}: {s.get('machine')}/{s.get('name')} {what}")
    elif method == "shutdown":
        send({"id": msg["id"], "result": None})
        break
    elif "id" in msg:
        send({"id": msg["id"], "error": {"code": -32601, "message": f"unknown method {method}"}})
