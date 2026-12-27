"""Keeps the assistant to delegating. Against drift, not against malice: a check script can do what a shell can."""
import json, os, re, shlex, sys

sys.path.insert(0, os.path.dirname(os.path.realpath(__file__)))

ONLY = "You only delegate. Hand this to a session."
READS = {"ls", "cat", "head", "tail", "wc", "grep"}
GIT = {"log", "show", "diff", "status", "fetch"}
GH = {"pr": {"view", "list", "diff", "checks", "status"}, "run": {"view", "list"}, "release": {"view", "list"},
      "issue": {"view", "list", "status", "create", "comment", "edit", "close"}}
TOOLS = {"Read", "Grep", "Glob", "LSP", "SendMessage", "ListAgents", "ToolSearch", "TaskOutput", "TaskStop", "BashOutput",
         "KillShell", "WebFetch", "WebSearch", "CronList", "CronDelete", "PushNotification"}
FLEET = {"fleet_machines", "fleet_start", "fleet_tag", "fleet_needs_you", "fleet_stop", "fleet_remove"}
READING = re.compile(r"^(get|list|search|read|query|view|retrieve|describe|resolve|find|fetch|pool_|usage_|recent_|explain_)", re.I)


def split(command):
    """The commands in one line, each as its words, or why it can't be read. They may be joined; nothing is written to a file."""
    command = re.sub(r"\s2>(&1|/dev/null)(?=[\s;|&]|$)", " ", command)
    parts, begin, quote, i = [], 0, None, 0
    while i < len(command):
        c = command[i]
        if quote != "'" and (c == "`" or command.startswith("$(", i) or command.startswith("${", i)):
            return None, "no command inside a command"
        if c == "\\" and quote != "'":
            i += 2
            continue
        if quote:
            quote = None if c == quote else quote
        elif c in "'\"":
            quote = c
        elif c in "<>()":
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
        return None if not args or args[0] in ("peek", "safe-to-remove", "list") else ONLY
    if name in ("pwd", "true", "echo", "sort", "uniq", "date"):
        return ONLY if any(a.startswith(("-o", "--output")) for a in args) else None
    if name in READS:
        roots = [cwd, store.dir, store.settings().get("repo") or cwd]
        if name == "tail" and any(re.match(r"-\w*f|--follow", a, re.I) for a in args):
            return "`tail -f` never ends. `sessions next` waits for news."
        paths = [a for a in args if not a.startswith("-")][1 if name == "grep" else 0:]
        out = [p for p in paths if not inside(p, roots, cwd) and not p.isdigit()]
        return f"Outside the project and the list: {out[0]}. `sessions peek NAME` reads a session." if out else None
    if name == "git":
        if any(a.startswith(("--output", "--ext-diff", "-c", "--exec", "--upload-pack", "-C")) for a in args):
            return ONLY
        if args[:1] and args[0] in GIT or args[:2] in (["branch", "--list"], ["worktree", "list"], ["remote", "-v"]):
            return None
        return ONLY
    if name == "gh":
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


def removing(given, store):
    """A session it started, seen to be safe in the last ten minutes."""
    import time
    which = str(given.get("session", ""))
    seen = store.read("safe.json", {}).get(which)
    known = next((s for s in store.read("sessions.json", {"sessions": []})["sessions"] if which in (s["name"], s["id"], s.get("job"))), None)
    if not known or known["name"] not in store.read("started.json", []):
        return "You didn't start this session. Ask the owner with `asks question`."
    if not seen or not seen["safe"] or time.time() - seen["at"] > 600:
        return f"Run `sessions safe-to-remove \"{known['name']}\"` first."


def verdict(tool, given, store, cwd):
    if tool in store.settings().get("refuse", []):
        return "Not in this try-out. Go on without it."
    if tool == "Bash":
        return bash(given.get("command", ""), store, cwd)
    if tool in ("Write", "Edit"):
        ok = inside(given.get("file_path", ""), [store.path("checks"), store.path("drafts")], cwd)
        return None if ok else ONLY + f" You write only in {store.path('drafts')} and {store.path('checks')}."
    if tool == "Agent":
        return None if given.get("subagent_type") == "Explore" else "Only Explore. " + ONLY
    if tool == "AskUserQuestion":
        return "An open dialog would stop you from hearing anything. Use `asks question`."
    if tool in TOOLS:
        return None
    if tool.startswith("mcp__"):
        name = tool.split("__")[-1]
        if name in ("fleet_stop", "fleet_remove"):
            return removing(given, store)
        if name in FLEET or READING.match(name) or tool in store.settings().get("tracker_tools", []):
            return None
    return ONLY


if __name__ == "__main__":
    from common import say, start
    given, store = start()
    try:
        no = verdict(given["tool_name"], given.get("tool_input") or {}, store, given.get("cwd") or os.getcwd())
    except Exception as why:  # noqa: BLE001 - whatever goes wrong here refuses
        no = f"The guard failed: {why}"
    if no:
        say("PreToolUse", permissionDecision="deny", permissionDecisionReason=no)
    if given["tool_name"].endswith("fleet_start") and given["tool_input"].get("name"):
        with store.lock():
            names = store.read("started.json", [])
            store.write("started.json", sorted({*names, given["tool_input"]["name"]}))
