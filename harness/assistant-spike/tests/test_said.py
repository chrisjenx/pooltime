"""What a session said before it asked: it stands on the page of its question, whole, whatever happens to that page later."""
import json, os, re, subprocess, sys, tempfile, unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path[:0] = [os.path.join(HERE, "..", "plugin", "lib")]
import board, collect, fleet, look  # noqa: E402
from pane import screen  # noqa: E402
from store import Store, now  # noqa: E402

ANSWERS = "Ten answers to customers, word for word:\n\n" + "\n\n".join(f"**{n}. Order {n}.** \"Where is my bread?\"\n> Sorry, order {n} is late. {'It is on its way to you. ' * 12}" for n in range(1, 11)).strip()


def text(lines):
    return "\n".join("".join(x["t"] for x in row["p"]) for row in lines)


def owner(words, at="2026-01-02T10:00:00Z"):
    return {"type": "user", "uuid": words, "origin": {"kind": "human"}, "timestamp": at, "message": {"content": words}}


def says(words, at="2026-01-02T10:01:00Z", **more):
    return {"type": "assistant", "timestamp": at, "message": {"content": [{"type": "text", "text": words}]}, **more}


def works():
    return [{"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "r", "name": "Bash", "input": {"command": "ls"}}]}},
            {"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "r", "content": "bread"}]}}]


def asks(text="Is the tone right?", key="t1"):
    return {"type": "assistant", "message": {"content": [{"type": "tool_use", "id": key, "name": "AskUserQuestion", "input": {"questions": [{"question": text, "options": [{"label": "Yes"}, {"label": "Shorter"}]}]}}]}}


def answers(text="Is the tone right?", key="t1"):
    return {"type": "user", "timestamp": "2026-01-02T10:05:00Z", "toolUseResult": {"answers": {text: "Yes"}}, "message": {"content": [{"type": "tool_result", "tool_use_id": key, "content": "Yes"}]}}


class Said(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.home, self.repo = os.path.join(self.tmp.name, "home"), os.path.join(self.tmp.name, "repo")
        subprocess.run(["git", "init", "-q", self.repo], check=True)
        subprocess.run(["git", "-C", self.repo, "remote", "add", "origin", "https://github.com/o/shop.git"], check=True)
        os.makedirs(f"{self.home}/jobs/j1"), os.makedirs(f"{self.home}/projects/p")
        self.s = Store(self.tmp.name)
        self.s.write("settings.json", {"assistant": "x", "project": "o/shop", "machines": ["."], "only": True, "profile": self.home, "since": "", "repo": self.repo, "on": True})
        self.state()

    def state(self, **more):
        with open(f"{self.home}/jobs/j1/state.json", "w") as f:
            json.dump({"sessionId": "s1", "name": "cart", "cwd": self.repo, "state": "blocked", "tempo": "blocked", **more}, f)

    def file(self, name, data=b"PNG"):
        path = f"{self.repo}/{name}"
        with open(path, "wb") as f:
            f.write(data)
        return path

    def look(self, *rows):
        with open(f"{self.home}/projects/p/s1.jsonl", "w") as f:
            f.write("".join(json.dumps(r) + "\n" for r in rows))
        c = collect.Collector(self.s)
        c.took(c.look())
        told = collect.queue.Queue()
        collect.make_pages(self.s, told)
        self.assertTrue(told.empty(), told.empty() or told.get())
        return (self.s.read("questions.json", []) or [None])[0]

    def q(self, n=0):
        return self.s.read("questions.json", [])[n]

    def page(self, q=None):
        with open((q or self.q())["page"]["path"], encoding="utf-8") as f:
            return f.read()

    def asks(self, *args):
        done = subprocess.run([os.path.join(HERE, "..", "plugin", "bin", "asks"), *args], env={**os.environ, "ASKS_DIR": self.tmp.name}, capture_output=True, text=True)
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout

    def test_what_it_said_stays_when_the_assistant_adds_a_link(self):
        self.look(owner("show me ten"), says(ANSWERS), asks())
        self.assertIn("Order 10.", self.page())
        with open(self.s.path("none.json"), "w") as f:
            f.write("[]")
        for given in ([self.s.path("none.json")], []):
            self.asks("show-with", "Q1", *given, "--links", "https://github.com/o/shop/issues/7")
            page = self.page()
            for words in ("Order 1.", "Order 10.", "issues/7"):
                self.assertIn(words, page)
        self.assertLess(page.index("Order 10."), page.index("Is the tone right?"))

    def test_all_since_the_owners_last_word_and_not_only_the_last_line(self):
        page = self.page(self.look(owner("hello"), says("An old story."), owner("show me ten"), says("I look at the orders."), *works(), says(ANSWERS), *works(),
                                   {"type": "user", "uuid": "p", "origin": {"kind": "peer"}, "message": {"content": "how far are you?"}}, says("Aside."),
                                   says("No response requested.", isApiErrorMessage=True), says("In a subagent.", isSidechain=True), says("I ask now."), asks()))
        at = [page.index(x) for x in ("I look at the orders.", "Order 1.", "Order 10.", "Aside.", "I ask now.", "Is the tone right?")]
        self.assertEqual(at, sorted(at))
        for words in ("An old story.", "No response requested.", "In a subagent."):
            self.assertNotIn(words, page)

    def test_an_answer_in_a_dialog_is_the_owners_word_too_and_a_closed_dialog_is_not(self):
        shut = {"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t0", "is_error": True, "content": "closed"}]}}
        page = self.page(self.look(owner("go"), says("Before the first."), asks("First?", "t1"), answers("First?", "t1"), says("After the first."), asks("Second?", "t0"), shut, says("Once more."), asks("Third?", "t2")))
        self.assertNotIn("Before the first.", page)
        self.assertLess(page.index("After the first."), page.index("Once more."))

    def test_it_is_found_behind_a_long_stretch_of_work_and_a_conversation_cut_down(self):
        noise = {"type": "x", "pad": "." * 50_000}
        page = self.page(self.look(owner("show me ten"), says(ANSWERS), *[noise] * 30, {"type": "user", "isCompactSummary": True, "message": {"content": "This session is being continued"}}, says("I ask now."), asks()))
        self.assertIn("Order 1.", page)

    def test_a_long_story_is_folded_and_a_very_long_one_begins_later(self):
        page = self.page(self.look(owner("go"), *(says(f"Step {n}. {'word ' * 100}") for n in range(60)), says(ANSWERS), asks()))
        fold = re.search(r"<details.*?</details>", page, re.S).group()
        self.assertIn("Step 0.", fold)
        self.assertNotIn("Order 1.", fold)
        self.assertIn("Order 1.", page)
        self.state()
        self.look(owner("go"), *(says(f"Step {n}. {'word ' * 100}") for n in range(300)), says(ANSWERS), asks("Is it right now?", key="t2"))
        page = self.page(self.q(-1))
        self.assertNotIn("Step 0.", page)
        self.assertIn("Order 1.", page)
        self.assertRegex(page, r"\d+ earlier messages")

    def test_pictures_and_files_it_named_come_along(self):
        picture, notes = self.file("bread.png"), self.file("prices.md", b"| Bread | Price |\n|---|---|\n| Rye | 4 |\n")
        self.look(owner("go"), says(f"The [new bread]({picture}) and the [prices]({notes}), [secret]({self.repo}/.env)."), *works(), says("I ask now."), asks())
        q = self.q()
        self.assertEqual((q["page"]["pictures"], [x["path"] for x in q["page"]["items"]]), (1, [picture]))
        self.assertIn("<td>Rye</td>", self.page())
        self.assertNotIn(".env", self.page())
        with open(self.s.path("more.json"), "w") as f:
            json.dump([{"session": "cart", "path": self.file("other.png"), "caption": "Other"}], f)
        with open(self.s.path("text.json"), "w") as f:
            json.dump([{"session": "cart", "path": notes, "caption": "Prices"}], f)
        self.asks("show-with", "Q1", self.s.path("text.json"))
        self.assertIn("<td>Rye</td>", self.page())
        self.assertNotIn(".md>", self.page())
        self.asks("show-with", "Q1", self.s.path("more.json"))
        os.remove(picture), os.remove(notes)  # they were fetched while they were there
        self.asks("show-with", "Q1", self.s.path("more.json"))
        self.assertEqual(self.q()["page"]["pictures"], 2)
        self.asks("show-with", "Q1", "--links", "https://github.com/o/shop/issues/7")
        self.assertEqual(self.q()["page"]["pictures"], 2)
        self.asks("show-with", "Q1", "--links", "https://github.com/o/shop/issues/8")
        page = self.page()
        self.assertNotIn("ot here", page)
        for words in ("<td>Rye</td>", "issues/7", "issues/8"):
            self.assertIn(words, page)
        self.s.write("collect.json", {"seen": {}, "said": {}})
        fleet.rename(self.s, self.s.read("collect.json", {}), {".": "oven"})
        q = self.q()
        self.assertEqual({x["machine"] for part in ("about_it", "gave", "page") for kind in ("items", "files") for x in q[part].get(kind, [])}, {"oven"})

    def test_a_question_that_waits_already_gets_its_text(self):
        rows = [owner("show me ten"), says(ANSWERS), asks()]
        self.look(*rows)
        old = self.q()
        old.pop("gave", None)
        old["about_it"] = {"wrote": ANSWERS[-3000:], "items": []}
        folder = os.path.dirname(old["page"]["path"])
        old["page"] = {"path": old["page"]["path"], "pictures": 0, "shown": [], "items": [], "links": ["https://github.com/o/shop/issues/7"], "at": now()}
        with open(f"{folder}/index.html", "w") as f:
            f.write("Is the tone right?")
        self.s.write("questions.json", [old])
        self.look(*rows)
        page = self.page()
        for words in ("Order 1.", "Order 10.", "issues/7"):
            self.assertIn(words, page)
        with mock.patch.object(look, "attach") as made:
            self.look(*rows)
        made.assert_not_called()
        old["about_it"] = {"wrote": "From before their last word.", "items": []}
        self.s.write("questions.json", [{**old, "page": {**old["page"], "links": []}}])
        self.look(rows[1], owner("ask me"), asks())
        self.assertFalse(self.q()["page"])

    def test_the_pictures_chosen_for_a_waiting_question_stay_those(self):
        pictures = [self.file(f"{n}.png") for n in range(4)]
        rows = [owner("go"), says(" ".join(f"[Shelf {n}]({p})" for n, p in enumerate(pictures))), *works(), says("I ask now."), asks()]
        for chosen, now_there in ((pictures[:2], 4), (pictures, 4), ([self.file("better.png")], 5)):
            self.s.write("questions.json", [])
            self.look(*rows)
            old = self.q()
            item = lambda p: {"session": "cart", "machine": ".", "path": p, "caption": "Chosen"}  # noqa: E731
            del old["gave"]
            old.update(about_it={"wrote": "I ask now.", "items": [item(p) for p in pictures]}, page={"path": old["page"]["path"], "pictures": len(chosen), "items": [item(p) for p in chosen], "links": []})
            self.s.write("questions.json", [old])
            self.look(*rows)
            self.assertEqual([x["path"] for x in self.q()["page"]["items"]][:len(chosen)], chosen)
            self.assertEqual(self.q()["page"]["pictures"], now_there)  # the others stand where its words name them

    def test_with_nothing_said_there_is_no_link_to_read_it(self):
        q = self.look(owner("ask me"), asks())
        words = lambda: text(screen(self.s, 70))  # noqa: E731
        self.assertFalse(q.get("page"))
        self.assertNotIn("what was said", words())
        self.assertNotIn("What was said", words())
        self.asks("show-with", "Q1", "--links", "https://github.com/o/shop/issues/7")
        self.assertNotIn("what was said", words())
        self.assertIn("Open its link", words())
        self.look(owner("ask me"), says("Here is why."), asks())
        self.assertIn("Read what was said", words())
        self.assertIn("issues/7", self.page())

    def test_a_question_the_assistant_asks_for_a_session_has_its_words(self):
        self.state(needs="which bread to bake")
        self.look(owner("go"), says("Rye or wheat: rye is cheaper."))
        self.assertEqual(self.s.read("questions.json", []), [])
        self.asks("question", "Which bread?", "--from", "cart", "--options", "Rye|Wheat", "--kind", "bread", "--nothing-to-see", "words only")
        self.look(owner("go"), says("Rye or wheat: rye is cheaper."))
        self.assertIn("rye is cheaper", self.page())
        self.look(owner("go"), says("Rye or wheat: rye is cheaper."), says("Wheat takes longer."))
        self.assertIn("longer", self.page())
        self.look(owner("go"), says("Rye or wheat: rye is cheaper."), says("Wheat takes longer."), owner("and the ovens?"), says("Oven A is hotter."))
        self.assertIn("rye is cheaper", self.page())
        self.assertNotIn("Oven A", self.page())

    def test_odd_rows_lose_nothing_else(self):
        odd = [{"type": "assistant", "message": {"content": content}} for content in ([{"type": "text", "text": None}, "x", None], [{"type": "tool_use", "name": "AskUserQuestion", "id": "o", "input": {"questions": None}}], "text")]
        odd += [{"type": "assistant", "message": "text"}, ["assistant", "text"], {"type": "user", "toolUseResult": {"answers": {"a": "b"}}, "message": {"content": [{"type": "tool_result", "tool_use_id": "o"}]}}]
        twice = says("Twice.", uuid="u")
        page = self.page(self.look(*odd, *[{"type": "x", "pad": "." * 50_000}] * 12, owner("go"), twice, twice, says("Here \ud800 it is."), asks()))
        self.assertEqual(page.count("Twice."), 1)
        self.assertIn("it is.", page)

    def test_what_comes_while_a_page_is_made_is_on_it(self):
        self.look(owner("go"), says("Here it is."), asks())
        real, link = look.page, "https://github.com/o/shop/issues/7"

        def slow(store, q, new):
            with mock.patch.object(look, "page", real):
                if not q["gave"]["links"]:
                    look.attach(store, "Q1", links=[link])  # the assistant's, in between
            return real(store, q, new)
        with mock.patch.object(look, "page", slow):
            look.attach(self.s, "Q1")
        self.assertIn(link, self.page())
        self.assertEqual(os.listdir(os.path.join(self.repo, ".scratch", "show")), ["Q1"])

    def test_the_phone_gets_it_too_and_loses_the_oldest_first(self):
        self.look(owner("go"), says("The first."), *works(), says(ANSWERS), asks())
        detail = board.question(self.q(), None)["detail"]
        self.assertTrue(detail.startswith("The first.") and detail.endswith(ANSWERS), detail[:80])
        made = {"questions": [{"from": {"name": "cart"}, "detail": f"{'old ' * 20_000}newest {n}"} for n in range(5)] + [{"from": None, "detail": "In Terminal" + "x" * 90_000}]}
        cut = json.loads(board.fit(made))["questions"]
        self.assertTrue(all(q["detail"].startswith("…") and q["detail"].endswith(f"newest {n}") for n, q in enumerate(cut[:5])))
        self.assertTrue(cut[5]["detail"].startswith("In Terminal"))


if __name__ == "__main__":
    unittest.main()
