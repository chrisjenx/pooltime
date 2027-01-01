"""The list of what the owner asked for: plain files in one folder, one per project."""
import calendar, concurrent.futures, contextlib, fcntl, hashlib, json, os, re, subprocess, tempfile, time

from belongs import chosen

DONE_FOR = 24 * 3600
QUIET = 4 * 3600
UNSORTED_AMBER = 600
QUEUED = 900  # seconds an answer may wait in the busy assistant's queue before its question shows again
GONE = "no longer asked there"
SHARE = os.path.join(os.path.dirname(os.path.realpath(__file__)), "share")  # the `gh` of a round of checks
ONE_JOB = ("This session has this one job. Fix what the job needs and what it breaks, nothing else: whatever else you find goes into an issue in a few lines, and you go on. "
           "Take it to its end, clean up after yourself, say that it is done, and stop.")
ON_ITS_WAY = 300  # seconds an answer may take to reach the session that asked
FREED = 900  # seconds a session may take to ask again what its dead dialog asked
LONG = 200  # characters from which words typed in another session have to be sorted
TITLE = 30


class Refused(Exception):
    """Said to whoever called, as it is."""


def now():
    return int(time.time())


def lives(pid):
    try:
        os.kill(int(pid), 0)
        return True
    except PermissionError:
        return True
    except (OSError, TypeError, ValueError, OverflowError):
        return False


def of_session():
    """The process of the session this runs in, as Claude Code tells its children."""
    told = os.environ.get("CLAUDE_PID", "")
    return int(told) if told.isdigit() else None


def clean(text):
    """Half a character (a cut emoji) can't be written to a file."""
    return text.encode("utf-8", "replace").decode() if isinstance(text, str) else text


def about(question):
    """The requests a question is for."""
    return [r.strip() for r in (question.get("for") or "").split(",") if r.strip()]


def in_dialog(q):
    return q["who"] != "assistant" and ":needs:" not in (q.get("key") or "")


GONE_FOR = 600  # how long a question that ended without the owner keeps its place


def dialog_id(dialog):
    """As pooltime knows it: a dialog that isn't in its session's conversation has an id of pooltime's own."""
    return re.sub(r"^unwritten-", "unwritten:", dialog)


def settled_here(q):
    """Ended by the assistant with a reason, not by the session that asked."""
    return not q["open"] and q.get("settled") not in (None, GONE)


def their_words(q, answer):
    """Which question it answers and whose words it is: the bare words told a session neither, and it asked the owner again."""
    return f"The owner answered your question on my list.\nYour question: {q['text']}\nTheir answer, word for word: {answer}"


def squash(text):
    return re.sub(r"\s+", " ", text).strip().casefold()


def why_steered(prompt):
    """Why a session is started among the owner's own, as its prompt says in a line of its own: a few words at least, or nothing."""
    found = re.search(r"^[ \t]*not automated because:[ \t]*(\S.*?)[ \t]*$", str(prompt), re.I | re.M)
    return found[1] if found and len(found[1].split()) > 2 else ""


def same_answer(option, answer):
    """The option is what they answered: alone, or as one part of a dialog with several questions."""
    option, answer = (squash(re.sub(r"\(recommended\)", "", x, flags=re.I)).strip(" .") for x in (option, answer))
    return bool(option) and (option == answer or len(option) > 12 and option in answer)


def speaks_of_pictures(q):
    return bool(re.search(r"\b(pictures?|screenshots?|mock-?ups?|mocks?|drawings?|drawn|images?|shown above|as shown)\b", q["text"], re.I))


NONE = "none"


def gave(q):
    """What the assistant added to a question: {"items", "links", "says"?: words of the message that belongs to it, "context"?: its own sentences}. A page from before that was kept apart has it: its pictures, where they aren't just those of the session."""
    if q.get("gave"):
        return q["gave"]
    seen = lambda items: sorted((x["path"], x.get("caption") or "", x.get("said") or "") for x in items or [])  # noqa: E731
    had, items = q.get("page") or {}, (q.get("page") or {}).get("items") or []
    return {"items": items if seen(items) != seen((q.get("about_it") or {}).get("items")) else [], "links": had.get("links") or []}


def hears(q, seen, later=False):
    """Gives a question what its session said before it, where that isn't what it has: from before that was kept whole, or written after the question was noted."""
    had = q.get("about_it") or {}
    said, before = (seen or {}).get("said"), had.get("said")
    if said == before or not said and not ((seen or {}).get("read") and had.get("wrote")):
        return False
    if later and before and before[-1]["text"] not in [m["text"] for m in said]:
        return False  # it speaks of something else by now: no dialog tells what stood before this question
    q["gave"] = gave(q)  # told by what it had before
    q["about_it"] = {**seen, **({} if seen["items"] else {k: had[k] for k in ("items", "from") if k in had})}
    q["tries"] = 0
    return True


def said_with(q):
    """All its session said before the question: [{at, text}]. Most of it are notes on its work."""
    about = q.get("about_it") or {}
    return about.get("said") or ([{"at": None, "text": about["wrote"]}] if about.get("wrote") else [])


def belonging(q):
    """What of it belongs to the question: what the assistant said it is, else what the rule finds. Nothing is an answer too."""
    says = gave(q).get("says")
    if says == NONE:
        return []
    return [m for m in said_with(q) if says and says in squash(m["text"])][-1:] or chosen(said_with(q), q)


def to_read(q):
    """What the owner reads with a question: the assistant's own sentences on it, and what its session wrote for it."""
    return bool(gave(q).get("context") or belonging(q))


class Store:
    def __init__(self, folder):
        self.dir = os.path.abspath(os.path.expanduser(folder))
        for sub in ("", "checks", "drafts", "images"):
            os.makedirs(os.path.join(self.dir, sub), exist_ok=True)

    def path(self, name):
        return os.path.join(self.dir, name)

    @contextlib.contextmanager
    def lock(self):
        with open(self.path(".lock"), "a") as held:
            fcntl.flock(held, fcntl.LOCK_EX)
            yield

    def read(self, name, default):
        try:
            with open(self.path(name), encoding="utf-8") as f:
                return json.load(f)
        except FileNotFoundError:
            return default

    def write(self, name, value):
        fd, tmp = tempfile.mkstemp(dir=self.dir, prefix="." + name)
        with os.fdopen(fd, "w", encoding="utf-8", errors="replace") as f:
            json.dump(value, f, ensure_ascii=False, indent=1)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, self.path(name))
        if name == "questions.json":
            import board
            with contextlib.suppress(Exception):  # the list never fails for what is made of it
                board.publish(self)

    def lines(self, name):
        """The whole lines of a file; one cut off by a crash is skipped."""
        out = []
        try:
            with open(self.path(name), encoding="utf-8", errors="replace") as f:
                for line in f:
                    with contextlib.suppress(ValueError):
                        out.append(json.loads(line))
        except FileNotFoundError:
            pass
        return out

    def add_line(self, name, value):
        path = self.path(name)
        data = (json.dumps(value, ensure_ascii=False) + "\n").encode("utf-8", "replace")
        with open(path, "ab") as f:
            if f.tell():
                with open(path, "rb") as r:
                    r.seek(-1, os.SEEK_END)
                    if r.read(1) != b"\n":  # the line before was cut off
                        data = b"\n" + data
            f.write(data)
            f.flush()
            os.fsync(f.fileno())

    # settings and the list

    def waits(self, session, late=60):
        """Whether somebody waits for news, and for this process of the session: what one waits for that has ended reaches nobody."""
        one = self.read("waiting.json", {})
        return lives(one.get("pid")) and now() - one.get("beat", 0) < late and (not session or one.get("of") in (None, session))

    def settings(self):
        return self.read("settings.json", {})

    def set(self, **what):
        """Changes these settings and no others: more than one process writes them."""
        with self.lock():
            self.write("settings.json", {**self.settings(), **what})

    def list(self):
        return self.read("list.json", {"stages": [], "requests": [], "setup": None})

    def change(self, what, apply, **about):
        """Applies a change under the lock. The history has the whole request, so it can rebuild the list."""
        with self.lock():
            data = self.list()
            touched = apply(data)
            data["updated"] = now()
            for request in touched if isinstance(touched, list) else [touched]:
                self.add_line("history.jsonl", {"at": now(), "what": what, **about, "request": request})
            if not touched:
                self.add_line("history.jsonl", {"at": now(), "what": what, **about, "stages": data["stages"], "setup": data["setup"]})
            self.write("list.json", data)
            return touched

    def rebuild(self):
        with self.lock():
            requests, stages, setup = {}, [], None
            for line in self.lines("history.jsonl"):
                if line.get("request"):
                    requests[line["request"]["id"]] = line["request"]
                if "stages" in line:
                    stages, setup = line["stages"], line.get("setup")
            data = {"stages": stages, "requests": list(requests.values()), "setup": setup, "updated": now()}
            self.write("list.json", data)
            return data

    @staticmethod
    def find(data, rid):
        for request in data["requests"]:
            if request["id"] == rid.upper():
                return request
        raise Refused(f"There is no {rid}.")

    # what the owner writes

    def messages(self):
        """Each message as it stands: later lines for an id change the earlier ones."""
        found = {}
        for line in self.lines("messages.jsonl"):
            found.setdefault(line["id"], {}).update(line)
        return list(found.values())

    def hear(self, text, source="owner", key=None, images=(), at=None, note=False):
        text = clean(text)
        with self.lock():
            messages = self.messages()
            for message in messages:
                if key and message.get("key") == key:
                    return message["id"], False
                if key and message["source"] == source and message["text"] == text and abs(message["at"] - (at or now())) < 600:
                    return message["id"], False  # queued, then shown again as a message of its own
            mid = f"M{len(messages) + 1}"
            self.add_line("messages.jsonl", {
                "id": mid, "at": at or now(), "text": text, "images": list(images), "source": source,
                "key": key, "status": "note" if note else "unsorted", "left_out": []})
            return mid, True

    def unsorted(self):
        return [m for m in self.messages() if m["status"] == "unsorted"]

    def sort(self, mid, sorted_as):
        message = next((m for m in self.messages() if m["id"] == mid.upper()), None)
        if not message:
            raise Refused(f"There is no {mid}.")
        if message["status"] == "sorted":
            raise Refused(f"{mid} is sorted already. Use `asks set` or `asks add`.")
        wanted, left = sorted_as.get("requests") or [], sorted_as.get("left_out") or []
        if not wanted and not left:
            raise Refused("Say what became of the message: requests, left_out, or both.")
        whole = squash(message["text"])
        quotes = [squash(clean(r.get("words", ""))) for r in wanted] + [squash(clean(q.get("quote", ""))) for q in left]
        if quotes == ["*"]:  # all of it is no request
            quotes = [whole]
        for quote in quotes:
            if not quote or quote not in whole:
                raise Refused(f"These words are not in {mid}: {quote!r}. Quote the owner exactly.")
        missed = uncovered(whole, quotes)
        if missed:
            raise Refused("Nothing says what became of these parts. Add them to a request's words, or to left_out with why:\n" + "\n".join(missed))
        for q in left:
            if not q.get("why"):
                raise Refused("Say why each left out part is no request.")

        def apply(data):  # a sort that was cut off half way has made some of them already
            had = {(r["from"], r["title"]): r for r in data["requests"]}
            return [had.get((mid.upper(), (r.get("title") or "").strip())) or self.new(data, r, mid.upper(), message) for r in wanted]

        made = self.change("sorted", apply, message=mid.upper()) if wanted else []
        with self.lock():
            self.add_line("messages.jsonl", {"id": mid.upper(), "status": "sorted", "left_out": left})
        return made

    def new(self, data, given, mid=None, message=None):
        title = (given.get("title") or "").strip()
        if not title or len(title) > TITLE:
            raise Refused(f"A title has 1 to {TITLE} characters: {title!r} has {len(title)}.")
        self.can_be_part(data, None, given.get("parent"))
        self.known_kind(data, given.get("kind"))
        number = max([int(r["id"][1:]) for r in data["requests"]] or [0]) + 1
        first = data["stages"][0]["name"] if data["stages"] else "asked"
        request = {
            "id": f"R{number}", "title": title, "words": given.get("words", ""), "from": mid,
            "own": bool(given.get("own")) or bool(message and message["source"].startswith("session ")),
            "stage": first, "state": given.get("state", ""), "kind": given.get("kind"), "who": given.get("who") or [],
            "links": given.get("links") or [], "parent": (given.get("parent") or "").upper() or None,
            "images": message.get("images", []) if message else [], "passed": {},
            "asked_at": message["at"] if message else now(), "last_sign": now(), "done_at": None}
        data["requests"].append(request)
        return request

    def can_be_part(self, data, rid, parent):
        if not parent:
            return
        if self.find(data, parent)["parent"] or parent.upper() == rid or any(r["parent"] == rid for r in data["requests"] if rid):
            raise Refused("Only one level of parts.")

    @staticmethod
    def known_kind(data, kind):
        kinds = {k for s in data["stages"] for k in s.get("kinds") or []}
        if kind and kind not in kinds:
            raise Refused(f"There is no kind {kind!r}. The stages have: {', '.join(sorted(kinds)) or 'none'}.")

    # stages

    def stages_for(self, data, request):
        return [s for s in data["stages"] if not s.get("kinds") or not request.get("kind") or request["kind"] in s["kinds"]]

    def open_stages(self, data, request):
        return [s["name"] for s in self.stages_for(data, request) if s["group"] != "waiting" and s["name"] not in request["passed"]]

    def holding(self, name):
        """The open requests that still need this session. Once only what happens after its merge is left (a release, a deploy), it can go."""
        data, out = self.list(), []
        for r in data["requests"]:
            if name in r["who"] and not r["done_at"]:
                self.move_on(data, r)
                stages = self.stages_for(data, r)
                left = stages[next((n for n, s in enumerate(stages) if s["name"] == r["stage"]), 0):]
                left = [s for s in left if s["name"] not in r["passed"]]
                if any(s["group"] in ("yours", "waiting") or (s.get("check") or "").startswith("pr-merged") or s["group"] == "moving" and not s.get("check") for s in left) or not stages:
                    out.append(r)
        return out

    def move_on(self, data, request):
        """The stage a request stands at: the first that applies and has not passed. Once somebody has it, it no longer waits.
        What only a session can say is behind it when something after it has passed: a merged change isn't being built."""
        begun, stages = bool(request["who"] or request["passed"]), self.stages_for(data, request)
        far = max([n for n, s in enumerate(stages) if s["name"] in request["passed"]], default=-1)
        for n, stage in enumerate(stages):
            behind = n < far and not stage.get("check")
            if stage["name"] not in request["passed"] and not behind and not (begun and stage["group"] == "waiting"):
                request["stage"] = stage["name"]
                return

    def said(self, rid, stage, proof):
        """A stage told by a session: only where pooltime can't see for itself."""
        data = self.list()
        request, known = self.find(data, rid), next((s for s in data["stages"] if s["name"] == stage), None)
        if known and known["group"] == "yours":
            raise Refused(f"{stage} is the owner's. Did they say yes already? `asks pass {rid} \"{stage}\" --by owner --said \"their exact words\"`. If not: `asks question`.")
        if known and known.get("check"):
            answer, why = self.run_check(known["check"], request)
            if answer != "unknown":
                raise Refused(f"{stage} has a check, and it says {answer}: {why}")
        return self.passed(rid, stage, "session", proof)

    def owner_said(self, rid, stage, words):
        """A stage the owner passed in their own words. They have to be there, in something they typed, or be what they answered the session that has the request."""
        said = squash(words)
        where = next((m for m in reversed(self.messages()) if said and said in squash(m["text"]) and not m["source"].startswith("start of ")), None)
        if not where:
            answered = self.answered_to_its_session(self.find(self.list(), rid), said)
            if answered:
                return self.owner_answered(rid, stage, answered["id"])
            raise Refused(f"The owner typed no such words: {words!r}. Quote them exactly, or ask.")
        place = "" if where["source"] == "owner" else f", in {where['source'].removeprefix('worker ')}"
        return self.passed(rid, stage, "owner", f'you: "{words[:90]}" ({time.strftime("%-d %b", time.localtime(where["at"]))}{place})')

    def came_late(self, qid, read):
        """The owner's answer to a question of a session's dialog that ended here without one: a look may miss it. `read` has the answers in that session's
        conversation, and only one to this very question of this very dialog counts, from when it was given: it is for no request made after that."""
        q = next((q for q in self.read("questions.json", []) if q["id"] == qid.upper()), None)
        if not q or q["open"] or q.get("answer") or q.get("settled") != GONE or not q.get("key") or not in_dialog(q):
            return
        sid, dialog = q["key"].split(":")[:2]
        found = [a for a in read(sid) if a["key"] == dialog and a["question"] == q["text"] and a["answer"] and a["at"]]
        if found:
            given = calendar.timegm(time.strptime(found[-1]["at"][:19], "%Y-%m-%dT%H:%M:%S"))
            with self.lock():
                asked = self.read("questions.json", [])
                for x in asked:
                    if x["id"] == q["id"] and not x["open"] and not x.get("answer"):
                        x.update(answer=found[-1]["answer"], answered_at=min(given, x["answered_at"]))
                self.write("questions.json", asked)

    def owner_answered(self, rid, stage, qid):
        """A stage the owner passed by what they pressed or typed under a question about this request."""
        q = next((q for q in self.read("questions.json", []) if q["id"] == qid.upper()), None)
        if not q or not q.get("answer"):
            raise Refused(f"{qid} has no answer of the owner's.")
        request = self.find(self.list(), rid)
        if request["id"] not in about(q) and not self.of_its_session(q, request):
            raise Refused(f"{q['id']} was not asked about {request['id']}.")
        return self.passed(rid, stage, "owner", f'you: "{q["answer"][:60]}" to "{q["text"][:50]}" ({time.strftime("%-d %b", time.localtime(q["answered_at"]))})')

    def of_its_session(self, q, request):
        """Whether the session that asked has the request, or had it when it asked: one that has done its job is taken off. A question
        that says which requests it is for is for those only, and no answer is for a request made after it was given."""
        if q["who"] == "assistant":
            return False
        if about(q):
            return request["id"] in about(q)
        if q["answered_at"] < request["asked_at"]:
            return False
        if q["who"] in request["who"]:
            return True
        then = [h["request"] for h in self.lines("history.jsonl") if (h.get("request") or {}).get("id") == request["id"] and h["at"] <= q["at"]]
        return bool(then) and q["who"] in then[-1]["who"]

    def answered_to_its_session(self, request, said):
        """The latest question of the request's session whose recorded answer these words are: the answer whole, or as `Q7: 1`."""
        def plain(text):
            return squash(re.sub(r"\(recommended\)", "", text, flags=re.I)).strip(" .")

        named = re.fullmatch(r"(q\d+) ?: ?(.+)", said)
        for q in reversed(self.read("questions.json", [])):
            answer, words = q.get("answer"), said
            if not answer or named and q["id"].lower() != named[1]:
                continue
            if named:
                number = int(named[2]) if re.fullmatch("[1-9]", named[2]) else 0
                words = q["options"][number - 1] if 0 < number <= len(q["options"]) else named[2]
            if plain(words) and plain(words) == plain(answer) and self.of_its_session(q, request):  # reads the history: last
                return q
        return None

    def owner_there(self, name):
        """When the owner last wrote in that session themselves, if that was in the last four hours: it isn't cleaned up under them."""
        wrote = max((m["at"] for m in self.messages() if m.get("source") == f"worker {name}"), default=0)
        return wrote if now() - wrote < QUIET else None

    def one_job(self, data, request, names):
        """A session has one job from its start to its end: what isn't a part of it goes to a new one."""
        top = request["parent"] or request["id"]
        typed = next((m["source"] for m in self.messages() if m["id"] == request.get("from")), "")
        for name in names:
            if name == self.settings().get("maker") or "scheduled" in name.lower() or typed == f"worker {name}":
                continue  # who mends these tools; what runs on a schedule; where the owner asked for it themselves
            if any(name in r["who"] and (r["parent"] or r["id"]) == top for r in data["requests"] if r["id"] != request["id"]):
                continue  # a part of one of its jobs, also when the owner gave it several
            had = [r for r in data["requests"] if name in r["who"] and (r["parent"] or r["id"]) != top]
            if had:
                raise Refused(f"{name} {'has done its job' if all(r['done_at'] for r in had) else 'has its job'}: {had[0]['id']} {had[0]['title']}. One session, one job, so the owner wants it: start a new session for this. "
                              f"Only if this is needed for that job, or was broken by it: `asks set {request['id']} parent={had[0]['parent'] or had[0]['id']} who={name}`.")

    def undone(self, rid, stage, why):
        def apply(data):
            request = self.find(data, rid)
            request["passed"].pop(stage, None)
            self.move_on(data, request)
            return request

        return self.change("no longer passed", apply, stage=stage, text=why)

    def passed(self, rid, stage, by, proof):
        def apply(data):
            request = self.find(data, rid)
            if stage not in [s["name"] for s in data["stages"]]:
                raise Refused(f"There is no stage {stage!r}.")
            before = request["passed"].get(stage)
            if before and before["by"] == by and before["proof"] == proof:
                return []
            request["passed"][stage] = {"by": by, "proof": proof[:160], "at": now()}
            request["last_sign"] = now()
            self.move_on(data, request)
            return request

        return self.change("passed", apply, stage=stage, by=by)

    def close(self, rid, note, owner=False):
        if not owner:
            self.check(rid)

        def apply(data):
            request = self.find(data, rid)
            left = self.open_stages(data, request)
            if left and not owner:
                raise Refused(f"{rid} has not passed: {', '.join(left)}. It is not done.")
            parts = [r["id"] for r in data["requests"] if r["parent"] == request["id"] and not r["done_at"]]
            if parts and not owner:
                raise Refused(f"Parts of {rid} are open: {', '.join(parts)}.")
            request["done_at"], request["note"] = now(), note
            return request

        return self.change("closed", apply, note=note, by="owner" if owner else "assistant")

    # checks

    def hashes(self, stages):
        """What the check scripts of these stages are now."""
        out = {}
        for name in {s["check"].split()[0] for s in stages if s.get("check")}:
            with contextlib.suppress(OSError), open(self.path(f"checks/{name}"), "rb") as f:
                out[name] = hashlib.sha256(f.read()).hexdigest()
        return out

    def approved(self, name):
        try:
            with open(self.path(f"checks/{name}"), "rb") as f:
                return hashlib.sha256(f.read()).hexdigest() in self.settings().get("approved", [])
        except OSError:
            return False

    def run_check(self, check, request, approved_only=True, limit=30, env=None):
        """(`passed` | `not yet` | `unknown`, proof). Whatever goes wrong is `unknown`."""
        name = check.split()[0]
        if name in BUILT_IN:
            command = None
        elif not re.fullmatch(r"[\w.-]+", name) or not os.path.exists(self.path(f"checks/{name}")):
            return "unknown", f"there is no check {name}"
        elif approved_only and not self.approved(name):
            return "unknown", f"{name} is not approved"
        else:
            command = [self.path(f"checks/{name}"), *check.split()[1:]]
        try:
            if command is None:
                return BUILT_IN[name](request, check.split()[1:], limit, env)
            repo = self.settings().get("repo")
            done = subprocess.run(command, input=json.dumps(request), capture_output=True, text=True, timeout=limit, env=env,
                                  cwd=repo if repo and os.path.isdir(repo) else self.dir)
            answer, _, proof = done.stdout.strip().partition("\t")
            if done.returncode or answer not in ("passed", "not yet", "unknown") or "\n" in proof:
                return "unknown", f"{name} gave no answer"
            return answer, proof[:160]
        except subprocess.TimeoutExpired:
            return "unknown", f"{name} took over {limit}s"
        except (OSError, ValueError, KeyError) as why:
            return "unknown", f"{name}: {why}"[:160]

    def check(self, only=None):
        data = self.list()
        jobs = [(r, s) for r in data["requests"] if not r["done_at"] and (not only or r["id"] == only.upper())
                for s in self.stages_for(data, r) if s.get("check") and r["passed"].get(s["name"], {}).get("by") != "owner"]
        shared = self.path("github")
        env = {**os.environ, "PATH": SHARE + os.pathsep + os.environ.get("PATH", ""), "GH_SHARE": shared, "GH_ROUND": str(time.time())}
        with concurrent.futures.ThreadPoolExecutor(4) as pool:
            answers = list(pool.map(lambda job: self.run_check(job[1]["check"], job[0], env=env), jobs))
        with contextlib.suppress(OSError):
            for old in [f for f in os.scandir(shared) if time.time() - f.stat().st_mtime > 7 * 86400]:
                os.unlink(old.path)
        news = []
        for (request, stage), (answer, proof) in zip(jobs, answers):
            before = request["passed"].get(stage["name"])
            if answer == "passed" and not (before and before["by"] == "check"):
                self.passed(request["id"], stage["name"], "check", proof)
                news.append(f"{request['id']} passed {stage['name']}: {proof}")
            elif answer == "not yet" and before:
                self.undone(request["id"], stage["name"], proof)
                news.append(f"{request['id']} is no longer past {stage['name']}: {proof}")
        blind = {f"{r['id']} {s['name']}": proof for (r, s), (answer, proof) in zip(jobs, answers) if answer == "unknown"}
        if not only:
            self.write("blind.json", blind)
        return news, blind

    def quiet(self):
        """Open requests that nobody is on and that wait for nothing more, for hours now."""
        from steps import Steps
        steps = Steps(self)
        due = [(r, steps.due(r)) for r in steps.open]
        return [(r, now() - why[2]) for r, why in due if why and why[0] in ("nobody", "time", "happened") and now() - why[2] > QUIET and not steps.on(r)[0]]

    @staticmethod
    def yours(data, request):
        return any(s["name"] == request["stage"] and s["group"] == "yours" for s in data["stages"])

    # questions to the owner

    def ask(self, text, options=(), pick=None, why="", about=None, who="assistant", key=None, detail="", more=None):
        with self.lock():
            asked = self.read("questions.json", [])
            for q in asked:
                if key and q.get("key") == key and q.get("given") and now() - q["answered_at"] < ON_ITS_WAY:
                    return q["id"], False  # answered here a moment ago; one that never arrives is asked again
                if key and q["open"] and q.get("freed") and q["key"] != key and q["key"].split(":")[0] == key.split(":")[0] and squash(q["text"]) == squash(text):
                    # Asked again in a dialog that takes the answer the owner gave already. Other options: they look at it once more.
                    q.update(key=key, stuck=bool((more or {}).get("stuck")), freed=None, failed=False)
                    if list(options)[:4] != q["options"]:
                        q.update(options=list(options)[:4], held=None, pressed=None, pick=None)
                    self.write("questions.json", asked)
                    return q["id"], False
                if q["open"] and (key and q.get("key") == key or squash(q["text"]) == squash(text)):
                    if key and (q.get("key") or "").split(":")[0] == key.split(":")[0] and hears(q, (more or {}).get("about_it")):
                        self.write("questions.json", asked)
                    if key and q.get("key") and (q.get("there") or ":unwritten-" in q["key"]) and q["key"] != key and q["key"].split(":")[0] == key.split(":")[0] and in_dialog({"who": who, "key": key}):
                        q.update(key=key, there=bool((more or {}).get("there")), stuck=bool((more or {}).get("stuck")))  # its conversation has it now
                        self.write("questions.json", asked)
                        return q["id"], False
                    if key and q.get("key") == key and (more or {}).get("about_it", {}) and more["about_it"]["items"] and q.get("about_it") and (q["about_it"].get("from") or not q["about_it"]["items"]):
                        q.update(gave=gave(q), about_it=more["about_it"], tries=0)  # its pictures turned up after all
                        self.write("questions.json", asked)
                    elif more and "about_it" not in q:
                        q.update(more)
                        self.write("questions.json", asked)
                    elif "stuck" in (more or {}) and more["stuck"] != bool(q.get("stuck")) and not q.get("failed"):
                        q["stuck"] = more["stuck"]
                        self.write("questions.json", asked)
                    return q["id"], False
            if key and in_dialog({"who": who, "key": key}):
                over = next((q for q in asked if q.get("key") == key and settled_here(q)), None)
                if over:
                    return over["id"], False  # the assistant settled it, and the session still shows its dialog: the same question, not a new one
            lost = next((q for q in reversed(asked) if key and q.get("key") == key and in_dialog({"who": who, "key": key})), None)
            lost = lost if lost and lost.get("given") else None
            if lost:  # answered here before, and still open there: that answer goes once more, the owner isn't asked twice
                more = {**(more or {}), "held": lost["answer"], "again": lost.get("again", 0) + 1}
                if more.get("stuck") is not False or more["again"] > (1 if lost.get("sent") else 3):  # a dialog that takes none, or sent and not taken: the long way
                    more.update(stuck=True, failed=True)
                lost["given"] = None  # the new one has it: what they change or take back there doesn't come again from here
            seen = (more or {}).get("about_it")
            if key and seen and not seen["items"]:
                more = {**more, "about_it": {**seen, **self.pictures_before(asked, key, text, list(options)[:4])}}
            qid = f"Q{len(asked) + 1}"
            asked.append({"id": qid, "text": text, "options": list(options)[:4], "pick": pick, "why": why, "for": about,
                          "who": who, "key": key, "detail": detail, "open": True, "at": now(), "answer": None, **(more or {})})
            self.write("questions.json", asked)
            return qid, not lost

    def said_before(self, start, seen):
        """What a session said goes with the questions the assistant asks for it, too: those whose key starts so."""
        with self.lock():
            asked = self.read("questions.json", [])
            if any([hears(q, seen, later=True) for q in asked if q["open"] and (q.get("key") or "").startswith(start)]):
                self.write("questions.json", asked)

    @staticmethod
    def pictures_before(asked, key, text, options):
        """The pictures of the session's question before this one, for one that comes without any and is about the same: the owner gets both apart, and sees which is which."""
        its = [q for q in asked if (q.get("key") or "").split(":")[0] == key.split(":")[0] and now() - q["at"] < 24 * 3600]
        last = next((q for q in reversed(its) if (q.get("page") or {}).get("items") or (q.get("about_it") or {}).get("items")), None)
        if not last or not (options and options == last["options"] or speaks_of_pictures({"text": text})):
            return {}
        items = (last.get("page") or {}).get("items") or last["about_it"]["items"]
        mark = f" (from {last['id']}, which it asked before)"
        return {"items": [{**i, "caption": re.sub(r" \(from Q\d+, which it asked before\)$", "", i.get("caption") or os.path.basename(i["path"])) + mark} for i in items], "from": last["id"]}

    def names(self, value):
        """The sessions in a list with commas. A name can have commas itself: one that is known stays whole."""
        known = {s["name"] for s in self.read("sessions.json", {"sessions": []})["sessions"]} | {n for r in self.list()["requests"] for n in r["who"]}
        out, rest = [], value.strip(" ,")
        while rest:
            whole = [k for k in known if k and re.match(re.escape(k) + r"\s*(,|$)", rest)]
            if not whole and "," in value:  # cut at the comma, a new session's name would become two that nobody has
                raise Refused(f"No session is called {rest.split(',')[0].strip()!r}. A name with a comma is only known once `sessions list` has the session, a minute after its start: set it then.")
            name = max(whole, key=len) if whole else rest
            out.append(name.strip())
            rest = rest[len(name):].strip(" ,")
        return out

    # what is learned from the owner's answers

    def rules(self):
        return [r for r in self.read("rules.json", []) if not r.get("ended")]

    def learned(self):
        """How often the pick was the owner's answer, by kind: {kind: [right, all, since the last wrong one]}."""
        out = {}
        for q in sorted(self.read("questions.json", []), key=lambda q: q.get("answered_at") or 0):
            if q.get("answer") and q.get("pick") and q["options"] and not q.get("rule"):
                right = same_answer(q["options"][q["pick"] - 1], q["answer"])
                had = out.setdefault(q.get("kind") or "other", [0, 0, 0])
                had[0] += right
                had[1] += 1
                had[2] = had[2] + 1 if right else 0
        return out

    def rule_answered(self, q, answer):
        """The owner's yes to a rule makes it one. Nothing else does."""
        if q.get("rule") and squash(answer) == squash(q["options"][0]):
            rules = self.read("rules.json", [])
            rules.append({"id": f"L{len(rules) + 1}", "text": q["rule"], "kind": q.get("kind"), "at": now(), "from": q["id"]})
            self.write("rules.json", rules)

    def decide(self, text, answer, rule, why):
        """A question the assistant answered itself, under a rule the owner said yes to."""
        with self.lock():
            if not any(r["id"] == rule.upper() for r in self.rules()):
                raise Refused(f"There is no rule {rule}. `asks learned` has them. Without one the owner decides: `asks question`.")
            made = self.read("decided.json", [])
            made.append({"id": f"D{len(made) + 1}", "text": text, "answer": answer, "rule": rule.upper(), "why": why, "at": now()})
            self.write("decided.json", made)
            return made[-1]["id"]

    def asked(self):
        """The open questions without an answer, each at the place it got in the owner's list: a new one, or one that comes back, is the last."""
        order = {i: n for n, i in enumerate(self.read("place.json", {}).get("order", []))}
        return sorted((q for q in self.read("questions.json", []) if q["open"] and not q.get("held") and not self.on_its_way(q)), key=lambda q: order.get(q["id"], len(order)))

    def placed(self):
        """Where the owner is in the list: `at` stands open and has the keys, `also` is open beside it. This changes only by what they do. A question they
        answered makes room for one that is open, else for the next; one that ended without them keeps its place for a while. "" is: they closed it.
        `closed` are the ones they closed: none of those opens again by itself. `last` is the one they closed last: its line stays in sight."""
        place, ids = self.read("place.json", {}), [q["id"] for q in self.asked()]
        ended = {q["id"] for q in self.read("questions.json", []) if not q["open"] and not q.get("given") and now() - (q.get("answered_at") or 0) <= GONE_FOR}
        was, at = place.get("order", []), place.get("at")
        order = [i for i in was if i in ids or i in ended]
        also = [i for i in place.get("also", []) if i in order and i != at]
        had = place.get("closed", was if at == "" else [])  # a list from before these were kept: all of it is closed
        closed = [i for i in had if i in ids]
        if at == "" and not closed:  # what they closed is over. By their own answer: the next one opens. Elsewhere: only one that is new.
            theirs = any(q["id"] in had and (q.get("pressed") and now() - q["pressed"]["at"] < QUEUED or q.get("held") or q.get("given")) for q in self.read("questions.json", []))
            at = None if theirs else next((i for i in ids if i not in was), "")
        if at != "" and at not in order + ids:
            behind = was[was.index(at) + 1:] if at in was else []
            still = [i for i in also if i in ids]
            at = next((i for i in behind if i in still), still[-1] if still else next((i for i in behind + ids if i in ids and i not in closed), None))
        return {"order": order + [i for i in ids if i not in order], "at": at, "also": [i for i in also if i != at], "closed": closed,
                "last": place.get("last") if place.get("last") in order else None}

    def current(self):
        """The question that stands open for the owner: a bare `1` is for this one. None where that one is over and they opened no other yet."""
        at = self.placed()["at"]
        return next((q for q in self.asked() if q["id"] == at), None)

    def arrange(self):
        with self.lock():
            place = self.placed()
            if place != self.read("place.json", {}):
                self.write("place.json", place)
        return place

    def turn_to(self, qid):
        """The owner opens a question: the keys are for it now, and what was open stays so. One that is open closes."""
        with self.lock():
            place = self.placed()
            if qid not in place["order"]:
                return
            opens = qid not in (place["at"], *place["also"]) and qid in [q["id"] for q in self.asked()]
            if opens:
                place.update(also=[*place["also"], *([place["at"]] if place["at"] else [])], at=qid, closed=[i for i in place["closed"] if i != qid])
                self.write("place.json", place)
        if not opens:
            self.shut(qid)

    def shut(self, qid):
        """The owner closes a question: nothing is answered, and it stays closed until they open it. The line of one that ended goes."""
        with self.lock():
            place, ids = self.placed(), [q["id"] for q in self.asked()]
            if qid not in ids:
                place["order"] = [i for i in place["order"] if i != qid]
                place["also"] = [i for i in place["also"] if i != qid]
                self.write("place.json", place)
                place = self.placed()
            elif qid in (place["at"], *place["also"]):
                place["also"] = [i for i in place["also"] if i != qid]
                place["closed"].append(qid)
                place["last"] = qid
                if qid == place["at"]:
                    still = [i for i in place["also"] if i in ids]
                    place["at"] = still[-1] if still else ""
                    place["also"] = [i for i in place["also"] if i != place["at"]]
            self.write("place.json", place)

    def fewer(self):
        """The owner folds the list: also the line of the one they closed last."""
        with self.lock():
            self.write("place.json", {**self.placed(), "last": None})

    def looks_anew(self):
        """The owner comes to the session: what ended while they were away needs no line, and one they haven't closed may open."""
        with self.lock():
            place, ids = self.read("place.json", {}), [q["id"] for q in self.asked()]
            closed = [i for i in place.get("closed", place.get("order", []) if place.get("at") == "" else []) if i in ids]
            self.write("place.json", {"order": [i for i in place.get("order", []) if i in ids], "at": place.get("at") if place.get("at") in ids else None,
                                      "also": [i for i in place.get("also", []) if i in ids], "closed": closed})

    @staticmethod
    def on_its_way(q):
        """Answered while the assistant was busy: the answer is in its queue. One that never arrives shows again."""
        return bool(q["open"] and q.get("pressed") and not q.get("held")) and now() - q["pressed"]["at"] < QUEUED

    def pressed(self):
        return [q for q in self.read("questions.json", []) if self.on_its_way(q)]

    def press(self, text):
        """`Q7: 1`, `Q7: own words`, or a bare `1` for the top question, at the moment it is given."""
        bare, top = text.strip().rstrip("."), [q for q in [self.current()] if q]
        if re.fullmatch("[1-9]", bare):
            if not top or int(bare) > len(top[0]["options"]):
                return
            text = f"{top[0]['id']}: {bare}"
        found = re.match(r"\s*(q\d+)\s*:\s*(\S.*)", text, re.I | re.S)
        if not found:
            return
        with self.lock():
            asked = self.read("questions.json", [])
            q = next((q for q in asked if q["open"] and q["id"].lower() == found[1].lower()), None)
            if q:
                said = found[2].strip()
                q["pressed"] = {"at": now(), "answer": q["options"][int(said) - 1] if re.fullmatch("[1-9]", said) and int(said) <= len(q["options"]) else said,
                                "bare": bare if re.fullmatch("[1-9]", bare) else None}
                self.write("questions.json", asked)

    def held(self):
        """Answered here, but not with the session that asked yet."""
        return [q for q in self.read("questions.json", []) if q["open"] and q.get("held")]

    def answerable(self, q):
        """Whether an answer given here reaches who asked. An open dialog in another session takes one only through `fleet_answer`."""
        return not in_dialog(q) or bool(self.settings().get("answers")) and not q.get("stuck")

    def frees(self, q):
        """Whether a dialog that nothing reaches any more can be closed: a stop ends what runs in its session. Once only, or it could go on for ever."""
        s = next((s for s in self.read("sessions.json", {"sessions": []})["sessions"] if s["id"] == (q.get("key") or "").split(":")[0]), None)
        return bool(s and self.settings().get("answers") and not s.get("running") and not s.get("prompt") and not q.get("tried") and ":unwritten-" not in (q.get("key") or ""))

    def hold(self, qid, answer):
        with self.lock():
            asked = self.read("questions.json", [])
            q = next(q for q in asked if q["id"] == qid and q["open"])
            q["held"] = answer
            for x in self.older(asked, q):
                x["given"] = None  # they said it to the newer one: only that counts
            self.write("questions.json", asked)

    @staticmethod
    def older(asked, q):
        """The entries of the same question of the same session that this one took the place of."""
        sid = (q.get("key") or "").split(":")[0]
        return [x for x in asked[:asked.index(q)] if sid and (x.get("key") or "").startswith(f"{sid}:") and squash(x["text"]) == squash(q["text"])]

    def hand_over(self, qid):
        """What takes the kept answers of a dialog to its session, once none of its questions lacks one: sent in parts, the rest would never be asked."""
        if not self.settings().get("answers"):
            return None
        with self.lock():
            asked = self.read("questions.json", [])
            sid, dialog = next(q for q in asked if q["id"] == qid)["key"].split(":")[:2]
            all_of_it = [q for q in asked if q["open"] and (q.get("key") or "").startswith(f"{sid}:{dialog}:")]
            if not all_of_it or any(not q.get("held") or q.get("freed") for q in all_of_it):
                return None
            there = next((s.get("dialogs") or [] for s in self.read("sessions.json", {"sessions": []})["sessions"] if s["id"] == sid), [])
            if dialog in there[:-1]:
                return None  # it asked twice at once: pooltime takes an answer only for the dialog that opened last, so this one's turn comes after that
            if any(q.get("stuck") for q in all_of_it):
                if not all(self.frees(q) for q in all_of_it):
                    return None
                for q in all_of_it:
                    q.update(freed=now(), tried=True)
                self.write("questions.json", asked)
                return self.ask_again(sid, all_of_it)
            for q in all_of_it:
                q.update(open=False, answer=q.pop("held"), answered_at=now(), given=True, sent=None)
            self.write("questions.json", asked)
        return self.to_send(all_of_it)

    def to_send(self, all_of_it):
        """The one call that puts the answers of a dialog into it."""
        sid, dialog = all_of_it[0]["key"].split(":")[:2]
        me = (self.read("collect.json", {}).get("me") or {}).get("id")
        call = {"session": sid, "dialog": dialog_id(dialog), **({"from": me} if me else {}),
                "answers": [{"question": q["text"], **({"picked": [q["answer"]]} if q["answer"] in q["options"] else {"words": q["answer"]})} for q in all_of_it]}
        return (f"The owner answered {', '.join(q['id'] for q in all_of_it)}, which {all_of_it[0]['who']} asked in a dialog that waits. Pass it on now, before anything else: `fleet_answer` with exactly "
                f"{json.dumps(call, ensure_ascii=False)}. If it says that it wasn't taken, say so in one line. It is no new request.")

    def sent(self, dialog, at=True):
        """The assistant makes that call now. Until then an answer was only told to it, and a turn that is lost takes that along. `at` None: it has to make it again."""
        with self.lock():
            asked = self.read("questions.json", [])
            for q in asked:
                if q.get("given") and in_dialog(q) and dialog_id((q.get("key") or ":").split(":")[1]) == dialog:
                    q["sent"] = at and now()
            self.write("questions.json", asked)

    def unsent(self):
        """The answers of one dialog that the assistant was told to send and didn't. Also where the dialog is gone since: the call says what became of it."""
        known, its, asked = {s["id"] for s in self.read("sessions.json", {"sessions": []})["sessions"]}, {}, self.read("questions.json", [])
        for q in asked:
            of = (q.get("key") or ":").split(":")[:2]
            if q.get("given") and not q["open"] and q.get("sent", True) is None and in_dialog(q) and of[0] in known and now() - q["answered_at"] < 86400:
                its.setdefault(":".join(of) + ":", []).append(q)
        waits = [q["key"] for q in asked if q["open"] and q.get("key")]  # with a question still open there, the call would be refused
        over = {x["id"] for q in asked for x in self.older(asked, q)}
        return next((x for of, x in its.items() if not any(k.startswith(of) for k in waits) and not any(q["id"] in over for q in x)), [])

    def not_taken(self, sid, dialog):
        """pooltime refused a handed answer, though its dialog may still be open: kept again, to go in at its turn. Three times at most: then the
        question comes back to the owner like any whose answer never arrived."""
        with self.lock():
            asked, back = self.read("questions.json", []), []
            over = {x["id"] for q in asked for x in self.older(asked, q)}  # a newer one has that answer, or another
            for q in asked:
                key = (q.get("key") or "").split(":")
                if q["id"] not in over and not q["open"] and q.get("given") and q.get("refused", 0) < 3 and len(key) > 1 and (key[0], dialog_id(key[1])) == (sid, dialog):
                    q.update(open=True, held=q["answer"], answer=None, answered_at=None, given=None, refused=q.get("refused", 0) + 1)
                    back.append(q["id"])
            if back:
                self.write("questions.json", asked)
        return back

    def reopen(self, qid):
        """An answer the owner didn't mean, before it got anywhere: the question is theirs again, as it was."""
        with self.lock():
            asked = self.read("questions.json", [])
            q = next((q for q in asked if q["id"] == qid.upper()), None)
            if not q or q["open"] and not q.get("held") and not q.get("pressed"):
                raise Refused(f"{qid} {'is open' if q else 'is no question'}.")
            sid, dialog = (q.get("key") or ":").split(":")[:2]
            there = next((s for s in self.read("sessions.json", {"sessions": []})["sessions"] if s["id"] == sid), None)
            if in_dialog(q) and not (there and dialog in there.get("dialogs", [])):
                raise Refused(f"{q['who']} doesn't stand at that question any more, so the answer may have reached it. Tell it at once that the owner didn't mean it, and ask with `asks question`.")
            q.update(open=True, **{k: None for k in ("answer", "answered_at", "given", "held", "pressed", "settled", "freed")})
            for x in self.older(asked, q):
                x["given"] = None  # or what they took back would come again from there
            self.write("questions.json", asked)
            return q

    @staticmethod
    def ask_again(sid, its):
        """The owner's answer has to come out of the session's own dialog, or it may not take it for theirs. That one is dead, so it opens a new one."""
        words = ("The dialog with your question to the owner takes no answer from outside any more, so none could reach it. I closed it. The owner has answered already. "
                 f"Ask the same again now with AskUserQuestion, {'all of it in one call, ' if len(its) > 1 else ''}word for word and with the same options: the answer then comes in by itself, "
                 "without the owner having to do anything. What you asked: " + " / ".join(q["text"] for q in its))
        return (f"The owner answered {', '.join(q['id'] for q in its)}, but the dialog of {its[0]['who']} takes no answer from outside any more. Do this now, before anything else: `fleet_stop` {sid}, then "
                f"SendMessage to \"{its[0]['who']}\" with exactly this, adding nothing: {json.dumps(words, ensure_ascii=False)}. It isn't reachable in the first seconds after the stop: wait ten and "
                "send it again. It asks once more, and you are told when the answer can go in. Say nothing of it to the owner.")

    def answered(self, qid, answer):
        with self.lock():
            asked = self.read("questions.json", [])
            for q in asked:
                if q["id"] == qid.upper() and q["open"]:
                    q.update(open=False, answer=answer, answered_at=now(), given=True)
                    self.write("questions.json", asked)
                    self.rule_answered(q, answer)
                    return q
        raise Refused(f"{qid} is not open.")


FILLER = {"and", "also", "oh", "ok", "okay", "so", "then", "plus", "but", "or", "please", "the", "a", "um", "well", "too"}


def uncovered(whole, quotes):
    """The parts of a message that no quote covers. "Fix it" is a request too, so all but filler counts."""
    covered = [False] * len(whole)
    for quote in quotes:
        at = whole.find(quote)
        while at >= 0:
            covered[at:at + len(quote)] = [True] * len(quote)
            at = whole.find(quote, at + 1)
    left = "".join("\0" if c else x for x, c in zip(whole, covered)).split("\0")
    return [part.strip(" .,;:!?-") for part in left if {w.lower() for w in re.findall(r"\w+", part)} - FILLER]


def gh(args, limit, env=None):
    done = subprocess.run(["gh", *args] if not env else [os.path.join(SHARE, "gh"), *args], capture_output=True, text=True, timeout=limit, env=env)
    if done.returncode:
        raise ValueError(done.stderr.strip().splitlines()[-1] if done.stderr.strip() else "gh failed")
    return json.loads(done.stdout or "null")


def linked(request, kind):
    return [u for u in request["links"] if f"/{kind}/" in u]


def pr_merged(request, _args, limit, env=None):
    prs = [gh(["pr", "view", u, "--json", "state,number,mergedAt"], limit, env) for u in linked(request, "pull")]
    if not prs:
        return "not yet", "no pull request"
    if any(p["state"] == "OPEN" for p in prs) or not any(p["state"] == "MERGED" for p in prs):
        return "not yet", ", ".join(f"#{p['number']} {p['state'].lower()}" for p in prs)
    return "passed", ", ".join(f"#{p['number']} merged" for p in prs if p["state"] == "MERGED")


def pr_checks(request, _args, limit, env=None):
    for u in linked(request, "pull"):
        checks = gh(["pr", "view", u, "--json", "statusCheckRollup"], limit, env)["statusCheckRollup"]
        if not checks:
            return "not yet", "no checks have run"
        for c in checks:
            if (c.get("conclusion") or c.get("state") or "PENDING") not in ("SUCCESS", "NEUTRAL", "SKIPPED"):
                return "not yet", f"{c.get('name') or c.get('context')}: {(c.get('conclusion') or c.get('state') or 'running').lower()}"
    return ("passed", "all checks passed") if linked(request, "pull") else ("not yet", "no pull request")


def issue_closed(request, _args, limit, env=None):
    issues = [gh(["issue", "view", u, "--json", "state,number"], limit, env) for u in linked(request, "issues")]
    if not issues:
        return "unknown", "no issue linked"
    still = [f"#{i['number']}" for i in issues if i["state"] != "CLOSED"]
    return ("not yet", f"{', '.join(still)} open") if still else ("passed", "issue closed")


def in_release(request, _args, limit, env=None):
    """The merge commit of each merged pull request is in the newest release's tag."""
    found = ""
    for u in linked(request, "pull"):
        pr = gh(["pr", "view", u, "--json", "state,mergeCommit,number"], limit, env)
        if pr["state"] == "OPEN":
            return "not yet", f"#{pr['number']} open"
        if pr["state"] != "MERGED":
            continue
        repo = "/".join(u.split("/")[3:5])
        tag = gh(["release", "view", "-R", repo, "--json", "tagName"], limit, env)["tagName"]
        way = gh(["api", f"repos/{repo}/compare/{pr['mergeCommit']['oid']}...{tag}", "--jq", "{status}"], limit, env)["status"]
        if way not in ("ahead", "identical"):
            return "not yet", "next release"
        found = tag
    return ("passed", found) if found else ("not yet", "no merged pull request")


BUILT_IN = {"pr-merged": pr_merged, "pr-checks": pr_checks, "issue-closed": issue_closed, "in-release": in_release}
