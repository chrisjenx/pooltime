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
    """The words of one plain command, or why it isn't one."""
    quote, i = None, 0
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
        elif c in ";&|<>\n":
            return None, "one command at a time, and nothing written to files"
        i += 1
    try:
        return shlex.split(command), None
    except ValueError as why:
        return None, str(why)


def inside(path, roots, cwd):
    path = os.path.realpath(os.path.join(cwd, os.path.expanduser(path)))
    return any(path == r or path.startswith(r + os.sep) for r in map(os.path.realpath, roots))


def bash(command, store, cwd):
    words, why = split(command.strip())
    if why:
        return why
    if not words:
        return "nothing to run"
    name, args = words[0], words[1:]
    if name == "asks":
        return "Only the owner approves and only a person rebuilds." if args[:1] in (["rebuild"], ["approve"]) else None
    if name == "sessions":
        return None if args[:1] and args[0] in ("next", "peek", "safe-to-remove", "list") else ONLY
    if name in READS:
        roots = [cwd, store.dir, store.settings().get("repo") or cwd]
        if any(a.startswith("-") and name == "tail" and "f" in a.lstrip("-")[:1] for a in args):
            return "`tail -f` never ends. `sessions next` waits for news."
        paths = [a for a in args if not a.startswith("-")][1 if name == "grep" else 0:]
        out = [p for p in paths if not inside(p, roots, cwd)]
        return f"Outside the project and the list: {out[0]}. `sessions peek NAME` reads a session." if out else None
    if name == "git":
        if any(a.startswith(("--output", "--ext-diff", "-c", "--exec", "--upload-pack", "-C")) for a in args):
            return ONLY
        if args[:1] and args[0] in GIT or args[:2] in (["branch", "--list"], ["worktree", "list"]):
            return None
        return ONLY
    if name == "gh":
        return None if len(args) > 1 and args[1] in GH.get(args[0], ()) and "--web" not in args else ONLY
    return ONLY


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
