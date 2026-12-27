"""Reads the sessions of one project on this machine. Runs there with `python3 -I -`; ASK is put before it. Only reads."""
import glob, json, os, re, subprocess, sys

TAIL = 300_000


def text_of(content):
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return "\n".join(b.get("text", "") for b in content if isinstance(b, dict) and b.get("type") == "text")
    return ""


def rows(data):
    for line in data.split(b"\n"):
        try:
            yield json.loads(line)
        except ValueError:
            pass


def from_owner(row):
    return (row.get("type") == "user" and (row.get("origin") or {}).get("kind") == "human" and not row.get("isMeta")
            and not row.get("isSidechain") and not row.get("isCompactSummary"))


def git(cwd, *args):
    try:
        done = subprocess.run(["git", "-C", cwd, *args], capture_output=True, text=True, timeout=5)
        return done.stdout.strip() if done.returncode == 0 else None
    except (OSError, subprocess.TimeoutExpired):
        return None


def project_of(cwd):
    url = git(cwd, "config", "--get", "remote.origin.url") or ""
    found = re.search(r"[:/]([^/:]+/[^/]+?)(?:\.git)?/?$", url)
    return found.group(1).lower() if found else None


def tail_of(path):
    """What it said last, and the questions of a dialog that is open."""
    with open(path, "rb") as f:
        f.seek(max(0, os.path.getsize(path) - TAIL))
        data = f.read()
    said, asked = "", {}
    for row in rows(data):
        if row.get("isSidechain"):
            continue
        content = (row.get("message") or {}).get("content")
        if row.get("type") == "assistant" and isinstance(content, list):
            said = text_of(content).strip() or said
            for b in content:
                if b.get("type") == "tool_use" and b.get("name") == "AskUserQuestion":
                    asked[b["id"]] = b["input"].get("questions", [])
        elif row.get("type") == "user" and isinstance(content, list):
            for b in content:
                if isinstance(b, dict) and b.get("type") == "tool_result":
                    asked.pop(b.get("tool_use_id"), None)
    return said, [{"key": key, "questions": q} for key, q in asked.items()]


def new_from_owner(path, offset, first_known):
    size, out = os.path.getsize(path), []
    if offset > size:  # rewritten
        offset = 0
    with open(path, "rb") as f:
        f.seek(offset)
        data = f.read(40_000_000)
    whole = data.rfind(b"\n") + 1
    for row in rows(data[:whole]):
        if from_owner(row):
            words = text_of(row["message"].get("content"))
            if words.strip() and not words.startswith("[Request interrupted"):
                out.append({"key": row.get("uuid"), "at": row.get("timestamp"), "text": words, "first": not first_known})
        if row.get("type") == "user":
            first_known = True
    return out, offset + whole


def read(ask):
    home, out, known = os.path.expanduser(ask["profile"]), [], {}
    for state in glob.glob(os.path.join(home, "jobs/*/state.json")):
        try:
            with open(state, encoding="utf-8") as f:
                job = json.load(f)
        except (OSError, ValueError):
            continue
        cwd = job.get("worktreePath") or job.get("cwd") or ""
        where = cwd if os.path.isdir(cwd) else job.get("cwd") or ""
        known.setdefault(where, project_of(where))
        sid = job.get("sessionId")
        if known[where] != ask["project"].lower() or not sid:
            continue
        kinds = (job.get("inFlight") or {}).get("kinds") or []
        found = {"id": sid, "job": os.path.basename(os.path.dirname(state)), "name": job.get("name") or sid[:8],
                 "state": job.get("state"), "tempo": job.get("tempo"), "needs": job.get("needs"), "detail": job.get("detail"),
                 "updated": job.get("updatedAt"), "cwd": cwd, "branch": job.get("worktreeBranch"), "running": kinds,
                 "prs": [c["href"] for c in job.get("children") or [] if c.get("kind") == "pr" and c.get("href")][-8:],
                 "said": "", "dialogs": [], "owner": [], "offset": 0}
        paths = glob.glob(os.path.join(home, "projects", "*", glob.escape(sid) + ".jsonl"))
        if paths:
            path = max(paths, key=os.path.getmtime)
            found["written"] = int(os.path.getmtime(path))
            found["said"], found["dialogs"] = tail_of(path)
            found["said"] = found["said"][-1500:]
            before = ask["offsets"].get(sid)
            if before is None and ask["first_look"]:
                found["offset"] = os.path.getsize(path)
            else:
                found["owner"], found["offset"] = new_from_owner(path, before or 0, bool(before))
        out.append(found)
    return {"sessions": out}


def peek(ask):
    for s in read({**ask, "offsets": {}, "first_look": True})["sessions"]:
        if ask["name"] in (s["name"], s["id"], s["job"]):
            cwd = s["cwd"]
            here = os.path.isdir(cwd) and git(cwd, "rev-parse", "--is-inside-work-tree") == "true"
            changed = git(cwd, "status", "--porcelain") if here else None
            s["git"] = {"branch": git(cwd, "branch", "--show-current"), "changed": changed.splitlines() if changed is not None else None,
                        "unpushed": (git(cwd, "log", "--oneline", "HEAD", "--not", "--remotes") or "").splitlines(),
                        "last": git(cwd, "log", "-1", "--format=%h %s (%cr)")} if here else None
            return s
    return None


if __name__ == "__main__":
    json.dump((peek if ASK.get("name") else read)(ASK), sys.stdout)  # noqa: F821 - put before this text
