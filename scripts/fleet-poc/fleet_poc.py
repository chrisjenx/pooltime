#!/usr/bin/env python3
"""Throwaway proof of concept for docs/specs/2026-11-30-fleet.md (server, agent, client).

Stdlib only, Python 3.9+. Not shipped; the real implementation is Rust inside pooltime.

  fleet_poc.py server --port 3470
  fleet_poc.py agent  --server URL --machine NAME [--ssh user@host] [--claude CMD] [--repo name=path ...]
  fleet_poc.py client --server URL

Every call needs FLEET_TOKEN in the environment (shared secret).
"""
import argparse
import json
import os
import platform
import re
import shlex
import subprocess
import sys
import threading
import time
import urllib.request
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

STALE_SECS = 15


def token():
    t = os.environ.get("FLEET_TOKEN")
    if not t:
        sys.exit("FLEET_TOKEN is not set")
    return t


# ---------------------------------------------------------------- server


class Registry:
    def __init__(self):
        self.lock = threading.Condition()
        self.machines = {}  # name -> last report
        self.queues = {}  # name -> [command]
        self.results = {}  # command id -> result

    def report(self, rep):
        with self.lock:
            rep["seen"] = time.time()
            self.machines[rep["machine"]] = rep
            self.queues.setdefault(rep["machine"], [])

    def healthy(self):
        now = time.time()
        return {n: m for n, m in self.machines.items() if now - m["seen"] < STALE_SECS}

    def enqueue(self, machine, cmd):
        cmd["id"] = uuid.uuid4().hex[:8]
        with self.lock:
            self.queues.setdefault(machine, []).append(cmd)
            self.lock.notify_all()
        return cmd["id"]

    def take(self, machine, wait):
        end = time.time() + wait
        with self.lock:
            while not self.queues.get(machine):
                left = end - time.time()
                if left <= 0:
                    return []
                self.lock.wait(left)
            cmds, self.queues[machine] = self.queues[machine], []
            return cmds

    def wait_result(self, cid, wait):
        end = time.time() + wait
        with self.lock:
            while cid not in self.results:
                left = end - time.time()
                if left <= 0:
                    return None
                self.lock.wait(left)
            return self.results.pop(cid)

    def put_result(self, cid, res):
        with self.lock:
            self.results[cid] = res
            self.lock.notify_all()


def score(m):
    load = m["load"]
    active = sum(1 for s in m["sessions"] if s.get("state") in ("working", "blocked"))
    return round(
        active / max(1, m.get("max_sessions", 8))
        + load["load1"] / max(1, load["cores"])
        + (1 - load["mem_free"]) * 2
        + (1 if load["swap_used_mb"] > 0 else 0),
        2,
    )


def place(reg, repo, machine=None):
    cands = {n: m for n, m in reg.healthy().items() if repo in m["repos"]}
    if machine:
        cands = {n: m for n, m in cands.items() if n == machine}
    if not cands:
        return None
    return min(cands, key=lambda n: (score(cands[n]), n))


def serve(args):
    reg = Registry()
    tok = token()

    class H(BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def _auth(self):
            if self.headers.get("Authorization") != "Bearer " + tok:
                self._send(401, {"error": "unauthorized"})
                return False
            return True

        def _send(self, code, body):
            data = json.dumps(body).encode()
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def _body(self):
            n = int(self.headers.get("Content-Length") or 0)
            return json.loads(self.rfile.read(n) or b"{}")

        def do_GET(self):
            if not self._auth():
                return
            path, _, q = self.path.partition("?")
            qs = dict(p.split("=", 1) for p in q.split("&") if "=" in p)
            if path == "/fleet/sessions":
                out = []
                for n, m in sorted(reg.healthy().items()):
                    out.append({**{k: m[k] for k in ("machine", "ssh", "claude", "repos", "load", "cc_version")},
                                "score": score(m), "sessions": m["sessions"]})
                self._send(200, out)
            elif path == "/fleet/commands":
                self._send(200, reg.take(qs.get("machine", ""), float(qs.get("wait", "25"))))
            else:
                self._send(404, {"error": "not found"})

        def do_POST(self):
            if not self._auth():
                return
            body = self._body()
            if self.path == "/fleet/report":
                reg.report(body)
                self._send(200, {"ok": True})
            elif self.path == "/fleet/result":
                reg.put_result(body["id"], body)
                self._send(200, {"ok": True})
            elif self.path == "/fleet/dispatch":
                target = place(reg, body["repo"], body.get("machine"))
                if not target:
                    self._send(409, {"error": "no healthy machine has repo " + body["repo"]})
                    return
                cid = reg.enqueue(target, {"op": "dispatch", "repo": body["repo"],
                                           "name": body["name"], "prompt": body["prompt"]})
                res = reg.wait_result(cid, 60)
                self._send(200, {"machine": target, "result": res})
            elif self.path == "/fleet/stop":
                cid = reg.enqueue(body["machine"], {"op": "stop", "session": body["session"]})
                self._send(200, {"result": reg.wait_result(cid, 30)})
            else:
                self._send(404, {"error": "not found"})

    srv = ThreadingHTTPServer(("127.0.0.1", args.port), H)
    print("fleet server on 127.0.0.1:%d" % args.port, flush=True)
    srv.serve_forever()


# ---------------------------------------------------------------- agent


def http(server, method, path, body=None, timeout=35):
    req = urllib.request.Request(server + path, method=method,
                                 data=json.dumps(body).encode() if body is not None else None,
                                 headers={"Authorization": "Bearer " + token(),
                                          "Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.loads(r.read())


def sh(cmd, cwd=None, timeout=60):
    return subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, timeout=timeout)


def load_sample():
    cores = os.cpu_count() or 1
    load1 = os.getloadavg()[0]
    mem_free, swap_mb = 1.0, 0.0
    if platform.system() == "Darwin":
        m = re.search(r"(\d+)%", sh(["memory_pressure", "-Q"]).stdout)
        mem_free = int(m.group(1)) / 100 if m else 1.0
        m = re.search(r"used = ([\d.]+)M", sh(["sysctl", "-n", "vm.swapusage"]).stdout)
        swap_mb = float(m.group(1)) if m else 0.0
    else:
        info = dict(l.split(":", 1) for l in open("/proc/meminfo"))
        kb = lambda k: int(info[k].split()[0])  # noqa: E731
        mem_free = kb("MemAvailable") / kb("MemTotal")
        swap_mb = (kb("SwapTotal") - kb("SwapFree")) / 1024
    return {"cores": cores, "load1": round(load1, 2), "mem_free": round(mem_free, 2),
            "swap_used_mb": round(swap_mb)}


def agent(args):
    claude = shlex.split(args.claude)
    repos = dict(r.split("=", 1) for r in args.repo)
    version = sh(claude + ["--version"]).stdout.strip().split(" ")[0]

    def report_loop():
        while True:
            try:
                sessions = json.loads(sh(claude + ["agents", "--json", "--all"]).stdout or "[]")
                http(args.server, "POST", "/fleet/report", {
                    "machine": args.machine, "ssh": args.ssh, "claude": args.claude,
                    "repos": sorted(repos), "cc_version": version, "max_sessions": args.max_sessions,
                    "load": load_sample(),
                    "sessions": [{k: s.get(k) for k in ("id", "name", "cwd", "state", "status", "startedAt")}
                                 for s in sessions],
                })
            except Exception as e:  # keep reporting through server restarts
                print("report failed:", e, flush=True)
            time.sleep(2)

    threading.Thread(target=report_loop, daemon=True).start()
    print("agent %s reporting to %s" % (args.machine, args.server), flush=True)
    while True:
        try:
            cmds = http(args.server, "GET", "/fleet/commands?machine=%s&wait=25" % args.machine)
        except Exception as e:
            print("poll failed:", e, flush=True)
            time.sleep(3)
            continue
        for c in cmds:
            if c["op"] == "dispatch":
                r = sh(claude + ["--bg", "--name", c["name"], c["prompt"]], cwd=repos[c["repo"]])
            elif c["op"] == "stop":
                r = sh(claude + ["stop", c["session"]])
            else:
                continue
            m = re.search(r"attach (\w+)", r.stdout)
            http(args.server, "POST", "/fleet/result", {
                "id": c["id"], "ok": r.returncode == 0, "session": m.group(1) if m else None,
                "output": (r.stdout + r.stderr)[-400:]})


# ---------------------------------------------------------------- client

STATE_ICON = {"working": "●", "blocked": "!", "done": "✓", "failed": "✗", "stopped": "■"}
ANSI = re.compile(rb"\x1b\[[0-9;?<>=]*[ -/]*[@-~]|\x1b\][^\x07]*\x07|\x1b[()][A-Z0-9]|\x1b[=>]")
# Agent view's footer; seen right after a forwarded ← means the session was left.
AGENT_VIEW = re.compile(rb"enter\s*to\s*return", re.I)
LEFT_KEYS = (b"\x1b[D", b"\x1bOD")
DETACH_KEY = b"\x1d"  # Ctrl+]


def relay(argv, cwd=None):
    """Run `claude attach` (local or over ssh) in a PTY between the user's terminal and the session.

    ← that lands in agent view is turned into a return to the fleet list (Esc is sent for the
    user); Ctrl+] detaches at once. The session keeps running either way.
    """
    import fcntl
    import pty
    import select
    import signal
    import termios
    import tty

    pid, fd = pty.fork()
    if pid == 0:
        if cwd and os.path.isdir(cwd):
            os.chdir(cwd)
        os.execvp(argv[0], argv)

    def sync_size(*_):
        try:
            fcntl.ioctl(fd, termios.TIOCSWINSZ, fcntl.ioctl(0, termios.TIOCGWINSZ, b"\0" * 8))
        except OSError:
            pass

    sync_size()
    old_winch = signal.signal(signal.SIGWINCH, sync_size)
    old_tty = termios.tcgetattr(0)
    tty.setraw(0)
    left_at, tail = 0.0, b""
    try:
        while True:
            try:
                ready, _, _ = select.select([0, fd], [], [], 0.5)
            except InterruptedError:
                continue
            if 0 in ready:
                data = os.read(0, 1024)
                if DETACH_KEY in data:
                    break
                if any(k in data for k in LEFT_KEYS):
                    left_at, tail = time.time(), b""
                os.write(fd, data)
            if fd in ready:
                try:
                    out = os.read(fd, 65536)
                except OSError:
                    break
                if not out:
                    break
                if left_at and time.time() - left_at < 3:
                    tail = (tail + ANSI.sub(b"", out))[-4000:]
                    if os.environ.get("FLEET_DEBUG"):
                        with open(os.environ["FLEET_DEBUG"], "a") as log:
                            log.write("after-left %r\n" % tail[-300:])
                    if AGENT_VIEW.search(tail):
                        os.write(fd, b"\x1b")
                        left_at = 0.0
                        continue  # don't paint agent view; we're leaving
                os.write(1, out)
    finally:
        termios.tcsetattr(0, termios.TCSADRAIN, old_tty)
        signal.signal(signal.SIGWINCH, old_winch)
        os.close(fd)  # hangs up the child; ssh ignores SIGTERM while it has a session open
        deadline = time.time() + 1.5
        while True:
            try:
                done, _ = os.waitpid(pid, os.WNOHANG)
            except ChildProcessError:
                break
            if done:
                break
            if time.time() > deadline:
                os.kill(pid, signal.SIGKILL)
                deadline = float("inf")
            time.sleep(0.05)
        os.write(1, b"\x1b[?1049l\x1b[?25h\x1b[0m")


def client(args):
    while True:
        try:
            fleet = http(args.server, "GET", "/fleet/sessions")
        except Exception as e:
            sys.exit("server unreachable: %s" % e)
        rows = []
        print("\033[2J\033[H", end="")
        for m in fleet:
            l = m["load"]
            print("\033[1m%s\033[0m  load %.1f/%d  mem free %d%%  swap %dM  score %.2f  cc %s  repos: %s" % (
                m["machine"], l["load1"], l["cores"], l["mem_free"] * 100, l["swap_used_mb"], m["score"],
                m["cc_version"], ", ".join(m["repos"]) or "-"))
            for s in sorted(m["sessions"], key=lambda s: -(s.get("startedAt") or 0)):
                if s.get("state") in ("done", "failed", "stopped") and not args.all:
                    continue
                rows.append((m, s))
                print("  %3d  %s %-8s %-45s %s" % (len(rows), STATE_ICON.get(s.get("state"), "?"),
                                                    s.get("state") or "", (s.get("name") or "")[:45], s["id"]))
        print("\n[N] attach (← or Ctrl+] to come back)  n new  s N stop  a toggle finished  r refresh  q quit")
        try:
            cmd = input("> ").strip()
        except EOFError:
            return
        if cmd == "q":
            return
        if cmd == "a":
            args.all = not args.all
        elif cmd.isdigit() and 0 < int(cmd) <= len(rows):
            m, s = rows[int(cmd) - 1]
            # Attach from the session's own (trusted) directory: agent view opened by ← asks for
            # workspace trust in an untrusted cwd such as the ssh login's home directory.
            attach = "%s attach %s" % (m["claude"], s["id"])
            if m["ssh"]:
                remote = "cd %s 2>/dev/null; %s" % (shlex.quote(s.get("cwd") or "."), attach)
                relay(["ssh", "-t", m["ssh"], remote])
            else:
                relay(shlex.split(attach), cwd=s.get("cwd"))
        elif cmd == "n":
            repo = input("repo: ").strip()
            name = input("name: ").strip()
            prompt = input("prompt: ").strip()
            machine = input("machine (blank = best): ").strip() or None
            try:
                r = http(args.server, "POST", "/fleet/dispatch",
                         {"repo": repo, "name": name, "prompt": prompt, "machine": machine}, timeout=70)
                print("placed on", r["machine"], "->", r["result"])
            except Exception as e:
                print("dispatch failed:", e)
            input("enter to continue")
        elif cmd.startswith("s ") and cmd[2:].isdigit() and 0 < int(cmd[2:]) <= len(rows):
            m, s = rows[int(cmd[2:]) - 1]
            print(http(args.server, "POST", "/fleet/stop", {"machine": m["machine"], "session": s["id"]}))
            input("enter to continue")


def main():
    p = argparse.ArgumentParser()
    sub = p.add_subparsers(dest="mode", required=True)
    s = sub.add_parser("server")
    s.add_argument("--port", type=int, default=3470)
    a = sub.add_parser("agent")
    a.add_argument("--server", required=True)
    a.add_argument("--machine", required=True)
    a.add_argument("--ssh", default=None, help="ssh target the client uses to attach; omit for local")
    a.add_argument("--claude", default="claude")
    a.add_argument("--repo", action="append", default=[], help="name=path, repeatable")
    a.add_argument("--max-sessions", type=int, default=8)
    c = sub.add_parser("client")
    c.add_argument("--server", required=True)
    c.add_argument("--all", action="store_true")
    args = p.parse_args()
    {"server": serve, "agent": agent, "client": client}[args.mode](args)


if __name__ == "__main__":
    main()
