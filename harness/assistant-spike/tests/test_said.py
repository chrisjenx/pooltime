"""What of all a session said before it asked stands on the page of its question: the message written for it, whole, and not its notes on its work."""
import json, os, re, subprocess, sys, tempfile, unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path[:0] = [os.path.join(HERE, "..", "plugin", "lib")]
import belongs, board, collect, fleet, look  # noqa: E402
from pane import screen  # noqa: E402
from store import Store, now  # noqa: E402

ANSWERS = "Ten answers to customers, word for word:\n\n" + "\n\n".join(f"**{n}. Order {n}.** \"Where is my bread?\"\n> Sorry, order {n} is late. {'It is on its way to you. ' * 12}" for n in range(1, 11)).strip()


NOTES = [f"The oven test {n} fails on the old code, as it should. I fix the {thing} and run it again." for n, thing in enumerate(("timer", "door", "lamp", "fan", "tray") * 3)]
PRICES = ("Here is what changes on the price list:\n\n| Bread | Now | New |\n|---|---|---|\n| Rye loaf | 4.00 | 4.50 |\n| Wheat loaf | 3.00 | 3.20 |\n\n"
          "Flour went up by a tenth in autumn, and the rye loaf has made a loss since. Two other bakeries in the street ask 4.80 for theirs.")
ASK_PRICES = "May the rye loaf cost 4.50 and the wheat loaf 3.20 from Monday on, as flour went up?"
REPORT = ("The new oven software is in review and nothing is live yet.\n\n- **Timer:** fixed and tested.\n- **Door sensor:** two tests still fail, and I look at them next.\n"
          "- **Lamp:** waits for a part.\n\nWhen the review is through I merge it, watch one night of baking and clean up my branches. " + "There is nothing for you to do. " * 6)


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


def update(words, of="m9", **more):
    """What Claude Code keeps of a text that was written just before a tool or a dialog: a summary, in a row of thinking, and the thinking itself is empty."""
    row = lambda text: {"type": "assistant", "timestamp": "2026-01-02T10:04:00Z", "thinkingDisplay": "updates", "message": {"id": of, "stop_reason": "tool_use", "content": [{"type": "thinking", "thinking": text, "signature": "x"}]}, **more}  # noqa: E731
    return [row(""), row(words + "\n\n")]


def asks_in(of, *args):
    row = asks(*args)
    return {**row, "message": {**row["message"], "id": of, "stop_reason": "tool_use"}}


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

    def file(self, name, data=None):
        path = f"{self.repo}/{name}"
        with open(path, "wb") as f:
            f.write(data or name.encode())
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

    LOST = "The rye loaf goes to 4.50 and the wheat loaf to 3.20 from Monday, as flour went up. Both drawn price lists are linked here."
    POINTS = "May the rye loaf cost 4.50, as on the price lists linked in the message above?"

    def test_of_a_message_right_before_the_dialog_the_summary_that_is_left_stands_on_the_page(self):
        before = [x for m in NOTES for x in (says(m), *works())]
        for text_, there in ((self.POINTS, True), (ASK_PRICES, True), ("Shall the shop close on Sunday in summer, when most people who buy from us are away at the lake?", False)):
            self.s.write("questions.json", [])
            q = self.look(owner("raise the prices"), *before, *update("The timer test fails as it should.", of="m8"), *works(), *update(self.LOST), asks_in("m9", text_))
            self.assertEqual(board.question(q, None)["detail"], self.LOST if there else "")
            said = self.asks("said", "Q1").splitlines()
            self.assertEqual((said[-1].startswith("ON THE PAGE "), "ONLY A SUMMARY IS LEFT" in said[-1], "ONLY" in said[0]), (there, True, False))
            if there:
                top = self.page().split("<details", 1)[0]
                self.assertLess(top.index("Only this summary of its message is left"), top.index("Both drawn price lists"))
                self.assertNotIn("The timer test", top)

    def test_a_whole_message_goes_before_a_summary_and_is_chosen_as_without_one(self):
        # The first is just close enough for the last message before a dialog, and only for that.
        near = "May rye bread cost more from Monday on, as flour went up, and shall I tell people who order by phone or by mail?"
        for ask in (near, ASK_PRICES, "Is it right?"):
            for left in ([], update("I ask about bread, rye, flour and Monday now.")):
                self.s.write("questions.json", [])
                q = self.look(owner("raise the prices"), says(PRICES), *left, asks_in("m9", ask))
                self.assertEqual([m["text"] for m in look.belonging(q)], [PRICES], (ask, left))

    def test_thinking_and_an_update_before_another_tool_are_not_the_message_before_the_dialog(self):
        beside = works()[0]  # two tools in one message, and the note is for the first
        beside["message"]["id"] = "m9"
        for rows_ in ([*update(self.LOST, of="m8"), *works()], [*update(self.LOST), beside], update(self.LOST, thinkingDisplay="summarized"), update(self.LOST, isSidechain=True)):
            self.s.write("questions.json", [])
            self.assertEqual(look.belonging(self.look(owner("go"), *rows_, asks_in("m9", self.POINTS))), [])

    def news(self):
        return "\n".join(e["text"] for e in self.s.lines("events.jsonl"))

    def test_the_assistant_hears_that_the_links_before_a_question_are_lost(self):
        picture = self.file("list.png")
        opened = {"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "r", "name": "Read", "input": {"file_path": picture}}]}}
        q = self.look(owner("go"), opened, *update(self.LOST), asks_in("m9", self.POINTS))
        self.assertIn("ONLY A SUMMARY", self.news())
        self.assertEqual([x["caption"] for x in q["about_it"]["items"]], ["list (it looked at this before it asked)"])
        self.s.write("questions.json", []), os.unlink(self.s.path("events.jsonl"))
        self.look(owner("go"), *update("I ask about the day now."), asks_in("m9", "May we open at nine?", "t2"))
        self.assertNotIn("SUMMARY", self.news())

    def test_pictures_linked_in_the_question_itself_come_along(self):
        picture = self.file("list.png")
        q = self.look(owner("go"), *update(self.LOST), asks_in("m9", f"Print [the new list]({picture})?"))
        self.assertEqual([(x["path"], x["caption"]) for x in q["page"]["items"]], [(picture, "the new list")])
        self.assertNotIn("SUMMARY", self.news())

    def sessions(self, *args):
        done = subprocess.run([os.path.join(HERE, "..", "plugin", "bin", "sessions"), *args], env={**os.environ, "ASKS_DIR": self.tmp.name}, capture_output=True, text=True)
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout

    def test_pictures_it_drew_are_listed_before_a_heap_it_downloaded(self):
        for n in range(300):
            self.scratch(f"photos/small/{n:04}.jpg", 5000 + n)
        self.scratch("photos/small/drawn-by-name.jpg", 10)
        for n, name in enumerate(("look/list.png", "look/forgotten.png", "pics/page.png", "pics/linked.png")):
            self.scratch(name, 100 + n)
        runs = {"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "r", "name": "Bash", "input": {"command": "cd .scratch && draw --out=look/list.png && cp x.png pics/page.png"}}]}}
        told = {"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "r", "content": "made drawn-by-name.jpg 0001.jpg"}]}}
        self.look(owner("go"), runs, told, *update(self.LOST), asks_in("m9", self.POINTS))
        out = self.sessions("pictures", "cart")
        files = re.findall(r"^   \d.*?\.scratch/(\S+)", out, re.M)
        self.assertEqual((set(files[:2]), files[2:6], len(files)), ({"look/list.png", "pics/page.png"}, ["pics/linked.png", "look/forgotten.png", "photos/small/0001.jpg", "photos/small/drawn-by-name.jpg"], 25))
        for words in ("only a summary", "280 more", '--from 25', "photos/small (301)"):
            self.assertIn(words, out)
        self.assertEqual(re.findall(r"\.scratch/(\S+)", self.sessions("pictures", "cart", "LOOK/")), ["look/list.png", "look/forgotten.png"])
        self.assertEqual(len(re.findall(r"^   \d.*\.scratch/\S+\.png", self.sessions("pictures", "cart", "png"), re.M)), 4)
        self.assertIn("photos/small/0000.jpg", self.sessions("pictures", "cart", "small", "--from", "300"))
        self.assertIn("No picture", self.sessions("pictures", "cart", "nothing-like-it"))
        self.look(owner("go"), runs, says(f"[List]({self.repo}/.scratch/pics/linked.png)"), asks())
        out = self.sessions("pictures", "cart")
        self.assertIn("305 pictures lie in its folder", out)
        self.assertEqual(re.findall(r"^   \d.*?\.scratch/(\S+)", self.sessions("pictures", "cart", "pics/"), re.M), ["pics/linked.png", "pics/page.png"])

    def scratch(self, name, at):
        path = f"{self.repo}/.scratch/{name}"
        os.makedirs(os.path.dirname(path), exist_ok=True)
        open(path, "w").close()
        os.utime(path, (at, at))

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
        self.assertLess(page.index("Is the tone right?"), page.index("Order 1."))

    def test_the_message_it_asks_about_is_whole_and_the_notes_are_folded_at_the_end(self):
        page = self.page(self.look(owner("hello"), says("An old story."), owner("show me ten"), says("I look at the orders."), *works(), says(ANSWERS), *works(),
                                   {"type": "user", "uuid": "p", "origin": {"kind": "peer"}, "message": {"content": "how far are you?"}}, says("Aside."),
                                   says("No response requested.", isApiErrorMessage=True), says("In a subagent.", isSidechain=True), says("I ask now."), asks()))
        at = [page.index(x) for x in ("Is the tone right?", "Order 1.", "Order 10.", "<details", "I look at the orders.", "Aside.", "I ask now.")]
        self.assertEqual(at, sorted(at))
        self.assertEqual((page.count("Order 10."), page.count("<details")), (1, 1))
        for words in ("An old story.", "No response requested.", "In a subagent."):
            self.assertNotIn(words, page)

    def test_notes_and_reports_on_the_work_make_no_page(self):
        for before in (NOTES, [REPORT, *NOTES[:3]], [*NOTES, REPORT], [REPORT, "No response requested."]):
            self.s.write("questions.json", [])
            q = self.look(owner("raise the prices"), *(x for m in before for x in (says(m), *works())), asks(ASK_PRICES))
            self.assertFalse(q.get("page"), before[-1])
            self.assertNotIn("what was said", text(screen(self.s, 70)).lower())
            self.assertEqual(board.question(q, None)["detail"], "")

    def test_of_an_hour_of_work_only_what_belongs_is_on_it(self):
        after = [x for m in NOTES[:4] for x in (says(m), *works())]
        for closing in ([], after, [says("No response requested.")]):
            self.s.write("questions.json", [])
            asked = PRICES + "\n\nShall I print the new list?"
            q = self.look(owner("raise the prices"), says(REPORT), *(x for m in NOTES for x in (says(m), *works())), says(asked), *closing, asks(ASK_PRICES))
            page = self.page()
            top, fold = page.split("<details", 1)
            self.assertLess(top.index("from Monday on"), top.index("<td>4.50</td>"))
            for note in ("oven test", "new oven software", "No response requested"):
                self.assertNotIn(note, top)
            self.assertIn("oven test 3", fold)
            self.assertNotIn("No response requested", fold)
            self.assertEqual(board.question(q, None)["detail"], asked)

    def test_one_that_puts_the_same_to_the_owner_goes_before_a_later_report(self):
        say = lambda *texts: [{"at": None, "text": t} for t in texts]  # noqa: E731
        question = {"text": ASK_PRICES, "options": ["Yes", "Only rye"], "told": [{"label": "Yes", "description": "I print the new price list for both loaves."}]}
        self.assertEqual([m["text"] for m in belongs.chosen(say(PRICES + " Is that right?", NOTES[0], REPORT), question)], [PRICES + " Is that right?"])
        self.assertEqual([m["text"] for m in belongs.chosen(say(PRICES + " Is that right?", *NOTES, PRICES), question)], [PRICES])
        self.assertEqual(belongs.chosen(say(REPORT + " Any wishes?", *NOTES), question), [])
        self.assertEqual(belongs.chosen([], question), [])

    def test_the_assistant_says_which_message_belongs_or_tells_it_itself(self):
        self.look(owner("raise the prices"), says(REPORT), *works(), says(NOTES[0]), asks("The way you wanted it, as in my message above: " + ASK_PRICES))
        events = [e["text"] for e in self.s.lines("events.jsonl")]
        self.assertTrue(any("POINTS AT A MESSAGE" in e for e in events), events)
        self.assertIn("The new oven software", self.asks("said", "Q1"))
        refused = subprocess.run([os.path.join(HERE, "..", "plugin", "bin", "asks"), "show-with", "Q1", "--says", "words nobody ever wrote"], env={**os.environ, "ASKS_DIR": self.tmp.name}, capture_output=True, text=True)
        self.assertIn("wrote nothing with these words", refused.stderr)
        self.asks("show-with", "Q1", "--says", "software is in review")
        self.assertIn("ON THE PAGE", self.asks("said", "Q1"))
        self.assertIn("Door sensor", self.page().split("<details")[0])
        self.asks("show-with", "Q1", "--says", "none", "--context", "Flour costs **more** since autumn. The rye loaf makes a loss.")
        top = self.page().split("<details")[0]
        self.assertNotIn("Door sensor", top)
        self.assertIn("Flour costs <b>more</b>", top)
        self.assertIn("from your assistant", top)
        self.assertEqual(board.question(self.q(), None)["detail"], "Flour costs **more** since autumn. The rye loaf makes a loss.")
        self.asks("show-with", "Q1", "--links", "https://github.com/o/shop/issues/7")  # what isn't given stays
        self.assertIn("Flour costs", self.page())
        self.assertNotIn("Door sensor", self.page().split("<details")[0])

    def test_pictures_of_the_work_are_not_with_a_question_about_something_else(self):
        oven, shelf = self.file("oven.png"), self.file("shelf.png")
        shown = [owner("go"), says(f"The [oven]({oven}) and the [shelf]({shelf}) as they are."), *works()]
        self.assertFalse(self.look(*shown, asks(ASK_PRICES)).get("page"))
        for question, there in (("Which look should the shop get?", [oven, shelf]), (f"Is the order in shelf.png right? {ASK_PRICES}", [shelf])):
            self.s.write("questions.json", [])
            self.assertEqual([x["path"] for x in self.look(*shown, asks(question))["page"]["items"]], there)

    def test_a_report_that_ended_its_turn_is_not_for_the_question_unless_it_asks(self):
        def ended(words):
            row = says(words)
            row["message"]["stop_reason"] = "end_turn"
            return row
        about = PRICES + " The rye loaf at 4.50 and the wheat loaf at 3.20 stand on the list from Monday on."
        for row, there in ((ended(about), False), (ended(about + " Shall I print it?"), True), (says(about), True)):
            self.s.write("questions.json", [])
            self.assertEqual(bool(self.look(owner("go"), row, asks(ASK_PRICES)).get("page")), there)

    def test_a_picture_is_there_once_and_a_wide_one_has_the_room(self):
        png = b"\x89PNG\r\n\x1a\n" + bytes(8) + (1400).to_bytes(4) + (700).to_bytes(4)
        one, same, tall = self.file("one.png", png), self.file("same.png", png), self.file("tall.png", b"PNG")
        q = self.look(owner("go"), says(f"[One]({one}), [the same]({same}) and [tall]({tall})."), asks("Which look, as in my message above? one.png, same.png or tall.png"))
        self.assertEqual((q["page"]["pictures"], self.page().count("<figure class=wide>"), self.page().count("<figure")), (2, 1, 2))
        self.assertIn("stands below", self.page())

    def test_a_question_for_a_session_has_the_message_the_assistant_quoted_and_no_older_question(self):
        self.state(needs="which bread to bake")
        old, asked = says(PRICES + " Shall I print the new list?"), says("All is ready. Tell me which of the two you want on the sign over the door, the gold one or the plain one?")
        rows = [owner("go"), old, *(x for m in NOTES for x in (says(m), *works())), asked]
        self.look(*rows)
        with open(self.s.path("show.json"), "w") as f:
            json.dump([{"session": "cart", "path": self.file("sign.png"), "caption": "Both signs"}], f)
        self.asks("question", "New sign and rye loaf price as pictured?", "--from", "cart", "--says", "which of the two you want on the sign", "--show", self.s.path("show.json"), "--options", "Gold|Plain", "--kind", "look")
        self.look(*rows)
        top = self.page().split("<details")[0]
        self.assertIn("the gold one or the plain one?", top)
        self.assertEqual(top.count("<div class=msg>"), 1)
        self.assertNotIn("Flour went up", top)
        self.assertEqual(self.q()["page"]["pictures"], 1)

    def test_what_isnt_on_the_page_can_still_get_there_when_its_file_is_gone(self):
        oven, notes = self.file("oven.png"), self.file("prices.md", b"| Rye | 4 |")
        self.look(owner("go"), says(f"The [oven]({oven}) as it is now, before the repair, and the [prices]({notes})."), *works(), says(PRICES), asks(ASK_PRICES))
        self.assertEqual(self.q()["page"]["pictures"], 0)
        with open(self.s.path("text.json"), "w") as f:
            json.dump([{"session": "cart", "path": notes, "caption": "Prices"}], f)
        self.asks("show-with", "Q1", self.s.path("text.json"))
        self.assertIn("prices (prices.md)", self.page().split("class=rest")[0])
        os.remove(oven)
        self.asks("show-with", "Q1", "--says", "as it is now, before the repair")
        self.assertEqual(self.q()["page"]["pictures"], 1)
        self.assertNotIn("ot here", self.page())

    def test_pictures_a_question_got_by_itself_and_that_are_gone_are_left_out_and_the_rest_is_kept(self):
        import shutil
        tree, outside = f"{self.repo}/.claude/worktrees/oven", os.path.join(self.tmp.name, "outside.png")
        os.makedirs(tree)
        with open(outside, "w") as f:
            f.write("PRIVATE")
        gone, shelf = [self.file(f".claude/worktrees/oven/{n}.png") for n in ("a", "b")] + [self.file("lamp.png")], self.file("shelf.png")
        rows = [owner("go"), says(" ".join(f"[Look]({p})" for p in [*gone, outside, shelf])), *works(), asks("Shall the sign have pictures of bread?")]
        for p in gone:
            os.remove(p)
        shutil.rmtree(tree)
        self.look(*rows)
        with open(self.s.path("drafts/run"), "w") as f:
            f.write("make sign\n")
        out = self.asks("show-with", "Q1", "--command", self.s.path("drafts/run"), "--on", "the mini", "--links", "https://github.com/o/shop/issues/7", "--kind", "Setup", "--says", "none")
        q, page = self.q(), self.page()
        self.assertEqual((q.get("command"), q.get("kind"), q["gave"]["links"], q["gave"]["says"]), ({"text": "make sign", "on": "the mini"}, "setup", ["https://github.com/o/shop/issues/7"], "none"))
        self.assertEqual(([x["path"] for x in q["page"]["items"]], q["page"]["pictures"]), ([shelf], 1))
        self.assertEqual((len(out.splitlines()), out.splitlines()[0]), (2, "Stored: its kind and its command."))
        for words in ("Left out", "a.png, b.png, lamp.png, outside.png", "stored"):
            self.assertIn(words, out)
        self.assertIn("make sign", page)
        self.assertIn("4 pictures", page)
        self.assertNotIn("Not here", page)
        folder = os.path.dirname(q["page"]["path"])
        for n in os.listdir(folder):
            with open(os.path.join(folder, n), "rb") as f:
                self.assertNotIn(b"PRIVATE", f.read(), n)
        self.asks("show-with", "Q1", "--context", "The sign hangs over the door.")  # what isn't given stays
        self.assertEqual((self.q()["command"]["text"], self.q()["kind"]), ("make sign", "setup"))
        given = self.s.path("given.json")
        for path in (gone[0], outside):  # one the assistant gives is not passed over
            with open(given, "w") as f:
                json.dump([{"session": "cart", "path": path, "caption": "Given"}], f)
            out = self.asks("show-with", "Q1", given)
            self.assertIn(f"{path}: not in a folder of this project, or gone", out)
            self.assertIn("Not here", self.page())
            self.assertNotIn("PRIVATE", self.page())
        with mock.patch.object(look, "run_on", return_value=None):  # away for now only: said, as before
            self.assertIn("doesn't answer", " ".join(look.attach(self.s, "Q1")))
        refused = subprocess.run([os.path.join(HERE, "..", "plugin", "bin", "asks"), "show-with", "Q1", "--on", "the laptop"], env={**os.environ, "ASKS_DIR": self.tmp.name}, capture_output=True, text=True)
        self.assertIn("--on goes with --command", refused.stderr)

    def test_a_page_with_a_part_that_cant_be_shown_has_no_lost_pictures(self):
        mock_up = self.file("mock.html", b"<p>New<img src=nowhere.png>")
        self.look(owner("go"), says(f"The [mock]({mock_up})."), *works(), asks("Which look should the shop get?"))
        self.assertIn("Not in the page: nowhere.png", self.page())
        self.assertNotIn("any more", self.page())

    def test_a_command_that_comes_while_a_page_is_made_is_on_it(self):
        self.look(owner("go"), says(ANSWERS), asks())
        real, command = look.page, {"text": "make sign", "on": "the mini"}

        def slow(store, q, new):
            made = real(store, q, new)
            if not q.get("command"):
                with mock.patch.object(look, "page", real):
                    look.attach(store, "Q1", more={"command": command})
            return made
        with mock.patch.object(look, "page", slow):
            look.attach(self.s, "Q1")
        self.assertIn("make sign", self.page())

    def test_the_assistant_hears_that_pictures_were_left_out(self):
        self.look(owner("go"), says(f"The [oven]({self.file('oven.png')})."), asks("As in my message above: " + ASK_PRICES), )
        self.assertTrue(any("POINTS AT A MESSAGE" in e["text"] for e in self.s.lines("events.jsonl")))
        self.look(owner("go"), says(f"The [oven]({self.file('oven.png')})."), asks(ASK_PRICES, "t2"))
        self.assertTrue(any("none is with it" in e["text"] for e in self.s.lines("events.jsonl")))
        self.assertEqual(look.no_paths("Keep /a/old/home.png or take /a/new/home.png?"), "Keep old/home.png or take new/home.png?")

    def test_a_question_names_its_files_without_their_folders(self):
        shelf = self.file("shelf.png")
        self.look(owner("go"), says(f"[Shelf]({shelf})"), asks(f"Build it as in {shelf}, or as in [the drawing]({shelf})? See https://example.com/a/b.png."))
        self.assertIn("Build it as in shelf.png, or as in the drawing?", re.sub("<[^>]+>", "", self.page()))
        self.assertIn('href="https://example.com/a/b.png"', self.page())
        self.assertNotIn(self.repo, self.page().split("<ol")[0])

    def test_an_answer_in_a_dialog_is_the_owners_word_too_and_a_closed_dialog_is_not(self):
        shut = {"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t0", "is_error": True, "content": "closed"}]}}
        page = self.page(self.look(owner("go"), says("Before the first."), asks("First?", "t1"), answers("First?", "t1"), says("After the first."), asks("Second?", "t0"), shut, says(PRICES), asks("Third?", "t2")))
        self.assertNotIn("Before the first.", page)
        self.assertLess(page.index("Rye loaf"), page.index("After the first."))

    def test_it_is_found_behind_a_long_stretch_of_work_and_a_conversation_cut_down(self):
        noise = {"type": "x", "pad": "." * 50_000}
        page = self.page(self.look(owner("show me ten"), says(ANSWERS), *[noise] * 30, {"type": "user", "isCompactSummary": True, "message": {"content": "This session is being continued"}}, says("I ask now."), asks()))
        self.assertIn("Order 1.", page)

    def test_a_long_story_is_folded_and_of_a_very_long_one_the_oldest_is_only_counted(self):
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
        self.assertRegex(page, r"\d+ earlier ones are only in its session")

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
        self.look(owner("ask me"), says(ANSWERS), asks())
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
        page = self.page(self.look(*odd, *[{"type": "x", "pad": "." * 50_000}] * 12, owner("go"), twice, twice, says("Here \ud800 it is. " + ANSWERS), asks()))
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
        self.assertEqual(detail, ANSWERS)
        made = {"questions": [{"from": {"name": "cart"}, "detail": f"{'old ' * 20_000}newest {n}"} for n in range(5)] + [{"from": None, "detail": "In Terminal" + "x" * 90_000}]}
        cut = json.loads(board.fit(made))["questions"]
        self.assertTrue(all(q["detail"].startswith("…") and q["detail"].endswith(f"newest {n}") for n, q in enumerate(cut[:5])))
        self.assertTrue(cut[5]["detail"].startswith("In Terminal"))


if __name__ == "__main__":
    unittest.main()
