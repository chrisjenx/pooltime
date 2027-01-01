"""Looks at the project's sessions on every machine and writes down what is new. One process per project."""
import calendar, concurrent.futures, fcntl, json, os, queue, re, signal, subprocess, sys, threading, time

sys.path.insert(0, os.path.dirname(os.path.realpath(__file__)))
import board, fleet, prs, steps  # noqa: E402
from belongs import points_back  # noqa: E402
from store import FREED, GONE, LONG, Store, belonging, now, speaks_of_pictures, squash, their_words  # noqa: E402

EVERY, HOLD, IDLE, DONE, CHECKS, STILL = 60, 180, 1200, 45, 600, 4 * 3600
STEERED = 3600  # how long one started for the owner to steer may wait for their first word
COPY, MOVE = 6 * 3600, 5 * 3600  # without a fresh safety copy for so long: the owner is told; before that it goes to another machine
KEPT = 1200  # seconds a restart of the other assistant may take before the owner hears of it
STRAYS = 3 * 3600  # how often it is shown what each session is for beside what it does
HERE = os.path.dirname(os.path.realpath(__file__))


def seconds(stamp):
    try:
        return calendar.timegm(time.strptime(stamp[:19], "%Y-%m-%dT%H:%M:%S"))
    except (TypeError, ValueError):
        return 0


def one_line(text, most=160):
    text = re.sub(r"\s+", " ", text or "").strip()
    return text if len(text) <= most else text[:most - 1] + "…"


def run_on(machine, ask, limit=20):
    """The answer of `remote_read.py` on a machine, or None."""
    with open(os.path.join(HERE, "remote_read.py"), encoding="utf-8") as f:
        script = f"import json\nASK = json.loads({json.dumps(ask)!r})\n" + f.read()
    command = [sys.executable, "-I", "-"] if machine == "." else ["pooltime", "ssh", machine, "--", "python3 -I -"]
    try:
        done = subprocess.run(command, input=script, capture_output=True, text=True, timeout=limit)
        answer = json.loads(done.stdout) if done.returncode == 0 else None
        return None if isinstance(answer, dict) and answer.get("error") else answer
    except (OSError, ValueError, subprocess.TimeoutExpired):
        return None


def dialogs_of(store, sid, limit=30):
    """A session as its whole conversation has it: what the owner `answered` in its dialogs, and the `dialogs` open now. None: it can't be read."""
    s, its = store.settings(), next((x for x in store.read("sessions.json", {"sessions": []})["sessions"] if x["id"] == sid), None)
    got = its and run_on(its["machine"], {"profile": s["profile"], "project": s["project"], "name": sid, "far": True}, limit)
    return got or None


class Collector:
    """`took` turns what the machines said into files and events. `look` asks them."""

    def __init__(self, store):
        self.store = store
        self.s = store.settings()

    def event(self, state, text, urgent=False, key=None, idle=None, hold=None):
        """Said once for a key: what happened to whom, and when."""
        key = key or text
        if key not in state["said"]:
            state["said"][key] = now()
            self.store.add_line("events.jsonl", {"at": now(), "text": text, "urgent": urgent, **({"idle": idle} if idle else {}), **({"hold": hold} if hold else {})})

    def took(self, answers):
        store, state = self.store, self.store.read("collect.json", {"seen": {}, "said": {}, "missed": {}, "looks": 0})
        state.setdefault("missed", {})
        state["said"] = {t: at for t, at in state["said"].items() if now() - at < 7 * 86400}
        me, started = self.s.get("assistant"), store.read("started.json", [])
        page = store.list().get("setup") or {}
        alone = set((page.get("sessions") or {}).get("leave", []))
        here = []
        for machine, answer in answers.items():
            if answer is None:
                state["missed"][machine] = state["missed"].get(machine, 0) + 1
                if state["missed"][machine] == 3:
                    self.event(state, f"can't reach {machine}: its sessions show as they were", key=f"away:{machine}")
                continue
            if state["missed"].pop(machine, 0) >= 3:
                state["said"].pop(f"away:{machine}", None)
            here += [{**s, "machine": machine} for s in answer["sessions"]]
        # A session that is moving is on two machines: the one written last counts.
        latest = {}
        for s in sorted(here, key=lambda s: s.get("written") or 0):
            latest[s["id"]] = s
        # What a move left on the machine it came from is not the session: not when the moved one is removed, nor while its machine doesn't answer.
        for sid, s in list(latest.items()):
            was = state["seen"].get(sid)
            if was and s["machine"] != was["machine"] and max(s.get("written") or 0, seconds(s["updated"])) < was["last"]:
                del latest[sid]
        met = state.setdefault("met", [])  # machines looked at before: what they have at the first look is no news
        self.tagged(state, latest, answers, me)
        shown, open_keys = [], set()
        for sid, s in latest.items():
            before, first = state["seen"].get(sid), s["machine"] not in met
            mine = s["name"] == me or bool(s["job"]) and s["job"] == self.s.get("job")  # also when the owner renames it
            active = s["state"] == "working" and (s["tempo"] == "active" or bool(s["running"]))
            last = max(s.get("written") or 0, seconds(s["updated"]))
            row = {k: s[k] for k in ("id", "job", "name", "machine", "state", "tempo", "detail", "needs", "prs", "branch", "running", "said")}
            row.update(dialogs=[d["key"] for d in s["dialogs"]], active=active, last=last, flag=s.get("flag"), tagged=state["tags"][sid].get("on"), owners=self.owners(state["tags"][sid]),
                       prompt=self.stands(state, s) if not mine and s["name"] not in alone else None)
            if mine:
                state["me"] = {"state": s["state"], "at": now(), "id": sid, "job": s["job"], "machine": s["machine"]}
            else:
                shown.append(row)
            if not mine:
                self.words(state, s, before, started)
                if before is None and not first:
                    self.event(state, f"new session: {s['name']}: {one_line(s['detail'] or s['said'])}", key=f"new:{sid}")
                if s["name"] not in alone:  # what the owner types there is still listed
                    open_keys |= self.asks(state, s)
                    self.moved(state, s, before, active, last, first)
                    self.on_its_job(state, s, before, active, first)
                    self.untagged(state, s, started)
            state["seen"][sid] = {"look": s["look"] or (before or {}).get("look"), "machine": s["machine"], "name": s["name"], "state": s["state"], "active": active,
                                  "last": last, "prs": s["prs"] or [], "branch": s["branch"] or (before or {}).get("branch"), "gone": False, "missing": 0, "mine": mine, "still": (before or {}).get("still")}
        for sid, seen in state["seen"].items():
            if sid in latest or seen["gone"]:
                continue
            if answers.get(seen["machine"]) is not None:
                seen["missing"] = seen.get("missing", 0) + 1  # one look can miss it: a file half written, git too slow
            if seen.get("missing", 0) >= 3:
                seen["gone"] = True
                if not seen.get("mine"):
                    self.event(state, f"gone: {seen['name']}", key=f"gone:{sid}:{seen['last']}")
            elif not seen.get("mine"):
                old = next((o for o in store.read("sessions.json", {"sessions": []})["sessions"] if o["id"] == sid), None)
                shown += [{**old, "away": old.get("away") or now()}] if old else []
        state["met"] = sorted({*met, *(m for m, a in answers.items() if a is not None)})
        self.settle(state, latest, open_keys, set(latest) | {sid for sid, seen in state["seen"].items() if seen["gone"]})
        ruled = {r.get("kind") for r in store.rules()} | {q.get("kind") for q in store.read("questions.json", []) if q.get("rule")}
        for kind, (_, _, row) in store.learned().items():
            if row >= 3 and kind not in ruled:
                self.event(state, f"your pick was the owner's answer {row} times in a row for {kind!r}. If one sentence says what they always choose, `asks rule` it; "
                                  "not for merges to a product, releases, money or what can't be undone, unless they brought it up.", key=f"rule:{kind}")
        self.jobs(state, shown)
        state["looks"] += 1
        store.write("sessions.json", {"at": now(), "sessions": sorted(shown, key=lambda s: s["name"])})
        self.follow_up(state)
        store.write("collect.json", state)
        return state

    def words(self, state, s, before, started):
        for w in s["owner"]:
            by_me = w["first"] and s["id"] in started
            if not w["first"]:
                state["tags"][s["id"]]["wrote"] = True
            if by_me:
                continue
            source = f"start of {s['name']}" if w["first"] else f"worker {s['name']}"
            note = len(w["text"]) < LONG and not w["first"]
            mid, new = self.store.hear(w["text"], source=source, key=w["key"], at=seconds(w["at"]) or None, note=note)
            if new:
                what = "began with, from the owner or another session" if w["first"] else "the owner wrote there"
                self.event(state, f"{s['name']}: {what}: {mid}{'' if note else ' (to sort)'}: \"{one_line(w['text'])}\"", urgent=not note, key=f"wrote:{mid}")

    def tagged(self, state, latest, answers, me):
        """Keeps for each session whether it is tagged automated (`on`, missing while nobody could say), whether it ever was, and who last changed that with a call.
        The fleet says what is; the conversations and what it was started with say who made it so, and fill in while no machine with a view answers."""
        told = next((a["tags"] for a in answers.values() if a and a.get("tags") is not None), None)
        tags, starts = state.setdefault("tags", {}), self.store.read("starts.json", {})
        for sid, s in latest.items():
            one = tags.setdefault(sid, {})
            if "was" not in one and sid in state["seen"] and any(m.get("source") == f"worker {s['name']}" for m in self.store.messages()):
                one["wrote"] = True  # before tags were looked at; a new session may only have the name of an old one
        for sid, s in latest.items():
            for call in s.get("tag_calls") or []:
                one = tags.setdefault(call["session"], {})  # also of one whose machine doesn't answer now: it is read once
                if call["on"]:
                    one["had"] = True
                if seconds(call["at"]) >= (one.get("call") or {}).get("at", 0):
                    one["call"] = {"on": call["on"], "at": seconds(call["at"]), "mine": s["name"] == me or bool(s["job"]) and s["job"] == self.s.get("job")}
                    if told is None:
                        one["on"] = call["on"]
        for sid in latest:
            one, start = tags[sid], (starts.get(sid) or {}).get("automated")
            if told is not None and sid in told:
                one["on"] = told[sid]
            elif "on" not in one and start is not None:
                one["on"] = start
            one["was"] = bool(one.get("was") or one.get("had") or one.get("on") or start)
            call = one.get("call")
            if one.get("on") and call and not call["on"] and now() - call["at"] > 300:
                one["call"] = None  # tagged again since

    @staticmethod
    def owners(one):
        """Whether the owner took its tag off: it had one, and no session's call took it."""
        return one.get("on") is False and bool(one.get("was")) and (one.get("call") or {}).get("on") is not False

    def untagged(self, state, s, started):
        """One it started that stands among the owner's own though they never wrote in it. Said once: tag it, or leave it on purpose."""
        one, start = state["tags"][s["id"]], self.store.read("starts.json", {}).get(s["id"]) or {}
        if one.get("on") is not False or one.get("told") or one.get("wrote") or s["id"] not in started or self.owners(one):
            return
        call = one.get("call") or {}
        if call.get("on") is False and call["mine"]:
            return  # its own choice
        if start.get("why") and now() - one.setdefault("since", now()) < STEERED:
            return
        one["told"] = True
        why = "it took its tag off itself" if call.get("on") is False else f"you started it so because: {one_line(start['why'])}" if start.get("why") else "you started it so"
        self.event(state, f"{s['name']} stands among the owner's own sessions: it isn't tagged automated ({why}), and they never wrote in it. Do they only want its result? Then "
                          f"`fleet_tag` {s['id']} with `automated: true`. Do they want to steer it, or is the tag refused because they took it off? Then leave it. You are told this once.",
                   key=f"untagged:{s['id']}")

    @staticmethod
    def seen(s, question=None, dialog=""):
        """What the session showed and said before it asked: the page of its question is made of it."""
        before = {"said": [], "more": 0, "files": [], **((s.get("before") or {}).get(dialog) or (s.get("before") or {}).get("") or {})}
        return {"about_it": {**before, "files": [{**x, "session": s["name"], "machine": s.get("machine")} for x in before["files"]], "items": [{**x, "session": s["name"], "machine": s.get("machine")} for x in (question or {}).get("named") or s.get("shown") or []]},
                "told": [{"label": o.get("label", ""), "description": o.get("description", "")} for o in (question or {}).get("options", [])]}

    def asks(self, state, s):
        """The questions a session has for the owner now, by their keys."""
        keys = set()
        for d in s["dialogs"]:
            for n, q in enumerate(d["questions"]):
                key = f"{s['id']}:{d['key']}:{n}"
                keys.add(key)
                qid, new = self.store.ask(q.get("question", ""), [o.get("label", "") for o in q.get("options", [])], who=s["name"], key=key, more={**self.seen(s, q, d["key"]), "stuck": s.get("takes") is False, "there": bool(s.get("there"))})
                if new:
                    self.event(state, f"{s['name']} asks the owner ({qid}): {one_line(q.get('question'))}{self.no_pictures(qid)}{self.said_before(s, qid)}", urgent=True, key=f"asks:{key}")
        if self.stands(state, s):  # its other questions stay as they are: it can't ask them while the prompt is open
            return keys | {q["key"] for q in self.store.read("questions.json", []) if q["open"] and (q.get("key") or "").startswith(f"{s['id']}:")}
        if not s["dialogs"]:
            self.store.said_before(f"{s['id']}:needs:", self.seen(s)["about_it"])
        needs = s["needs"] or (s["detail"] if s["state"] == "blocked" and s["tempo"] != "active" else None)
        if needs and not s["dialogs"]:
            key = f"{s['id']}:needs:{one_line(needs, 300)}"
            keys.add(key)
            before = [q for q in self.store.read("questions.json", []) if q["open"] and (q.get("key") or "").startswith(f"{s['id']}:needs:")]
            if before and all(q["key"] != key for q in before):  # often the same thing in other words
                self.event(state, f"{s['name']} now says it waits for: {one_line(needs)}. From it the owner has {', '.join(q['id'] + ' (' + one_line(q['text'], 80) + ')' for q in before)}. "
                                  f"The same thing: `asks same Q`. Something else: `asks question … --from \"{s['name']}\"` as well. Over: `asks settle Q --why …`.", urgent=True, key=f"waits:{key}")
                return keys
            # Claude Code's own summary of its last message, not a question anybody asked: the assistant judges it, the owner never sees it raw.
            self.event(state, f"{s['name']} may wait for the owner, by an automatic summary: {one_line(needs)}. `sessions peek` it. A real decision of theirs in "
                              f"this project, and it only wants to know: `asks question … --from \"{s['name']}\"`. One it needs their own yes for (to push, merge, build, spend): tell it to ask "
                              f"that with AskUserQuestion, and it comes onto the list by itself. Else leave it, or tell the session what they decided before.", urgent=True, key=f"waits:{key}")
        return keys

    def no_pictures(self, qid):
        """What the assistant has to know about the pictures of a new question, or nothing."""
        q = next((q for q in self.store.read("questions.json", []) if q["id"] == qid), None)
        seen = (q or {}).get("about_it") or {}
        if seen.get("from"):
            return f". It showed no pictures, so the owner gets those of {seen['from']}. Not the right ones? `asks show-with {qid} FILE`"
        linked = any(not x.get("looked") for x in seen.get("items") or [])
        if q and any(m.get("led") for m in seen.get("said") or []) and not linked and (points_back(q) or speaks_of_pictures(q)):
            return (f". IT POINTS AT WHAT IT WROTE RIGHT BEFORE IT, AND ONLY A SUMMARY OF THAT IS LEFT, without its links{'; the pictures with it are those it looked at itself' if seen.get('items') else ''}. "
                    f"`sessions pictures \"{q['who']}\"` lists those it drew first: give the right ones, `asks show-with {qid} FILE`")
        if q and "items" in seen and not seen["items"] and speaks_of_pictures(q):
            return f". IT SPEAKS OF PICTURES AND NONE CAME WITH IT: the owner can't see them. Find them now (`sessions pictures \"{q['who']}\"`) and give them: `asks show-with {qid} FILE`"
        from look import shows
        there = shows(q) if q else []
        if q and "said" in seen and points_back(q) and not there and not belonging(q):
            return (f". IT POINTS AT A MESSAGE BEFORE IT, AND NONE WAS FOUND: `asks said {qid}` has what it wrote. Give the owner the right one, `asks show-with {qid} --says \"words of it\"`, "
                    f"or say in two sentences what they need to know: `asks show-with {qid} --context \"…\"`")
        if q and not there and any(not x.get("looked") for x in seen.get("items") or []):
            return f". Its session showed {len(seen['items'])} pictures, but not for this by its words, so none is with it. Should one be? `asks show-with {qid} FILE`"
        return ""

    def said_before(self, s, qid):
        """What the owner answered this session here lately: a session that wants their own yes asks the same again in its dialog."""
        had = [q for q in self.store.read("questions.json", []) if q["id"] != qid and q.get("answer") and now() - (q.get("answered_at") or 0) < 2 * 3600 and (q.get("key") or "").startswith(f"{s['id']}:")]
        if not had:
            return ""
        return (f". Here they answered it lately: {'; '.join(q['id'] + ' ' + one_line(q['text'], 80) + ' → ' + one_line(q['answer'], 80) for q in had[-3:])}. "
                f"Is it the same again? Then `asks pick {qid} N` that answer, with a why that starts with \"You said this already\" and says why one more press is needed.")

    def stands(self, state, s):
        """Whether it stands still at a permission prompt. Only the owner can allow it: the list says so until they did."""
        open_now, had = state.setdefault("prompts", {}), (s["needs"] or "").startswith("approve ") and s["state"] == "blocked"
        if not had:
            open_now.pop(s["id"], None)
            return None
        what = one_line(s["needs"][len("approve "):], 100)
        if (open_now.get(s["id"]) or {}).get("what") != what:
            open_now[s["id"]] = {"what": what, "since": max(s.get("written") or 0, seconds(s["updated"])) or now()}
        one = open_now[s["id"]]
        behind = f" Behind it waits its question: {one_line(s['detail'], 200)} Bring that with `asks question … --from \"{s['name']}\"`, with its pictures." if (s["detail"] or "").rstrip().endswith("?") else ""
        self.event(state, f"{s['name']} stands still at a permission prompt: {what}. Only the owner can allow it, there; the list shows it on top with a link, so write nothing "
                          f"about it.{behind}", urgent=True, key=f"prompt:{s['id']}:{what}:{one['since']}")
        return one

    def settle(self, state, latest, open_keys, reached):
        """A worker's question that it no longer has is over, with the owner's answer where there is one. One whose machine didn't answer stays."""
        told = {(s["id"], a["key"], a["question"]): a["answer"] for s in latest.values() for a in s.get("answered") or []}
        with self.store.lock():
            asked, changed = self.store.read("questions.json", []), False
            for q in asked:
                if q["open"] and ":needs:" in (q.get("key") or "") and q["key"].split(":")[0] in latest:
                    # Taken over by the assistant: a summary in other words doesn't end it. The owner's answer does, or the assistant.
                    s, waited = latest[q["key"].split(":")[0]], state.setdefault("waited", [])
                    if q["key"] in open_keys and q["id"] not in waited:
                        waited.append(q["id"])
                    elif q["id"] in waited and not s["needs"] and not s["dialogs"] and s["state"] != "blocked":
                        self.event(state, f"{q['who']} went on without an answer to {q['id']} ({one_line(q['text'], 90)}). Answered there, or no longer needed: `asks settle {q['id']} --why …`. "
                                          "Else leave it.", key=f"on:{q['id']}")
                elif q["open"] and q.get("freed") and q["key"].split(":")[0] in reached:  # its dead dialog was closed: it asks again
                    there = None if q["key"] in open_keys else told.get((*q["key"].split(":")[:2], q["text"]))
                    if not there and now() - q["freed"] < FREED:
                        continue
                    if q["key"] in open_keys:
                        q.update(freed=None, tried=False)  # nobody closed it: once more
                    elif there:  # it got in after all: nothing is left to hand over
                        if squash(there) != squash(q.get("held") or ""):
                            self.event(state, f"the owner answered {q['who']} ({q['id']}) in the session itself, otherwise than here, and that counts: {one_line(q['text'], 90)} → {one_line(there, 200)}", key=f"answered:{q['key']}")
                        q.update(open=False, answer=there, held=None, answered_at=now(), freed=None, settled=GONE)
                    else:
                        q.update(open=False, answer=q.pop("held", None), answered_at=now(), freed=None)
                        self.event(state, f"{q['who']} didn't ask {q['id']} again. Give it the owner's answer yourself: SendMessage to \"{q['who']}\" with exactly this, adding nothing: "
                                          f"{json.dumps(their_words(q, q['answer']), ensure_ascii=False)}", urgent=True, key=f"freed:{q['id']}")
                    changed = True
                elif q["open"] and q.get("key") and q["key"] not in open_keys and q["key"].split(":")[0] in reached:
                    q.update(open=False, settled=GONE, answered_at=now())
                    sid, dialog = q["key"].split(":")[:2]
                    answer = told.get((sid, dialog, q["text"]))
                    if answer:
                        q["answer"] = answer
                        self.event(state, f"the owner answered {q['who']} ({q['id']}): {one_line(q['text'], 90)} → {one_line(answer, 200)}", key=f"answered:{q['key']}")
                    changed = True
            if changed:
                self.store.write("questions.json", asked)
        for q in self.store.held():
            told = self.store.hand_over(q["id"]) if q["id"] in {x["id"] for x in self.store.held()} else None  # a dialog goes as one
            if told:
                self.event(state, told, urgent=True, key=f"held:{q['id']}:{now()}:{'freed' if '`fleet_stop`' in told else ''}")

    def moved(self, state, s, before, active, last, first):
        name, sid = s["name"], s["id"]
        if first or not before:
            return
        if s["state"] == "failed" and before["state"] != "failed":
            self.event(state, f"failed: {name}: {one_line(s['detail'])}", urgent=True, key=f"failed:{sid}:{last}")
        elif s["state"] == "stopped" and before["state"] != "stopped":
            self.event(state, f"stopped: {name}: {one_line(s['detail'])}", key=f"stopped:{sid}:{last}")
        elif before["active"] and not active and not s["needs"]:
            done = s["state"] == "done" and self.at_work_for_us(s)  # it says it is finished with what it was given: soon, not in 20 minutes
            self.event(state, f"{'finished' if done else 'idle'}: {name}: {one_line(s['said'].splitlines()[-1] if s['said'] else s['detail'])}",
                       key=f"idle:{sid}:{last}", idle=sid, hold=DONE if done else None)
        if not active and not s["running"] and not s["needs"] and not s["dialogs"] and now() - last > IDLE and not self.store.holding(name) and not self.store.owner_there(name):
            self.event(state, f"nothing left to do: {name}. Does it still wait for something it has to check itself, such as a deploy? Then `fleet_tag` {sid} with `waiting_on` \"deploy\", or pooltime removes it. Else clean it up now: `sessions safe-to-remove \"{name}\"`, then `fleet_remove`.", key=f"over:{sid}:{last}")
        if s["state"] == "working" and not active and now() - last > STILL and before.get("still") != last:
            self.event(state, f"still for {(now() - last) // 3600}h though it says it works: {name}: {one_line(s['detail'])}", key=f"still:{sid}:{last}")
            before["still"] = last

    def on_its_job(self, state, s, before, active, first):
        """Signs that a session has left the one job it was started for."""
        name, sid = s["name"], s["id"]
        its = [r for r in self.store.list()["requests"] if name in r["who"]]
        if first or not before or name == self.s.get("maker") or not its:
            return
        job, linked = its[0]["title"], {u for r in its for u in r["links"]}
        for url in [u for u in s["prs"] or [] if "prs" in before and u not in before["prs"] and u not in linked]:
            self.event(state, f"{name} opened {url}. Its job is \"{job}\". Part of that: link it (`asks set {its[0]['id']} links=…`). If not, it is off its job: it finishes or hands over that "
                              "branch, the rest goes into an issue, and it goes back or is done.", key=f"pr:{sid}:{url}")
        times, had = ((x or {}).get("compacted") or 0 for x in (s["look"], before.get("look")))
        if times > had:
            self.event(state, f"{name}'s conversation got too long and was cut down ({times} times now). Its job is \"{job}\". Close to its end: let it finish. If not: have it push, write what "
                              "is left into the issue, and stop; a new session takes that up.", key=f"long:{sid}:{times}")
        if active and "scheduled" not in name.lower() and self.at_work_for_us(s) and not self.store.holding(name) and now() - max(r["done_at"] or r["last_sign"] for r in its) > 900:
            self.event(state, f"{name} works on though its job is over (\"{job}\"): {one_line(s['detail'])}. Only what that job broke is still its own; else have it push, note the rest in an issue "
                              "and stop, then clean it up.", key=f"beyond:{sid}:{','.join(r['id'] for r in its)}")

    def jobs(self, state, shown):
        """Every few hours of work: what each session is for beside what it does, so that one that strays is seen."""
        if now() - state.setdefault("jobs_at", now()) < STRAYS:
            return
        its = {n: r["title"] for r in reversed(self.store.list()["requests"]) for n in r["who"] if not r["done_at"]}
        rows = [f"{s['name']}: \"{its[s['name']]}\" / now: {one_line(s['detail'], 100)}" for s in shown if s["active"] and s["name"] in its and s["name"] != self.s.get("maker")]
        state["jobs_at"] = now()
        if rows:
            self.event(state, "still on their jobs? Peek only at those where the two don't fit, and bring those back. " + " · ".join(rows), key=f"jobs:{now()}")

    def unseen(self, state):
        """Whether a machine was never reached yet, for an hour at most: a session there may be on what looks as if nobody were."""
        return any(m not in state.get("met", []) and state["missed"].get(m, 0) < 60 for m in self.s["machines"])

    def follow_up(self, state):
        """The requests that are due, as one piece of news."""
        try:
            text = None if self.unseen(state) else steps.news(self.store, state)
        except Exception as why:  # noqa: BLE001 - the other news doesn't wait for this
            text = self.store.add_line("collect.log", {"at": now(), "error": f"follow up: {type(why).__name__}: {why}"})
        if text:
            self.event(state, text, key=f"due:{now()}")
            state["due_line"] = len(self.store.lines("events.jsonl"))

    def pull_requests(self, state, got):
        """Those that stand still with nobody on them."""
        if self.unseen(state):
            return
        text = prs.news(self.store, state, got)
        if text:
            self.event(state, text, key=f"prs:{now()}:{text}")

    def at_work_for_us(self, s):
        return s["id"] in self.store.read("started.json", []) or any(s["name"] in r["who"] and not r["done_at"] for r in self.store.list()["requests"])

    def others(self, state):
        """The other assistant, seen by its folder: down when its session is, or its collector. `assistant keep` starts it again, so the owner
        hears of it only once that gave up, or when it is down for long all the same."""
        since = state.setdefault("down", {})
        for folder in self.s.get("watch_over", []):
            other = Store(folder)
            seen, name = other.read("collect.json", {}), other.settings().get("assistant", folder)
            why, kept = self.down(other, seen), other.read("keep.json", {}) if other.settings().get("on") else {}
            if why:
                since.setdefault(folder, now())
            else:
                since.pop(folder, None)
            why = kept.get("failed") or (why if why and now() - since[folder] > KEPT else kept.get("overdue"))
            if why:
                self.event(state, f"the {name} needs the owner: {why}. Tell them with fleet_needs_you.", urgent=True, key=f"down:{folder}")
            else:
                state["said"].pop(f"down:{folder}", None)

    @staticmethod
    def down(store, seen):
        beat = store.read("beat.json", {}).get("at", 0)
        me = seen.get("me") or {}
        if not store.settings().get("on"):
            return None
        if now() - beat > 300:
            return "nothing collects for it"
        if not me or me["state"] in ("failed", "stopped") or now() - me["at"] > 300:
            return f"its session is {me.get('state') or 'missing'}"
        waiting = store.read("waiting.json", {})
        if me["state"] != "working" and now() - waiting.get("beat", 0) > 300:
            return "it stopped waiting for news"
        return None

    def look(self):
        seen = self.store.read("collect.json", {"seen": {}, "said": {}, "missed": {}, "looks": 0})
        if not self.s.get("only"):
            fleet.follow(self.store, seen, lambda old, new: self.same(seen, old, new), lambda text, key: self.event(seen, text, key=key))
            self.s = self.store.settings()
        ask = {"profile": self.s["profile"], "project": self.s["project"], "since": self.s["since"], "tags": True,
               "looks": {sid: s["look"] for sid, s in seen["seen"].items() if s.get("look")}}
        machines = self.s["machines"]
        with concurrent.futures.ThreadPoolExecutor(len(machines)) as pool:
            answers = dict(zip(machines, pool.map(lambda m: run_on(m, ask), machines)))
        had = {s["machine"] for s in seen["seen"].values() if not s["gone"]}  # the profile can't just be gone where sessions of it ran
        return {m: None if a and a.get("bare") and m in had else a for m, a in answers.items()}

    def same(self, state, old, new):
        """Whether a machine whose host key was never seen goes by another name now: most of its sessions are there, or the safety copy is."""
        had = {sid for sid, seen in state["seen"].items() if seen["machine"] == old and not seen["gone"]}
        if had:
            got = run_on(new, {"profile": self.s["profile"], "project": self.s["project"], "since": "9", "looks": {}})
            if len(had & {s["id"] for s in (got or {}).get("sessions", [])}) * 2 > len(had):
                return True
        if not self.s.get("backup") or lies(self.store)["on"] != old:
            return False
        try:
            return subprocess.run(["pooltime", "ssh", new, "--", f"test -f {self.s['backup']}/settings.json"], stdin=subprocess.DEVNULL, capture_output=True, timeout=20).returncode == 0
        except (OSError, subprocess.TimeoutExpired):
            return False


def lies(store):
    """Where the safety copy is: `on` which machine, `at` when it got there last, `failing` since when it doesn't, `before` where older ones may still lie."""
    return {"on": store.settings().get("backup_on"), **store.read("copy.json", {})}


def back_up(store):
    """Sends the safety copy where the last one went, or to another machine when that one takes none for long. What to tell of that."""
    def note(**what):
        with store.lock():  # its machine may have been renamed meanwhile
            store.write("copy.json", {**lies(store), **what})
    if not store.settings().get("backup"):
        return None
    had = lies(store)
    try:
        send_copy(store, had["on"])
    except (OSError, subprocess.TimeoutExpired):
        since = had.get("failing") or now()
        note(failing=since)
        for other in fleet.others(store, had["on"]) if now() - since >= MOVE else []:
            try:
                send_copy(store, other)
            except (OSError, subprocess.TimeoutExpired):
                continue
            note(on=other, at=now(), failing=None, before=[m for m in dict.fromkeys([*had.get("before", []), had["on"]]) if m != other])
            return f"The safety copy of the list goes to {other} now, into {store.settings()['backup']}: {had['on']} took none since {time.strftime('%d %b %H:%M', time.localtime(since))}. Nothing to do."
        raise
    note(at=now(), failing=None)
    return None


def send_copy(store, machine):
    where = store.settings()["backup"]
    source = subprocess.Popen(["tar", "-C", store.dir, "-cf", "-", "."], stdout=subprocess.PIPE)
    target = f"mkdir -p {where} && tar -C {where} -xf -"
    try:
        to = subprocess.Popen(["pooltime", "ssh", machine, "--", target], stdin=source.stdout, stdout=subprocess.DEVNULL,
                              stderr=subprocess.PIPE, text=True)
        source.stdout.close()  # or tar never learns that nobody reads
        try:
            _, said = to.communicate(timeout=60)
        finally:
            to.kill()
        source.wait(10)
    finally:
        source.kill()
        source.wait()
    if to.returncode or source.returncode:
        raise OSError(f"the copy to {machine} failed: {said.strip()[-120:]}")


def make_pages(store, told):
    """The page of each question a session asks. Beside the looks: pictures come from other machines."""
    from look import attach, outdated
    for q in store.read("questions.json", []):
        if q["open"] and outdated(q) and q.get("tries", 0) < 3:
            try:
                attach(store, q["id"])
            except Exception as why:  # noqa: BLE001
                told.put(("page", None, f"{q['id']}: {type(why).__name__}: {why}"))
                with store.lock():
                    asked = store.read("questions.json", [])
                    for x in asked:
                        x["tries"] = x.get("tries", 0) + (x["id"] == q["id"])
                    store.write("questions.json", asked)


def slow_part(store, told):
    """The checks, what requests wait for, the copy and the open pull requests, beside the looks: a `gh` that hangs must not stop those."""
    for name, work in (("checks", store.check), ("steps", lambda: steps.look(store)), ("copy", lambda: back_up(store)), ("prs", lambda: prs.look(store))):
        try:
            told.put((name, work(), None))
        except Exception as why:  # noqa: BLE001
            told.put((name, None, f"{type(why).__name__}: {why}"))


def main(folder):
    store = Store(folder)
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    held = open(store.path(".collector"), "a")
    try:
        fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        sys.exit("one collects for this project already")
    checked, copied, told, beside, pages = 0, time.time(), queue.Queue(), None, None
    while store.settings().get("on"):
        began = time.time()
        try:
            c = Collector(store)
            state = c.took(c.look())
            c.others(state)
            store.write("collect.json", state)
            store.write("beat.json", {"at": now(), "pid": os.getpid()})
            board.publish(store)
            if not (pages and pages.is_alive()):
                pages = threading.Thread(target=make_pages, args=(store, told), daemon=True)
                pages.start()
            if time.time() - checked > CHECKS and not (beside and beside.is_alive()):
                checked = time.time()
                beside = threading.Thread(target=slow_part, args=(store, told), daemon=True)
                beside.start()
            while not told.empty():
                name, got, why = told.get()
                if why:
                    store.add_line("collect.log", {"at": now(), "error": f"{name}: {why}"})
                elif name == "checks":
                    for n in got[0]:
                        c.event(state, n)
                elif name == "steps":
                    pass  # it is in the list; the next look tells of it
                elif name == "prs":
                    if got:
                        c.pull_requests(state, got)
                else:
                    copied = time.time()
                    state["said"].pop("copy", None)
                    if got:
                        c.event(state, got)
            if store.settings().get("backup") and time.time() - copied > COPY:
                c.event(state, f"The list has no fresh copy on {lies(store)['on']}. Tell the owner.", key="copy")
            store.write("collect.json", state)
        except Exception as why:  # noqa: BLE001 - one bad look must not end it
            store.add_line("collect.log", {"at": now(), "error": f"{type(why).__name__}: {why}"})
        time.sleep(max(5, EVERY - (time.time() - began)))
    board.withdraw(store)


if __name__ == "__main__":
    main(sys.argv[1])
