"""What the pane shows, as lines of coloured pieces for a given width. All of the layout is here, so it can be tested."""
import os, re, time
from urllib.parse import quote

from store import DONE_FOR, UNSORTED_AMBER, about, now
from steps import short, whole as next_step
from words import asking, rows as laid, tidy, width

AMBER, GREEN, RED = "warning", "success", "error"
MARK = {"check": "●", "owner": "●", "session": "◐"}


def waits_for_page(q):
    from look import something  # only here: it brings the collector along
    return something(q)


def cut(text, most):
    text = " ".join(str(text or "").split())
    if width(text) <= most:
        return text
    while text and width(text) > most - 1:
        text = text[:-1]
    return text.rstrip() + "…" if most > 0 else ""


def pad(text, wide):
    text = cut(text, wide)
    return text + " " * (wide - width(text))


def age(at):
    s = max(0, now() - (at or now()))
    return f"{s // 60}m" if s < 3600 else f"{s // 3600}h" if s < 86400 else f"{s // 86400}d"


def p(text, color=None, bold=False, dim=False):
    return {"t": text, **({"c": color} if color else {}), **({"b": 1} if bold else {}), **({"d": 1} if dim else {})}


def line(*pieces, **press):
    return {"p": [x for x in pieces if x["t"]], **({"press": press} if press else {})}


def between(left, right, columns):
    gap = columns - sum(width(x["t"]) for x in left) - sum(width(x["t"]) for x in right)
    return [*left, p(" " * max(1, gap)), *right]


def wrap(text, columns, most=4):
    out, row = [], ""
    for word in str(text or "").split():
        if row and width(row) + 1 + width(word) > columns:
            out.append(row)
            row = ""
        row = f"{row} {word}".strip()
    out = [cut(r, columns) for r in out + [row] if r]
    return out[:most - 1] + [cut(out[most - 1] + " …", columns)] if len(out) > most else out


def shell(command, columns):
    """A command over several rows, in full. Each break is one the shell takes too, so that rows selected with the mouse still run as the whole."""
    out = []
    for one in command.split("\n"):
        began = ""  # inside a quote since a row before
        while width(one) > columns:
            quoted, best = began, {}  # the last place of each sort: after a step, between two words, between an option and its value
            for n, c in enumerate(one[:columns - 2]):
                if quoted:
                    quoted = "" if c == quoted else quoted
                elif c in "'\"":
                    quoted = c
                elif c == " " and one[:n].strip() and one[n - 1] != "\\":
                    word = one[:n].split()[-1]
                    best["step" if word in ("&&", "||", "|") or word[-1] == ";" else "option" if re.match(r"--?\w[\w-]*$", word) else "word"] = n
            at = best["step"] if best.get("step", 0) >= columns // 3 else best.get("word") or best.get("option")
            if at:
                out.append(one[:at] + " \\")
                one, began = "  " + one[at + 1:], ""
            else:  # one long word: cut as it is
                for c in one[columns - 2:columns]:
                    quoted = "" if c == quoted else c if not quoted and c in "'\"" else quoted
                out.append(one[:columns])
                one, began = one[columns:], quoted
        out.append(one)
    return out


def pressed(stage, request):
    return MARK.get(request["passed"].get(stage["name"], {}).get("by"))


class Pane:
    def __init__(self, store, columns, opened=(), rows=0):
        self.store, self.columns, self.opened, self.rows = store, max(24, columns), set(opened), rows
        self.data, self.settings = store.list(), store.settings()
        self.wide = self.columns >= 60
        stages = self.data["stages"]
        out = [s for s in stages if s.get("out")]
        checked = [s for s in stages if s["group"] != "waiting"]
        self.dots = checked if len(checked) <= 3 else out[:4]
        self.many = len(checked) > 3
        self.grouped = self.many  # a column for each of many stages would leave the titles no room
        self.said_often = set()
        for r in self.data["requests"]:
            if not r["done_at"]:
                store.move_on(self.data, r)
        self.quiet = {r["id"]: s for r, s in store.quiet()}
        self.place = store.arrange()
        self.at = store.current()
        self.asked, self.held, self.pressed = store.asked(), store.held(), store.pressed()

    def finished(self, r):
        return self.grouped and not r["done_at"] and any(s["name"] == r["stage"] and s["group"] == "done" and not s.get("check") for s in self.data["stages"])

    def head(self, waiting, count, finished=0):
        right = [p(f"{waiting} to answer" if self.columns > 30 else f"{waiting} ?", AMBER), p(" · ", dim=True)] if waiting else []
        right.append(p(f"{count - finished} open" + (f" · {finished} finished" if finished and self.columns > 40 else ""), dim=True))
        still = sum(bool(s.get("prompt")) for s in self.store.read("sessions.json", {"sessions": []})["sessions"])
        if still and self.asked:  # what it is about stands under the questions
            right = [p(f"{still} to allow", RED, bold=True), p(" · ", dim=True), *right]
        beat = self.store.read("beat.json", {}).get("at", 0)
        listening = self.store.read("waiting.json", {}).get("beat", 0)
        if now() - beat > 300:
            right += [p(" · ", dim=True), p("not watching", RED)]
        elif now() - listening > 900:
            right += [p(" · ", dim=True), p("assistant down", RED)]
        return line(*between([p(cut(self.settings.get("title", ""), 20), bold=True)], right, self.columns))

    def draw(self):
        setup = self.data.get("setup")
        new = bool(setup and not setup.get("approved"))
        if new and (not self.data["stages"] or "setup" in self.opened):
            return self.setup(setup)
        requests = self.data["requests"]
        mine = [r for r in requests if not r["own"] and not r["parent"]]
        still = [r for r in mine if not r["done_at"]]
        done = [r for r in mine if r["done_at"] and now() - r["done_at"] < DONE_FOR]
        out = [self.head(len(self.asked), len(still), sum(map(self.finished, still)))]
        above, out = out, []  # what comes and goes by itself stands under the questions: it would push away the one they read
        for m in self.store.unsorted():
            late = now() - m["at"] > UNSORTED_AMBER
            text = f"{'not sorted yet' if late else 'sorting'}: \"{m['text']}"
            out.append(line(*between([p(cut(text, self.columns - 7) + "\"", AMBER if late else None, dim=not late)],
                                     [p(age(m["at"]), dim=True)], self.columns)))
        if new:
            out += [line(), line(p("  A change to the set-up to approve ▸", AMBER), open="setup")]
        stuck = [s for s in self.store.read("sessions.json", {"sessions": []})["sessions"] if s.get("prompt")]
        if stuck:
            out += [line(), line(p(cut(f"{len(stuck)} session{'s stand' if len(stuck) > 1 else ' stands'} still until you allow something there", self.columns), RED, bold=True))]
            for s in stuck:
                out.append(self.door(s["name"], "  "))
                out.append(line(*between([p("    " + cut(s["prompt"]["what"], self.columns - 11), dim=True)], [p(age(s["prompt"]["since"]), dim=True)], self.columns)))
        news, out = out, above
        each = {q["id"]: q for q in self.asked}
        if each or self.place["at"]:
            places, whole = self.place["order"], (self.place["at"], *self.place["also"])
            least = max(8, *(places.index(i) + 1 for i in whole if i in places), 0)  # what is open is in sight, and the one they have just closed
            n, few = len(each), max(least, places.index(self.place["last"]) + 1 if self.place["last"] else 0)
            out += [line(), line(p(cut(f"{n or 'No'} question{'s' * (n != 1)} waiting for your answer", self.columns), AMBER, bold=True)), line()]
            for i in places if "asked" in self.opened else places[:few]:
                out += self.question(each[i], i in whole) if i in each else self.over(i, i in whole)
            if len(places) > (least if "asked" in self.opened else few):
                out.append(line(p("  ▾ fewer" if "asked" in self.opened else f"  ▸ {len(places) - few} more", dim=True), open="asked"))
            elif len(places) > least:
                out.append(line(p("  ▾ fewer", dim=True), open="fewer"))  # folded, but for the one they closed last
        out += news
        if self.pressed:
            out += [line(), line(p(cut(f"{len(self.pressed)} answered, taken when the assistant is done with this", self.columns), GREEN))]
            for q in self.pressed:
                said = cut(self.plain(q["pressed"]["answer"]), (self.columns - 7) // 2)
                out.append(line(p("  ✓ ", GREEN), p(cut(" ".join(q["text"].split()).partition("?")[0] + "?", self.columns - 7 - width(said)), dim=True), p("  " + said)))
        if self.held:
            late = self.settings.get("answers") and any(q.get("stuck") or q.get("freed") for q in self.held)
            until = "the rest of what that session asks is answered too" if self.settings.get("answers") else f"pooltime can hand {'them' if len(self.held) > 1 else 'it'} over"
            out += [line(), line(p(cut(f"{len(self.held)} answered, {'not there yet' if late else 'kept until ' + until}", self.columns), GREEN))]
            for q in self.held:
                out += self.answer_held(q)
        if still and self.grouped:
            out += [line(), line(p("What you asked for", bold=True))]
            out += self.groups(still, len(out) + (min(5, len(done)) + 2 if done else 0) + 2)
        elif still:
            out += [line(), self.titles()]
            still.sort(key=lambda r: (r["id"] not in self.quiet, -r["asked_at"]))
            for r in still:
                out += self.request(r)
        if done:
            out += [line(), line(p("Done", dim=True))]
            for r in sorted(done, key=lambda r: -r["done_at"])[:5]:
                out += self.request(r)
        if not requests and not self.asked and not self.store.unsorted():
            out += [line(), line(p("Nothing here yet. Tell the assistant what you want.", dim=True))]
        own = [r for r in requests if r["own"] and not r["done_at"]]
        before = [r for r in mine if r["done_at"] and r not in done]
        rest = [f"{n} {len(x)}" for n, x in (("The assistant's own jobs", own),
                                              ("Done before", before)) if x]
        if rest:
            out += [line()]
            if own:
                out.append(line(p(("▾ " if "own" in self.opened else "▸ ") + rest[0], dim=True), open="own"))
                if "own" in self.opened:
                    for r in own[:12]:
                        out += self.request(r)
                rest = rest[1:]
            if rest:
                out.append(line(p("  " + "   ".join(rest), dim=True)))
        sessions = self.store.read("sessions.json", {"sessions": []})["sessions"]
        if sessions:
            whole = "sessions" in self.opened
            out.append(line(p(f"{'▾' if whole else '▸'} Sessions {len(sessions)}", dim=True), open="sessions"))
            out += [self.door(s["name"], "    " + ("● " if s["active"] else "○ ")) for s in sessions] if whole else []
        out += self.learning() if self.data["stages"] else []
        shut = any("shut" in x for x in out)
        out += [line(), line(p("  " + cut("↓ on an empty line: into this list · ↑ ↓ enter" + (f" 1-{min(9, len(self.at['options']) + 1)}" if self.at and not self.at.get("there") else "") + (" c" if self.at and self.at.get("command") else "") + (" · esc: close the question" if shut else " · esc: back"), self.columns - 2), dim=True))]
        return out

    def groups(self, still, used):
        """The requests under the stage they stand at, so that it is said once. Long groups fold until all of them fit."""
        starts = [" ".join(r["state"].split()[:3]) for r in still if r["state"]]
        self.said_often = {x for x in starts if starts.count(x) > 2}  # said of many, it tells them apart no more
        groups, before = [("", "Quiet", AMBER, [r for r in still if r["id"] in self.quiet])], None
        for s in self.data["stages"]:
            name = f"{before} ✓ · next {s['name']}" if s.get("check") and before else s["name"] + (" · for you" if s["group"] == "yours" else "")
            groups.append((s["name"], name, AMBER if s["group"] == "yours" else None,
                           [r for r in still if r["stage"] == s["name"] and r["id"] not in self.quiet and not self.finished(r)]))
            before = s["name"] if s["group"] == "moving" else before  # an owner's stage may be for some kinds only
        groups = [g for g in groups if g[3]]
        finished = sorted((r for r in still if self.finished(r) and r["id"] not in self.quiet), key=lambda r: -r["last_sign"])
        most = {g[0]: len(g[3]) for g in groups if f"g:{g[0]}" not in self.opened}
        free = (self.rows or 45) - used - 3 * len(groups) - 6 - sum(len(g[3]) for g in groups if g[0] not in most)
        while most and sum(most.values()) > free and max(most.values()) > 4:
            most[max(most, key=most.get)] -= 1
        out = []
        for key, name, color, asked in groups:
            asked.sort(key=lambda r: (not self.waits(r), -r["last_sign"]))
            shown = most.get(key, len(asked))
            if len(asked) - shown == 1:
                shown += 1
            out += [line(), line(p(cut(name, self.columns - 5), color, dim=not color), p(f"  {len(asked)}", dim=True))]
            for r in asked[:shown]:
                out += self.request(r)
            if len(asked) > shown:
                out.append(line(p(f"  ▸ {len(asked) - shown} more", dim=True), open=f"g:{key}"))
            elif key not in most and len(asked) > 4:
                out.append(line(p("  ▾ fewer", dim=True), open=f"g:{key}"))
        if finished:
            whole = "g:done" in self.opened
            words = f"{'▾' if whole else '▸'} Finished  {len(finished)}"
            out += [line(), line(p(words, dim=True), p("  " + cut(f"latest: {finished[0]['title']}", self.columns - width(words) - 2) if not whole and self.wide else "", dim=True), open="g:done")]
            for r in finished if whole else []:
                out += self.request(r)
        return out

    def waits(self, r):
        return any(r["id"] in about(q) for q in self.asked) or self.store.yours(self.data, r)

    def titles(self):
        if not self.wide or not self.dots:
            return line(p("Asked by you", dim=True))
        dots = "".join(pad(s["name"], self.dot_width(s)) for s in self.dots)
        return line(*between([p("Asked by you", dim=True)], [p(dots + "    ", dim=True)], self.columns))

    @staticmethod
    def dot_width(stage):
        return min(8, width(stage["name"])) + 2

    def over(self, qid, whole):
        """A question that ended without them keeps its rows for a while, so that nothing slides under their finger."""
        q = next(q for q in self.store.read("questions.json", []) if q["id"] == qid)
        was = self.question(q, whole)
        said = was[0]["p"][2:-3 if q["who"] != "assistant" and self.wide and not whole else -2]  # between its mark and the gap, the session and the age
        out = [line(p("  – ", dim=True), p("".join(x["t"] for x in said), dim=True), turn=qid, **({"here": 1} if qid == self.place["at"] else {}))]
        out[0].update({"shut": qid} if whole else {})
        if not whole:
            return out + [line(p("".join(x["t"] for x in r["p"]), dim=True)) for r in was[1:]]
        why = f"answered in its session: {self.plain(q['answer'])}" if q.get("answer") else "no longer needed"
        out += [line(p("    " + r)) for r in wrap(f"Over: {why}. Press the line above to close it.", self.columns - 5, 4)]
        return out + [line(p(" "))] * (len(was) - len(out) - 1) + [line()]

    def question(self, q, whole):
        """`?` and one line for each; the one they are at, and those they opened, with all it takes to answer. The first line opens it and closes it."""
        who, first, c = q["who"] if q["who"] != "assistant" else "", bool(self.at) and q["id"] == self.at["id"], self.columns
        there = f"in {cut(who, 20)} " if who and self.wide and not whole else ""
        if whole:
            body, choices = self.written(q), self.choices(q, first)
        else:
            body = [[(r, False)] for r in wrap(" ".join(q["text"].split()).partition("?")[0] + "?" * ("?" in q["text"]), c - 9 - width(there), 1 if self.wide else 2)]
        top, *more = body or [[]]
        # for the arrows the first line of the one they are at is no stop, but where none of its choices is one
        press = {"open": f"held:{q['id']}"} if q.get("held") else {"turn": q["id"], **({} if not first else {"here": 1} if q.get("there") else {"mouse": 1})}
        out = [line(*between([p("▾ " if whole else "▸ ", dim=True), p("✓ ", GREEN) if q.get("held") else p("? ", AMBER, bold=True), *(p(t, bold=b) for t, b in top)], [p(there, dim=True), p(age(q["at"]).rjust(4), dim=True)], c), **press)]
        if not whole:
            return out + [line(p("    " + r[0][0])) for r in more]
        out[0].update(top=q["id"], shut=press.get("open") or q["id"])  # where reading starts, and what esc closes
        for row in more:
            out.append(row if isinstance(row, dict) else line(p("    "), *(p(t, bold=b) for t, b in row)) if row else line())
        out.append(line())
        if q.get("held"):  # what they said, before the choices
            out += [line(p("    " + r, GREEN)) for r in wrap(f"You: {self.plain(q['held'])}", c - 5, 8)]
        if q.get("command"):
            run, on = q["command"], q["command"]["on"]
            said = f" (copied {time.strftime('%H:%M' if now() - run['copied'] < 43200 else '%b %d, %H:%M', time.localtime(run['copied']))})" if run.get("copied") else ""
            again = f"the same command as {age(run['since'])} ago" if run.get("since") else "this"
            for n, words in enumerate(wrap(f"⧉ Copy {again}, and run it in Terminal on {on}{said}:", c - 8)):
                out.append(line(p("" if first and not n else "    "), p(words), **({"copy": run["text"], "of": q["id"], **({"key": "c"} if first else {})} if not n else {})))
            out += [line(p("      " + r)) for r in shell(run["text"], c - 8)]
        if q.get("there"):  # said before the choices: as plain text they look like buttons that don't work
            out += [line(p("    " + r, AMBER)) for r in wrap("You can't pick this one here. Open its session and pick there:", c - 5, 3)]
            out.append(self.door(who or q["who"], "    ", "open "))
        words = ("Close, answer later" if c >= 40 and not q.get("held") else "Close") + (" · esc" if first or not self.at else "")
        out += [*choices, line(p("    ▴  " + words, dim=True), close=out[0]["shut"]), line()]
        if q.get("why"):
            out += [line(p("    " + r, dim=True)) for r in wrap(("✦ " if q.get("pick") or not q["options"] else "") + q["why"], c - 5, 3)]
        if q.get("page"):
            n, said, links = q["page"]["pictures"], q["page"].get("said"), len(q["page"].get("links") or [])
            words = f"See {n} picture{'s' * (n > 1)}{', and what was said' * bool(said)}" if n else "Read what was said" if said else f"Open its link{'s' * (links > 1)}" if links else "Open its page"
            out.append(line(p("    ▣ " + words), link="file://" + quote(q["page"]["path"])))
        elif q.get("about_it") and waits_for_page(q):
            out.append(line(p("    ▣ " + ("Getting what was said…" if q.get("tries", 0) < 3 else "What was said can't be shown"), dim=True)))
        if who and not q.get("there"):
            out.append(self.door(who, "    ", "asked by "))
            if not self.store.answerable(q):
                out += [line(p("    " + r, dim=True)) for r in wrap(self.late(q), c - 5, 3)]
        return out + ([line()] if out[-1]["p"] else [])

    def written(self, q):
        """The question as it was written, whole. Where it and its choices are taller than the pane, its first part and what it asks, with a row that
        opens the rest: the choices are in view as it opens, and the middle of a text is no place to start reading."""
        text = tidy(q["text"])
        asks = asking(text)
        body = laid(text, self.columns - 9, asks)
        short = body[:next((n for n, r in enumerate(body) if not r), len(body))]
        short = short if len(short) <= 10 else body[:6]
        ask, bold = text[asks[0]:asks[1]], "".join(t for r in short for t, b in r if b)
        ask = [] if "".join(bold.split()) == "".join(ask.split()) else laid(ask, self.columns - 9, (0, len(ask)))  # it stands in the part that shows
        hidden = sum(bool(r) for r in body) - len(short) - len(ask)
        # what comes in later, as the reason for a pick, stands under the choices and is not counted: it must not fold what they are reading
        if len(body) + 2 + len(self.choices(q, True)) <= (self.rows or 45) or hidden < 4:
            return body
        if f"whole:{q['id']}" in self.opened:
            return [*short, line(p("    ▾ Show less", dim=True), open=f"whole:{q['id']}"), *body[len(short):]]
        return [*short, line(p(f"    ▸ Show all of it ({hidden} more lines)"), open=f"whole:{q['id']}"), *([[]] + ask if ask else [])]

    def choices(self, q, first):
        """Its choices, each with all of what the session said about it. Only the choice itself takes a press, not the words under it."""
        out, c = [], self.columns
        told = {o.get("label"): o.get("description") for o in q.get("told") or []}
        for n, option in enumerate(q["options"], 1):
            pick = q.get("pick") == n
            keyed = first and n < 10 and not q.get("there")  # its key is drawn before it
            number = "" if keyed else "    ○  "  # numbers stand only where a key takes them
            means = [line(p("       "), *(p(t, dim=True) for t, _ in r)) for r in laid(tidy(told.get(option)), c - 12) if r]
            option = self.plain(option)
            pieces = [p(number), p(cut(option, c - (width(number) or 7) - 13), GREEN if pick else None, bold=pick), p("  ✦ my pick" if pick else "", GREEN)]
            more = option.endswith("…")  # it asks for words of theirs after it: typed, not sent
            if q.get("there"):  # no press takes it: they pick in the session
                out += [line(p("    •  "), *pieces[1:]), *means]
                continue
            out.append(line(*pieces, **({"fill": f"{q['id']}: {option[:-1]}: "} if more else {"answer": f"{q['id']}: {n}"}), **({"key": str(n)} if keyed else {})))
            out += means
        n = len(q["options"]) + 1  # the last choice, as in Claude Code's own questions
        keyed = first and n < 10
        if not q.get("there"):
            out.append(line(p("" if keyed else "    ○  "), p(cut("✎ In my own words" if q["options"] else "✎ Answer in my own words", c - 8)), fill=f"{q['id']}: ", **({"key": str(n)} if keyed else {})))
        return out

    def late(self, q):
        """Why an answer given here doesn't get there at once."""
        if q.get("freed"):
            return "On its way: it gets there in a minute or two."
        if q.get("there"):
            return "Open its session and pick there."
        if q.get("stuck") and self.store.settings().get("answers"):
            if self.store.frees(q):
                return "Pick again to change it." if q.get("held") else "Your pick takes a minute or two to get there."
            why = "It can't take your pick from here now." if q.get("tried") else "Something still runs there: your pick goes in when that is done."
            return f"{why} Quicker: answer it there."
        return "Pick again to change it." if q.get("held") else "Your pick is kept here until pooltime can hand it over. Quicker: answer it there."

    @staticmethod
    def plain(option):
        return re.sub(r"\s*\(recommended\)", "", option, flags=re.I)

    def answer_held(self, q):
        """The answer given here, closed again once it is given: the question is off their hands."""
        if f"held:{q['id']}" in self.opened:
            return self.question(q, True)
        ask = " ".join(q["text"].split()).partition("?")
        half = (self.columns - 7) // 2
        said = cut(self.plain(q["held"]), max(half, self.columns - 7 - width(ask[0] + ask[1])))
        why = wrap(self.late(q), self.columns - 5, 3) if q.get("freed") or q.get("stuck") and not self.store.frees(q) else []
        return [line(p("▸ ", dim=True), p("✓ ", GREEN), p(cut(ask[0] + ask[1], self.columns - 7 - width(said)), dim=True), p("  " + said), open=f"held:{q['id']}"), *(line(p("    " + r, dim=True)) for r in why)]

    def door(self, name, lead="", before=""):
        """A session's name that opens it (`pooltime view` follows the link)."""
        s = next((s for s in self.store.read("sessions.json", {"sessions": []})["sessions"] if s["name"] == name), None)
        words = lead + before + cut(name, self.columns - width(lead + before) - 4)
        if not self.settings.get("doors"):  # the view follows such links from the release after 1.72.0
            return line(p(words, dim=True))
        return line(p(words + " ↗"), link=f"pooltime://session/{s['id']}") if s else line(p(words, dim=True))

    def learning(self):
        """What the assistant has learned, and what it decided by a rule of the owner's."""
        counts, rules, whole = self.store.learned(), self.store.rules(), "learned" in self.opened
        made = [d for d in self.store.read("decided.json", []) if not d.get("undone")]
        right, every = sum(x[0] for x in counts.values()), sum(x[1] for x in counts.values())
        words = [f"my pick was yours {right} of {every} times" if every else "learning from your answers, none counted yet"]
        words += [f"{len(rules)} rule{'s' * (len(rules) > 1)}"] if rules else []
        words += [f"decided for you {len(made)}"] if made else []
        out = [line(p(cut(("▾ " if whole else "▸ ") + " · ".join(words), self.columns), dim=True), open="learned")]
        if whole:
            out += [line(p("    " + cut(f"{k}: {x[0]} of {x[1]}", self.columns - 5), dim=True)) for k, x in sorted(counts.items())]
            for r in rules:
                out += [line(p("    " + x)) for x in wrap(f"I decide: {r['text']}", self.columns - 5, 3)] + [line(p("      ask me again", dim=True), fill=f"end {r['id']}")]
            for d in made[-5:]:
                out += [line(p("    " + x)) for x in wrap(f"{d['text']} → {d['answer']}", self.columns - 5, 3)] + [line(p("      undo", dim=True), fill=f"undo {d['id']}: ")]
        return out

    def state(self, r, parts):
        """What stands beside the title: (mark, words, colour). The next step where there is one: the state is among the details then."""
        said = short(r["next"]) if r.get("next") else r["state"]
        if r["done_at"]:
            return "✓", " ".join((r.get("note") or "done").split()), None  # the last state may still say what it waited for
        if r["id"] in self.quiet:
            return "", f"quiet {self.quiet[r['id']] // 3600}h · {said or (r['who'] or ['nobody has it'])[0]}", AMBER
        if self.waits(r):
            return "", f"{r['stage']} · for you" if self.many and not self.grouped else r["state"] or "waits for you", AMBER
        if parts:
            return "", f"{sum(bool(x['done_at']) for x in parts)} of {len(parts)}" + (f" · {said}" if said else ""), None
        mark = ""
        if self.many and not self.grouped:
            passed = [s for s in self.store.stages_for(self.data, r) if s["name"] in r["passed"]]
            mark = pressed(passed[-1], r) if passed else ""
            words = r["stage"] + (f" · {said}" if said else "")
        else:
            words = said or (f"with {r['who'][0]}" if r["who"] else "nobody has it yet")
        return mark, words, None

    def request(self, r, deep=0):
        parts = [x for x in self.data["requests"] if x["parent"] == r["id"]]
        mark, words, color = self.state(r, parts)
        whole = r["id"] in self.opened
        dots = [p(pad(pressed(s, r) or ("○" if s in self.store.stages_for(self.data, r) else "·"), self.dot_width(s)),
                  {"●": GREEN}.get(pressed(s, r)), dim=not pressed(s, r)) for s in self.dots] if self.wide and self.dots and not self.grouped else []
        if self.many and dots and not any(pressed(s, r) for s in self.dots) and not r["done_at"]:
            dots = [p(" " * sum(self.dot_width(s) for s in self.dots))]
        used = sum(width(d["t"]) for d in dots) + 5
        lead = "  " * deep + ("▾ " if parts and whole else "▸ " if parts else "  ")
        title = min(30, (self.columns - used) // 2 + (2 if self.wide else 3)) - 2 * deep
        if self.grouped and not self.wide:
            title = min(30, self.columns - used - 3) - 2 * deep
        room = self.columns - used - width(lead) - title - 1 - (2 if mark else 0)
        if self.grouped and (not self.wide or color is None and " ".join(words.split()[:3]) in self.said_often):
            words = ""
        if words and width(words) > room:  # cut at the end of a word
            words = cut(words, room)[:-1].rsplit(" ", 1)[0].rstrip(" ,;:·") + "…" if " " in cut(words, room) else ""
        when = r["done_at"] or r["asked_at"]
        left = [p(lead, dim=True), p(pad(r["title"], title), AMBER if color == AMBER and (r["id"] in self.quiet or not self.wide) else None), p(" "),
                p(mark + " " if mark else "", GREEN if mark in ("●", "✓") else None), p(words, color, dim=not color)]
        out = [line(*between(left, [*dots, p(age(when).rjust(4), dim=True)], self.columns), open=r["id"])]
        if whole:
            out += self.details(r, parts, deep)
        return out

    def details(self, r, parts, deep):
        out, room, lead = [], self.columns - 4 - 2 * deep, "  " * deep + "    "
        for x in parts:
            if not x["done_at"]:
                out += self.request(x, deep + 1) if deep < 1 else []
        if parts and any(x["done_at"] for x in parts):
            out.append(line(p(lead + f"{sum(bool(x['done_at']) for x in parts)} done", dim=True)))
        if r["words"]:
            out += [line(p(lead + w)) for w in wrap(f"\"{r['words']}\"", room, 5)]
        if r.get("next") and not r["done_at"]:
            out += [line(p(lead + w)) for w in wrap(next_step(r["next"]), room, 3)] + [line(p(lead + w, dim=True)) for w in wrap(f"now: {r['state']}" if r["state"] else "", room, 3)]
        far = [s["name"] for s in self.store.stages_for(self.data, r) if s["name"] in r["passed"]][-1:]
        behind = [s["name"] for s in self.store.stages_for(self.data, r)]
        behind = [x for x in behind[:behind.index(far[0])] if not any(s["name"] == x and s.get("check") for s in self.data["stages"])] if far else []
        seen = [f"{pressed(s, r) or ('◐' if s['name'] in behind else '→' if s['name'] == r['stage'] else '○')} {s['name']}{': ' + r['passed'][s['name']]['proof'] if s['name'] in r['passed'] else ''}"
                for s in self.store.stages_for(self.data, r) if s["group"] != "waiting"]
        blind = self.store.read("blind.json", {})
        for text, s in zip(seen, [s for s in self.store.stages_for(self.data, r) if s["group"] != "waiting"]):
            why = blind.get(f"{r['id']} {s['name']}")
            out.append(line(p(lead + cut(text + (f" (can't check: {why})" if why else ""), room), dim=True)))
        notes = [h for h in self.store.lines("history.jsonl") if (h.get("request") or {}).get("id") == r["id"] and (h.get("text") or h.get("note"))]
        out += [line(p(lead + cut(f"{age(h['at'])} {h.get('text') or h.get('note')}", room), dim=True)) for h in notes[-3:]]
        if r["who"]:
            out += [self.door(name, lead, "with ") for name in r["who"][:3]]
        out += [line(p(lead + cut(u, room), dim=True)) for u in r["links"][:3]]
        out.append(line(p(lead + "not this", dim=True), fill=f"Not this ({r['id']}): "))
        out.append(line(p(lead + "nudge", dim=True), fill=f"Nudge {r['id']}"))
        return out

    def setup(self, page):
        c = self.columns
        out = [line(*between([p(f"Set up {self.settings.get('title', '')}", bold=True)],
                             [p("nothing starts until you approve" if self.wide else "not approved", dim=True)], c)), line()]

        def part(title, rows, note=""):
            if rows:
                out.append(line(p(title, bold=True), p("  " + cut(note, c - width(title) - 2) if note else "", dim=True)))
                out.extend(rows)
                out.append(line())
        stages = " → ".join(s["name"] + ("*" if s["group"] == "yours" else "") for s in page["stages"])
        told = [s["name"] for s in page["stages"] if s["group"] not in ("waiting", "yours") and not s.get("check")]
        kinds = list(dict.fromkeys(k for s in page["stages"] for k in s.get("kinds", [])))
        if kinds:  # each kind goes its own way
            wide, rows = max(map(width, kinds)) + 2, []
            for k in kinds[:6]:
                way = " → ".join(s["name"] + ("*" if s["group"] == "yours" else "") for s in page["stages"]
                                 if s["group"] != "waiting" and (not s.get("kinds") or k in s["kinds"]))
                rows += [line(p("  " + (k + " " * (wide - width(k)) if not n else " " * wide), dim=True), p(r)) for n, r in enumerate(wrap(way, c - wide - 2, 3))]
        else:
            rows = [line(p("  " + r)) for r in wrap(stages, c - 2, 5)]
        if told:
            rows += [line(p("  " + r, dim=True)) for r in wrap(f"◐ only a session can say: {', '.join(told)}", c - 2, 2)]
        if "*" in stages:
            rows.append(line(p("  * yours", AMBER)))
        part("Stages", rows)
        part("Came out wrong", [line(p("  " + r, AMBER)) for w in page.get("wrong", [])[:5] for r in wrap(w, c - 2, 2)], page.get("tried", ""))
        for title, key in (("Take on", "take"), ("Leave alone", "leave")):
            names = page.get("sessions", {}).get(key, [])
            part(f"{title} {len(names)}", [line(p("  " + r)) for r in wrap(", ".join(names), c - 2, 4)] if names else [])
        have = [r["title"] for r in self.data["requests"] if not r["done_at"] and not r["own"]]
        part(f"On your list already {len(have)}", [line(p("  " + r)) for r in wrap(", ".join(have), c - 2, 4)] if have else [])
        found = page.get("found", [])
        rows = [line(p(f"  \"{cut(f.get('words', ''), (c - 24 if self.wide else c - 5))}\""), p(f"  {cut(f.get('who', ''), 18)}" if self.wide else "", dim=True))
                for f in found[:8]]
        part(f"Open requests found {len(found)}", rows + ([line(p(f"  {len(found) - 8} more", dim=True))] if len(found) > 8 else []))
        part("Could look every so often", [line(p("  " + cut(x, c - 2))) for x in page.get("looks", [])[:4]], "off until you say so")
        rows, picks = [], False
        for n, q in enumerate(page.get("questions", [])[:3], 1):
            q = q if isinstance(q, dict) else {"text": q}
            rows += [line(p("  " + r)) for r in wrap(f"{n}. {q['text']}", c - 2, 3)]
            for m, o in enumerate(q.get("options", []), 1):
                picks |= q.get("pick") == m
                mark = "     ✦ " if q.get("pick") == m else "       "
                rows.append(line(p(mark + cut(o, c - 7), GREEN if q.get("pick") == m else None)))
            rows += [line(p("       " + r, dim=True)) for r in wrap(q.get("why", ""), c - 7, 2)] if q.get("why") else []
        part("Questions", rows, "approving takes the ✦ answers" if picks else "")
        if self.data["stages"]:
            out.append(line(p("back to the list", dim=True), open="setup"))
        if page.get("hashes") and self.store.hashes(page["stages"]) != page["hashes"]:
            out.append(line(p("a check is being corrected: wait a minute to approve", AMBER)))
            return out
        out.append(line(p("[ Approve ]", GREEN, bold=True), p("  or type approve, or what to change", dim=True), submit="approve"))
        return out


def screen(store, columns, opened=(), rows=0):
    try:
        out = Pane(store, columns, opened, rows).draw()
        return [x for n, x in enumerate(out) if x["p"] or not n or out[n - 1]["p"]]  # never two empty lines
    except Exception as why:  # noqa: BLE001 - the pane says so rather than show an old list as new
        return [line(p("The list can't be read: ", RED), p(f"{type(why).__name__}: {why}"[:200]))]
