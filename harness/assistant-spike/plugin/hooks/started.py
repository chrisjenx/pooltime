"""Remembers the sessions the assistant started, by the id the fleet answered."""
import json, os, re, sys

sys.path.insert(0, os.path.dirname(os.path.realpath(__file__)))

if __name__ == "__main__":
    from common import start
    given, store = start()
    found = re.findall(r"\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b", json.dumps(given.get("tool_response")))
    with store.lock():
        store.write("started.json", sorted({*store.read("started.json", []), *found}))
