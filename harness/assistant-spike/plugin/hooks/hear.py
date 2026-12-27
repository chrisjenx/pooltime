"""Keeps what the owner types before the assistant reads it."""
import hashlib, os, re, subprocess, sys

sys.path.insert(0, os.path.dirname(os.path.realpath(__file__)))
TAGGED = re.compile(r"^\s*(<(assistant-start|cross-session-message|agent-message|task-notification|system-reminder|local-command|command-)|\[SYSTEM|"
                    r"\[Cross-session|This session is being continued)")
PICTURE = re.compile(r"\[Image[^\]]*?source: ([^\]]+)\]|(?<![\w/])((?:~|/)[^\s'\"\]]+\.(?:png|jpe?g|gif|webp))", re.I)


def approve(store):
    """The set-up page as the owner last saw it, with the checks as they are now."""
    page = store.list().get("setup")
    if not page or page.get("approved"):
        return "There is no set-up page to approve."
    hashes = []
    for name in {s["check"].split()[0] for s in page["stages"] if s.get("check")}:
        path = store.path(f"checks/{name}")
        if os.path.exists(path):
            with open(path, "rb") as f:
                hashes.append(hashlib.sha256(f.read()).hexdigest())
    with store.lock():
        store.write("settings.json", {**store.settings(), "approved": hashes})

    def apply(data):
        data["stages"] = [{k: s[k] for k in ("name", "group", "check", "kinds", "out") if s.get(k)} for s in page["stages"]]
        data["setup"]["approved"] = True
        for r in data["requests"]:
            store.move_on(data, r)
        return []
    store.change("approved", apply)
    return "The owner approved the set-up page. Take on its sessions and requests now."


def hear(text, store, images=()):
    """What the assistant is told about it, or None when it isn't the owner's."""
    if TAGGED.match(text) or not text.strip() or re.match(r"^\s*/[a-z][\w:-]*(\s|$)", text):
        return None
    word = text.strip().lower().rstrip(".!")
    if word == "approve":
        return approve(store)
    if word == "list":
        asks = os.path.join(os.path.dirname(os.path.realpath(__file__)), "..", "bin", "asks")
        short = subprocess.run([sys.executable, "-I", asks, "show", "--short"], capture_output=True, text=True,
                               env={**os.environ, "ASKS_DIR": store.dir}).stdout
        return f"The owner wants the open list. Answer with exactly this and nothing else:\n{short}"
    number = re.fullmatch(r"(?:(q\d+): )?([1-9])", word)
    if number:
        which, word = number.groups()
        for q in store.read("questions.json", []):
            if q["open"] and q["who"] == "assistant" and (not which or q["id"].lower() == which) and len(q["options"]) >= int(word):
                chosen = q["options"][int(word) - 1]
                store.answered(q["id"], chosen)
                return f"The owner answered {q['id']} ({q['text']}): {chosen}. Act on it. It is no new request."
    found = [a or b for a, b in PICTURE.findall(text)] + list(images)
    mid, _ = store.hear(text, images=found)
    return (f"Kept as {mid}. Sort it first (`asks sort {mid} FILE`), then answer in one line." +
            (f" Pictures: {', '.join(found)}" if found else ""))


if __name__ == "__main__":
    from common import say, start
    given, store = start()
    told = hear(given.get("prompt", ""), store)
    if told:
        say("UserPromptSubmit", additionalContext=told)
