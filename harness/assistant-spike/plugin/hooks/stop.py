"""Holds a turn open while something the owner wrote is unsorted, or nothing would wake the assistant."""
import json, os, sys, time

sys.path.insert(0, os.path.dirname(os.path.realpath(__file__)))


def reason(store, again, told):
    unsorted = [m["id"] for m in store.unsorted()]
    if unsorted and told != unsorted:
        return unsorted, f"{', '.join(unsorted)} is not sorted yet. `asks show --unsorted`, then `asks sort`. Write nothing else."
    page = store.list().get("setup")
    if page and not page.get("approved") and page.get("hashes") and store.hashes(page["stages"]) != page["hashes"] and told != "page":
        return "page", "A check changed after you proposed the set-up, so the owner can't approve it. Run `asks propose` again now. Write nothing."
    waiting = store.read("waiting.json", {})
    waits = alive(waiting.get("pid")) and time.time() - waiting.get("beat", 0) < 60
    if not waits and not (again and told == "watch"):
        return "watch", "Run `sessions next` with Bash in the background (run_in_background), and write nothing."
    return None, None


def alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except (TypeError, ProcessLookupError):
        return False
    except PermissionError:
        return True


if __name__ == "__main__":
    from common import start
    given, store = start()
    last = store.read("held.json", {})
    again = bool(given.get("stop_hook_active"))
    told, why = reason(store, again, last.get("told") if again else None)
    store.write("held.json", {"told": told, "at": int(time.time())})
    if why:
        print(json.dumps({"decision": "block", "reason": why}))
