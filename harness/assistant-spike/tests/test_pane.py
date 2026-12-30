import json, os, subprocess, sys, tempfile, unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "plugin", "lib"))
from pane import screen, shell, width  # noqa: E402
from store import Store, now  # noqa: E402

LOOSE = [{"name": "asked", "group": "waiting"}, {"name": "main", "group": "moving"}, {"name": "released", "group": "done"}]
COMPLEX = [{"name": n, "group": g, **({"out": True} if n in ("backend", "android", "ios", "web") else {})} for n, g in (
    ("idea", "waiting"), ("spec", "yours"), ("ticket", "moving"), ("building", "moving"), ("QA", "moving"), ("review", "moving"),
    ("land", "yours"), ("backend", "done"), ("android", "done"), ("ios", "done"), ("web", "done"))]


def text(lines):
    return "\n".join("".join(x["t"] for x in row["p"]) for row in lines)


class Pane(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.s = Store(self.tmp.name)
        self.s.write("settings.json", {"title": "shop"})
        self.s.write("beat.json", {"at": now()})
        self.s.write("waiting.json", {"beat": now()})

    def test_a_command_stands_there_whole_and_can_be_copied(self):
        one = """printf '%s|' first "two  words" 'it is  "quoted" here' $(echo a) && printf '%s|' last"""
        ran = lambda text: subprocess.run(["bash", "-c", text], capture_output=True, text=True).stdout  # noqa: E731
        for wide in (20, 34, 60, 200):
            rows = shell(one, wide)
            self.assertTrue(all(width(r) <= wide for r in rows), rows)
            if wide > 20:  # narrower than one of its words, a row can't be selected
                self.assertEqual(ran("\n".join(rows)), ran(one), rows)
        deploy = 'd=$(mktemp -d) && gh repo clone owner/infra "$d" && cd "$d" && pooltime secrets run Deploy --only A_KEY -- ansible-playbook deploy.yml'
        self.assertEqual(shell(deploy, 40)[:2], ["d=$(mktemp -d) && \\", '  gh repo clone owner/infra "$d" && \\'])
        self.assertFalse(any(r.endswith("--only \\") for w in range(30, 90) for r in shell(deploy, w)))
        long = "x" * 50 + " --flag"
        self.assertEqual("".join(shell(long, 20)).replace(" ", "").replace("\\", ""), long.replace(" ", ""))
        self.s.ask("Did the fix go in on your laptop?", ["Yes", "Not yet"], more={"command": {"text": one, "on": "your laptop"}})
        rows = screen(self.s, 50, opened=[])
        self.assertIn("run it in Terminal on", " ".join(text(rows).split()))
        self.assertIn("1-3 c", text(screen(self.s, 100)))
        self.assertEqual([r["press"]["copy"] for r in rows if "copy" in r.get("press", {})], [one])

    def test_a_question_only_its_session_takes_offers_no_press_but_the_way_there(self):
        self.s.write("settings.json", {"title": "shop", "answers": True, "doors": True})
        self.s.write("sessions.json", {"sessions": [{"id": "c3", "name": "check", "running": ["local_agent"]}]})
        self.s.ask("What may it cost?", ["A (Recommended)", "B"], who="check", key="c3:unwritten-1:0", more={"stuck": True, "there": True})
        rows = screen(self.s, 80, opened=[])
        said = text(rows)
        for words in ("What may it cost?", "•  A", "•  B", "can't pick this one here", "open check"):
            self.assertIn(words, said)
        self.assertNotIn("own words", said)
        self.assertNotIn("1-", said)
        self.assertEqual([r["press"] for r in rows if {"answer", "fill"} & set(r.get("press", {}))], [])
        self.assertTrue(any(r.get("press", {}).get("link") == "pooltime://session/c3" for r in rows))

    def fill(self, stages):
        self.s.change("stages", lambda d: d.update(stages=stages) or [])
        mid, _ = self.s.hear("search finds nothing in dutch, refunds, bigger buttons, 日本語 text, faster photos")
        self.s.sort(mid, {"requests": [{"title": "Search finds nothing in Dutch", "words": "search finds nothing in dutch"},
                                       {"title": "Refund flow", "words": "refunds"}, {"title": "Refund email", "words": "refunds", "parent": "R2"},
                                       {"title": "日本語 text that is long", "words": "日本語 text"}, {"title": "Faster photos", "words": "faster photos"}],
                          "left_out": [{"quote": "bigger buttons", "why": "you took it back"}]})

        def old(d):
            d["requests"][0]["last_sign"] = now() - 6 * 3600
            return d["requests"][0]
        self.s.change("old", old)
        self.s.passed("R5", stages[-1]["name"], "check", "out 21:12")
        self.s.passed("R4", stages[1]["name"], "session", "said")
        self.s.ask("Empty cart: which line should it show when nobody has put anything in there yet?", ["Short", "Friendly"], 1, "you chose it before", "R2")
        self.s.ask("OK to merge #12?", who="cart-copy", key="k")
        self.s.hear("and one more thing")

    def test_every_line_fits(self):
        for stages in (LOOSE, COMPLEX):
            self.fill(stages)
            for columns in (24, 40, 49, 59, 60, 78, 120):
                for opened in ((), ("R1", "R2", "R4", "Q2", "own")):
                    self.s.write("place.json", {"at": "Q1", "also": ["Q2"]} if opened else {})
                    lines = screen(self.s, columns, opened)
                    self.assertNotIn("can't be read", text(lines))
                    for row in lines:
                        self.assertLessEqual(width("".join(x["t"] for x in row["p"])), columns, text([row]))

    def test_what_it_says(self):
        self.fill(LOOSE)
        seen = text(screen(self.s, 78))
        self.assertLess(seen.index("Search finds"), seen.index("Refund flow"))
        for words in ("2 to answer", "2 questions waiting for your answer", "4 open", "quiet 6h", "for you", "nobody has it yet", "sorting", "Short  ✦ my pick"):
            self.assertIn(words, seen)
        self.assertNotIn("Refund email", seen)
        self.assertIn("Refund email", text(screen(self.s, 78, ["R2"])))

    def test_many_stages(self):
        self.fill(COMPLEX)
        for q in self.s.read("questions.json", []):
            self.s.answered(q["id"], "ok")
        self.assertIn("my pick was yours 0 of 1", text(screen(self.s, 78)))
        self.s.ask("Merge it?", ["Yes", "No"], about="R4, R2")
        self.s.ask("And this?", ["Yes", "No"])
        for r in ("R4", "R2", "R5"):
            for stage in ("ticket", "building"):
                self.s.passed(r, stage, "check", "x")
        self.s.turn_to("Q4")
        wide, thin = text(screen(self.s, 78)), text(screen(self.s, 40))
        self.assertIn("    ○  Yes", wide)
        self.assertEqual(wide.count("✎ In my own words"), 2)
        self.assertIn("Yes", thin)
        self.assertIn("waits for you", wide)
        self.assertNotIn("waits for you", thin)
        self.assertIn("QA  2", wide)

    def test_a_session_opens_from_its_name(self):
        self.fill(LOOSE)
        self.s.write("sessions.json", {"sessions": [{"id": "s-1", "name": "cart-copy", "active": True, "last": now()}]})
        self.s.turn_to("Q2")
        links = lambda: [l["press"]["link"] for l in screen(self.s, 78, ["sessions"]) if (l.get("press") or {}).get("link")]  # noqa: E731,E741
        self.assertEqual(links(), [])
        self.s.write("settings.json", {"title": "shop", "doors": True})
        self.assertEqual(links(), ["pooltime://session/s-1"] * 2)

    def test_a_sessions_question_takes_an_answer_here(self):
        self.s.ask("Which card?", ["Compact", "Graph"], 2, "less to read", who="board", key="b:needs:x")
        self.s.ask("Where does it run?", ["Here", "There"], who="check", key="c:toolu_1:0")
        presses = lambda: [x["press"].get("answer") for x in screen(self.s, 80) if x.get("press") and not x["press"].get("mouse")]  # noqa: E731
        self.assertEqual(presses()[:2], ["Q1: 1", "Q1: 2"])  # the open question's first line is for the mouse only
        self.s.turn_to("Q2")
        self.assertTrue({"Q1: 1", "Q2: 1"} <= set(presses()))  # the first stays open, and an open dialog's options can be picked too
        self.assertIn("kept here until", text(screen(self.s, 80)))
        self.s.hold("Q2", "There")
        seen = text(screen(self.s, 80))
        self.assertIn("1 question waiting", seen)
        self.assertIn("1 answered, kept until pooltime can hand it over", seen)
        self.assertRegex(seen, "✓ Where does it run\\? +There")
        self.assertNotIn("Q2: 1", presses())  # closed once answered, also when it was open before
        again = screen(self.s, 80, ["held:Q2"])
        self.assertIn("You: There", text(again))
        self.assertIn("Q2: 1", [x["press"].get("answer") for x in again if x.get("press")])
        self.assertNotIn("\n\n\n", text(again))

    def test_a_question_whose_dialog_is_dead_is_answered_like_any_other(self):
        self.s.write("settings.json", {**self.s.settings(), "answers": True, "doors": True})
        there = {"id": "c3", "name": "check", "active": True, "last": now(), "running": []}
        self.s.write("sessions.json", {"sessions": [there]})
        self.s.ask("Where does it run?", ["Here", "There"], 2, "it is quiet", who="check", key="c3:toolu_1:0", more={"stuck": True})
        for columns in (30, 80):
            seen = screen(self.s, columns, ["Q1"])
            self.assertEqual([x["press"]["answer"] for x in seen if "answer" in (x.get("press") or {})], ["Q1: 1", "Q1: 2"])
            self.assertIn("Q1: ", [x["press"].get("fill") for x in seen if x.get("press")])
            self.assertTrue(all(width("".join(x["t"] for x in r["p"])) <= columns for r in seen), text(seen))
        self.assertIn("a minute or two", text(seen))
        self.s.write("sessions.json", {"sessions": [{**there, "running": ["local_bash"]}]})
        self.assertIn("Something still runs there", text(screen(self.s, 80, ["Q1"])))
        self.s.hold("Q1", "There")
        seen = text(screen(self.s, 80))
        self.assertNotIn("waiting for your answer", seen)
        self.assertIn("1 answered, not there yet", seen)
        self.assertIn("Something still runs there", seen)
        self.s.write("sessions.json", {"sessions": [there]})
        self.s.hand_over("Q1")
        self.assertIn("On its way", text(screen(self.s, 80)))

    def test_a_session_at_a_prompt_is_counted_on_top_and_pushes_no_question_down(self):
        self.s.write("settings.json", {**self.s.settings(), "doors": True})
        self.s.write("sessions.json", {"sessions": [{"id": "x1", "name": "Shop: cards", "active": False, "prompt": {"what": "Entering worktree", "since": now() - 7200}}]})
        self.s.ask("Which one?", ["A"])
        for columns in (30, 78):
            seen = screen(self.s, columns)
            self.assertLess(text(seen).index("Which one?"), text(seen).index("Entering worktree"))
            self.assertIn("1 to allow", text(seen[:1]))
            self.assertTrue(all(width("".join(x["t"] for x in r["p"])) <= columns for r in seen), text(seen))
        self.assertIn("1 session stands still until you allow something there", text(seen))
        self.assertIn("pooltime://session/x1", json.dumps(seen))

    def test_what_they_look_at_changes_only_by_what_they_do(self):
        rows = lambda: text(screen(self.s, 78)).split("\n")  # noqa: E731
        above = lambda what: (lambda seen: seen[1:next(n for n, x in enumerate(seen) if what in x)])(rows())  # noqa: E731
        self.s.write("settings.json", {**self.s.settings(), "answers": True, "doors": True})
        cart = {"id": "c3", "name": "cart", "active": True, "last": now()}
        self.s.write("sessions.json", {"sessions": [cart]})
        self.s.ask("From a session?", ["A", "B"], who="cart", key="c3:toolu_1:0")
        self.s.ask("Mine?", ["C", "D"])
        self.s.turn_to("Q2")
        was = above("D")
        self.s.ask("New?", ["E", "F"])  # one comes in, one can be answered now, a session stands still, a message waits to be sorted
        self.s.write("sessions.json", {"sessions": [{**cart, "dialogs": ["toolu_1"], "prompt": {"what": "x", "since": now()}}]})
        self.s.hear("one more thing")
        self.assertEqual(above("D")[3:], was[3:])
        self.assertEqual([q["id"] for q in self.s.asked()], ["Q1", "Q2", "Q3"])
        self.assertEqual(self.s.current()["id"], "Q2")
        self.s.turn_to("Q3")  # opening another leaves the first as it was
        self.assertTrue(all(any(x in row for row in rows()) for x in "CDEF"))
        self.assertEqual(self.s.current()["id"], "Q3")
        self.s.turn_to("Q2")  # and one open beside it closes
        self.assertEqual(self.s.placed()["also"], ["Q1"])

    def test_one_that_ends_without_them_leaves_its_line(self):
        for n in (1, 2, 3):
            self.s.ask(f"Which {n}?", ["A", "B"])
        self.s.turn_to("Q2")
        was = text([{"p": [{"t": "".join(x["t"] for x in r["p"]).rstrip()}]} for r in screen(self.s, 78)])
        asked = self.s.read("questions.json", [])
        asked[1].update(open=False, answer=None, settled="x", answered_at=now())
        self.s.write("questions.json", asked)
        seen = text(screen(self.s, 78))
        self.assertIn("– Which 2?", seen)
        self.assertIn("no longer needed", seen)
        at = lambda rows: next(n for n, r in enumerate(rows.split("\n")) if "Which 3?" in r)  # noqa: E731
        self.assertEqual(at(seen), at(was))  # and nothing below it moves
        self.assertIsNone(self.s.current())  # a number typed now is for no other question
        self.s.press("1")
        self.assertEqual(self.s.pressed(), [])
        self.s.looks_anew()
        self.assertNotIn("Which 2?", text(screen(self.s, 78)))
        self.assertEqual(self.s.current()["id"], "Q1")

    def test_their_own_answer_opens_the_next(self):
        for n in (1, 2, 3):
            self.s.ask(f"Which {n}?", ["A", "B"])
        self.s.press("1")
        self.assertEqual([q["id"] for q in self.s.pressed()], ["Q1"])
        self.assertEqual(self.s.current()["id"], "Q2")
        self.s.arrange()
        self.s.turn_to("Q3")
        self.s.press("1")
        self.assertEqual(self.s.current()["id"], "Q2")  # still open: back to that one

    def test_after_a_while_the_line_goes_and_nothing_opens_beside_an_open_one(self):
        for n in (1, 2, 3):
            self.s.ask(f"Which {n}?", ["A", "B"])
        self.s.turn_to("Q2")  # 1 stays open beside it
        asked = self.s.read("questions.json", [])
        asked[1].update(open=False, answer="A", answered_at=now() - 700)
        self.s.write("questions.json", asked)
        self.assertEqual((self.s.current()["id"], self.s.placed()["also"]), ("Q1", []))

    def test_an_ended_one_open_beside_it_keeps_its_rows_till_they_close_it(self):
        for n in (1, 2):
            self.s.ask(f"Which {n}?", ["A", "B"])
        self.s.turn_to("Q2")
        row = lambda: next(n for n, r in enumerate(screen(self.s, 78)) if "Which 2?" in text([r]))  # noqa: E731
        was, asked = row(), self.s.read("questions.json", [])
        asked[0].update(open=False, answer="B", answered_at=now())
        self.s.write("questions.json", asked)
        self.assertEqual((row(), self.s.current()["id"]), (was, "Q2"))
        self.assertIn("answered in its session: B", text(screen(self.s, 78)))
        self.s.turn_to("Q1")
        self.assertNotIn("Which 1?", text(screen(self.s, 78)))
        self.assertEqual(self.s.current()["id"], "Q2")

    def test_one_that_takes_no_pick_here_can_be_closed_again(self):
        self.s.ask("There?", ["A"], who="cart", key="c3:toolu_1:0", more={"there": True})
        self.assertEqual([r["press"].get("here") for r in screen(self.s, 78) if "turn" in (r.get("press") or {})], [1])
        self.s.turn_to("Q1")
        self.assertIsNone(self.s.current())
        self.s.ask("New?", ["A"])
        self.assertIsNone(self.s.current())  # they closed all: nothing opens by itself
        self.s.looks_anew()
        self.assertEqual(self.s.current()["id"], "Q2")  # the new one, never the one they closed

    def test_every_open_question_says_how_it_closes_and_closes_by_its_first_line(self):
        self.s.write("settings.json", {"title": "shop", "answers": True, "doors": True})
        for n in (1, 2, 3):
            self.s.ask(f"Which {n}?", ["A", "B"] if n < 3 else [])
        self.s.ask("There?", ["A"], who="cart", key="c3:toolu_1:0", more={"there": True})
        self.s.ask("Kept?", ["A", "B"], who="cart", key="c4:toolu_1:0")
        self.s.hold("Q5", "B")
        for qid in ("Q2", "Q3", "Q4"):
            self.s.turn_to(qid)
        for columns in (24, 78):
            seen = screen(self.s, columns, ["held:Q5"])
            self.assertEqual([r["shut"] for r in seen if "shut" in r], ["Q1", "Q2", "Q3", "Q4", "held:Q5"])
            for r in seen:
                if "shut" in r:
                    self.assertIn(r["shut"], (r["press"].get("turn"), r["press"].get("open")))
            rows = [r for r in seen if "close" in r.get("press", {})]
            self.assertEqual([r["press"]["close"] for r in rows], ["Q1", "Q2", "Q3", "Q4", "held:Q5"])
            self.assertTrue(all("Close" in text([r]) for r in rows))
            self.assertEqual([r["press"]["close"] for r in rows if "esc" in text([r])], ["Q4"])  # the one that has the keys
            if columns > 60:
                self.assertIn("esc: close", text(seen))
            self.assertTrue(all(width("".join(x["t"] for x in r["p"])) <= columns for r in seen), text(seen))

    def test_a_closed_question_stays_closed_and_unanswered(self):
        for n in (1, 2, 3):
            self.s.ask(f"Which {n}?", ["A", "B"])
        was = self.s.read("questions.json", [])
        self.s.shut("Q1")
        self.s.shut("Q1")  # said twice it doesn't open again
        for _ in range(3):
            seen = screen(self.s, 78)
        self.assertEqual([r for r in seen if "shut" in r or "answer" in r.get("press", {})], [])
        self.assertIn("esc: back", text(seen))
        self.assertIn("3 questions waiting", text(seen))
        self.assertEqual(self.s.read("questions.json", []), was)
        self.assertIsNone(self.s.current())
        self.s.press("1")  # a number typed now answers nothing
        self.assertEqual(self.s.pressed(), [])
        self.s.turn_to("Q2")
        self.s.press("1")  # nor does it come back when they have answered another
        self.assertEqual(self.s.current()["id"], "Q3")
        self.s.shut("Q3")
        self.s.looks_anew()  # or when they come back to the session
        self.assertIsNone(self.s.current())
        self.s.ask("New?", ["A"])
        self.s.looks_anew()
        self.assertEqual(self.s.current()["id"], "Q4")
        self.s.turn_to("Q1")  # they can open it again themselves
        self.assertEqual(self.s.current()["id"], "Q1")

    def test_a_new_one_opens_when_all_but_a_closed_one_are_answered(self):
        for n in (1, 2):
            self.s.ask(f"Which {n}?", ["A", "B"])
        self.s.shut("Q1")
        self.s.turn_to("Q2")
        self.s.press("1")
        screen(self.s, 78)
        self.assertIsNone(self.s.current())
        self.s.ask("New?", ["A"])
        screen(self.s, 78)
        self.assertEqual(self.s.current()["id"], "Q3")

    def test_a_new_one_opens_once_the_one_they_closed_is_over(self):
        self.s.ask("Which 1?", ["A", "B"])
        self.s.shut("Q1")
        self.s.ask("Which 2?", ["A"])
        screen(self.s, 78)
        self.assertIsNone(self.s.current())
        self.s.press("Q1: 1")
        screen(self.s, 78)
        self.assertEqual(self.s.current()["id"], "Q2")

    def test_one_they_closed_that_ends_elsewhere_opens_no_old_one(self):
        for n in (1, 2, 3):
            self.s.ask(f"Which {n}?", ["A", "B"])
        self.s.shut("Q1")
        asked = self.s.read("questions.json", [])
        asked[0].update(open=False, answer="B", answered_at=now())
        self.s.write("questions.json", asked)
        for _ in range(2):
            screen(self.s, 78)
            self.assertIsNone(self.s.current())
        self.s.ask("New?", ["A"])
        screen(self.s, 78)
        self.assertEqual(self.s.current()["id"], "Q4")  # a new one may show itself

    def test_a_list_closed_before_that_was_kept_stays_closed(self):
        self.s.ask("Which 1?", ["A"])
        self.s.write("place.json", {"order": ["Q1"], "at": "", "also": []})
        for _ in range(2):
            screen(self.s, 78)
            self.assertIsNone(self.s.current())
            self.s.looks_anew()
        self.s.write("place.json", {"order": ["Q1"], "at": "", "also": []})
        self.s.looks_anew()  # before anything is drawn
        screen(self.s, 78)
        self.assertIsNone(self.s.current())

    def test_an_answer_that_never_arrived_is_no_answer_of_theirs(self):
        self.s.ask("Which 1?", ["A"])
        self.s.press("1")
        asked = self.s.read("questions.json", [])
        asked[0]["pressed"]["at"] = now() - 2000
        self.s.write("questions.json", asked)
        self.s.looks_anew()
        self.assertEqual(self.s.current()["id"], "Q1")  # it is back
        self.s.shut("Q1")
        self.s.ask("Which 2?", ["A"])
        screen(self.s, 78)
        asked = self.s.read("questions.json", [])
        asked[0].update(open=False, answer="A", answered_at=now())
        self.s.write("questions.json", asked)
        screen(self.s, 78)
        self.assertIsNone(self.s.current())

    def far(self, opened=()):
        """The questions that stand in the list, and whether it can be folded or unfolded."""
        seen = text(screen(self.s, 78, opened))
        return [n for n in range(1, 13) if f"Which {n}?" in seen], "▾ fewer" in seen, "more" in seen

    def test_one_that_closes_far_down_stays_in_sight(self):
        for n in range(1, 13):
            self.s.ask(f"Which {n}?", ["A"])
        self.s.turn_to("Q10")  # Q1 is open too
        self.s.shut("Q10")
        ten = (list(range(1, 11)), False, True)
        self.assertEqual(self.far(), ten)
        self.s.shut("Q1")  # nearer: what stood there may go now
        self.s.turn_to("Q10")
        self.s.shut("Q10")
        asked = self.s.read("questions.json", [])
        asked[9].update(open=False, answer="A", answered_at=now())
        self.s.write("questions.json", asked)
        self.assertEqual(self.far(), ten)  # it ends elsewhere: no row goes by itself
        asked[0].update(open=False, answer="A", answered_at=now())
        self.s.write("questions.json", asked)
        self.assertEqual(self.far(), ten)
        for n in (0, 9):  # a while later their lines are gone
            asked[n].update(answered_at=now() - 700)
        self.s.write("questions.json", asked)
        self.assertEqual(self.far(), (list(range(2, 10)), False, True))

    def test_every_open_one_is_in_sight_and_fewer_folds_the_list_after_a_close(self):
        for n in range(1, 13):
            self.s.ask(f"Which {n}?", ["A"])
        self.s.turn_to("Q10")
        self.s.turn_to("Q2")
        self.assertEqual(self.far()[0], list(range(1, 11)))
        for q in ("Q1", "Q2", "Q10"):
            self.s.shut(q)
        self.s.turn_to("Q12")
        self.s.shut("Q12")
        self.assertEqual(self.far(["asked"]), (list(range(1, 13)), True, False))
        self.assertEqual(self.far(), (list(range(1, 13)), True, False))  # folded, the last one still stands there: that can go too
        self.assertEqual([r["press"] for r in screen(self.s, 78) if "fewer" in text([r])], [{"open": "fewer"}])
        subprocess.run([sys.executable, "-I", os.path.join(HERE, "..", "plugin", "bin", "asks"), "fewer"], env={**os.environ, "ASKS_DIR": self.tmp.name}, check=True)
        self.assertEqual(self.far(), (list(range(1, 9)), False, True))

    def test_closing_one_leaves_the_others_open_and_one_that_ended_goes(self):
        for n in (1, 2, 3):
            self.s.ask(f"Which {n}?", ["A", "B"])
        self.s.turn_to("Q2")
        self.s.shut("Q3")  # it isn't open
        self.assertEqual((self.s.current()["id"], self.s.placed()["also"]), ("Q2", ["Q1"]))
        self.s.shut("Q2")
        self.assertEqual((self.s.current()["id"], self.s.placed()["also"]), ("Q1", []))
        asked = self.s.read("questions.json", [])
        asked[0].update(open=False, settled="x", answered_at=now())
        self.s.write("questions.json", asked)
        self.assertEqual([r["shut"] for r in screen(self.s, 78) if "shut" in r], ["Q1"])
        self.s.shut("Q1")
        self.assertNotIn("Which 1?", text(screen(self.s, 78)))
        self.assertEqual(self.s.current()["id"], "Q3")

    def test_a_question_stands_there_as_it_was_written(self):
        said = ("Almost there: one wrong setting. \"Denver\" arrives as \"Dnv\".\n\nOpen the rule and set these three fields:\n1. Method: Remove\n"
                "2. Data Type: Anything (it seems to be on \"Regex matches\" now; the pattern field then disappears)\n3. Source, only this text: $user.geo.**\nThen Save Rule.\n\n\nDone?")
        why = "It stays on the launch list, and the city stays half readable until you have changed it there."
        self.s.ask(said, ["Changed it", "Not now"], who="rule", key="c:toolu_1:0", more={"told": [{"label": "Changed it", "description": ""}, {"label": "Not now", "description": why}]})
        for columns in (24, 34, 70, 100):
            seen = screen(self.s, columns)
            rows = text(seen).split("\n")
            self.assertTrue(all(width(r) <= columns for r in rows), rows)
            whole = " ".join(text(seen).split()).replace(" 0m ", " ")  # its age stands beside the first row
            for words in (*said.split("\n"), why):
                self.assertIn(" ".join(words.split()), whole)
            for words in ("1. Method:", "2. Data", "3. Source", "Then Save", "Done?"):
                self.assertTrue(any(r.startswith("    " + words) for r in rows), (words, rows))
            self.assertEqual([x["t"] for r in seen for x in r["p"] if x.get("b") and x["t"].startswith(("Almost", "Done", "1."))], ["Done?"])
        rows = text(screen(self.s, 70)).split("\n")
        self.assertEqual(rows[rows.index("    Done?") - 1], "")
        self.assertTrue(rows[next(n for n, r in enumerate(rows) if "2. Data" in r) + 1].startswith("       now; "))
        self.assertEqual([r.get("press") for r in screen(self.s, 70) if "launch list" in text([r])], [None])

    def test_a_question_taller_than_the_pane_opens_with_its_start_and_what_it_asks(self):
        text_of = "It is ready.\n\n" + "\n".join(f"{n}. Point {n}" for n in range(1, 31)) + "\n\nSend it?"
        self.s.ask(text_of, ["Yes", "No"])
        self.assertIn("30. Point 30", text(screen(self.s, 70, rows=60)))
        seen = screen(self.s, 70, rows=30)
        self.assertNotIn("Point 30", text(seen))
        for words in ("It is ready.", "▸ Show all of it (30 more lines)", "Send it?"):
            self.assertIn(words, text(seen))
        asked = self.s.read("questions.json", [])
        asked[0].update(pick=1, why="a reason that comes later " * 5)
        self.s.write("questions.json", asked)
        self.assertEqual(sum("Show all" in text([r]) for r in screen(self.s, 70, rows=40)), 0)  # what comes in later folds nothing
        self.assertEqual([r["press"]["open"] for r in seen if "Show all" in text([r])], ["whole:Q1"])
        seen = text(screen(self.s, 70, ["whole:Q1"], rows=30))
        self.assertIn("▾ Show less", seen)
        self.assertEqual(seen.count("Point "), 30)
        self.assertEqual(seen.count("Send it?"), 1)

    def test_one_without_an_empty_line_folds_too_and_one_that_ended_keeps_its_words(self):
        self.s.ask("\n".join(f"Line {n}" for n in range(1, 31)) + "\nGo?", ["Yes", "No"])
        seen = text(screen(self.s, 70, rows=20))
        for words in ("Line 6", "Show all of it (24 more lines)", "Go?"):
            self.assertIn(words, seen)
        self.assertNotIn("Line 7", seen)
        self.s.ask("It is ready. Merge it now?", ["Yes"], who="cart")
        self.s.turn_to("Q2")
        asked = self.s.read("questions.json", [])
        asked[1].update(open=False, settled="x", answered_at=now())
        self.s.write("questions.json", asked)
        self.assertRegex(text(screen(self.s, 70)), r"– It is ready\. Merge it now\?\n")

    def test_what_comes_later_moves_no_choice(self):
        self.s.ask("Which?", ["A", "B"], who="cart", key="c:toolu_1:0", more={"about_it": {"wrote": "x", "items": []}})
        at = lambda: [n for n, r in enumerate(screen(self.s, 70)) if (r.get("press") or {}).get("answer")]  # noqa: E731
        was, asked = at(), self.s.read("questions.json", [])
        asked[0].update(pick=2, why="you said so before", page={"path": "/x/index.html", "pictures": 0})
        self.s.write("questions.json", asked)
        self.assertEqual(at(), was)

    def test_down_is_said(self):
        self.s.write("beat.json", {"at": now() - 400})
        self.assertIn("not watching", text(screen(self.s, 49)))
        self.s.write("beat.json", {"at": now()})
        self.s.write("waiting.json", {"beat": now() - 1000})
        self.assertIn("assistant down", text(screen(self.s, 49)))

    def test_empty_and_broken(self):
        self.assertIn("Nothing here yet", text(screen(self.s, 78)))
        with open(self.s.path("list.json"), "w") as f:
            f.write("{")
        self.assertIn("can't be read", text(screen(self.s, 78)))

    def test_setup(self):
        page = {"stages": COMPLEX, "wrong": ["ios: needs a sign-in"], "sessions": {"take": ["a", "b"], "leave": ["c"]},
                "found": [{"words": "x " * 60, "who": "a"}] * 10, "looks": ["errors hourly"], "questions": ["Is land yours for all?", {"text": "Who releases?", "options": ["You", "The assistant"], "pick": 2, "why": "you said so"}], "approved": False}
        self.s.change("proposed", lambda d: d.update(setup=page) or [])
        for columns in (24, 49, 78):
            lines = screen(self.s, columns)
            self.assertEqual(lines[-1]["press"], {"submit": "approve"})
            self.assertNotIn("can't be read", text(lines))
            if columns > 40:
                self.assertTrue(all(width("".join(x["t"] for x in r["p"])) <= columns for r in lines), text(lines))
        self.assertIn("✦ The assistant", text(lines))
        self.assertIn("approving takes the ✦ answers", text(lines))
        self.s.change("proposed", lambda d: d.update(setup={**page, "stages": [
            {"name": "Asked", "group": "waiting"}, {"name": "Merged", "group": "done", "kinds": ["docs"]},
            {"name": "You look", "group": "yours", "kinds": ["app"]}, {"name": "Out", "group": "done", "kinds": ["app"]}]}) or [])
        self.assertIn("  docs  Merged\n  app   You look* → Out\n", text(screen(self.s, 78)))


if __name__ == "__main__":
    unittest.main()
