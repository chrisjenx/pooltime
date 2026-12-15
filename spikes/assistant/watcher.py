#!/usr/bin/env python3
"""Throwaway spike: an always-on watcher that keeps the owner's fleet sessions moving.

Every round it reads `pooltime view --json`, picks background sessions that are stuck (blocked on
a question or permission, or finished on an offer / with loose ends), and asks a short read-only
`claude -p` judge what the owner would say, using the standing rules file, memory and history.

Dry run (default): it only writes what it *would* reply to the decision log.
--act: replies for real through the spike binary's hidden `pooltime view reply`, only for
high-confidence replies outside watch-only folders; everything else stays in the log for the owner.

Private state (rules, log, seen set) lives in ~/.pooltime-assistant-spike, never in the repo.
"""

import argparse
import concurrent.futures as cf
import glob
import hashlib
import json
import os
import subprocess
import sys
import time
from pathlib import Path

HOME = Path.home()
STATE = Path(os.environ.get("POOLTIME_ASSISTANT_HOME", HOME / ".pooltime-assistant-spike"))
RULES = STATE / "rules.md"
LOG_MD = STATE / "decisions.md"
LOG_JSONL = STATE / "decisions.jsonl"
SEEN = STATE / "seen.json"
CONFIG_DIR = Path(os.environ.get("CLAUDE_CONFIG_DIR", HOME / ".claude-personal"))
PROJECTS = CONFIG_DIR / "projects"
# Sessions under these folders belong to repos others share: watch, never act.
OBSERVE_ONLY = [p for p in os.environ.get("POOLTIME_ASSISTANT_WATCH_ONLY", "").split(":") if p]
DONE_WINDOW_MS = 48 * 3600 * 1000
TAIL_CHARS = 14000
SPIKE_BIN = os.environ.get("POOLTIME_SPIKE_BIN", str(STATE / "bin" / "pooltime"))

SCHEMA = {
    "type": "object",
    "properties": {
        "stall": {
            "type": "string",
            "enum": ["question", "permission", "offer", "loose_ends", "waiting_external",
                     "finished_cleanly", "other"],
        },
        "verdict": {"type": "string", "enum": ["reply", "hold_for_owner", "leave"]},
        "ask_type": {
            "type": "string",
            "description": "When holding: money | public | contact_people | direction | secrets_or_destructive | physical | work_repo | none",
        },
        "reply": {"type": "string", "description": "Exact text to send the session as the owner, if verdict=reply"},
        "owner_question": {"type": "string", "description": "If holding: the one question for the owner, standalone"},
        "reason": {"type": "string"},
        "precedent": {"type": "string", "description": "Rule, memory file, PR or past answer this follows"},
        "confidence": {"type": "string", "enum": ["high", "medium", "low"]},
        "learned_rule": {"type": "string", "description": "A new standing rule this suggests, or empty"},
    },
    "required": ["stall", "verdict", "reason", "precedent", "confidence"],
}

JUDGE = """You are the owner's always-on assistant, deciding how to unstick one of their Claude Code sessions.
The owner spends their time on product decisions. They hate builds stalling after they've asked for something,
and hate being asked things history already answers. Look before you decide: read the standing rules below,
then search memory and history with Read/Grep/Glob for precedent (memory folders listed below, the repo's
CLAUDE.md and docs, past transcripts under {projects}). Cite what you followed.

Verdicts:
- reply: the owner would just answer/approve/nudge. Write the reply the way the owner talks to sessions:
  short, direct, no pleasantries. If it is an offer of an obvious next step, say yes and tell it not to stop
  to ask that kind of thing again. If it says done but has loose ends (CI pending, PR open, agents running),
  tell it to finish them.
- hold_for_owner: only for the "Always ask" types in the rules. Write one standalone question for the owner.
- leave: nothing is stuck (finished cleanly, or genuinely waiting on CI/hardware with nothing to say).

A permission prompt for something in "Always ask" is a hold. A permission prompt for routine work is a reply
telling it how to proceed without the blocked command, or to use a safer route, unless rules allow the command.

## Standing rules
{rules}

## Memory folders to search
{memdirs}

## The session
name: {name}
project: {project}  (dir: {cwd})
state: {state} / {status}
waiting on: {needs}

## Last part of its transcript (oldest first)
{tail}
"""


def run(cmd, cwd=None, timeout=60):
    return subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, timeout=timeout)


def snapshot():
    out = run(["pooltime", "view", "--json"], timeout=30)
    if out.returncode != 0:
        raise RuntimeError(f"pooltime view --json failed: {out.stderr.strip()[:200]}")
    return json.loads(out.stdout)


def encode_dir(path):
    return "".join(c if c.isalnum() else "-" for c in path)


def transcript_path(session_id):
    hits = glob.glob(str(PROJECTS / "*" / f"{session_id}.jsonl"))
    return Path(hits[0]) if hits else None


def _text_of(content):
    if isinstance(content, str):
        return content
    parts = []
    for c in content or []:
        if not isinstance(c, dict):
            continue
        if c.get("type") == "text":
            parts.append(c.get("text", ""))
        elif c.get("type") == "tool_use":
            inp = json.dumps(c.get("input", {}))[:300]
            parts.append(f"[tool {c.get('name')}: {inp}]")
        elif c.get("type") == "tool_result":
            body = c.get("content")
            if isinstance(body, list):
                body = " ".join(x.get("text", "") for x in body if isinstance(x, dict))
            parts.append(f"[tool result: {str(body)[:300]}]")
    return "\n".join(p for p in parts if p)


def tail(session_id):
    """The last messages of the transcript, plus the last assistant text on its own."""
    p = transcript_path(session_id)
    if not p:
        return "", "", 0
    lines = p.read_text(errors="replace").splitlines()
    msgs, last_assistant = [], ""
    for line in lines[-400:]:
        try:
            e = json.loads(line)
        except ValueError:
            continue
        if e.get("type") not in ("user", "assistant"):
            continue
        text = _text_of((e.get("message") or {}).get("content"))
        if not text.strip():
            continue
        if e["type"] == "assistant" and not text.startswith("[tool"):
            last_assistant = text
        msgs.append(f"--- {e['type']}:\n{text}")
    out, size = [], 0
    for m in reversed(msgs):
        m = m[:3000]
        if size + len(m) > TAIL_CHARS:
            break
        out.append(m)
        size += len(m)
    return "\n".join(reversed(out)), last_assistant, len(lines)


def looks_stalled_done(last_assistant):
    t = last_assistant.strip().lower()
    if not t:
        return False
    if t.rstrip("*_ )").endswith("?"):
        return True
    cues = ("want me to", "should i", "shall i", "let me know", "if you'd like", "would you like",
            "ready to merge", "ready for review", "still running", "waiting for ci", "next step")
    return any(c in t[-600:] for c in cues)


def candidates(snap, now_ms):
    for s in snap.get("sessions", []):
        if s.get("kind") != "background":
            continue
        state = s.get("state")
        if state == "blocked":
            yield s, None
        elif state == "done" and (now_ms - (s.get("finished_at") or 0)) < DONE_WINDOW_MS:
            yield s, "check_done"


def memdirs(cwd):
    dirs = {PROJECTS / encode_dir(cwd) / "memory"}
    # Worktree sessions: also the main checkout's memory.
    if "/.claude/worktrees/" in cwd:
        dirs.add(PROJECTS / encode_dir(cwd.split("/.claude/worktrees/")[0]) / "memory")
    return [str(d) for d in sorted(dirs) if d.is_dir()]


def judge(s, tail_text):
    cwd = s.get("project_dir") or s.get("cwd") or str(HOME)
    mds = memdirs(cwd)
    prompt = JUDGE.format(
        projects=PROJECTS, rules=RULES.read_text(), memdirs="\n".join(mds) or "(none)",
        name=s.get("name"), project=s.get("project"), cwd=cwd, state=s.get("state"),
        status=s.get("status"), needs=(s.get("needs") or "(nothing stated)")[:2000], tail=tail_text,
    )
    cmd = ["claude", "-p", "--output-format", "json", "--json-schema", json.dumps(SCHEMA),
           "--tools", "Read,Grep,Glob", "--allowedTools", "Read,Grep,Glob",
           "--no-session-persistence", "--add-dir", str(PROJECTS)]
    for d in mds:
        cmd += ["--add-dir", d]
    run_cwd = cwd if os.path.isdir(cwd) else str(HOME)
    out = subprocess.run(cmd, input=prompt, cwd=run_cwd, capture_output=True, text=True, timeout=600)
    if out.returncode != 0:
        raise RuntimeError(f"judge failed: {out.stderr.strip()[:300] or out.stdout[:300]}")
    res = json.loads(out.stdout)
    v = res.get("structured_output")
    if v is None:
        v = json.loads(res.get("result") or "{}")
    v["_cost_usd"] = res.get("total_cost_usd")
    return v


def send_reply(session_id, text):
    out = subprocess.run([SPIKE_BIN, "view", "reply", session_id], input=text,
                         capture_output=True, text=True, timeout=120)
    if out.returncode != 0:
        raise RuntimeError(f"reply failed: {out.stderr.strip()[:300]}")
    return out.stdout.strip()


def load_seen():
    try:
        return json.loads(SEEN.read_text())
    except (OSError, ValueError):
        return {}


def log(s, v, observe_only, acted):
    when = time.strftime("%Y-%m-%d %H:%M")
    entry = {"at": when, "session": s.get("session_id"), "name": s.get("name"),
             "project": s.get("project"), "state": s.get("state"), "needs": (s.get("needs") or "")[:400],
             "observe_only": observe_only, "acted": acted, **v}
    with LOG_JSONL.open("a") as f:
        f.write(json.dumps(entry) + "\n")
    icon = {"reply": "↩︎ would reply" if not entry["acted"] else "↩︎ replied",
            "hold_for_owner": "✋ hold for you", "leave": "· leave"}.get(v.get("verdict"), "?")
    if observe_only and v.get("verdict") == "reply":
        icon = "👁 watch-only (would reply)"
    lines = [f"### {when} · {s.get('name') or s.get('session_id')} ({s.get('project')})",
             f"- **Stuck on:** {v.get('stall')} — {(s.get('needs') or 'ended its turn').strip()[:300]}",
             f"- **Decision:** {icon} ({v.get('confidence')} confidence)"]
    if v.get("reply"):
        lines.append(f"- **Reply:** {v['reply'].strip()}")
    if v.get("owner_question"):
        lines.append(f"- **Question for you:** {v['owner_question'].strip()} _(type: {v.get('ask_type')})_")
    lines.append(f"- **Why:** {v.get('reason', '').strip()}")
    lines.append(f"- **Precedent:** {v.get('precedent', '').strip()}")
    if v.get("learned_rule"):
        lines.append(f"- **Rule it suggests:** {v['learned_rule'].strip()}")
    with LOG_MD.open("a") as f:
        f.write("\n".join(lines) + "\n\n")


def one_round(act, max_judges):
    STATE.mkdir(mode=0o700, exist_ok=True)
    seen = load_seen()
    now_ms = int(time.time() * 1000)
    work = []
    for s, mode in candidates(snapshot(), now_ms):
        sid = s.get("session_id")
        tail_text, last_assistant, nlines = tail(sid)
        if mode == "check_done" and not looks_stalled_done(last_assistant):
            continue
        key = hashlib.sha256(f"{sid}|{s.get('needs')}|{nlines}".encode()).hexdigest()[:16]
        if seen.get(sid) == key:
            continue
        work.append((s, tail_text, key))
    done = 0
    with cf.ThreadPoolExecutor(max_workers=max_judges) as pool:
        futs = {pool.submit(judge, s, t): (s, key) for s, t, key in work}
        for fut in cf.as_completed(futs):
            s, key = futs[fut]
            try:
                v = fut.result()
            except Exception as e:  # noqa: BLE001 - spike: log and move on
                print(f"judge error for {s.get('name')}: {e}", file=sys.stderr)
                continue
            cwd = s.get("project_dir") or s.get("cwd") or ""
            observe_only = any(cwd.startswith(p) for p in OBSERVE_ONLY)
            acted = (act and not observe_only and v.get("verdict") == "reply"
                     and v.get("confidence") == "high" and (v.get("reply") or "").strip())
            if acted:
                try:
                    send_reply(s.get("session_id"), v["reply"].strip())
                except Exception as e:  # noqa: BLE001
                    print(f"reply error for {s.get('name')}: {e}", file=sys.stderr)
                    acted = False
            log(s, v, observe_only, bool(acted))
            seen[s.get("session_id")] = key
            SEEN.write_text(json.dumps(seen))
            done += 1
            print(f"{v.get('verdict'):>15}  {s.get('name')}")
    return done


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--once", action="store_true")
    ap.add_argument("--act", action="store_true")
    ap.add_argument("--every", type=int, default=180, help="seconds between rounds")
    ap.add_argument("--judges", type=int, default=2, help="judges at once")
    a = ap.parse_args()
    while True:
        try:
            n = one_round(a.act, a.judges)
            print(f"{time.strftime('%H:%M:%S')} round done, {n} decided", flush=True)
        except Exception as e:  # noqa: BLE001
            print(f"round failed: {e}", file=sys.stderr, flush=True)
        if a.once:
            return
        time.sleep(a.every)


if __name__ == "__main__":
    main()
