"""The owner answered a question the assistant put to them as a dialog."""
import os, sys

sys.path.insert(0, os.path.dirname(os.path.realpath(__file__)))

if __name__ == "__main__":
    from common import say, start
    given, store = start()
    from cards import took
    from hear import hear
    got = given.get("tool_response") or {}
    answers = list((got.get("answers") or {}).values()) if isinstance(got, dict) else []
    if answers and isinstance(answers[0], str) and answers[0].strip():
        say("PostToolUse", additionalContext=took(store, answers[0].strip(), hear))
