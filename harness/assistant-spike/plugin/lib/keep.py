"""Keeps an assistant's session up. `assistant keep` runs it once a minute, from outside: a session that is gone can't look after itself.
It starts one that is down again, with its conversation; it starts one that runs an older role again, at a quiet moment; and it says so to the
owner only when that didn't work. What a started session does first is its own part (`listen` in hooks/register.tsx)."""
import glob, json, os, re, subprocess, time

from store import Store, lives, now

HERE = os.path.dirname(os.path.realpath(__file__))
ROLE = ("agents/assistant.md", "hooks/hooks.json", ".claude-plugin/plugin.json")  # what counts only from a start on
GONE = 45  # seconds without a process before it counts as down: Claude Code brings back one that crashed by itself
DEAF = 900  # seconds idle with nobody waiting for news, though the session was told to start that again meanwhile
TRIES, BETWEEN, SLOWLY = 3, 180, 3600
OVERDUE = 24 * 3600  # a new role that found no quiet moment for this long
STILL, LEFT = 60, 600  # seconds since the session, and since the owner, last did anything


def run(command, **more):
    try:
        return subprocess.run(command, capture_output=True, text=True, timeout=120, **more)
    except (OSError, subprocess.TimeoutExpired) as why:
        return subprocess.CompletedProcess(command, 1, "", f"{type(why).__name__}: {why}")


def same(one):
    """Whether the process is still the one that wrote the record: after a restart of the machine its number may be another's."""
    began = str(one.get("procStart") or "")
    if not re.match(r"[A-Z][a-z]{2} ", began):
        return True
    said = run(["ps", "-o", "lstart=", "-p", str(one["pid"])], env={**os.environ, "TZ": "UTC", "LC_ALL": "C"}).stdout
    return not said.strip() or said.split() == began.split()


def process(home, job):
    """Claude Code's own record of the session's process, or None when none runs."""
    for path in glob.glob(os.path.join(home, "sessions", "*.json")):
        try:
            with open(path, encoding="utf-8") as f:
                one = json.load(f)
        except (OSError, ValueError):
            continue
        if one.get("jobId") == job and not one.get("pooltimePeer") and lives(one.get("pid")) and same(one):
            return one
    return None


def job_of(home, job):
    try:
        with open(os.path.join(home, "jobs", job, "state.json"), encoding="utf-8") as f:
            return json.load(f)
    except (OSError, ValueError):
        return None


def role_since(plugin):
    """When the files that count only from a start on were last put there: also a file moved over the old one."""
    return max(max(s.st_mtime, s.st_ctime) for s in (os.stat(os.path.join(plugin, f)) for f in ROLE))


def written(home, sid):
    return max((os.path.getmtime(p) for p in glob.glob(os.path.join(home, "projects", "*", glob.escape(sid or "?") + ".jsonl"))), default=0)


def quiet(store, home, proc, job):
    """Why it can't be started again now, or None: no turn, no dialog, nothing half done by it or by the owner."""
    here, needs = store.read("here.json", {}), str(job.get("needs") or "")
    if proc.get("status") not in ("idle", "shell") or here.get("busy") is not False:
        return "it is in a turn or at a dialog"
    if here.get("pid") != proc["pid"] or now() - here.get("at", 0) > 25:
        return "it doesn't say what it is at"
    if needs.startswith(("approve ", "answer: ")) or job.get("block"):
        return "a dialog is open"
    if here.get("draft"):
        return "the owner has something typed there"
    typed = max((m["at"] for m in store.messages() if m["source"] == "owner"), default=0)
    if now() - max(here.get("used") or 0, typed) < LEFT:
        return "the owner is at it"
    if store.unsorted():
        return "something of the owner's isn't sorted"
    if not store.waits(proc["pid"]):
        return "it doesn't wait for news"
    if [x for x in job.get("fan") or [] if "sessions next" not in str(x.get("label"))] or (job.get("inFlight") or {}).get("tasks", 0) > 1:
        return "something else runs in it"
    if time.time() - written(home, proc.get("sessionId")) < STILL:
        return "it did something just now"
    return None


def down(store, proc, had):
    """(what is wrong, since when), or None."""
    if not proc:
        return "its session doesn't run", had.get("gone") or now()
    if proc.get("status") not in ("idle", "shell") or store.waits(proc["pid"], 120):
        return None
    return "it doesn't wait for news", had.get("deaf") or now()


def elsewhere(store, home, sid):
    """Whether it runs on another machine, by pooltime's record of the sessions there or by the last look: moved, not down."""
    for path in glob.glob(os.path.join(home, "sessions", "*.json")) if sid else []:
        try:
            with open(path, encoding="utf-8") as f:
                one = json.load(f)
        except (OSError, ValueError):
            continue
        if one.get("pooltimePeer") and one.get("sessionId") == sid and lives(one.get("pid")):
            return True
    return ((store.read("collect.json", {}).get("me") or {}).get("machine") or ".") != "."


def start_again(store, home, launch):
    """With its conversation. Claude Code forgets the job when somebody removed it, not the conversation."""
    s, sid = store.settings(), store.read("keep.json", {}).get("sid")
    env = {**os.environ, "CLAUDE_CONFIG_DIR": home}
    if job_of(home, s["job"]) or not sid:
        done = run(["claude", "respawn", s["job"]], env=env, cwd=os.path.expanduser("~"))
        return None if done.returncode == 0 else (done.stderr or done.stdout).strip()[-300:] or "claude respawn failed"
    return launch(store, sid)


def tell(store, what):
    """The owner is told by the other assistant (it looks at `failed`). With none that works, a session of its own says it. None: nobody could."""
    s = store.settings()
    for folder in s.get("watch_over") or []:
        other = Store(folder)
        home = os.path.expanduser(other.settings().get("profile") or "")
        proc = process(home, other.settings().get("job")) if other.settings().get("on") else None
        if proc and other.waits(proc["pid"], 120):
            return "the other assistant"
    text = (f"The {s['assistant']} is down: {what}. Starting it again by itself didn't work. Call the tool fleet_needs_you with exactly this: \"The {s['assistant']} is down and can't be "
            f"started again: {what}\". Then end your turn with that one sentence. Change nothing and try no repair before the owner asks you to.")
    done = run(["claude", "--bg", "--name", f"{s['assistant']} is down", "--model", "sonnet", "--", text], env={**os.environ, "CLAUDE_CONFIG_DIR": os.path.expanduser(s["profile"])}, cwd=s["repo"])
    return "a session of its own" if done.returncode == 0 else None


def note(store, what):
    store.add_line("keep.log", {"at": now(), "what": what})


def look(store, launch, plugin=os.path.dirname(HERE)):
    """One look at one assistant. What was done, or None."""
    s = store.settings()
    if not s.get("on") or not re.fullmatch(r"[0-9a-f]{8}", s.get("job") or ""):
        return None
    home, had = os.path.expanduser(s["profile"]), store.read("keep.json", {})
    if had.get("job") != s["job"]:
        had = {"job": s["job"]}
    if elsewhere(store, home, had.get("sid")):
        store.write("keep.json", {**had, "at": now(), "gone": None, "deaf": None})
        return None
    proc, job = process(home, s["job"]), job_of(home, s["job"]) or {}
    had.update(at=now(), sid=(proc or job).get("sessionId") or had.get("sid"))
    had["name"] = job.get("name") or had.get("name")  # the owner may have given it another
    wrong, did = down(store, proc, had), None
    kind = None if not wrong else "gone" if not proc else "deaf"
    for k in ("gone", "deaf"):
        had[k] = wrong[1] if kind == k else None
    if kind == "deaf" and store.read("here.json", {}).get("draft"):
        pass  # what the owner has typed there would be lost
    elif wrong and now() - wrong[1] >= (GONE if kind == "gone" else DEAF):
        tries = had.get("tries") or []
        if len(tries) >= TRIES and now() - tries[-1] >= BETWEEN and not had.get("told") and now() - (had.get("told_at") or 0) >= SLOWLY:
            had["failed"] = had.get("failed") or f"{wrong[0]}{': ' + had['why'] if had.get('why') else ''}"
            store.write("keep.json", had)  # before it is told: the other assistant reads it here
            had.update(told=tell(store, had["failed"]), told_at=now())  # again in an hour when nobody could: it may have been slow, not failed
            if had["told"]:
                note(store, f"gave up, told by {had['told']}: {had['failed']}")
        if not tries or now() - tries[-1] >= (BETWEEN if len(tries) < TRIES else SLOWLY):
            store.write("keep.json", had)
            had["why"] = start_again(store, home, launch)
            had["tries"] = [*tries, now()][-10:]
            if kind == "deaf":
                had["deaf"] = now()
            did = f"started again ({wrong[0]})" + (f", which failed: {had['why']}" if had["why"] else "")
    elif not wrong and (had.get("tries") or had.get("failed")) and store.waits(proc["pid"]):
        note(store, "up again, and it waits for news")
        had.update(tries=[], failed=None, told=None, told_at=None, why=None)
    elif not wrong and role_since(plugin) > proc.get("startedAt", 0) / 1000:
        had["old"] = had.get("old") or now()
        had["not_now"] = quiet(store, home, proc, job)
        if not had["not_now"] and now() - (had.get("renewed") or 0) > SLOWLY:
            had["renewed"] = now()
            had["why"] = start_again(store, home, launch)
            did = "started again for its new role" + (f", which failed: {had['why']}" if had["why"] else "")
        elif now() - had["old"] > OVERDUE and not had.get("overdue"):
            had["overdue"] = f"its new role doesn't reach it: {had.get('why') or had['not_now'] or 'it was started again and still runs the old one'}"
            store.write("keep.json", had)
            note(store, f"told by {tell(store, had['overdue']) or 'nobody'}: {had['overdue']}")
    elif not wrong:
        had.update(old=None, not_now=None, renewed=None, overdue=None)
    store.write("keep.json", had)
    if did:
        note(store, did)
    return did
