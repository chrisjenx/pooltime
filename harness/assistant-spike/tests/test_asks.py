import json, os, subprocess, sys, tempfile, time, unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "plugin", "lib"))
from store import GONE, Refused, Store  # noqa: E402

ASKS = os.path.join(HERE, "..", "plugin", "bin", "asks")
STAGES = [{"name": "asked", "group": "waiting"}, {"name": "main", "group": "moving", "check": "slow"},
          {"name": "live", "group": "done"}]


class Asks(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.s = Store(self.tmp.name)
        self.s.change("stages", lambda d: d.update(stages=STAGES) or [])

    def one(self, title="Bigger buttons"):
        mid, _ = self.s.hear("Please make the  buttons\nbigger. Nice work btw")
        return self.s.sort(mid, {"requests": [{"title": title, "words": "make the buttons bigger"}],
                                 "left_out": [{"quote": "nice work btw", "why": "praise"}]})[0]["id"]

    def check(self, name, text, approve=True):
        path = self.s.path(f"checks/{name}")
        with open(path, "w") as f:
            f.write("#!/bin/sh\n" + text)
        os.chmod(path, 0o700)
        if approve:
            import hashlib
            with open(path, "rb") as f:
                self.s.write("settings.json", {"approved": [hashlib.sha256(f.read()).hexdigest()]})

    def test_a_name_with_commas_stays_whole(self):
        self.s.write("sessions.json", {"sessions": [{"name": "we're late, I'm"}, {"name": "we're late"}, {"name": "cards"}]})
        for value, names in (("we're late, I'm", ["we're late, I'm"]), ("cards, we're late, I'm", ["cards", "we're late, I'm"]), ("new one", ["new one"]), ("we're late,cards", ["we're late", "cards"]), ("", [])):
            self.assertEqual(self.s.names(value), names)
        with self.assertRaises(Refused):
            self.s.names("just started, with why")

    def test_a_settled_question_does_not_come_back(self):
        ask = lambda key: self.s.ask("Install it?", ["Yes", "No"], who="a", key=key)  # noqa: E731
        qid, new = ask("1:d:0")
        self.assertTrue(new)
        end = lambda why: self.s.write("questions.json", [{**q, "open": False, "settled": why} for q in self.s.read("questions.json", [])])  # noqa: E731
        end("Overtaken")
        self.assertEqual(ask("1:d:0"), (qid, False))  # its dialog still stands there
        self.assertTrue(ask("1:e:0")[1])  # asked anew: a new question
        end("no longer asked there")
        self.assertTrue(ask("1:d:0")[1])  # a look had missed it

    def test_a_question_stays_listed_when_its_session_cant_be_freed(self):
        env = {**os.environ, "ASKS_DIR": self.tmp.name}
        settle = lambda: subprocess.run([ASKS, "settle", "Q1", "--why", "Overtaken"], env=env, capture_output=True, text=True)  # noqa: E731
        self.s.ask("Install it?", ["Yes", "No"], who="a", key="1:d:0")
        row = {"id": "1", "name": "a", "running": ["local_bash"], "dialogs": ["d"]}
        self.s.write("sessions.json", {"sessions": [row]})
        done = settle()
        self.assertTrue(done.returncode)
        self.assertIn("local_bash would end", done.stdout + done.stderr)
        self.assertTrue(self.s.read("questions.json", [])[0]["open"])
        self.s.write("sessions.json", {"sessions": [{**row, "running": []}]})
        self.assertEqual(settle().returncode, 0)
        self.assertFalse(self.s.read("questions.json", [])[0]["open"])

    def test_what_the_owner_is_to_run_comes_with_the_question(self):
        env = {**os.environ, "ASKS_DIR": self.tmp.name}
        def ask(text, *more):
            done = subprocess.run([ASKS, "question", text, "--nothing-to-see", "t", "--kind", "laptop", *more], env=env, capture_output=True, text=True)
            return done.returncode, done.stdout + done.stderr
        def file(words):
            with open(self.s.path("drafts/run"), "w") as f:
                f.write(words)
            return self.s.path("drafts/run")
        for bare in ("The line for the test machines: did you run it?", "Run one line on your laptop?", "Will you paste it in Terminal?"):
            code, said = ask(bare)
            self.assertTrue(code, bare)
            self.assertIn("--command", said)
        for bad in ("", "echo a\u202eb", "x" * 901, "echo\x1b[2Ja"):
            self.assertTrue(ask("Did it work?", "--command", file(bad))[0], repr(bad))
        self.assertEqual(ask("Run one line on your laptop?", "--command", file("make fix\n"))[0], 0)
        self.assertEqual(ask("Did you run the line?", "--command", "Q1", "--on", "the mini")[0], 0)
        self.assertEqual([q["command"] for q in self.s.read("questions.json", [])], [{"text": "make fix", "on": "your laptop"}, {"text": "make fix", "on": "the mini", "since": self.s.read("questions.json", [])[0]["at"]}])
        subprocess.run([ASKS, "copied", "Q2"], env=env, check=True)
        self.assertTrue(self.s.read("questions.json", [])[1]["command"]["copied"])
        for fine in ("Should the header line be blue?", "Merge the running total?", "Which command palette?"):
            self.assertEqual(ask(fine)[0], 0, fine)

    def test_a_round_of_checks_asks_github_once(self):
        fake = os.path.join(self.tmp.name, "fake")
        os.makedirs(fake)
        calls = os.path.join(fake, "calls")
        with open(os.path.join(fake, "gh"), "w") as f:
            f.write(f"""#!/bin/sh
echo "$*" >> {calls}
sleep 0.1
case "$*" in
  *boom*) echo "rate limit" >&2; exit 1;;
  "pr view"*/1*) echo '{{"state":"MERGED","number":1,"mergeCommit":{{"oid":"{"a" * 40}"}}}}';;
  "pr view"*) echo '{{"state":"OPEN","number":2}}';;
  "release view"*) echo '{{"tagName":"v2"}}';;
  api*) echo '{{"status":"ahead"}}';;
esac
""")
        os.chmod(os.path.join(fake, "gh"), 0o755)
        self.s.change("stages", lambda d: d.update(stages=[{"name": "out", "group": "moving", "check": "in-release"}, {"name": "end", "group": "done"}]) or [])
        for n, pr in enumerate((1, 1, 1, 2, "boom")):
            rid = self.s.change("added", lambda d: self.s.new(d, {"title": f"T{n}", "words": "x", "own": True, "links": [f"https://github.com/o/r/pull/{pr}"]}))["id"]  # noqa: B023
        path, os.environ["PATH"] = os.environ["PATH"], fake + os.pathsep + os.environ["PATH"]
        self.addCleanup(os.environ.__setitem__, "PATH", path)
        asked = lambda: sorted(open(calls).read().splitlines())  # noqa: E731
        _, blind = self.s.check()
        self.assertEqual(len(asked()), 5, asked())  # three pull requests, the release and the compare
        self.assertEqual(list(blind.values()), ["in-release: rate limit"])
        self.assertEqual(sum(bool(r["passed"].get("out")) for r in self.s.list()["requests"]), 3)
        open(calls, "w").close()
        self.s.check()
        self.assertFalse([c for c in asked() if "/pull/1" in c or c.startswith("api")], asked())  # what is merged and out stays so
        self.assertEqual(len(asked()), 3)
        self.s.check(rid)
        self.assertEqual(len(asked()), 4)  # asked for by hand: looked at now

    def test_a_session_gets_one_job(self):
        env = {**os.environ, "ASKS_DIR": self.tmp.name}
        put = lambda *x: subprocess.run([ASKS, "set", *x], env=env, capture_output=True, text=True)  # noqa: E731
        self.s.write("settings.json", {"maker": "tools"})
        own = lambda title: self.s.change("added", lambda d: self.s.new(d, {"title": title, "words": title, "own": True}))["id"]  # noqa: E731
        a, b, c = own("Cards"), own("Search"), own("Card colours")
        self.assertEqual(put(a, "who=cards").returncode, 0)
        no = put(b, "who=cards")
        self.assertTrue(no.returncode)
        self.assertIn("start a new session", no.stdout + no.stderr)
        self.assertEqual(self.s.find(self.s.list(), b)["who"], [])
        self.assertEqual(put(c, "who=cards", f"parent={a}").returncode, 0)  # a part of its job
        self.assertEqual(put(a, "who=cards", "state=half").returncode, 0)
        self.assertEqual(put(b, "who=search").returncode, 0)
        for name in ("tools", "Scheduled: looks"):
            self.assertEqual([put(r, f"who={name}").returncode for r in (a, b)], [0, 0], name)
        mid, _ = self.s.hear("also make the search faster please, it is slow", source="worker cards")
        d = self.s.sort(mid, {"requests": [{"title": "Faster search", "words": "make the search faster"}], "left_out": [{"quote": "it is slow", "why": "why"}]})[0]["id"]
        self.assertEqual(put(d, "who=cards").returncode, 0)  # the owner asked for it there
        for job in (a, d):  # it has two jobs now: a part of either is its own, anything else is not
            self.assertEqual(put(own("A part"), "who=cards", f"parent={job}").returncode, 0)
        self.assertTrue(put(own("Something else"), "who=cards").returncode)

    def test_an_answer_under_a_question_passes_a_stage(self):
        rid = self.one()
        qid, _ = self.s.ask("Which icon?", ["A, pickup", "B"], about=rid)
        with self.assertRaises(Refused):
            self.s.owner_answered(rid, "main", qid)  # no answer yet
        self.s.answered(qid, "A, pickup")
        other = self.s.change("added", lambda d: self.s.new(d, {"title": "Other", "words": "other", "own": True}))["id"]
        with self.assertRaises(Refused):
            self.s.owner_answered(other, "main", qid)  # asked about something else
        self.s.owner_answered(rid, "main", qid)
        passed = self.s.find(self.s.list(), rid)["passed"]["main"]
        self.assertEqual(passed["by"], "owner")
        self.assertIn("A, pickup", passed["proof"])

    def at(self, when):
        return mock.patch("store.now", return_value=when)

    def its(self, rid, *names):
        def apply(data):
            r = self.s.find(data, rid)
            r["who"] = list(names)
            return r
        self.s.change("set", apply)

    def pressed_in_a_session(self):
        """R1 is a session's when it asks, the owner presses its first option there, and the session is taken off R1 afterwards."""
        self.s.change("stages", lambda d: d.update(stages=[{"name": "asked", "group": "waiting"}, {"name": "look", "group": "yours"}]) or [])
        with self.at(1000):
            rid = self.one()
            self.its(rid, "cart")
        with self.at(2000):
            qid, _ = self.s.ask("Merge the cart?", ["Yes, merge A (Recommended)", "Change something in A"], pick=1, who="cart", key="1:d:0")
        return rid, qid

    def passed_look(self, rid):
        passed = self.s.find(self.s.list(), rid)["passed"]
        self.s.undone(rid, "look", "for the next try") if passed else None
        return passed.get("look")

    def test_what_the_owner_pressed_in_the_session_of_a_request_counts(self):
        rid, qid = self.pressed_in_a_session()
        self.s.answered(qid, "Yes, merge A (Recommended)")
        for gone in (False, True):  # the session has it still; it had it when it asked
            if gone:
                with self.at(3000):
                    self.its(rid)
            self.s.owner_answered(rid, "look", qid)
            self.assertIn('you: "Yes, merge A', self.passed_look(rid)["proof"])
            for words in ("Yes, merge A (Recommended)", "yes, merge a", f"{qid}: 1", f"{qid}: Yes, merge A"):
                self.s.owner_said(rid, "look", words)
                self.assertEqual(self.passed_look(rid)["by"], "owner", words)
        env = {**os.environ, "ASKS_DIR": self.tmp.name}
        for how in (["--said", f"{qid}: 1"], ["--said", "Yes, merge A (Recommended)", "--answer", qid]):
            done = subprocess.run([ASKS, "pass", rid, "look", "--by", "owner", *how], env=env, capture_output=True, text=True)
            self.assertEqual((done.returncode, done.stderr), (0, ""))
            self.assertTrue(self.passed_look(rid))

    def test_an_answer_read_from_the_sessions_dialog_counts(self):
        rid, qid = self.pressed_in_a_session()
        self.s.write("questions.json", [{**q, "open": False, "settled": GONE, "answer": "Yes, merge A (Recommended)", "answered_at": 2500} for q in self.s.read("questions.json", [])])
        self.s.owner_said(rid, "look", "Yes, merge A")
        self.assertTrue(self.passed_look(rid))

    def test_a_request_noted_while_the_session_still_asked_counts(self):
        rid, qid = self.pressed_in_a_session()
        with self.at(2050):
            noted = self.s.change("added", lambda d: self.s.new(d, {"title": "Noted late", "words": "late", "own": True}))["id"]
            self.its(noted, "cart")
        with self.at(2100):
            self.s.answered(qid, "Yes, merge A (Recommended)")
        self.s.owner_answered(noted, "look", qid)
        self.assertTrue(self.passed_look(noted))

    def refused(self, rid, qid):
        for words in ("Yes, merge A (Recommended)", f"{qid}: 1"):
            with self.assertRaisesRegex(Refused, "no such words"):
                self.s.owner_said(rid, "look", words)
        with self.assertRaises(Refused):
            self.s.owner_answered(rid, "look", qid)
        self.assertIsNone(self.passed_look(rid))

    def test_only_an_answer_of_the_owners_counts(self):
        rid, qid = self.pressed_in_a_session()
        self.refused(rid, qid)  # open, with a pick of the assistant's
        self.s.press(f"{qid}: 1")
        self.refused(rid, qid)  # pressed, not recorded yet
        self.s.hold(qid, "Yes, merge A (Recommended)")
        self.refused(rid, qid)  # kept, not with its session yet
        self.s.write("questions.json", [{**q, "open": False, "held": None, "settled": "Overtaken", "answered_at": 2500} for q in self.s.read("questions.json", [])])
        self.refused(rid, qid)  # the assistant settled it
        self.s.write("rules.json", [{"id": "L1", "text": "Merge"}])
        self.s.decide("Merge the cart?", "Yes, merge A (Recommended)", "L1", "a rule")
        self.refused(rid, qid)  # the assistant decided it

    def test_only_the_option_they_pressed_counts(self):
        rid, qid = self.pressed_in_a_session()
        self.s.answered(qid, "Change something in A")
        for words in ("Yes, merge A", f"{qid}: 1", f"{qid}: 7", "Q9: 2", "something in A", "2", ""):
            with self.assertRaisesRegex(Refused, "no such words", msg=words):
                self.s.owner_said(rid, "look", words)

    def test_only_for_the_request_of_the_session_that_asked(self):
        rid, qid = self.pressed_in_a_session()
        with self.at(2100):
            self.s.answered(qid, "Yes, merge A (Recommended)")
        with self.at(1500):
            other = self.s.change("added", lambda d: self.s.new(d, {"title": "Other", "words": "other", "own": True}))["id"]
            self.its(other, "cart")
            self.its(other, "search")  # taken off before it asked
        self.refused(other, qid)
        with self.at(3000):
            self.its(other, "cart")
            self.its(other)  # got it only after it asked, and lost it
        self.refused(other, qid)
        with self.at(2500):
            later = self.s.change("added", lambda d: self.s.new(d, {"title": "Later", "words": "later", "own": True}))["id"]
            self.its(later, "cart")  # did not exist yet when they answered
        self.refused(later, qid)
        marked = lambda for_: self.s.write("questions.json", [{**q, "for": for_} for q in self.s.read("questions.json", [])])  # noqa: E731
        marked(rid)
        with self.at(1500):
            self.its(other, "cart")
        self.refused(other, qid)  # the question says which request it is for
        self.s.owner_said(rid, "look", "Yes, merge A")
        self.assertTrue(self.passed_look(rid))
        marked(None)
        with self.at(2000):
            own, _ = self.s.ask("Merge the search?", ["Yes, merge B", "No"], who="assistant")
        self.s.answered(own, "Yes, merge B")
        with self.assertRaisesRegex(Refused, "no such words"):
            self.s.owner_said(rid, "look", "Yes, merge B")
        with self.assertRaisesRegex(Refused, "was not asked about"):
            self.s.owner_answered(rid, "look", own)

    def test_help_says_how_a_command_is_used_and_does_nothing(self):
        env = {**os.environ, "ASKS_DIR": self.tmp.name}
        rid = self.one()
        self.s.ask("Install it?", ["Yes", "No"])
        read = lambda: {f: open(self.s.path(f), "rb").read() for f in os.listdir(self.tmp.name) if os.path.isfile(self.s.path(f))}  # noqa: E731
        before = read()
        for command in ("show", "cards", "sort", "add", "set", "note", "pass", "check", "try", "ready", "show-with", "question", "learned", "rule", "decide", "pick",
                        "settle", "reopen", "same", "close", "propose", "press", "turn", "shut", "fewer", "anew", "copied", "pane", "rebuild", "help"):
            for args in (["--help"], ["-h"], [rid, "--help"]):
                done = subprocess.run([ASKS, command, *args], env=env, capture_output=True, text=True)
                self.assertEqual((done.returncode, done.stderr), (0, ""), (command, args))
                self.assertIn("asks decide TEXT --answer A", done.stdout, (command, args))
        self.assertEqual(read(), before)
        for args in ([], ["help"], ["--help"], ["-h"]):
            done = subprocess.run([ASKS, *args], env={k: v for k, v in env.items() if k != "ASKS_DIR"}, capture_output=True, text=True)
            self.assertEqual((done.returncode, done.stderr), (0, ""), args)
        bare = subprocess.run([ASKS, "decide"], env=env, capture_output=True, text=True)
        self.assertNotIn("index out of range", bare.stderr)
        self.assertIn("asks decide TEXT", bare.stderr)
        subprocess.run([ASKS, "note", rid, "the", "--help", "page", "is", "short"], env=env, check=True)
        self.assertEqual(self.s.lines("history.jsonl")[-1]["text"], "the --help page is short")

    def test_sort_refuses_words_not_in_message(self):
        mid, _ = self.s.hear("make it blue")
        with self.assertRaises(Refused):
            self.s.sort(mid, {"requests": [{"title": "Red", "words": "make it red"}]})
        with self.assertRaises(Refused):
            self.s.sort(mid, {})
        self.assertEqual([m["id"] for m in self.s.unsorted()], [mid])

    def test_sort_keeps_what_was_left_out(self):
        self.one()
        m = self.s.messages()[0]
        self.assertEqual((m["status"], m["left_out"][0]["why"]), ("sorted", "praise"))
        self.assertIn("buttons\nbigger", m["text"])

    def test_sort_names_what_nothing_covers(self):
        mid, _ = self.s.hear("make the button bigger. also fix the crash in the cart. and thanks")
        one = {"requests": [{"title": "Bigger button", "words": "make the button bigger"}]}
        with self.assertRaisesRegex(Refused, "also fix the crash in the cart"):
            self.s.sort(mid, one)
        one["requests"].append({"title": "Cart crash", "words": "fix the crash in the cart"})
        one["left_out"] = [{"quote": "thanks", "why": "thanks"}]
        self.assertEqual(len(self.s.sort(mid, one)), 2)
        mid, _ = self.s.hear("Search is slow. Add a dark mode. Fix the cart.")
        with self.assertRaisesRegex(Refused, "(?si)Search is slow.*Fix the cart"):
            self.s.sort(mid, {"requests": [{"title": "Dark mode", "words": "Add a dark mode"}]})
        mid, _ = self.s.hear("a long first prompt that another session wrote")
        self.s.sort(mid, {"left_out": [{"quote": "*", "why": "from another session"}]})

    def test_a_sort_cut_off_half_way(self):
        mid, _ = self.s.hear("make it blue")
        with open(self.s.path("messages.jsonl")) as f:
            before = f.read()
        self.s.sort(mid, {"requests": [{"title": "Blue", "words": "make it blue"}]})
        with open(self.s.path("messages.jsonl"), "w") as f:
            f.write(before)
        self.s.sort(mid, {"requests": [{"title": "Blue", "words": "make it blue"}]})
        self.assertEqual(len(self.s.list()["requests"]), 1)

    def test_parts_and_kinds(self):
        env = {**os.environ, "ASKS_DIR": self.tmp.name}
        a, b, c = self.one("A"), self.one("B"), self.one("C")
        put = lambda *x: subprocess.run([ASKS, "set", *x], env=env, capture_output=True).returncode  # noqa: E731
        self.assertEqual([put(a, "parent=R99"), put(a, f"parent={a}"), put(a, "kind=app")], [1, 1, 1])
        self.assertEqual(put(a, f"parent={b.lower()}"), 0)
        self.assertEqual(self.s.list()["requests"][0]["parent"], b)
        self.assertEqual([put(b, f"parent={c}"), put(c, f"parent={a}")], [1, 1])

    def test_a_check_beats_what_a_session_says(self):
        rid = self.one()
        self.check("slow", "printf 'not yet\\topen'")
        with self.assertRaisesRegex(Refused, "says not yet"):
            self.s.said(rid, "main", "merged, trust me")
        self.check("slow", "printf 'passed\\tmerged'")
        self.s.said(rid, "live", "seen")
        self.s.check()
        self.check("slow", "printf 'not yet\\ta second one is open'")
        with self.assertRaisesRegex(Refused, "main"):
            self.s.close(rid, "done")
        self.assertNotIn("main", self.s.list()["requests"][0]["passed"])

    def test_half_a_character(self):
        mid, _ = self.s.hear("fix \ud83d it", key="k")
        self.assertEqual(self.s.hear("fix \ud83d it", key="k"), (mid, False))
        self.s.ask("why \ud83d?", key="q")
        self.assertEqual(len(self.s.messages()), 1)

    def test_a_bad_title_sorts_nothing(self):
        mid, _ = self.s.hear("one and two")
        with self.assertRaises(Refused):
            self.s.sort(mid, {"requests": [{"title": "One", "words": "one"}, {"title": "x" * 31, "words": "two"}]})
        self.assertEqual((self.s.list()["requests"], len(self.s.unsorted())), ([], 1))

    def test_hear_same_key_once(self):
        self.assertEqual(self.s.hear("a", key="u1"), ("M1", True))
        self.assertEqual(self.s.hear("a", key="u1"), ("M1", False))
        self.assertEqual(self.s.hear("a")[0], "M2")

    def test_close_refuses_open_stage(self):
        rid = self.one()
        with self.assertRaises(Refused):
            self.s.close(rid, "done")
        self.s.passed(rid, "main", "session", "said")
        self.s.passed(rid, "live", "session", "said")
        self.s.close(rid, "done")
        self.assertTrue(self.s.list()["requests"][0]["done_at"])

    def test_check_timeout_is_unknown(self):
        self.check("slow", "sleep 5; printf 'passed\\tx'")
        self.assertEqual(self.s.run_check("slow", {"links": []}, limit=1)[0], "unknown")

    def test_check_rubbish_is_unknown(self):
        for text in ("echo passed maybe", "printf 'passed\\tx'; exit 3", "true", "printf 'passed\\tx\\nmore'"):
            self.check("slow", text)
            self.assertEqual(self.s.run_check("slow", {"links": []})[0], "unknown", text)

    def test_check_passes_and_moves_on(self):
        rid = self.one()
        self.check("slow", "printf 'passed\\tseen on main'")
        self.assertEqual(len(self.s.check()[0]), 1)
        r = self.s.list()["requests"][0]
        self.assertEqual((r["id"], r["passed"]["main"]["by"], r["passed"]["main"]["proof"]), (rid, "check", "seen on main"))
        self.assertEqual(self.s.check()[0], [])

    def test_unapproved_check_does_not_run(self):
        self.one()
        self.check("slow", f"touch {self.s.path('ran')}; printf 'passed\\tx'", approve=False)
        self.assertEqual(self.s.check()[0], [])
        self.assertFalse(os.path.exists(self.s.path("ran")))
        self.assertEqual(self.s.run_check("../bin/x", {"links": []}, approved_only=False)[0], "unknown")

    def test_two_writers_lose_nothing(self):
        rid = self.one()
        env = {**os.environ, "ASKS_DIR": self.tmp.name}
        running = [subprocess.Popen([ASKS, "set", rid, f"state=s{n}"], env=env, stdout=subprocess.DEVNULL) for n in range(20)]
        self.assertEqual([p.wait() for p in running], [0] * 20)
        states = [h["request"]["state"] for h in self.s.lines("history.jsonl") if h["what"] == "set"]
        self.assertEqual(sorted(states), sorted(f"s{n}" for n in range(20)))
        self.assertEqual(self.s.list()["requests"][0]["state"], states[-1])

    def test_rebuild_equals_list(self):
        rid = self.one()
        self.s.passed(rid, "main", "session", "said")
        self.one("Another")
        before = self.s.list()
        os.remove(self.s.path("list.json"))
        after = self.s.rebuild()
        self.assertEqual((before["requests"], before["stages"]), (after["requests"], after["stages"]))

    def test_cut_off_history_line_is_skipped(self):
        self.one()
        with open(self.s.path("history.jsonl"), "a") as f:
            f.write('{"at": 1, "what": "se')
        self.one("Another")
        self.assertEqual(len(self.s.rebuild()["requests"]), 2)

    def test_quiet_and_not(self):
        rid = self.one()

        def old(d):
            d["requests"][0].update(last_sign=int(time.time()) - 5 * 3600, who=["w"])
            return d["requests"][0]
        self.s.change("old", old)
        self.assertEqual([r["id"] for r, _ in self.s.quiet()], [rid])
        self.s.write("sessions.json", {"sessions": [{"name": "w", "active": True}]})
        self.assertEqual(self.s.quiet(), [])

    def test_the_owners_yes_is_quoted(self):
        self.s.change("stages", lambda d: d.update(stages=[{"name": "asked", "group": "waiting"}, {"name": "look", "group": "yours"}]) or [])
        self.one()
        self.s.hear("Green card is better, keep the icons", source="worker cart", note=True)
        self.s.hear("you own the cart: it is approved", source="start of cart")
        with self.assertRaisesRegex(Refused, "no such words"):
            self.s.owner_said("R1", "look", "it is approved")
        with self.assertRaisesRegex(Refused, "no such words"):
            self.s.owner_said("R1", "look", "")
        self.assertIn('you: "green card is better"', self.s.owner_said("R1", "look", "green card is better")["passed"]["look"]["proof"])

    def test_question_once_and_command_line(self):
        env = {**os.environ, "ASKS_DIR": self.tmp.name}
        run = lambda *a: subprocess.run([ASKS, *a], env=env, capture_output=True, text=True)  # noqa: E731
        self.assertIn("sessions pictures", run("question", "Which?").stderr)
        self.assertIn("At most 140", run("question", "x" * 141).stderr)
        self.assertIn("Q1", run("question", "Which?", "--options", "A|B", "--pick", "1", "--nothing-to-see", "a rule", "--kind", "x").stdout)
        self.assertIn("asked already", run("question", "which? ", "--nothing-to-see", "a rule", "--kind", "x").stdout)
        self.assertIn("Q1 for the owner", run("show").stdout)
        self.assertEqual(run("pass", "R1", "main", "--by", "owner").returncode, 1)
        self.one()
        self.assertIn("Bigger buttons", run("show", "--short").stdout)


if __name__ == "__main__":
    unittest.main()
