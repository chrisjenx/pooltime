import json, os, sys, tempfile, time, unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "plugin", "lib"))
import board  # noqa: E402
from store import Store  # noqa: E402


class Board(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.s = Store(tmp.name + "/shop")
        self.job = tmp.name + "/profile/jobs/abcd1234"
        os.makedirs(self.job)
        self.s.write("settings.json", {"on": True, "title": "Shop", "profile": tmp.name + "/profile", "job": "abcd1234", "answers": True})
        self.s.write("sessions.json", {"sessions": [{"id": "one", "name": "Shop: cards"}, {"id": "me", "name": "Shop: Assistant"}]})
        self.s.write("collect.json", {"me": {"id": "me", "job": "abcd1234"}})

    def file(self):
        with open(self.job + "/tmp/board.json", encoding="utf-8") as f:
            return json.load(f)

    def test_a_question_is_there_as_soon_as_it_is_asked_and_gone_when_answered(self):
        self.s.ask("Which one?", ["A", "B"], pick=2, why="Smaller.")
        got = self.file()
        q = got["questions"][0]
        self.assertEqual((got["v"], got["title"], q["id"], q["state"], q["prepared"], q["own_words"]), (1, "Shop", "Q1", "open", True, "Q1: "))
        self.assertEqual([(o["label"], o["send"], o["pick"]) for o in q["options"]], [("A", "Q1: 1", False), ("B", "Q1: 2", True)])
        self.s.press("Q1: 2")
        self.assertEqual([(q["state"], q["answer"]) for q in self.file()["questions"]], [("kept", "B")])
        self.s.answered("Q1", "B")
        self.assertEqual(self.file()["questions"], [])

    def test_a_list_nobody_looks_after_goes_stale(self):
        self.s.ask("Which one?", ["A", "B"])
        path, me, t = self.job + "/tmp/board.json", {"id": "me", "job": "abcd1234"}, time.time()
        for state, beat, fresh in ((dict(state="working", at=t), t - 900, True), (dict(state="blocked", at=t), t - 10, True), (dict(state="working", at=t), t - 2000, False),
                                   (dict(state="blocked", at=t), t - 400, False), (dict(state="failed", at=t), t, False), (dict(state="working", at=t - 400), t, False)):
            self.s.write("collect.json", {"me": {**me, **state}})
            self.s.write("waiting.json", {"beat": beat})
            os.utime(path, (1, 1))
            board.publish(self.s)
            self.assertEqual(os.path.getmtime(path) > 1, fresh, (state, beat - t))

    def test_it_covers_exactly_the_waits_on_the_list(self):
        self.s.ask("Colour?", ["Red"], who="Shop: cards", key="one:toolu_1:0")
        self.s.ask("Size?", ["S"], who="Shop: cards", key="one:toolu_1:1")
        self.s.ask("May I push: now?", who="Shop: cards", key="one:needs:May I push: now?")
        self.s.ask("Mine?", ["Yes"])
        got = self.file()
        self.assertEqual(got["covers"], [{"session": "one", "dialog": "toolu_1"}, {"session": "one", "needs": "May I push: now?"}])
        self.assertEqual(got["manages"], ["one"])
        self.assertEqual([q["prepared"] for q in got["questions"]], [False, False, False, True])

    def test_a_flag_raised_with_the_question_is_covered_and_another_is_not(self):
        flag = {"what": "Say yes here to push", "fresh": True}
        self.s.write("sessions.json", {"sessions": [{"id": "one", "flag": flag}, {"id": "two", "flag": {"what": "Plug in your phone", "fresh": True}}]})
        self.s.ask("May I push?", who="Shop: cards", key="one:needs:May I push?")
        self.assertEqual(self.file()["covers"], [{"session": "one", "needs": "May I push?"}, {"session": "one", "flag": "Say yes here to push"}])
        self.s.write("sessions.json", {"sessions": [{"id": "one", "flag": {**flag, "fresh": False}}]})
        self.assertEqual(board.board(self.s)["covers"], [{"session": "one", "needs": "May I push?"}])

    def test_what_did_not_arrive_goes_the_long_way(self):
        q, _ = self.s.ask("Colour?", ["Red"], who="Shop: cards", key="one:toolu_1:0")
        self.s.hold(q, "Red")
        self.assertIn("fleet_answer", self.s.hand_over(q))
        self.assertEqual(self.file()["covers"], [{"session": "one", "dialog": "toolu_1"}])  # on its way
        asked = self.s.read("questions.json", [])
        asked[0]["answered_at"] -= 1000
        self.s.write("questions.json", asked)
        self.assertEqual(self.file()["covers"], [])
        again, new = self.s.ask("Colour?", ["Red"], who="Shop: cards", key="one:toolu_1:0")
        self.assertEqual((new, [q["held"] for q in self.s.held()]), (False, ["Red"]))  # they said it once: not asked twice
        self.assertEqual(self.file()["covers"], [{"session": "one", "dialog": "toolu_1"}])
        self.assertIn("fleet_stop", self.s.hand_over(again))  # the long way
        self.assertIsNone(self.s.hand_over(again))  # not over and over

    def test_an_answer_that_was_never_sent_goes_the_same_way_once_more_while_the_dialog_takes_it(self):
        key, late = "one:toolu_1:0", lambda: self.s.write("questions.json", [{**q, "answered_at": q["answered_at"] and q["answered_at"] - 1000} for q in self.s.read("questions.json", [])])
        q, _ = self.s.ask("Colour?", ["Red"], who="Shop: cards", key=key, more={"stuck": False})
        self.s.hold(q, "Red")
        self.assertIn("fleet_answer", self.s.hand_over(q))
        self.s.sent("toolu_1")
        late()
        again, new = self.s.ask("Colour?", ["Red"], who="Shop: cards", key=key, more={"stuck": False})
        told = self.s.hand_over(again)
        self.assertEqual((new, "fleet_answer" in told, "fleet_stop" in told, '"picked": ["Red"]' in told), (False, True, False, True))
        self.s.sent("toolu_1")
        late()
        last, _ = self.s.ask("Colour?", ["Red"], who="Shop: cards", key=key, more={"stuck": False})
        self.assertIn("fleet_stop", self.s.hand_over(last))  # twice is enough: now the long way

    def test_it_is_only_touched_while_nothing_changes(self):
        self.s.ask("Which one?", ["A"])
        path, had = self.job + "/tmp/board.json", self.file()
        os.utime(path, (1, 1))
        board.publish(self.s)
        self.assertEqual(self.file(), had)
        self.assertGreater(os.path.getmtime(path), time.time() - 60)

    def test_long_texts_are_cut_and_no_question_is(self):
        for n in range(40):
            self.s.ask(f"Which {n}?", ["A"], detail="ü" * 20000)
        got = self.file()
        self.assertEqual(len(got["questions"]), 40)
        self.assertLess(os.path.getsize(self.job + "/tmp/board.json"), 256 << 10)

    def test_nothing_is_written_without_a_job_folder(self):
        self.s.write("settings.json", {**self.s.settings(), "job": "ffff0000"})
        self.s.ask("Which one?", ["A"])
        self.assertFalse(os.path.exists(self.job + "/tmp"))


if __name__ == "__main__":
    unittest.main()
