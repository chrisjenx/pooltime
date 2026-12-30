"""Remembers the sessions the assistant started, by the id the fleet answered, and whether it left one untagged and why."""
import json, os, re, sys

sys.path[:0] = [os.path.dirname(os.path.realpath(__file__)), os.path.join(os.path.dirname(os.path.realpath(__file__)), "..", "lib")]
from remote_read import NOT_TAGGED  # noqa: E402
from store import why_steered  # noqa: E402

if __name__ == "__main__":
    from common import start
    given, store = start()
    found = re.findall(r"\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b", json.dumps(given.get("tool_response")))
    with store.lock():
        store.write("started.json", sorted({*store.read("started.json", []), *found}))
        asked = given.get("tool_input") or {}
        if isinstance(asked.get("automated"), bool):
            store.write("starts.json", {**store.read("starts.json", {}), **{sid: {"automated": asked["automated"] and NOT_TAGGED not in json.dumps(given.get("tool_response")), "why": why_steered(asked.get("prompt", ""))} for sid in found}})
