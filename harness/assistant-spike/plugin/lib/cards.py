"""The open questions as Claude Code's own question dialog, one at a time: what the phone can draw and answer. The phone's
answer reaches a dialog as one text, which answers its first question only, so each dialog has one."""
import json, re

from store import now

LATER, YOURS = "Not now", "You decide"


def plain(label):
    return re.sub(r"\s*\(recommended\)", "", label, flags=re.I).strip()


def call_for(q, at, of):
    told = {o.get("label"): o.get("description") or "" for o in q.get("told") or []}
    options = [{"label": plain(o) + (" (Recommended)" if q.get("pick") == n else ""), "description": told.get(o, "")} for n, o in enumerate(q["options"][:4], 1)] or \
              [{"label": YOURS, "description": "Or type your answer"}]
    if len(options) < 4:
        options.append({"label": LATER, "description": "It stays in the list"})
    text = q["text"] + (f"\n\n{q['why']}" if q.get("why") else "") + (f"\n\nIn Terminal, on {q['command']['on']}:\n{q['command']['text']}" if q.get("command") else "") + (f"\n\nAsked by {q['who']}" if q["who"] != "assistant" else "") + \
        (f"\n\n{'Pictures' if q['page']['pictures'] else 'What was said' if q['page'].get('said') else 'Links' if q['page'].get('links') else 'Its page'}: {q['page']['path']}" if q.get("page") else "")
    return {"questions": [{"question": text, "header": f"{at} of {of}", "multiSelect": False, "options": options}]}


def ask_next(store, fresh=False):
    """What the assistant is told to ask now, or None when no question is left in this round."""
    before = {"later": [], "done": 0} if fresh else store.read("cards.json", {"later": [], "done": 0})
    left = [q for q in store.asked() if q["id"] not in before["later"] and store.answerable(q)]
    if not left:
        store.write("cards.json", {})
        return None
    call = call_for(left[0], before["done"] + 1, before["done"] + len(left))
    store.write("cards.json", {**before, "qid": left[0]["id"], "call": call, "at": now()})
    return f"Call AskUserQuestion now with exactly this, and write nothing: {json.dumps(call, ensure_ascii=False)}"


def allowed(store, given):
    had = store.read("cards.json", {})
    return bool(had.get("call")) and now() - had["at"] < 900 and given.get("questions") == had["call"]["questions"]


def took(store, answer, hear):
    """The answer to the dialog, taken as if typed for its question; then the next one."""
    had = store.read("cards.json", {})
    q = next((q for q in store.asked() if q["id"] == had.get("qid")), None)
    told = ""
    if q and plain(answer) == LATER:
        had["later"].append(q["id"])
    elif q:
        n = next((n for n, o in enumerate(q["options"], 1) if plain(o).casefold() == plain(answer).casefold()), None)
        told = hear(f"{q['id']}: {n or answer}", store) or ""
    store.write("cards.json", {"later": had.get("later", []), "done": had.get("done", 0) + 1})
    more = ask_next(store)
    if more:
        return (told + "\nBut first the next question, while they are here. " if told else "") + more + " Act on the answers once none is left."
    return told + "\nThat was the last one. Act on every answer of this round now, then say in one line what you do with them."
