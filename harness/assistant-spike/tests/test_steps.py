"""What comes next for an open request, when it is due, and how often that is said. Made-up names, no network."""
import json, os, subprocess, sys, tempfile, time, unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path[:0] = [os.path.join(HERE, "..", "plugin", "lib"), os.path.join(HERE, "..", "plugin", "hooks")]
import collect, steps  # noqa: E402
from pane import screen  # noqa: E402
from store import Refused, Store  # noqa: E402
from test_collect import session  # noqa: E402

ASKS, NEXT = (os.path.join(HERE, "..", "plugin", "bin", x) for x in ("asks", "sessions"))
STAGES = [{"name": "Asked", "group": "waiting"}, {"name": "Working", "group": "moving"}, {"name": "You look", "group": "yours"}, {"name": "Done", "group": "done"}]
HOUR, DAY = 3600, 86400
HEAD = "To follow up."


class Steps(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.s = Store(os.path.join(self.tmp.name, "list"))
        self.s.write("settings.json", {"assistant": "shop assistant", "title": "shop", "project": "o/shop", "machines": ["."], "on": True, "night": []})
        self.s.change("stages", lambda d: d.update(stages=STAGES) or [])
        fake = os.path.join(self.tmp.name, "bin")
        os.makedirs(fake)
        with open(f"{fake}/gh", "w") as f:
            f.write(f'#!/bin/sh\necho "$*" >> "{fake}/calls"\ncase "$1" in api) n="${{2##*/}}";; *) n=release;; esac\ncat "{fake}/$n" || exit 1\n')
        os.chmod(f"{fake}/gh", 0o755)
        self.fake = fake
        path = mock.patch.dict(os.environ, {"PATH": f"{fake}:{os.environ['PATH']}", "ASKS_DIR": self.s.dir, "CLAUDE_PID": ""})
        path.start()
        self.addCleanup(path.stop)
        self.real, self.ahead = time.time, 0
        clock = mock.patch("time.time", lambda: self.real() + self.ahead)
        clock.start()
        self.addCleanup(clock.stop)

    def github(self, number, **what):
        with open(f"{self.fake}/{number}", "w") as f:
            json.dump(([what] if what else []) if number == "release" else what, f)

    def add(self, *titles, **more):
        return [self.s.change("added", lambda d, t=t: self.s.new(d, {"title": t, **more}))["id"] for t in titles]

    def change(self, rid, **what):
        self.s.change("test", lambda d: self.s.find(d, rid).update(what) or self.s.find(d, rid))

    def of(self, rid):
        return self.s.find(self.s.list(), rid)

    def asks(self, *args, ok=True):
        done = subprocess.run([sys.executable, "-I", ASKS, *args], capture_output=True, text=True)
        self.assertEqual(done.returncode == 0, ok, done.stdout + done.stderr)
        return done.stdout + done.stderr

    def look(self, *here, hours=0):
        """A look at the sessions after so many hours. The follow-up news it brought, if any. The assistant has read it."""
        self.ahead += hours * HOUR
        before = len(self.s.lines("events.jsonl"))
        collect.Collector(self.s).took({".": {"sessions": list(here)}})
        events = self.s.lines("events.jsonl")
        self.s.write("read.json", {"lines": len(events)})
        got = [e["text"] for e in events[before:] if e["text"].startswith(HEAD)]
        self.assertLess(len(got), 2)
        return got[0] if got else ""

    # what is said, and how often

    def test_one_without_a_next_step_comes_up_until_it_has_one(self):
        rid, = self.add("Bigger buttons")
        self.assertEqual(self.look(), "")  # just asked: it may be handed out in a moment
        self.assertIn(f"{rid} Bigger buttons: no next step, and nobody on it", self.look(hours=2))
        self.assertEqual(self.look(hours=1), "")
        for _ in range(3):
            self.assertIn(f"- {rid} ", self.look(hours=4))
        self.change(rid, state="still thinking", last_sign=int(time.time()))  # words alone don't deal with it
        self.assertIn(f"- {rid} ", self.look(hours=4))
        self.asks("set", rid, "next=draw it", "look=2w")
        self.assertEqual(self.look(hours=48), "")

    def test_a_time_comes_and_comes_again_until_there_is_a_new_one(self):
        rid, = self.add("Review the counts")
        self.asks("set", rid, "next=review the counts", "look=5h")
        self.assertEqual(self.look(hours=4), "")
        said = self.look(hours=2)
        self.assertIn("it is time to look again. Next: review the counts", said)
        self.assertEqual(self.look(hours=1), "")
        self.assertIn(f"- {rid} ", self.look(hours=4))
        self.s.change("test", lambda d: d["requests"][0].update(next={**d["requests"][0]["next"], "look": int(time.time()) + 5 * HOUR}) or d["requests"][0])
        self.assertEqual(self.look(hours=4), "")
        self.assertIn(f"- {rid} ", self.look(hours=2))

    def test_several_come_as_one_piece(self):
        self.add(*(f"Wish {n}" for n in range(14)))
        said = self.look(hours=2)
        self.assertEqual(said.count("\n- "), 12)
        self.assertIn("and 2 more", said)
        self.assertEqual(self.look(), "")
        self.assertEqual(self.look(hours=1).count("\n- "), 2)

    def test_not_said_again_while_the_last_one_is_unread(self):
        self.add("Bigger buttons")
        self.look(hours=2)
        self.s.write("read.json", {"lines": 0})
        collect.Collector(self.s).took({".": {"sessions": []}})
        self.ahead += 9 * HOUR
        collect.Collector(self.s).took({".": {"sessions": []}})
        self.assertEqual(sum(e["text"].startswith(HEAD) for e in self.s.lines("events.jsonl")), 1)

    def test_nothing_at_night_but_what_was_set_for_the_clock(self):
        a, b = self.add("Bigger buttons", "Restart the shop")
        midnight = int(time.mktime((*time.localtime(time.time())[:2], time.localtime(time.time()).tm_mday + 1, 0, 0, 0, 0, 0, -1)))
        self.s.set(night=[22, 8])
        self.ahead = midnight + HOUR - self.real()  # one o'clock
        self.asks("set", b, "next=see it start", time.strftime("look=%Y-%m-%d 02:00", time.localtime(midnight + HOUR)))
        self.change(a, next={"what": "draw it", "look": midnight + 2 * HOUR, "clock": False, "after": [], "at": 1})
        self.assertEqual(self.look(), "")
        said = self.look(hours=1.1)
        self.assertIn(f"- {b} ", said)
        self.assertNotIn(f"- {a} ", said)
        self.assertEqual(self.look(hours=4.5), "")  # said once: the second time waits for the morning
        said = self.look(hours=2)
        self.assertTrue(f"- {a} " in said and f"- {b} " in said)

    # what counts as being on it

    def test_a_session_on_it_is_enough_and_one_that_is_gone_is_not(self):
        rid, = self.add("Bigger buttons")
        self.change(rid, who=["cart"])
        on = lambda **more: session(written=int(time.time()), **more)  # noqa: E731
        self.look(on())
        for _ in range(3):
            self.ahead += 5 * HOUR
            self.assertEqual(self.look(on()), "")
        asleep = on(tempo="idle", state="done")
        self.assertEqual(self.look(asleep, hours=3), "")
        self.assertIn("cart sleeps or is gone", self.look(asleep, hours=2))

    def test_one_that_a_busy_session_has_beside_others_comes_up_after_a_day(self):
        a, b = self.add("Bigger buttons", "Fewer steps")
        for r in (a, b):
            self.change(r, who=["cart"])
        self.look(session())
        self.ahead += 25 * HOUR
        self.change(a, last_sign=int(time.time()))
        said = self.look(session(written=int(time.time())))
        self.assertIn(f"{b} Fewer steps: no next step: cart has it beside 1 other, and nothing was noted on it for 25h", said)
        self.assertNotIn(f"- {a} ", said)

    def test_the_owners_stage_is_named_though_its_session_is_busy_or_a_part_is_open(self):
        rid, = self.add("Bigger buttons")
        part, = self.add("Its colours", parent=rid)
        self.asks("set", part, "next=pick them", "look=4w")
        self.change(rid, who=["cart"])
        self.s.passed(rid, "Working", "session", "built")
        self.assertEqual(self.look(session(), hours=5), "")  # it may still change what they said no to
        self.ahead += 20 * HOUR
        self.assertIn("no question asks them", self.look(session(written=int(time.time()))))

    def test_a_request_with_parts_waits_for_them(self):
        top, = self.add("New cart")
        part, = self.add("Its colours", parent=top)
        self.asks("set", part, "next=pick them", "look=4w")
        self.assertEqual(self.look(hours=30), "")
        self.change(part, done_at=int(time.time()))
        self.assertIn(f"{top} New cart: no next step", self.look())

    def test_the_owners_stage_needs_a_question(self):
        rid, = self.add("Bigger buttons")
        self.s.passed(rid, "Working", "session", "built")
        self.assertIn("stands at You look, which is the owner's, and no question asks them", self.look(hours=2))
        qid, _ = self.s.ask("Good so?", ["Yes", "No"], about=rid)
        self.assertEqual(self.look(hours=30), "")
        self.s.answered(qid, "No")
        self.assertEqual(self.look(), "")  # the answer is being worked on
        self.assertIn(f"- {rid} ", self.look(hours=2))

    def test_what_only_looks_like_work_does_not_hide_it(self):
        """A settled question whose dialog stands there still, something left running."""
        rid, = self.add("Bigger buttons")
        self.change(rid, who=["cart"])
        start = int(time.time())
        dialog = [{"key": "toolu_1", "questions": [{"question": "Which one?", "options": [{"label": "A"}, {"label": "B"}]}]}]
        for here in (session(tempo="blocked", state="blocked", dialogs=dialog, written=start), session(tempo="idle", running=["vite"], written=start)):
            with self.subTest(here["running"]):
                self.ahead = 0
                self.change(rid, last_sign=start)
                self.s.write("collect.json", {"seen": {}, "said": {}, "missed": {}, "looks": 0})
                self.s.write("questions.json", [])
                self.look(here)
                asked = self.s.read("questions.json", [])
                if asked:
                    self.assertEqual(self.look(here, hours=30), "")  # the owner has it
                    self.s.write("questions.json", [{**q, "open": False, "settled": "no longer needed", "answered_at": int(time.time())} for q in asked])
                self.assertIn(f"- {rid} ", self.look(here, hours=30))

    def test_what_was_last_seen_on_a_machine_that_is_away_counts_for_hours_only(self):
        rid, = self.add("Bigger buttons")
        self.change(rid, who=["cart"])
        got = []
        for hours, here in ((0, {"sessions": [session()]}), (1, None), (3, None), (3, None)):
            self.ahead += hours * HOUR
            collect.Collector(self.s).took({".": here})
            got.append(sum(e["text"].startswith(HEAD) for e in self.s.lines("events.jsonl")))
        self.assertEqual(got, [0, 0, 0, 1])

    def test_a_permission_prompt_is_the_owners(self):
        rid, = self.add("Bigger buttons")
        self.change(rid, who=["cart"])
        here = session(tempo="blocked", state="blocked", needs="approve Bash: rm x", written=int(time.time()))
        self.assertEqual([self.look(here, hours=h) for h in (0, 30, 30)], [""] * 3)

    def test_a_machine_never_reached_yet_holds_it_back(self):
        self.s.set(machines=[".", "m2"])
        self.add("Bigger buttons")
        self.assertEqual(self.look(hours=5), "")
        self.ahead += 60
        collect.Collector(self.s).took({".": {"sessions": []}, "m2": {"sessions": []}})
        self.assertEqual(sum(e["text"].startswith(HEAD) for e in self.s.lines("events.jsonl")), 1)

    def test_a_fault_in_it_stops_no_other_news(self):
        with mock.patch.object(steps, "news", side_effect=ValueError("odd")):
            self.look()
            self.look(session())
            self.look(session())
        self.assertEqual(sum(e["text"].startswith("new session") for e in self.s.lines("events.jsonl")), 1)
        self.assertIn("odd", self.s.lines("collect.log")[0]["error"])
        for odd in (22, ["22:00", "08:00"], [22], None):
            self.s.set(night=odd)
            self.assertEqual(steps.hours(self.s), [22, 8])

    # what it waits for

    def test_after_another_request(self):
        first, then = self.add("First app", "Second app")
        self.asks("set", first, "next=x", "look=4w")
        self.asks("set", then, "next=switch it too", f"after={first}")
        self.assertEqual(self.look(hours=30), "")
        self.s.close(first, "done", owner=True)
        self.assertIn(f"{then} Second app: First app is closed. Next: switch it too", self.look())
        self.assertIn(f"- {then} ", self.look(hours=4))
        self.asks("set", then, "look=3w")  # it can't move yet: a new time
        self.assertEqual(self.look(hours=4), "")
        self.assertEqual(self.of(then)["next"]["after"], [])

    def test_after_a_pull_request_and_a_release_and_only_then(self):
        rid, = self.add("Bigger buttons")
        self.github(12, state="open", pull=True, merged=None)
        self.github("release", tagName="v1", publishedAt="2020-01-01T00:00:00Z")
        self.asks("set", rid, "next=ask before it is switched on", "after=#12,release")
        steps.look(self.s)
        self.github(12, state="closed", pull=True, merged="2026-01-01T00:00:00Z")
        steps.look(self.s)
        self.assertEqual(self.look(), "")
        self.assertIn("after the next release", steps.short(self.of(rid)["next"]))
        self.github("release", tagName="v2", publishedAt=time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() + 60)))
        steps.look(self.s)
        self.assertIn("#12 is merged, v2 is out. Next: ask before it is switched on", self.look())
        with open(f"{self.fake}/calls") as f:
            asked = len(f.readlines())
        steps.look(self.s)
        with open(f"{self.fake}/calls") as f:
            self.assertEqual(len(f.readlines()), asked)  # nothing more to ask

    def test_one_that_never_happens_comes_up_after_a_week(self):
        rid, = self.add("Bigger buttons")
        self.github(12, state="open", pull=True, merged=None)
        self.asks("set", rid, "next=look at it", "after=#12")
        self.assertEqual(self.look(hours=5 * 24), "")
        self.assertIn("it is time to look again, and it still waits for #12", self.look(hours=3 * 24))

    def test_what_happens_right_after_a_reminder_is_told_at_once(self):
        rid, = self.add("Bigger buttons")
        self.github(12, state="open", pull=True, merged=None)
        self.asks("set", rid, "next=look at it", "after=#12", "look=5h")
        self.assertIn("still waits for #12", self.look(hours=6))
        self.github(12, state="closed", pull=True, merged="2026-01-01T00:00:00Z")
        self.ahead += 600
        steps.look(self.s)
        self.assertIn("#12 is merged", self.look(hours=0.5))
        self.assertEqual(self.look(hours=1), "")

    def test_a_first_release_can_be_waited_for(self):
        rid, = self.add("Bigger buttons")
        self.github("release")
        self.asks("set", rid, "next=look at it", "after=release")
        self.assertEqual(steps.left(self.of(rid)["next"]), "the next release")

    def test_one_that_cannot_be_read_does_not_stop_the_others(self):
        a, b = self.add("Bigger buttons", "Fewer steps")
        for n, r in ((12, a), (13, b)):
            self.github(n, state="open", pull=False, merged=None)
            self.asks("set", r, "next=look at it", f"after=#{n}")
        os.remove(f"{self.fake}/12")
        self.github(13, state="closed", pull=False, merged=None)
        with self.assertRaises(ValueError):
            steps.look(self.s)
        self.assertEqual([bool(steps.over(self.of(r)["next"])) for r in (a, b)], [False, True])

    def test_news_of_what_it_no_longer_waits_for_is_dropped(self):
        rid, = self.add("Bigger buttons")
        self.github(12, state="open", pull=True, merged=None)
        self.asks("set", rid, "next=look at it", "after=#12")
        was = self.of(rid)["next"]
        self.change(rid, next={**was, "at": was["at"] + 1})
        steps.note(self.s, rid, was, was["after"][0], "#12 is merged")
        self.assertFalse(steps.over(self.of(rid)["next"]))
        self.assertEqual(self.s.rebuild()["requests"][0]["next"]["what"], "look at it")

    # setting it

    def test_what_asks_takes_and_refuses(self):
        rid, = self.add("Bigger buttons")
        over, = self.add("Old one")
        self.s.close(over, "x", owner=True)
        self.github(12, state="closed", pull=True, merged="2026-01-01T00:00:00Z")
        for given, why in ((["look=3d"], "what comes next"), (["next=draw it"], "When is it"), (["next=" + "x" * 61, "look=3d"], "at most 60"), (["next=x", "look=soon"], "look= takes"),
                           (["next=x", "look=2020-01-01"], "is over"), (["next=x", "look=999d"], "At most 92 days"), (["next=x", f"after={rid}"], "wait for itself"),
                           (["next=x", f"after={over}"], "closed already"), (["next=x", "after=#12"], "merged already"), (["next=x", "after=#99"], "can't be read"),
                           (["next=x", "after=a drive"], "What nothing can see")):
            self.assertIn(why, self.asks("set", rid, *given, ok=False))
            self.assertIsNone(self.of(rid).get("next"))
        self.asks("set", rid, "next=draw it", "look=3d")
        at = time.localtime(self.of(rid)["next"]["look"])
        self.assertEqual((at.tm_hour, at.tm_min), (8, 0))  # the days have one hour: they come up together
        self.asks("set", rid, "next=draw it twice")
        self.assertEqual(time.localtime(self.of(rid)["next"]["look"]), at)
        for _ in range(2):  # also the one that had it: it was told to carry on
            self.asks("set", rid, "who=cart")
            self.assertIsNone(self.of(rid)["next"])
            self.asks("set", rid, "next=x", "look=92d")
        self.asks("set", rid, "next=x", "look=3d")
        self.asks("set", rid, "next=")
        self.assertIsNone(self.of(rid)["next"])

    def test_asks_says_when_nobody_is_on_it_and_when_it_waits_for_the_owner(self):
        rid, = self.add("Bigger buttons")
        self.assertIn("TO FOLLOW UP R1", self.asks("show"))
        self.assertIn("no next step, and nobody on it. Put a session on it", self.asks("set", rid, "state=thinking"))
        self.assertIn("nothing asks them", self.asks("set", rid, "state=waits for you", "next=ask", "look=3d"))
        self.assertNotIn("nothing asks them", self.asks("set", rid, "state=live; yours to try"))
        self.assertNotIn("next step", self.asks("set", rid, "who=cart"))
        self.s.write("list.json", {**self.s.list(), "requests": []})
        with open(self.s.path("drafts/a.json"), "w") as f:
            json.dump({"title": "New wish"}, f)
        self.assertIn("nobody on it", self.asks("add", "drafts/a.json"))

    # what the owner sees

    def test_the_owner_reads_what_comes_and_when(self):
        rid, = self.add("Review the counts")
        self.asks("set", rid, "next=review them", "look=2w", "state=counting since Monday")
        text = lambda *opened: "\n".join("".join(x["t"] for x in row["p"]) for row in screen(self.s, 100, opened))  # noqa: E731
        day = time.strftime("%-d %b", time.localtime(self.of(rid)["next"]["look"]))
        self.assertIn(f"{day} · review them", text())
        self.assertIn(f"next: review them · looked at again {day}", text(rid))
        self.assertIn("now: counting since Monday", text(rid))
        self.ahead = 9 * DAY
        self.assertNotIn("quiet", text())  # it waits on purpose
        self.ahead = 16 * DAY
        self.assertIn("quiet", text())

    def test_sessions_next_wakes_with_it(self):
        self.add("Bigger buttons")
        self.ahead = -3 * HOUR
        self.change("R1", last_sign=int(time.time()))
        self.ahead = 0
        self.s.write("beat.json", {"at": int(time.time())})
        self.s.write("collect.json", {"seen": {}, "said": {}, "missed": {}, "looks": 0, "met": ["."]})
        collect.Collector(self.s).took({".": {"sessions": []}})
        events = self.s.lines("events.jsonl")
        with open(self.s.path("events.jsonl"), "w") as f:
            f.writelines(json.dumps({**e, "at": e["at"] - 200}) + "\n" for e in events)
        done = subprocess.run([sys.executable, "-I", NEXT, "next"], capture_output=True, text=True, timeout=20)
        self.assertIn("R1 Bigger buttons: no next step", done.stdout)


if __name__ == "__main__":
    unittest.main()
