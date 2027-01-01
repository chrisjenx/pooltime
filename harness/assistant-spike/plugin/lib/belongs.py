"""Which of all a session said before it asked belongs to its question. Most of it are notes on its work, which say nothing about the question.
Long reports and handovers are among them too, so length alone tells nothing: what belongs also speaks of the same things as the question."""
import re

NOTE = 400  # characters: what is shorter, in one piece and without a list, a table or a file, is a note on the work
LAID_OUT = re.compile(r"^\s*(?:[-*•]|\d{1,2}[.)])\s+\S|^\s*#{1,6}\s|^\s*\|.*\||^\s*```|^\s*>|\]\([^)\n]{1,500}\.(?:png|jpe?g|gif|webp|svg|pdf|html|mp4|md|txt|csv|diff|patch)>?\)", re.M | re.I)
NOTHING = re.compile(r"no response requested\.?", re.I)  # written by Claude Code itself after an interruption
BACK = re.compile(r"\babove\b|\b(?:my|last|previous|the) message\b|\bmessage (?:just )?before\b", re.I)
STOP = set("the a an and or of to in on for is it its this that with as at by be are was you your my me we our they them from not no yes now so if may shall should can do does did "
           "have has will what which how when where one two only also than then there these those would like into out up go keep make new still".split())


def words(text):
    text = re.sub(r"\]\([^)\n]{0,500}\)|https?://\S+|(?<!\S)[~/]\S*/\S+", " ", text).lower()
    return {w for w in re.findall(r"[^\W\d_][\w'-]{2,}|\d[\d',.\"-]*\d", text) if w not in STOP}


def for_the_owner(text):
    return len(text) >= NOTE or len(text) >= 150 and bool(LAID_OUT.search(text))


def asks(text):
    """Whether it puts a question to its reader: in its first paragraph or its last two."""
    parts = [p for p in re.split(r"\n\s*\n", text.strip()) if p.strip()]
    return any(re.search(r"\?[\"')*\]]*(\s|$)", p) for p in parts[:1] + parts[-2:])


def points_back(question):
    """Whether the question sends its reader to something the session wrote before it."""
    return bool(BACK.search(question.get("text") or ""))


def same(about, mine):
    """How much two texts speak of the same things, by their words."""
    return len(about & mine) / max(8, min(len(about), len(mine)))


def asked(question):
    return words(" ".join([question.get("text") or "", *(question.get("options") or []), *(o.get("description") or "" for o in question.get("told") or [])]))


def chosen(said, question):
    """The messages of `said` ([{at, text, ends?}]) that belong to a question ({text, options, told}): the one written for it, or none.
    Only where no whole message does: the summary that is left of one written together with the dialog (`led`). It is too short to be told by its looks."""
    left, about = said[-1:] if said and said[-1].get("led") else [], asked(question)
    return whole([m for m in said if not m.get("short")], question) or [m for m in left if points_back(question) or len(about) < 8 or same(about, words(m["text"])) >= 0.25]


def whole(said, question):
    """The whole message that belongs to it, or none."""
    said = [m for m in said if not NOTHING.fullmatch(m["text"].strip())]
    about, rows = asked(question), []
    in_chat = ":needs:" in (question.get("key") or "")  # it asked in its chat, so its last message is where it did, however short
    for left, m in enumerate(reversed(said)):  # `left`: how many came after it
        if in_chat and not left or for_the_owner(m["text"]) and not (m.get("ends") and not asks(m["text"])):  # it ended its turn there and asked nothing: a report
            close = same(about, words(m["text"]))
            rows.append((close, close - min(0.15, 0.005 * left), left, m))  # what lies far back has to be the closer to it
    last = [r for r in rows if r[2] == 0 and r[0] >= 0.25]
    if len(about) < 8:  # "Is the tone right?" shares no words with the ten texts before it
        last = [r for r in rows if r[2] <= 2][:1]
    if last and points_back(question):
        return [last[0][3]]
    # The last thing it said, or one that puts the same to the owner; else one that speaks of just what the question does.
    near = last + [r for r in rows if r[2] and r[0] >= 0.35 and r[1] >= 0.3 and asks(r[3]["text"])] or [r for r in rows if r[1] >= 0.6]
    return [max(near, key=lambda r: r[1])[3]] if near else []
