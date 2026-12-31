"""The open questions as a file that pooltime's phone app and server read (its issues #453 and #454): the app shows them, and the server doesn't
say a second time that a session needs the owner when its question is on this list."""
import json, os, re, tempfile, time

from store import dialog_id, said_with  # noqa: E402

MOST = 200 << 10  # the reader takes 256 KiB
NEEDS = 300  # characters of a session's `needs` that its key keeps
TRIED = 300  # seconds an answer handed to its session may take before the wait is the owner's again


def option(q, n, label):
    told = next((o.get("description") for o in q.get("told") or [] if o.get("label") == label), "")
    return {"label": label, "send": f"{q['id']}: {n}", "pick": q.get("pick") == n, "description": told or ""}


def to_run(q):
    return f"In Terminal, on {q['command']['on']}:\n\n```\n{q['command']['text']}\n```\n\n" if q.get("command") else ""


def question(q, answer):
    page = q.get("page") or {}
    pictures = [{k: v for k, v in p.items() if k in ("path", "caption", "said") and v} for p in page.get("shown") or []]
    sid = (q.get("key") or "").split(":")[0]
    more = (q.get("about_it") or {}).get("more")
    wrote = (f"*{more} earlier messages are only in its session.*\n\n" if more else "") + "\n\n".join(m["text"] for m in said_with(q))
    return {"id": q["id"], "text": q["text"], "detail": to_run(q) + (q.get("detail") or wrote), "why": q.get("why") or "", "at": q["at"],
            "from": {"name": q["who"], "session": sid} if q["who"] != "assistant" else None,
            "prepared": q["who"] == "assistant" or bool(q.get("pick")), "state": "kept" if answer else "open", "answer": answer,
            "options": [option(q, n, o) for n, o in enumerate(q["options"], 1)], "own_words": f"{q['id']}: ",
            "pictures": pictures, "page": page.get("path")}


def covers(q):
    """The wait of a session that this question stands for, as the server knows it."""
    sid, _, rest = (q.get("key") or "").partition(":")
    if not rest:
        return None
    if rest.startswith("needs:"):
        return {"session": sid, "needs": rest[len("needs:"):][:NEEDS]}
    return {"session": sid, "dialog": dialog_id(rest.rsplit(":", 1)[0])}


def board(store):
    asked, now = store.read("questions.json", []), time.time()
    waiting = {q["id"] for q in store.asked()}
    top = [q for q in store.asked() if not q.get("stuck") or store.frees(q)]  # else it is quicker answered in its session, and shows there
    kept = [q for q in asked if q["open"] and q["id"] not in waiting]
    shown = [question(q, None) for q in top] + [question(q, q.get("held") or q["pressed"]["answer"]) for q in kept]
    handed = [q for q in asked if not q["open"] and q.get("given") and now - q["answered_at"] < TRIED]
    held = [c for c in (covers(q) for q in top + kept + handed) if c]
    everyone = store.read("sessions.json", {"sessions": []})["sessions"]
    asking = {c["session"] for c in held}
    held += [{"session": s["id"], "flag": s["flag"]["what"]} for s in everyone if s["id"] in asking and (s.get("flag") or {}).get("fresh")]
    me = (store.read("collect.json", {}).get("me") or {}).get("id")
    sessions = [s["id"] for s in everyone if s["id"] != me]
    return {"v": 1, "title": store.settings().get("title") or os.path.basename(store.dir), "questions": shown,
            "manages": sorted(sessions), "covers": [c for n, c in enumerate(held) if c not in held[:n]]}


def fit(made):
    """Under the size the reader takes: long texts go first, the questions never do. Of what a session said the oldest goes, as it asks about the last."""
    whole = [q["detail"] for q in made["questions"]]
    for most in (None, 20000, 8000, 4000, 1000, 200, 0):
        for q, detail in zip(made["questions"], whole):
            if most is not None and len(detail) > most:
                last = q.get("from") and not detail.startswith("In Terminal, on ")
                q["detail"] = "" if not most else "…" + detail[-most:].lstrip() if last else detail[:most].rstrip() + "…"
            if most == 0:
                q["pictures"] = q.get("pictures", [])[:12]
        text = json.dumps(made, ensure_ascii=False)
        if len(text.encode()) <= MOST:
            break
    return text


def place(store):
    """The board's file in the assistant's own job folder, or None while it has none here."""
    job, profile = store.settings().get("job") or "", store.settings().get("profile")
    if not (profile and re.fullmatch(r"[0-9a-f]{8}", job)):
        return None
    folder = os.path.join(os.path.expanduser(profile), "jobs", job)
    return os.path.join(folder, "tmp", "board.json") if os.path.isdir(folder) else None


def kept(store):
    """Whether the assistant itself is there to look after the list. A script that goes on without it must not keep the list alive."""
    me, beat = store.read("collect.json", {}).get("me") or {}, store.read("waiting.json", {}).get("beat")
    if me.get("state") in ("failed", "stopped") or me.get("at") and time.time() - me["at"] > 300:
        return False
    return beat is None or time.time() - beat < (1800 if me.get("state") == "working" else 300)


def publish(store):
    """Writes the file when it says something new, and else only its time: while that is fresh, the list is looked after."""
    path = place(store)
    if not path or not kept(store):
        return None
    made = board(store)
    try:
        with open(path, encoding="utf-8") as f:
            had = json.load(f)
        if {k: v for k, v in had.items() if k != "at"} == json.loads(fit(made)):
            os.utime(path)
            return path
    except (OSError, ValueError):
        pass
    made["at"] = int(time.time())
    os.makedirs(os.path.dirname(path), exist_ok=True)
    fd, new = tempfile.mkstemp(dir=os.path.dirname(path), prefix=".board-")
    with os.fdopen(fd, "w", encoding="utf-8") as f:
        f.write(fit(made))
    os.replace(new, path)
    return path


def withdraw(store):
    """The assistant is off: nobody looks after these questions any more."""
    path = place(store)
    if path and os.path.exists(path):
        os.remove(path)
