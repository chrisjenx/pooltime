#!/usr/bin/env python3
"""POC (throwaway): map Herdr panes to Claude Code sessions per profile, and reply through Herdr.

  herdr_driver.py SOCK list PROFILE_DIR...      Herdr agents joined to `claude agents --json` rows
  herdr_driver.py SOCK reply PANE TEXT          type TEXT and press Enter (pane.send_text + send_keys)
  herdr_driver.py SOCK keys PANE KEY...         raw keys, e.g. `down enter` to pick option 2 of a question
  herdr_driver.py SOCK watch PANE               stream pane.agent_status_changed events
"""
import json, os, socket, subprocess, sys


def call(sock_path, method, params):
    s = socket.socket(socket.AF_UNIX)
    s.connect(sock_path)
    s.sendall((json.dumps({"id": "poc", "method": method, "params": params}) + "\n").encode())
    resp = json.loads(s.makefile().readline())
    if "error" in resp:
        raise SystemExit(f"{method}: {resp['error']}")
    return resp["result"]


def claude_rows(profile):
    env = dict(os.environ, CLAUDE_CONFIG_DIR=profile)
    out = subprocess.run(["claude", "agents", "--json"], env=env, capture_output=True, text=True).stdout
    return json.loads(out or "[]")


def list_cmd(sock_path, profiles):
    by_sid, by_pid = {}, {}
    for p in profiles:
        for r in claude_rows(p):
            r["profile"] = p
            by_sid[r.get("sessionId")] = r
            if isinstance(r.get("pid"), int):
                by_pid[r["pid"]] = r
    for a in call(sock_path, "agent.list", {})["agents"]:
        if a.get("agent") != "claude":
            continue
        sid = (a.get("agent_session") or {}).get("value")
        how, row = "hook", by_sid.get(sid)
        if row is None:  # no SessionStart hook: the pane's foreground process is the claude pid
            info = call(sock_path, "pane.process_info", {"pane_id": a["pane_id"]})["process_info"]
            how, row = "pid", by_pid.get(info.get("foreground_process_group_id"))
        print(json.dumps({
            "pane": a["pane_id"], "herdr_status": a.get("agent_status"), "matched_by": how if row else None,
            "session_id": row and row.get("sessionId"), "profile": row and row["profile"],
            "kind": row and row.get("kind"), "claude_status": row and row.get("status"),
            "waiting_for": row and row.get("waitingFor"),
        }))


def main():
    sock_path, cmd, *rest = sys.argv[1:]
    if cmd == "list":
        list_cmd(sock_path, rest)
    elif cmd == "reply":
        pane, text = rest
        call(sock_path, "pane.send_text", {"pane_id": pane, "text": text})
        call(sock_path, "pane.send_keys", {"pane_id": pane, "keys": ["enter"]})
    elif cmd == "keys":
        call(sock_path, "pane.send_keys", {"pane_id": rest[0], "keys": rest[1:]})
    elif cmd == "watch":
        s = socket.socket(socket.AF_UNIX)
        s.connect(sock_path)
        sub = [{"type": "pane.agent_status_changed", "pane_id": rest[0]}]
        s.sendall((json.dumps({"id": "w", "method": "events.subscribe", "params": {"subscriptions": sub}}) + "\n").encode())
        for line in s.makefile():
            print(line.strip(), flush=True)


if __name__ == "__main__":
    main()
