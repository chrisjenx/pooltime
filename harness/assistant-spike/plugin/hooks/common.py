import json, os, sys

HERE = os.path.dirname(os.path.realpath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "lib"))
from store import Store  # noqa: E402


def start():
    """The hook's input and the list, or an end when this isn't an assistant. Only its own session has ASKS_DIR. What a
    subagent of it does is guarded too; what it is told and when it stops is not the owner's."""
    given = json.load(sys.stdin)
    folder = os.environ.get("ASKS_DIR")
    if not folder and str(given.get("agent_type", "")).endswith("crew:assistant") and given.get("hook_event_name") == "PreToolUse":
        say("PreToolUse", permissionDecision="deny", permissionDecisionReason="ASKS_DIR is missing: this assistant was not started by `assistant`.")
    if not folder or given.get("agent_id") and given.get("hook_event_name") != "PreToolUse":
        sys.exit(0)
    return given, Store(folder)


def say(event, **what):
    print(json.dumps({"hookSpecificOutput": {"hookEventName": event, **what}}))
    sys.exit(0)
