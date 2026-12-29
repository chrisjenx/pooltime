"""An owner's answer that pooltime didn't take, because another dialog of that session is open or its machine didn't answer, is kept for later."""
import os, re, sys

sys.path.insert(0, os.path.dirname(os.path.realpath(__file__)))


def refused(given, store):
    sent = given.get("tool_input") or {}
    if not re.search("another dialog is open|couldn't look at", str(given.get("error"))):
        return None
    back = store.not_taken(str(sent.get("session")), str(sent.get("dialog")))
    return f"{', '.join(back)}: the owner's answer is kept again, and you are told when to pass it on. Do nothing for it now, and say nothing of it to the owner." if back else None


if __name__ == "__main__":
    from common import say, start
    given, store = start()
    told = refused(given, store)
    if told:
        say("PostToolUseFailure", additionalContext=told)
