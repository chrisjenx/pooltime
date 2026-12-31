"""What comes next for each open request: somebody is on it, or it waits for something and is looked at again at a time. What is due wakes the
assistant, in one piece and by day, and again until it is dealt with. The next step is `next` of a request: {what, look, clock, after, at}."""
import re, time

from prs import at as stamp
from store import QUIET, Refused, about, gh, now

NOBODY, SHARED = 3600, 86400  # from when a request with nobody on it is due, and one whose session has others beside it
AGAIN, GATHER, MOST = 4 * 3600, 1800, 12  # when what is still due is said again, how far apart such news is at least, how many at once
WEEK, FAR, WHAT = 7, 92, 60  # days until a look when only `after` is given, and at most; characters of the step
NIGHT = [22, 8]  # hours, here; `night` in settings.json changes it, [] is none
FORMS = "4h, 3d, 2w, 17:00, 2027-01-31 or \"2027-01-31 17:00\""
THEIRS = re.compile(r"\b(waits?|waiting) for (you|the owner)\b(?! to (try|see|test))|\b(you|the owner) decides?\b|\b(needs?|until|waits? for|once) (your|the owner's) (yes|ok|answer|choice|decision|word)\b", re.I)


def hours(store):
    night = store.settings().get("night", NIGHT)
    if night == []:
        return None
    return night if isinstance(night, list) and len(night) == 2 and all(type(h) is int and 0 <= h < 24 for h in night) else NIGHT


def is_night(store, at):
    night, hour = hours(store), time.localtime(at).tm_hour
    return bool(night) and (night[0] <= hour or hour < night[1] if night[0] > night[1] else night[0] <= hour < night[1])


def morning(store, day):
    """The hour the night ends, on that day: what is for the same day comes up together."""
    return int(time.mktime((*day[:3], (hours(store) or NIGHT)[1], 0, 0, 0, 0, -1)))


# setting one

def when(store, text):
    """(the time meant, whether it is one of the clock: then the night doesn't put it off)."""
    text, today, clock = text.strip().lower(), time.localtime(now()), False
    later = re.fullmatch(r"(\d{1,3}) ?([hdw])", text)
    if later and later[2] == "h":
        at = now() + int(later[1]) * 3600
    elif later:
        at = morning(store, (today.tm_year, today.tm_mon, today.tm_mday + int(later[1]) * (7 if later[2] == "w" else 1)))
    else:
        try:
            if re.fullmatch(r"\d{1,2}:\d\d", text):
                hour = time.strptime(text, "%H:%M")
                at, clock = int(time.mktime((*today[:3], hour.tm_hour, hour.tm_min, 0, 0, 0, -1))), True
            elif " " in text:
                at, clock = int(time.mktime((*time.strptime(text, "%Y-%m-%d %H:%M")[:5], 0, 0, 0, -1))), True
            else:
                at = morning(store, time.strptime(text, "%Y-%m-%d"))
        except (ValueError, OverflowError):
            raise Refused(f"When is {text!r}? look= takes {FORMS}.") from None
    if at <= now():
        raise Refused(f"{text} is over ({time.strftime('%-d %b %H:%M', time.localtime(at))}). look= takes {FORMS}.")
    if at > now() + (FAR + 1) * 86400:
        raise Refused(f"At most {FAR} days ahead: then it gets a new time.")
    return at, clock


def waits_for(store, data, rid, text):
    """What `after=` names, each as something that is seen to happen."""
    project, out = store.settings().get("project") or "", []
    for part in [x.strip() for x in text.split(",") if x.strip()]:
        link = re.fullmatch(r"https://github\.com/([\w.-]+/[\w.-]+)/(?:pull|issues)/(\d+)(?:[/?#].*)?", part)
        number, release = re.fullmatch(r"#(\d+)", part), re.fullmatch(r"release(?: ([\w.-]+/[\w.-]+))?", part, re.I)
        if re.fullmatch(r"r\d+", part, re.I):
            other = store.find(data, part)
            if other["id"] == rid.upper():
                raise Refused(f"{other['id']} can't wait for itself.")
            if other["done_at"]:
                raise Refused(f"{other['id']} is closed already: there is nothing to wait for.")
            out.append({"kind": "request", "id": other["id"], "name": other["title"]})
            continue
        if not link and not number and not release:
            raise Refused(f"after= takes a request (R12), a pull request or an issue (#12 or its link), or `release`, with commas between; not {part!r}. "
                          "What nothing can see goes into next=, with the day to look in look=.")
        repo = link[1] if link else release[1] if release and release[1] else project
        if not re.fullmatch(r"[\w.-]+/[\w.-]+", repo):
            raise Refused(f"Give the whole link instead of {part}: the project has no repository on GitHub.")
        one = {"kind": "release", "repo": repo, "name": "the next release" + (f" of {repo.split('/')[1]}" if repo.lower() != project.lower() else ""), "at": now()} if release else \
              {"kind": "issue", "repo": repo, "id": int((link or number)[2 if link else 1]), "name": f"#{(link or number)[2 if link else 1]}"}
        try:
            over = happened(one)
        except Exception as why:  # noqa: BLE001 - a number that isn't there would never happen
            raise Refused(f"{part} can't be read on GitHub ({str(why)[:120]}). Without after=, only look= says when it comes up.") from None
        if over:
            raise Refused(f"{over} already: there is nothing to wait for.")
        out.append(one)
    return out


def step(store, r, given, after):
    """The next step of a request from what `asks set` was given: `next`, `look`, and `after` as `waits_for` read it. `next=` alone and empty takes it away."""
    if given == {"next": ""}:
        return None
    had = r.get("next") or {}
    what = " ".join(given.get("next", had.get("what") or "").split())
    if not what:
        raise Refused("Say in a few plain words what comes next, the owner reads them: next=\"switch the second app too\".")
    if len(what) > WHAT:
        raise Refused(f"next= has at most {WHAT} characters, and this has {len(what)}. The rest goes into the state.")
    if after is None:
        after = [a for a in had.get("after", [])] if not over(had) else []
    if "look" in given:
        at, clock = when(store, given["look"])
    elif had.get("look", 0) > now():
        at, clock = had["look"], had.get("clock", False)
    elif after:
        at, clock = when(store, f"{WEEK}d")
    else:
        raise Refused(f"When is it looked at again? look= ({FORMS}), or after= (R12, #12, release).")
    return {"what": what, "look": at, "clock": clock, "after": after, "at": now()}


def over(step):
    """Whether all it waited for has happened."""
    return bool(step and step.get("after")) and all(a.get("done") for a in step["after"])


# in words

def day(at):
    then, today = time.localtime(at), time.localtime(now())
    return time.strftime("%H:%M" if then[:3] == today[:3] else "%-d %b", then)


def left(step):
    return " and ".join(a["name"] for a in step.get("after") or [] if not a.get("done"))


def short(step):
    """For the row of a request: when, then what."""
    if over(step):
        return f"{step['after'][-1]['done']} · {step['what']}"
    return f"{'after ' + left(step) if left(step) else day(step['look'])} · {step['what']}"


def whole(step):
    if over(step):
        return f"next: {step['what']} · {', '.join(a['done'] for a in step['after'])}"
    return f"next: {step['what']} · " + (f"after {left(step)}, or {day(step['look'])} at the latest" if left(step) else f"looked at again {day(step['look'])}")


# what is due

class Steps:
    def __init__(self, store):
        self.store, self.data = store, store.list()
        self.open = [r for r in self.data["requests"] if not r["done_at"]]
        for r in self.open:
            store.move_on(self.data, r)
        self.sessions = {s["name"]: s for s in store.read("sessions.json", {"sessions": []})["sessions"]}
        self.questions = store.read("questions.json", [])
        self.asking = [q for q in self.questions if q["open"]]

    def asked(self, r):
        return any(r["id"] in about(q) or not about(q) and q["who"] in r["who"] for q in self.asking)

    def sign(self, r):
        """When it was last noted or answered."""
        return max([r["last_sign"], *(q.get("answered_at") or 0 for q in self.questions if r["id"] in about(q))])

    @staticmethod
    def works(s, noted):
        """Whether a session is at it: also one that rested a while ago only. What was last seen of one whose machine is away counts no longer than that,
        and something it left running no longer than a day. A dialog is no work: its question is on the list, or was settled."""
        quiet = now() - max(s.get("last") or 0, noted)
        return quiet <= QUIET or bool(s.get("active") or s.get("prompt")) and now() - (s.get("away") or now()) <= QUIET and (quiet <= SHARED or bool(s.get("prompt")))

    def on(self, r):
        """(whether a session is on it, the one that only has it beside others). One that isn't seen yet may have been started just now."""
        beside = None
        for name in r["who"]:
            s = self.sessions.get(name)
            if not (self.works(s, r["last_sign"]) if s else now() - r["last_sign"] < NOBODY):
                continue
            others = sum(name in x["who"] for x in self.open) - 1
            if not others or now() - r["last_sign"] <= SHARED:
                return True, None
            beside = (name, others)
        return False, beside

    def due(self, r, grace=True):
        """(sort, in words, since when) of a request that needs a next step now, or None."""
        n = r.get("next")
        if r["done_at"] or self.asked(r):
            return None
        if over(n):
            return "happened", f"{', '.join(a['done'] for a in n['after'])}. Next: {n['what']}", max(a["at_done"] for a in n["after"])
        if n:
            if n["look"] > now():
                return None
            return "time", f"it is time to look again{', and it still waits for ' + left(n) if left(n) else ''}. Next: {n['what']}", n["look"]
        sign, (on, beside) = self.sign(r), self.on(r)
        if self.store.yours(self.data, r):  # a session that is on it may still change what they said no to
            return ("yours", f"it stands at {r['stage']}, which is the owner's, and no question asks them", sign) if now() - sign > (SHARED if on else NOBODY if grace else -1) else None
        if any(p["parent"] == r["id"] for p in self.open):
            return None  # its parts have theirs
        if on:
            return None
        if beside:
            return "beside", f"no next step: {beside[0]} has it beside {beside[1]} other{'s' * (beside[1] > 1)}, and nothing was noted on it for {(now() - r['last_sign']) // 3600}h", r["last_sign"]
        sign = max([sign, *(self.sessions.get(n, {}).get("last") or 0 for n in r["who"])])
        if grace and now() - sign <= NOBODY:
            return None
        return "nobody", f"no next step, and {', '.join(r['who']) + (' sleeps or is gone' if len(r['who']) == 1 else ' sleep or are gone') if r['who'] else 'nobody on it'}", sign


def happened(a):
    """What came of something on GitHub, in a few words, or None as long as it hasn't happened."""
    if a["kind"] == "release":
        got = gh(["release", "list", "-R", a["repo"], "--exclude-drafts", "--exclude-pre-releases", "--limit", "1", "--json", "tagName,publishedAt"], 30)
        return f"{got[0]['tagName']} is out" if got and stamp(got[0]["publishedAt"]) > a["at"] else None
    got = gh(["api", f"repos/{a['repo']}/issues/{a['id']}", "--jq", "{state, pull: (.pull_request != null), merged: .pull_request.merged_at}"], 30)
    if got["state"] != "closed":
        return None
    return f"#{a['id']} is " + ("merged" if got["merged"] else "closed without a merge" if got["pull"] else "closed")


def same(a, b):
    return all(a.get(k) == b.get(k) for k in ("kind", "repo", "id"))


def note(store, rid, step, a, words):
    """Something it waited for has happened. Not if it waits for something else by now."""
    def apply(data):
        r = store.find(data, rid)
        one = next((x for x in (r.get("next") or {}).get("after", []) if same(x, a) and not x.get("done")), None)
        if not one or r["next"]["at"] != step["at"] or r["done_at"]:
            return []
        one.update(done=words, at_done=now())
        return r
    store.change("waited for", apply, text=words)


def look(store):
    """Asks GitHub for what the open requests wait for, each thing once. One that can't be read doesn't stop the others."""
    said, failed = {}, []
    for r in store.list()["requests"]:
        for a in (r.get("next") or {}).get("after", []) if not r["done_at"] else []:
            if a.get("done") or a["kind"] == "request":
                continue
            key = (a["repo"], a.get("id"), a.get("at"))
            if key not in said:
                try:
                    said[key] = happened(a)
                except Exception as why:  # noqa: BLE001
                    said[key] = None
                    failed.append(f"{a['repo']} {a['name']}: {why}")
            if said[key]:
                note(store, r["id"], r["next"], a, said[key])
    if failed:
        raise ValueError("; ".join(failed)[:400])


def news(store, state):
    """What to tell of the requests that are due, all in one, or None. Each again after some hours, until it has a next step or somebody on it."""
    data = store.list()
    done = {r["id"]: r for r in data["requests"] if r["done_at"]}
    for r in data["requests"]:
        for a in (r.get("next") or {}).get("after", []) if not r["done_at"] else []:
            if a["kind"] == "request" and not a.get("done") and a["id"] in done:
                note(store, r["id"], r["next"], a, f"{a['name']} is closed")
    steps, told = Steps(store), state.setdefault("due", {})
    still = {r["id"] for r in steps.open if steps.due(r, grace=False)}
    for rid in [rid for rid in told if rid not in still]:
        del told[rid]
    due, night = [(r, steps.due(r)) for r in steps.open], is_night(store, now())

    def says(r, why):
        before = told.get(r["id"], 0)
        new = why[0] in ("time", "happened") and before < why[2]  # told before this came
        return (new or now() - before >= AGAIN) and (not night or new and why[0] == "time" and r["next"].get("clock"))
    due = [(r, why) for r, why in due if why and says(r, why)]
    if not due or now() - state.get("due_at", 0) < GATHER or store.read("read.json", {}).get("lines", 0) < state.get("due_line", 0):
        return None  # nothing, or the last such news hasn't been read yet
    due.sort(key=lambda x: (("happened", "time", "yours", "nobody", "beside").index(x[1][0]), x[1][2]))
    told.update({r["id"]: now() for r, _ in due[:MOST]})
    state["due_at"] = now()
    lines = [f"- {r['id']} {r['title']}: {why[1]}.{' State: ' + chr(34) + ' '.join(r['state'].split())[:160] + chr(34) if r['state'] else ''}" for r, why in due[:MOST]]
    return ("To follow up. Move each one on, or say when it is looked at again: `asks set R next=\"what comes then\" look=3d`, or after=R12, #12 or release. Only the owner can decide it: "
            "`asks question … --for R`. Over: `asks close R`. What gets none of these comes up again.\n" + "\n".join(lines) + (f"\nand {len(due) - MOST} more, a little later" if len(due) > MOST else ""))
