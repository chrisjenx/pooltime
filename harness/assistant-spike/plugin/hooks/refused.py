"""An owner's answer that pooltime didn't take. Another dialog of that session is open, or its machine didn't answer: it is kept for later. No dialog is open:
the session's conversation says whether the answer is in already, given there or in another view just before. If not, it goes as a message."""
import calendar, json, os, re, sys, time

sys.path.insert(0, os.path.dirname(os.path.realpath(__file__)))
sys.path.insert(0, os.path.join(os.path.dirname(os.path.realpath(__file__)), "..", "lib"))
from collect import dialogs_of  # noqa: E402
from store import dialog_id, squash, their_words  # noqa: E402

KEPT = "the owner's answer is kept again, and you are told when to pass it on. Do nothing for it now, and say nothing of it to the owner."


def refused(given, store, read=lambda store, sid: dialogs_of(store, sid, 12)):
    sent, error = given.get("tool_input") or {}, str(given.get("error"))
    sid, dialog = str(sent.get("session")), str(sent.get("dialog"))
    if re.search("has no question dialog open now|not open there any more", error):
        return closed(store, sid, dialog, read)
    if not re.search("another dialog is open|couldn't look at", error):
        return None
    back = store.not_taken(sid, dialog)
    return f"{', '.join(back)}: {KEPT}" if back else None


def closed(store, sid, dialog, read):
    """Only what the owner answered here is ever passed on, and only where its conversation shows that the dialog ended without it."""
    def of_it(q):
        key = (q.get("key") or "").split(":")
        return len(key) > 1 and (key[0], dialog_id(key[1])) == (sid, dialog)

    its = [q for q in store.read("questions.json", []) if of_it(q) and not q["open"] and q.get("given") and q.get("answer")]
    if not its:
        return None
    names, who, seen = ", ".join(q["id"] for q in its), its[0]["who"], read(store, sid)
    if not seen:
        store.sent(dialog, None)
        return f"{names}: whether the answer is in already can't be seen now, as the conversation of {who} can't be read. You are told to send it again at the end of this turn. Until then send {who} nothing."

    def same(key, at=None):
        """One that wasn't in the conversation when it was asked has another id there: then it is the one with that question, answered since."""
        if not dialog.startswith("unwritten:"):
            return dialog_id(key) == dialog
        return not at or calendar.timegm(time.strptime(at[:19], "%Y-%m-%dT%H:%M:%S")) >= its[0]["at"] - 60

    texts = {squash(q["text"]) for q in its}
    there = {squash(a["question"]): a["answer"] for a in seen.get("answered") or [] if squash(a["question"]) in texts and same(a["key"], a.get("at"))}
    if there:
        other = [f"{q['id']} there: {there[squash(q['text'])]}" for q in its if squash(q["text"]) in there and squash(there[squash(q["text"])]) != squash(q["answer"])]
        return (f"{names}: done, no fault. That dialog was answered just before, in the session or in another view, so {who} has the owner's answer and goes on. Send it nothing."
                + (f" They answered otherwise there, and that counts: {'; '.join(other)}." if other else ""))
    if any(same(d["key"]) and texts & {squash(str(x.get("question"))) for x in d["questions"]} for d in seen.get("dialogs") or []):
        back = store.not_taken(sid, dialog)
        return f"{', '.join(back)}: the dialog is still open, though pooltime didn't see it: {KEPT}" if back else None
    words = "\n\n".join(their_words(q, q["answer"]) for q in its)
    return (f"{names}: that dialog was closed without the answer, so {who} doesn't have it. Give it now: SendMessage to \"{who}\" with exactly this, adding nothing: "
            f"{json.dumps(words, ensure_ascii=False)}")


if __name__ == "__main__":
    from common import say, start
    given, store = start()
    told = refused(given, store)
    if told:
        say("PostToolUseFailure", additionalContext=told)
