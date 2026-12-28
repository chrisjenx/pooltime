"""Keeps what the owner types before the assistant reads it."""
import json, os, re, subprocess, sys, time

sys.path.insert(0, os.path.dirname(os.path.realpath(__file__)))
sys.path.insert(0, os.path.join(os.path.dirname(os.path.realpath(__file__)), "..", "lib"))
from remote_read import from_pooltime  # noqa: E402
from store import in_dialog, squash  # noqa: E402
TAGGED = re.compile(r"^\s*(<(assistant-start|cross-session-message|agent-message|task-notification|system-reminder|local-command|command-)|\[SYSTEM NOTIFICATION|"
                    r"\[Cross-session|This session is being continued)")
APPROVAL = set("approve approved approving yes yep ok okay i i've it this that the setup page again now please all both looks good to me".split())
COMMAND = re.compile(r"^\s*/([a-z][\w:-]*\s*$|(compact|model|effort|pane|rename|crew:\S+|loop|context|clear|btw)\s)")
PICTURE = re.compile(r"\[Image[^\]]*?source: ([^\]]+)\]|(?<![\w/])((?:~|/)[^\s'\"\]]+\.(?:png|jpe?g|gif|webp))", re.I)


def approve(store):
    """The set-up page as the owner last saw it, with the checks as they are now."""
    page = store.list().get("setup")
    if not page or page.get("approved"):
        return "There is no set-up page to approve."
    if store.hashes(page["stages"]) != page.get("hashes"):
        return "Not approved: a check was changed after the owner saw the page. Propose it again and say so in one line."
    with store.lock():
        store.write("settings.json", {**store.settings(), "approved": list(page["hashes"].values())})

    def apply(data):
        data["stages"] = [{k: s[k] for k in ("name", "group", "check", "kinds", "out") if s.get(k)} for s in page["stages"]]
        data["setup"]["approved"] = True
        for r in data["requests"]:
            store.move_on(data, r)
        return []
    store.change("approved", apply)
    picks = [f"{q['text']} {q['options'][q['pick'] - 1]}" for q in page.get("questions", []) if q.get("pick")]
    return "The owner approved the set-up page. Take on its sessions and requests now." + (f" With it they took your picks: {'; '.join(picks)}." if picks else "")


def about_rules(word, store):
    """`undo D2` and `end L1`: the owner takes back what was decided for them, or the rule."""
    found = re.fullmatch(r"(undo|end) ([dl]\d+)\b[:,]?\s*(.*)", word, re.S)
    if not found:
        return None
    name, key = ("decided.json", "undone") if found[2][0] == "d" else ("rules.json", "ended")
    with store.lock():
        had = store.read(name, [])
        one = next((x for x in had if x["id"].lower() == found[2]), None)
        if not one:
            return None
        one[key] = {"at": int(time.time()), "said": found[3]}
        store.write(name, had)
    if key == "ended":
        return f"The owner ended the rule {one['id']}: {one['text']}. Ask again from now on. Undo nothing they didn't name."
    return (f"The owner takes back {one['id']} ({one['text']} → {one['answer']}, by {one['rule']}).{' They say: ' + found[3] if found[3] else ''} Have it undone now, "
            f"and if the rule was wrong for this, propose better words for it.")


def hold(store, q, answer):
    """For an open dialog: kept until it can be handed over, with the answers to the dialog's other questions."""
    if q.get("stuck"):
        return (f"The owner answered {q['id']} here ({answer}), but {q['who']} can take an answer only in its own window: it runs since before pooltime could pass one on. Nothing has reached it. "
                f"Tell them in one line, now: open {q['who']} from the list and answer there. Don't pass the answer on in any other way, don't ask anyone else to, and don't say it is answered.")
    store.hold(q["id"], answer)
    return store.hand_over(q["id"]) or (
        f"The owner answered {q['id']}, which {q['who']} asked ({q['text']}): {answer}. It is kept in the list. That session is at an open dialog, which takes no message: "
        f"send it nothing. You are told when it can be passed on. It is no new request; write nothing.")


def pass_on(q, answer):
    """Which question it answers and whose words it is: the bare words told a session neither, and it asked the owner again."""
    words = f"The owner answered your question on my list.\nYour question: {q['text']}\nTheir answer, word for word: {answer}"
    return "" if q["who"] == "assistant" else (f"{q['who']} asked it and waits. Pass it on now, before anything else: SendMessage to \"{q['who']}\" with exactly this, adding nothing: {json.dumps(words, ensure_ascii=False)}. "
                                               "If it doesn't get there, say so in one line.")


def meant(text, store):
    """The open question that a message without its `Q7:` answers: it starts with an option's words, with or without its number.
    `1 thing I saw` is no answer, and words that fit two questions are left to the assistant."""
    found = re.match(r"\s*(?:([1-9])[\s.:,)-]+)?(\S.*)", text, re.S)
    if not found:
        return None
    fits = []
    for q in store.pressed() + store.asked() + store.held():
        for n, option in enumerate(q["options"], 1):
            plain = re.sub(r"\s*\(recommended\)", "", option, flags=re.I)
            words = [re.escape(w) for w in re.findall(r"\w+", plain)]
            if len(words) > (0 if found[1] else 1) and found[1] in (None, str(n)):
                rest = re.match(r"\W*" + r"\W+".join(words) + r"(?!\w)(.*)", found[2], re.I | re.S)
                if rest:
                    fits.append((q["id"], text.strip() if re.search(r"\w", rest[1]) else str(n)))
    return fits[0] if len({f[0] for f in fits}) == 1 else None


def hear(text, store, images=()):
    """What the assistant is told about it, or None when it isn't the owner's."""
    if TAGGED.match(text) or from_pooltime(text) or not text.strip() or COMMAND.match(text):
        return None
    word = text.strip().lower().rstrip(".!")
    said = re.findall(r"[a-z']+", word.replace("set-up", "setup").replace("set up", "setup"))
    if said and {"approve", "approved"} & set(said) and set(said) <= APPROVAL:
        return approve(store)
    if word in ("ask me", "ask", "questions", "what do you need from me", "what do you need from me?"):
        from cards import ask_next
        return ask_next(store, fresh=True) or "Say in one line that nothing waits for their answer."
    if word == "list":
        asks = os.path.join(os.path.dirname(os.path.realpath(__file__)), "..", "bin", "asks")
        short = subprocess.run([sys.executable, "-I", asks, "show", "--short"], capture_output=True, text=True,
                               env={**os.environ, "ASKS_DIR": store.dir}).stdout
        return f"The owner wants the open list. Answer with exactly this and nothing else:\n{short}"
    ruled = about_rules(word, store)
    if ruled:
        store.hear(text, note=True)
        return ruled
    named = None if re.match(r"\s*q\d+\b", text, re.I) else meant(text, store)
    if named and named[1].isdigit():
        word = f"{named[0]}: {named[1]}".lower()
    number = re.fullmatch(r"(?:(q\d+)(?:\s*[:.,-]\s*|\s+))?([1-9])", word)
    if number:
        which, word = number.groups()
        early = sorted((q for q in store.pressed() if (q["id"].lower() == which if which else q["pressed"].get("bare") == word)), key=lambda q: q["pressed"]["at"])
        for q in early + store.asked() + (store.held() if which else []):
            if not which or q["id"].lower() == which:
                if len(q["options"]) < int(word):
                    break
                chosen = q["options"][int(word) - 1]
                if in_dialog(q):
                    return hold(store, q, chosen)
                store.answered(q["id"], chosen)
                return f"The owner answered {q['id']} ({q['text']}): {chosen}. {pass_on(q, chosen) or 'Act on it.'} It is no new request."
    twice = re.match(r"\s*(q\d+)\s*:\s*(\S.*)", text, re.I | re.S)
    had = twice and next((q for q in store.read("questions.json", []) if q["id"].lower() == twice[1].lower() and not q["open"] and q.get("answer")), None)
    if had and squash(twice[2]) in {squash(had["answer"]), *(str(n) for n, o in enumerate(had["options"], 1) if o == had["answer"])}:
        return f"The owner gave this answer to {had['id']} twice; you have it already. Do nothing for it and write nothing."
    own = re.match(r"\s*(q\d+)\s*:\s*(\S.*)", f"{named[0]}: {named[1]}" if named else text, re.I | re.S)
    q = own and next((q for q in store.pressed() + store.asked() + store.held() if q["id"].lower() == own[1].lower()), None)
    found = [a or b for a, b in PICTURE.findall(text)] + list(images)
    mid, _ = store.hear(text, images=found)
    if q and in_dialog(q):
        return hold(store, q, own[2].strip()) + f" Their words are kept as {mid} too: sort it, what only answers goes to left_out."
    if q:
        store.answered(q["id"], own[2].strip())
        return (f"The owner answered {q['id']} ({q['text']}) in their own words, kept as {mid}. {pass_on(q, own[2].strip()) or 'Act on it as they say, also where it fits none of the options.'} "
                f"Then `asks sort {mid} FILE`: what only answers goes to left_out, a new wish in it becomes a request." + (f" Pictures: {', '.join(found)}" if found else ""))
    return (f"Kept as {mid}. Sort it first (`asks sort {mid} FILE`), then answer in one line." +
            (f" Pictures: {', '.join(found)}" if found else ""))


if __name__ == "__main__":
    from common import say, start
    given, store = start()
    told = hear(given.get("prompt", ""), store)
    if told:
        say("UserPromptSubmit", additionalContext=told)
