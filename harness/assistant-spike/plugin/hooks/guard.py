"""Keeps the assistant to delegating. Against drift, not against malice: a check script can do what a shell can."""
import calendar, glob, json, os, re, shlex, sys, time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.realpath(__file__)), "..", "lib"))
from store import ONE_JOB, settled_here, squash, why_steered  # noqa: E402

sys.path.insert(0, os.path.dirname(os.path.realpath(__file__)))

ONLY = "You only delegate. Hand this to a session."
READS = {"ls", "cat", "head", "tail", "wc", "grep"}
GIT = {"log", "show", "diff", "status", "fetch"}
GH = {"pr": {"view", "list", "diff", "checks", "status"}, "run": {"view", "list"}, "release": {"view", "list"},
      "issue": {"view", "list", "status", "create", "comment", "edit", "close"}}
TOOLS = {"SubagentHandback", "LSP", "ListAgents", "ToolSearch", "TaskOutput", "TaskStop", "BashOutput",
         "KillShell", "WebFetch", "WebSearch", "CronList", "CronDelete", "PushNotification"}
FLEET = {"fleet_machines", "fleet_start", "fleet_tag", "fleet_needs_you", "fleet_stop", "fleet_remove"}
READING = re.compile(r"^(get|list|search|read|query|view|retrieve|describe|resolve[-_]library|find|fetch|pool_|usage_|recent_|explain_)", re.I)
HOME = "chrisjenx/pooltime"  # where these tools are kept. Its assistant, which mends them, is `mender` in settings.json


def split(command):
    """The commands in one line, each as its words, or why it can't be read. They may be joined; nothing is written to a file."""
    command = re.sub(r"\s2>(&1|/dev/null)(?=[\s;|&]|$)", " ", command)
    parts, begin, quote, i = [], 0, None, 0
    while i < len(command):
        c = command[i]
        if quote != "'" and c in "`$":
            return None, "no variables and no command inside a command; put text with $ or ` in single quotes"
        if c == "\\" and quote != "'":
            i += 2
            continue
        if quote:
            quote = None if c == quote else quote
        elif c in "'\"":
            quote = c
        elif c in "<>(){}":
            return None, "nothing is read from or written to files this way"
        elif c in ";|&\n":
            wide = 2 if command[i:i + 2] in ("&&", "||") else 1
            if c == "&" and wide == 1:
                return None, "use run_in_background, not &"
            parts.append(command[begin:i])
            i += wide
            begin = i
            continue
        i += 1
    parts.append(command[begin:])
    try:
        return [w for w in map(shlex.split, parts) if w], None
    except ValueError as why:
        return None, str(why)


SECRET = re.compile(r"(^|/)(\.env[^/]*|\.netrc|\.npmrc|\.pypirc|\.git-credentials|id_[a-z0-9]+|[^/]*\.(pem|key|p12|jks|keystore)|[^/]*credentials?[^/]*|"
                    r"secrets?(\.[^/]*)?|local\.properties|hosts\.yml)(/|$)", re.I)


def may_read(path, store, cwd):
    """Why a file may not be read, or None."""
    settings = store.settings()
    profile = os.path.expanduser(settings.get("profile") or "~/.claude")
    memory = os.path.join(profile, "projects", re.sub(r"[^A-Za-z0-9]", "-", settings.get("repo_root") or settings.get("repo") or cwd), "memory")
    roots = [cwd, store.dir, settings.get("repo") or cwd, memory, "/tmp/claude-501", os.path.join(os.environ.get("TMPDIR", "/nowhere"), "pooltime-images")]
    if SECRET.search(os.path.realpath(os.path.join(cwd, os.path.expanduser(path)))) or SECRET.search(path):
        return "That may hold a secret."
    if not inside(path, roots, cwd):
        return f"Outside the project and the list: {path}. `sessions peek NAME` reads a session."


def inside(path, roots, cwd):
    path = os.path.realpath(os.path.join(cwd, os.path.expanduser(path)))
    return any(path == r or path.startswith(r + os.sep) for r in map(os.path.realpath, roots))


def bash(command, store, cwd):
    commands, why = split(command.strip())
    if why:
        return why
    for words in commands:
        no = one(words, store, cwd, piped=len(commands) > 1)
        if no:
            return f"`{' '.join(words)[:60]}`: {no}"
    return None if commands else "nothing to run"


def one(words, store, cwd, piped=False):
    name, args = words[0], words[1:]
    if name == "asks":
        return "Only the owner approves and only a person rebuilds." if args[:1] in (["rebuild"], ["approve"]) else None
    if name == "sessions":
        if args[:1] == ["next"]:
            return "run `sessions next` alone" if piped else None
        return None if not args or args[0] in ("look", "peek", "pictures", "safe-to-remove", "list", "mender", "leave-pr") else ONLY
    if name in ("pwd", "true", "echo", "date"):
        return None
    if name in ("sort", "uniq"):
        files = [a for a in args if not a.startswith("-")]
        return ONLY if files or any(a.startswith(("-o", "--o", "-T")) for a in args) else None
    if name in READS:
        if name == "grep" and any(re.match(r"-\w*f|--file", a) for a in args):
            return "no patterns from files"
        if name == "grep" and any(re.match(r"-[a-zA-Z]*[rRd]|--(recursive|deref|dir)", a) for a in args):
            return "search folders with the Grep tool; it leaves out what git ignores"
        if name == "tail" and any(re.match(r"-\w*f|--follow", a, re.I) for a in args):
            return "`tail -f` never ends. `sessions next` waits for news."
        paths = [a for a in args if not a.startswith("-")][1 if name == "grep" else 0:]
        if any(c in p for p in paths for c in "*?["):
            return "name each file; `*` can catch a secret one"
        return next(filter(None, (may_read(p, store, cwd) for p in paths if not p.isdigit())), None)
    if name == "git":
        if any(a.startswith(("--output", "--ext-diff", "--no-index", "-c", "--exec", "--upload-pack", "-C")) for a in args):
            return ONLY
        if any(SECRET.search(part) for a in args[1:] for part in a.split(":")):
            return "That may hold a secret."
        if args[:1] and args[0] in GIT or args[:2] in (["branch", "--list"], ["worktree", "list"], ["remote", "-v"]):
            return None
        return ONLY
    if name == "gh":
        files = [args[n + 1] for n, a in enumerate(args[:-1]) if a in ("-F", "--body-file")]
        files += [a.split("=", 1)[1] for a in args if a.startswith("--body-file=")] + [a[2:] for a in args if re.match(r"-F.", a)]
        if any(not inside(f, [store.path("drafts")], cwd) for f in files):
            return f"A text from a file comes from {store.path('drafts')}."
        return github(args, (store.settings().get("project") or "").lower())
    return ONLY


def github(args, project):
    for n, a in enumerate(args):
        where = args[n + 1] if a in ("-R", "--repo") and n + 1 < len(args) else a.split("=", 1)[1] if a.startswith("--repo=") else a[2:] if re.match(r"-R.", a) else None
        if where is None and re.match(r"https://github\.com/", a):
            where = "/".join(a.split("/")[3:5])
        if where is not None and where.lower().removeprefix("https://github.com/") != project:
            return f"Only this project's repository, {project}."
    if args[:1] == ["api"]:  # a plain read
        flags = {a.split("=")[0] for a in args[1:] if a.startswith("-")}
        return None if len(args) > 1 and args[1].lstrip("/").lower().startswith(f"repos/{project}/") and flags <= {"--jq", "-q", "--paginate"} else ONLY
    return None if args[:2] == ["repo", "view"] and len(args) < 3 or len(args) > 1 and args[1] in GH.get(args[0], ()) and "--web" not in args else ONLY


def known(store):
    return store.read("sessions.json", {"sessions": []})["sessions"]


def stopping(given, store):
    """To take away a dialog whose questions are all settled: a stopped session keeps its conversation, and a message wakes it. Any other stop is as strict as a removal."""
    refused, session = whose(given, store)
    if refused:
        return refused
    dialogs = session.get("dialogs") or []
    if not dialogs or session.get("prompt"):
        return safe(session, store)
    if session.get("running"):
        return f"It stands at its dialog, but a stop would end what runs in it ({', '.join(session['running'])}). Only the owner can close that dialog, there: its question belongs on the list."
    asked = [q for q in store.read("questions.json", []) if (q.get("key") or "").startswith(f"{session['id']}:")]
    for dialog in dialogs:
        its = [q for q in asked if q["key"].startswith(f"{session['id']}:{dialog}:")]
        # One that is over and was asked anew under another number goes by the newer: the owner's own answer to that waits for this stop.
        anew = {q["key"] for q in its if q["open"] and q.get("freed") and q.get("held")}
        its = [q for q in its if q["open"] or q["key"] not in anew]
        if not its or not all(settled_here(q) or q["open"] and q.get("freed") for q in its):
            return "Its dialog holds a question to the owner that isn't settled. Only when every one of them is outdated: `asks settle Q --why …`, then stop it."
    if any(q["open"] and not q.get("freed") for q in asked):
        return "The owner still has a question from it on the list."


def removing(given, store):
    """A session it started, named by its id, seen to be safe in the last two minutes."""
    refused, session = whose(given, store)
    return refused or safe(session, store)


def whose(given, store):
    """Why it may not touch this session, or the session."""
    which = str(given.get("session", ""))
    session = next((s for s in known(store) if which in (s["id"], s.get("job"))), None)
    if not session:
        named = [s for s in known(store) if s["name"] == which]
        return (f"Name it by its id: {', '.join(s['id'] for s in named)}" if named else "No session of this project has that id."), None
    if session["id"] not in store.read("started.json", []) and not store.settings().get("removes_all"):
        return "You didn't start this session. Ask the owner with `asks question`.", None
    if session.get("active") and session.get("tempo") != "blocked":
        return "It is working.", None
    return None, session


def safe(session, store):
    seen = store.read("safe.json", {}).get(session["id"])
    if not seen or not seen["safe"] or time.time() - seen["at"] > 120:
        return f"Run `sessions safe-to-remove \"{session['name']}\"` first."


def starting(given, store):
    project = (store.settings().get("project") or "").lower()
    wanted = str(given.get("project", "")).lower()
    if wanted not in (project, project.split("/")[-1]):
        return f"Only in this project: {project}."
    if any(s["name"] == given.get("name") for s in known(store)):
        return "A session has that name already. Take another name: one session, one job."
    prompt = squash(str(given.get("prompt", "")))
    if "done when:" not in prompt or squash(ONE_JOB) not in prompt:
        return f"One session, one job. End its prompt with a line `Done when: …` that can be checked, and with exactly this: {ONE_JOB}"
    if str(given.get("model", "")).lower() not in ("haiku", "sonnet", "opus"):
        return ("Choose the `model` for this job. sonnet: the usual for watching CI, merges and deploys, scheduled looks, clean-ups, docs and small clear fixes. "
                "opus: features, bugs whose cause isn't known, looks, anything with judgement in it. haiku: only copying and counting.")
    if store.settings().get("effort") and given.get("effort") not in ("low", "medium", "high", "xhigh"):
        return ("Choose the `effort` too. medium: nearly always. low: watching and looking things up. high: only where opus at medium has failed or would, "
                "an exceedingly difficult job; say why in the request's state.")
    if given.get("automated") is not True and not (given.get("automated") is False and why_steered(given.get("prompt", ""))):
        return ("Say with `automated` whether the owner needs to be in it. true: scheduled looks, quick fixes, clean-ups, research, anything they only want the result of; "
                "it folds away under Automated, on a remote machine. false: work they will want to look at and steer, like a new look or a feature still to be shaped. Then it stands among "
                "their own sessions, so say why in a line of its own in the prompt: `Not automated because: …`, in a few words.")


def tuning(given, store):
    """Model and effort of a session of this project, for the work it has left. What the owner picked, the tool itself leaves alone."""
    if not any(given.get("session") in (s["id"], s.get("job"), s["name"]) for s in known(store)):
        return "Only this project's sessions: `sessions list` has them."
    if not given.get("model") and not given.get("effort"):
        return "Say the `model`, the `effort`, or both."
    if given.get("model") and str(given["model"]).lower() not in ("haiku", "sonnet", "opus"):
        return "sonnet for watching and small clear work, opus for real work, haiku only for copying and counting."
    if given.get("effort") and given["effort"] not in ("low", "medium", "high", "xhigh"):
        return "low, medium, high or xhigh."


def tagging(given, store):
    """Only what it started itself: the owner's own sessions stay where they put them."""
    which = str(given.get("session", ""))
    session = next((s for s in known(store) if which in (s["id"], s.get("job"), s["name"])), None)
    if not session or session["id"] not in store.read("started.json", []):
        return "Only a session you started. The owner's own stay as they are."


def owed(to, hook):
    """Whether `to` is the address of a session of this profile that wrote here in the last day and has had no answer since: it gets one.
    Who wrote is what Claude Code itself noted beside the message, never what the message says."""
    path, wrote, sent, failed = hook.get("transcript_path") or "", None, [], set()
    if not to.startswith("uds:") or not path:
        return False
    home = os.path.dirname(os.path.dirname(os.path.dirname(path)))
    there = []
    for one in glob.glob(os.path.join(home, "sessions", "*.json")):
        try:
            with open(one, encoding="utf-8") as f:
                there.append(json.load(f).get("messagingSocketPath"))
        except (OSError, ValueError):
            continue
    if to[len("uds:"):] not in there:
        return False  # gone, or another profile's
    with open(path, "rb") as f:
        f.seek(max(0, os.path.getsize(path) - (8 << 20)))
        lines = f.read().decode("utf-8", "replace").splitlines()
    for text in lines:
        if to not in text and '"is_error":true' not in text.replace(" ", ""):
            continue
        try:
            row = json.loads(text)
        except ValueError:
            continue
        origin = row.get("origin") or (row.get("attachment") or {}).get("origin") or {}
        if row.get("type") in ("user", "attachment") and isinstance(origin, dict) and origin.get("kind") == "peer" and origin.get("from") == to:
            wrote, sent = row.get("timestamp") or "", []
            continue
        parts = (row.get("message") or {}).get("content")
        for x in parts if isinstance(parts, list) else []:
            if x.get("type") == "tool_use" and x.get("name") == "SendMessage" and (x.get("input") or {}).get("to") == to and x.get("id") != hook.get("tool_use_id"):
                sent.append(x["id"])
            elif x.get("type") == "tool_result" and x.get("is_error"):
                failed.add(x.get("tool_use_id"))
    if not wrote or set(sent) - failed:
        return False
    return time.time() - calendar.timegm(time.strptime(wrote[:19], "%Y-%m-%dT%H:%M:%S")) < 86400


def writing(given, store, hook):
    to = str(given.get("to", ""))
    if to and re.sub(r" \[[0-9a-f]+\]$", "", to) == store.settings().get("mender") and (store.settings().get("project") or "").lower() != HOME:
        return None  # a fault of these tools: allowed from other projects to this one, and not back
    if any(to in (s["name"], s["id"]) or to == f"{s['name']} ({s['machine']})" for s in known(store)):
        return None
    if len(to) > 5 and any(squash(to) in squash(m["text"]) for m in store.messages()[-8:] if m["source"] == "owner" and time.time() - m["at"] < 1800):
        return None  # the owner named it themselves, just now
    if owed(to, hook):
        return None
    return ("Only this project's sessions, by the name alone: `sessions list` has them. Another only when the owner names it in a message, or as the one answer to what it wrote you: "
            "to the address its message came from (`uds:…`).")


def answering(given, store):
    """Only what the owner answered here, to the very question."""
    which = str(given.get("session", ""))
    ids = {s["id"] for s in known(store) if which in (s["id"], s["name"], s.get("job"))}
    answers, dialog = given.get("answers"), given.get("dialog")
    dialog = re.sub(r"^unwritten:", "unwritten-", dialog) if isinstance(dialog, str) else dialog  # as keys have it here
    if given.get("skipped") or set(given) - {"session", "dialog", "from", "answers"}:
        return "Only the session, its dialog, from and the answers: exactly what you were given to send."
    if not ids or not isinstance(answers, list) or not answers:
        return "Name the session by its id, with its answers."
    for a in answers:
        said = [q["answer"] for q in store.read("questions.json", []) if q.get("given") and q["text"] == a.get("question") and (q.get("key") or "").split(":")[0] in ids and dialog in (None, q["key"].split(":")[1])]
        gives = a.get("words") or "".join(a.get("picked") or [])
        if a.get("note") or a.get("words") and a.get("picked") or gives not in said:
            return "Only the owner's own answer to that very question, in their exact words, and nothing beside it."
    names = {a.get("question") for a in answers}
    if any(q["text"] not in names for q in store.read("questions.json", []) if dialog and q["open"] and (q.get("key") or "").startswith(tuple(f"{i}:{dialog}:" for i in ids))):
        return "That dialog has a question the owner has not answered yet, and sending closes it. You are told when all are answered."


def verdict(tool, given, store, cwd, hook=None):
    if tool in store.settings().get("refuse", []):
        return "Not in this try-out. Go on without it."
    if tool == "Bash":
        return bash(given.get("command", ""), store, cwd)
    if tool in ("Read", "Grep", "Glob"):
        if any(SECRET.search(str(given.get(k) or "")) for k in (("glob",) if tool == "Grep" else ("pattern",) if tool == "Glob" else ())):
            return "That may hold a secret."
        return may_read(given.get("file_path") or given.get("path") or cwd, store, cwd)
    if tool == "SendMessage":
        return writing(given, store, hook or {})
    if tool in ("Write", "Edit"):
        ok = inside(given.get("file_path", ""), [store.path("checks"), store.path("drafts")], cwd)
        return None if ok else ONLY + f" You write only in {store.path('drafts')} and {store.path('checks')}."
    if tool == "Agent":
        return None if given.get("subagent_type") == "Explore" else "Only Explore. " + ONLY
    if tool == "AskUserQuestion":
        from cards import allowed
        return None if allowed(store, given) else "An open dialog stops you from hearing anything. Use `asks question`; only when the owner says `ask me`, exactly what you are given to ask."
    if tool in TOOLS:
        return None
    if tool.startswith("mcp__"):
        name = tool.split("__")[-1]
        if name == "fleet_stop":
            return stopping(given, store)
        if name == "fleet_remove":
            return removing(given, store)
        if name == "fleet_tag":
            return tagging(given, store)
        if name == "fleet_answer":
            return answering(given, store)
        if name == "fleet_start":
            return starting(given, store)
        if name == "fleet_tune":
            return tuning(given, store)
        if name in FLEET or READING.match(name) or tool in store.settings().get("tracker_tools", []):
            return None
    return ONLY


if __name__ == "__main__":
    from common import say, start
    given, store = start()
    try:
        no = verdict(given["tool_name"], given.get("tool_input") or {}, store, given.get("cwd") or os.getcwd(), given)
        if not no and given["tool_name"].endswith("__fleet_answer"):
            store.sent(given["tool_input"].get("dialog"))
    except Exception as why:  # noqa: BLE001 - whatever goes wrong here refuses
        no = f"The guard failed: {why}"
    if no:
        say("PreToolUse", permissionDecision="deny", permissionDecisionReason=no)
