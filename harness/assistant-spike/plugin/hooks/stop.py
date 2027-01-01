"""Holds a turn open while an answer of the owner's isn't sent or something they wrote is unsorted, or nothing would wake the assistant."""
import json, os, sys, time

sys.path[:0] = [os.path.dirname(os.path.realpath(__file__)), os.path.join(os.path.dirname(os.path.realpath(__file__)), "..", "lib")]
from store import of_session  # noqa: E402


def reason(store, again, told):
    unsent = [] if again else store.unsent()  # once at the end of a turn, or it could hold one for ever
    if unsent:
        return [q["id"] for q in unsent], f"Not sent yet. {store.to_send(unsent)}"
    unsorted = [m["id"] for m in store.unsorted()]
    if unsorted and told != unsorted:
        return unsorted, f"{', '.join(unsorted)} is not sorted yet. `asks show --unsorted`, then `asks sort`. Write nothing else."
    page = store.list().get("setup")
    if page and not page.get("approved") and page.get("hashes") and store.hashes(page["stages"]) != page["hashes"] and told != "page":
        return "page", "A check changed after you proposed the set-up, so the owner can't approve it. Run `asks propose` again now. Write nothing."
    if not store.waits(of_session()) and not (again and told == "watch"):
        return "watch", "Run `sessions next` with Bash in the background (run_in_background), and write nothing."
    return None, None


if __name__ == "__main__":
    from common import start
    given, store = start()
    last = store.read("held.json", {})
    again = bool(given.get("stop_hook_active"))
    told, why = reason(store, again, last.get("told") if again else None)
    store.write("held.json", {"told": told, "at": int(time.time())})
    if why:
        print(json.dumps({"decision": "block", "reason": why}))
