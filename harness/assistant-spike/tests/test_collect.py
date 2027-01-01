import base64, hashlib, json, os, subprocess, sys, tempfile, time, unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path[:0] = [os.path.join(HERE, "..", "plugin", "lib"), os.path.join(HERE, "..", "plugin", "hooks")]
import board, collect, guard, look, remote_read, store as st  # noqa: E402
from store import Store  # noqa: E402


def session(name="cart", **more):
    return {"id": f"id-{name}", "job": f"j-{name}", "name": name, "state": "working", "tempo": "active", "needs": None, "detail": "tests run",
            "updated": None, "cwd": "/x", "branch": "b", "running": [], "prs": [], "said": "Working on it.", "dialogs": [], "owner": [],
            "look": {"offset": 10, "mark": "m"}, "written": int(time.time()), **more}


class Collect(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.s = Store(self.tmp.name)
        self.s.write("settings.json", {"assistant": "shop assistant", "project": "o/shop", "machines": [".", "m2"], "on": True})

    def took(self, *here, **more):
        return collect.Collector(self.s).took({".": {"sessions": list(here)}, **more})

    def events(self):
        return [e["text"] for e in self.s.lines("events.jsonl")]

    def test_first_look_is_quiet_and_events_come_once(self):
        self.took(session(), session("shop assistant"))
        self.assertEqual(self.events(), [])
        for _ in range(3):
            self.took(session(tempo="idle", said="All\nPR is up."), session("shop assistant", tempo="idle"))
        self.assertEqual(self.events(), ["idle: cart: PR is up."])
        self.assertEqual([s["name"] for s in self.s.read("sessions.json", {})["sessions"]], ["cart"])

    def test_machine_that_fails(self):
        self.took(session(), m2={"sessions": [session("far")]})
        for back in range(4):  # one that comes and goes says nothing
            self.took(session(), m2=None)
            self.took(session(), m2={"sessions": [session("far")]})
        self.assertEqual(self.events(), [])
        for _ in range(5):
            self.took(session(), m2=None)
        self.assertEqual(len(self.events()), 1)
        self.assertIn("can't reach m2", self.events()[0])
        self.assertEqual([s["name"] for s in self.s.read("sessions.json", {})["sessions"]], ["cart", "far"])
        self.took(session(), m2={"sessions": []})
        self.took(session(), m2={"sessions": []})
        self.assertEqual(len(self.events()), 1)
        self.took(session(), m2={"sessions": []})
        self.assertEqual(self.events()[1:], ["gone: far"])

    def test_renamed_assistant_is_still_itself(self):
        self.s.write("settings.json", {**self.s.settings(), "job": "j-new"})
        self.took(session("shop assistant", id="i", job="j-new"))
        self.took(session("my shop", id="i", job="j-new", tempo="idle", owner=[{"key": "u", "at": None, "text": "x " * 200, "first": False}]))
        self.assertEqual((self.events(), self.s.messages(), self.s.read("sessions.json", {})["sessions"]), ([], [], []))

    def test_copy_that_fails_ends(self):
        with open(self.s.path("big"), "wb") as f:
            f.write(os.urandom(400_000))
        self.s.write("settings.json", {**self.s.settings(), "backup": "~/x", "backup_on": "m2"})
        with tempfile.TemporaryDirectory() as fake:
            with open(f"{fake}/pooltime", "w") as f:
                f.write("#!/bin/sh\necho no route >&2\nexit 255\n")
            os.chmod(f"{fake}/pooltime", 0o755)
            os.symlink(f"{fake}/pooltime", f"{fake}/gh")  # no network in tests
            told, began = collect.queue.Queue(), time.time()
            with mock.patch.dict(os.environ, {"PATH": f"{fake}:{os.environ['PATH']}"}):
                collect.slow_part(self.s, told)
            self.assertLess(time.time() - began, 5)
        self.assertEqual([told.get()[0], told.get()[0]], ["checks", "steps"])
        self.assertIn("no route", told.get()[2])

    def test_dead_collector_is_started_again_then_told_once(self):
        fake = tempfile.TemporaryDirectory()
        self.addCleanup(fake.cleanup)
        os.symlink("/usr/bin/false", f"{fake.name}/gh")  # no network in tests
        env = {**os.environ, "ASKS_DIR": self.tmp.name, "PATH": f"{fake.name}:{os.environ['PATH']}"}
        tool = os.path.join(HERE, "..", "plugin", "bin", "sessions")
        beat = st.now() - 3600
        self.s.write("beat.json", {"at": beat})
        self.s.write("revived.json", {"beat": beat, "at": st.now() - 400})
        done = subprocess.run([tool, "next"], env=env, capture_output=True, text=True, timeout=5)
        self.assertIn("Tell the owner", done.stdout)
        with self.assertRaises(subprocess.TimeoutExpired):
            subprocess.run([tool, "next"], env=env, capture_output=True, timeout=1.5)
        # another outage: a collector is started first
        self.s.write("settings.json", {**self.s.settings(), "machines": ["."], "only": True, "profile": self.tmp.name, "since": ""})
        os.makedirs(self.s.path("projects"))
        self.s.write("beat.json", {"at": beat + 1})
        waits = subprocess.Popen([tool, "next"], env=env, stdout=subprocess.PIPE)
        for _ in range(50):
            if self.s.read("beat.json", {})["at"] > beat + 1:
                break
            time.sleep(0.1)
        waits.kill()
        waits.communicate()
        fresh = self.s.read("beat.json", {})
        self.assertGreater(fresh["at"], beat + 1)
        os.kill(fresh["pid"], 15)
        time.sleep(0.3)

    def test_moved_session_is_not_new(self):
        self.took(session(), m2={"sessions": []})
        self.took(session(written=1), m2={"sessions": [session()]})
        self.took(m2={"sessions": [session()]})
        self.assertEqual(self.events(), [])
        self.assertEqual(self.s.read("sessions.json", {})["sessions"][0]["machine"], "m2")

    def test_owner_words_whole(self):
        self.took(session())
        long = "please " * 100
        said = [{"key": "u1", "at": "2026-01-01T00:00:00Z", "text": long, "first": False}, {"key": "u2", "at": None, "text": "yes", "first": False}]
        self.took(session(owner=said))
        self.took(session(owner=said))
        self.assertEqual([(m["text"], m["status"]) for m in self.s.messages()], [(long, "unsorted"), ("yes", "note")])
        self.assertEqual(len(self.events()), 2)

    def test_first_look_at_a_machine_is_no_news(self):
        self.took(session(), m2=None)
        self.took(session(), m2={"sessions": [session("far")]})
        self.assertEqual([e for e in self.events() if "far" in e], [])

    def test_each_turn_end_is_news(self):
        t = int(time.time())
        self.took(session())
        for n in range(3):
            self.took(session(tempo="idle", written=t + n))
            self.took(session(written=t + n))
        self.assertEqual(len([e for e in self.events() if e.startswith("idle")]), 3)

    def test_first_prompt_of_others_but_not_its_own(self):
        self.took(session())
        self.s.write("started.json", ["id-mine"])
        first = [{"key": "k", "at": None, "text": "build a thing", "first": True}]
        self.took(session(), session("mine", owner=first), session("theirs", owner=[{**first[0], "key": "k2"}]))
        self.assertEqual([m["source"] for m in self.s.messages()], ["start of theirs"])

    def reported(self):
        return [e for e in self.events() if "isn't tagged automated" in e]

    def tags(self, on, *here, **more):
        """One look, with what the fleet says of the tags (None: nobody could say)."""
        return collect.Collector(self.s).took({".": {"sessions": list(here), "tags": None}, "m2": {"sessions": [], "tags": on}, **more})

    def later(self, seconds, *looks):
        t = int(time.time()) + seconds
        with mock.patch("collect.now", lambda: t), mock.patch("store.now", lambda: t):
            for look in looks:
                look()

    def test_an_untagged_session_it_started_is_reported_once(self):
        self.s.write("started.json", ["id-cart", "id-tagged"])
        for _ in range(3):
            self.tags({"id-cart": False, "id-tagged": True, "id-theirs": False}, session(), session("tagged"), session("theirs"))
        self.assertEqual(len(self.reported()), 1)
        self.assertRegex(self.reported()[0], r"^cart .*`fleet_tag` id-cart with `automated: true`.*leave it")
        self.later(9 * 86400, lambda: self.tags({"id-cart": False}, session()))
        self.assertEqual(len(self.reported()), 1)  # also when what was said is forgotten

    def test_one_the_owner_wrote_in_is_not_reported(self):
        self.s.write("started.json", ["id-cart", "id-old"])
        self.s.hear("make it blue", source="worker old", key="u1", at=int(time.time()) - 5 * 86400, note=True)  # before tags were looked at
        first = {"key": "k", "at": None, "text": "build a thing", "first": True}
        wrote = [first, {"key": "k2", "at": None, "text": "no, blue", "first": False}]
        self.took(session("old"))
        state = self.s.read("collect.json", {})
        self.s.write("collect.json", {k: v for k, v in state.items() if k != "tags"})
        self.tags({"id-cart": False, "id-old": False}, session(owner=wrote), session("old"))
        self.tags({"id-cart": False, "id-old": False}, session("cart renamed", id="id-cart"), session("old"))
        self.assertEqual(self.reported(), [])

    def test_its_own_first_prompt_is_not_the_owner_writing(self):
        self.s.write("started.json", ["id-cart"])
        self.tags({"id-cart": False}, session(owner=[{"key": "k", "at": None, "text": "build a thing", "first": True}]))
        self.assertEqual(len(self.reported()), 1)

    def test_one_the_owner_untagged_is_not_reported(self):
        self.s.write("started.json", ["id-cart", "id-begun"])
        self.s.write("starts.json", {"id-begun": {"automated": True, "why": ""}})  # untagged before it was ever seen
        self.tags({"id-cart": True, "id-begun": False}, session(), session("begun"))
        for hours in (0, 1, 30):
            self.later(hours * 3600, lambda: self.tags({"id-cart": False, "id-begun": False}, session(), session("begun")))
        self.assertEqual(self.reported(), [])
        self.assertEqual({s["name"]: s["owners"] for s in self.s.read("sessions.json", {})["sessions"]}, {"cart": True, "begun": True})

    def test_one_untagged_by_the_owner_before_tags_were_looked_at(self):
        self.s.write("started.json", ["id-cart"])
        begun = {"session": "id-cart", "on": True, "at": time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime(time.time() - 3600))}
        self.tags({"id-cart": False}, session(), session("shop assistant", tag_calls=[begun]))
        self.assertEqual((self.reported(), self.s.read("sessions.json", {})["sessions"][0]["owners"]), ([], True))

    def test_a_tag_change_counts_also_while_its_session_is_out_of_reach(self):
        self.s.write("started.json", ["id-cart"])
        begun = {"session": "id-cart", "on": True, "at": time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime(time.time() - 3600))}
        self.tags({"id-cart": False}, session("shop assistant", tag_calls=[begun]))
        self.tags({"id-cart": False}, session("shop assistant"), session())
        self.assertEqual(self.reported(), [])

    def test_a_new_session_with_an_old_name_is_not_the_old_one(self):
        self.s.write("started.json", ["id-cart"])
        self.s.hear("make it blue", source="worker cart", key="u1", at=int(time.time()) - 5 * 86400, note=True)
        self.tags({"id-cart": False}, session())
        self.assertEqual(len(self.reported()), 1)

    def test_one_that_took_its_own_tag_off_is_reported(self):
        self.s.write("started.json", ["id-cart"])
        self.tags({"id-cart": True}, session())
        call = {"session": "id-cart", "on": False, "at": time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime())}
        self.tags({"id-cart": True}, session(tag_calls=[call]))  # the fleet was asked just before
        self.tags({"id-cart": False}, session())
        self.assertEqual(len(self.reported()), 1)

    def test_an_old_untagging_of_its_own_does_not_hide_the_owners(self):
        self.s.write("started.json", ["id-cart"])
        call = {"session": "id-cart", "on": False, "at": time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime(time.time() - 3600))}
        self.tags({"id-cart": True}, session(tag_calls=[call]))  # tagged again since
        self.tags({"id-cart": False}, session())
        self.assertEqual(self.reported(), [])

    def test_one_the_assistant_untagged_is_its_choice(self):
        self.s.write("started.json", ["id-cart"])
        self.tags({"id-cart": True}, session())
        call = {"session": "id-cart", "on": False, "at": time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime())}
        self.tags({"id-cart": False}, session(), session("shop assistant", tag_calls=[call]))
        self.tags({"id-cart": False}, session())
        self.assertEqual(self.reported(), [])

    def test_one_started_untagged_for_a_reason_gets_an_hour(self):
        self.s.write("started.json", ["id-cart"])
        self.s.write("starts.json", {"id-cart": {"automated": False, "why": "the owner shapes the look there"}})
        look = lambda: self.tags({"id-cart": False}, session())  # noqa: E731
        look()
        self.later(1800, look)
        self.assertEqual(self.reported(), [])
        self.later(3700, look, look)
        self.assertEqual(len(self.reported()), 1)
        self.assertIn("the owner shapes the look there", self.reported()[0])

    def test_tags_nobody_can_tell(self):
        self.s.write("started.json", ["id-cart", "id-new"])
        self.tags(None, session())
        self.assertEqual(self.reported(), [])  # not known is not untagged
        self.tags({"id-cart": True}, session())
        self.tags(None, session(), m2=None)
        self.assertEqual([s["tagged"] for s in self.s.read("sessions.json", {})["sessions"]], [True])
        self.s.write("starts.json", {"id-new": {"automated": False, "why": "steer"}})
        self.tags(None, session(), session("new"))  # what it was started with counts until then
        self.assertEqual({s["name"]: s["tagged"] for s in self.s.read("sessions.json", {})["sessions"]}, {"cart": True, "new": False})

    def test_the_list_marks_what_is_not_tagged(self):
        self.tags({"id-cart": False, "id-tagged": True, "id-his": True}, session(), session("tagged"), session("his"), session("unknown"))
        self.tags({"id-cart": False, "id-tagged": True, "id-his": False}, session(), session("tagged"), session("his"), session("unknown"))
        listed = subprocess.run([os.path.join(HERE, "..", "plugin", "bin", "sessions"), "list"], env={**os.environ, "ASKS_DIR": self.tmp.name}, capture_output=True, text=True).stdout
        self.assertEqual({x.split(" · ")[0]: x.split(" · ")[-1] for x in listed.splitlines() if "not tagged" in x},
                         {"cart": "not tagged automated", "his": "not tagged automated (the owner took the tag off)"})

    def test_what_the_fleet_and_the_conversations_say_of_tags(self):
        home = os.path.join(self.tmp.name, "home")
        fake, view = os.path.join(home, "bin", "pooltime"), os.path.join(home, ".pooltime", "fleet", "view.toml")
        for path in (fake, view):
            os.makedirs(os.path.dirname(path))
        with open(fake, "w") as f:
            f.write("""#!/bin/sh\necho '{"sessions": [{"session_id": "a", "automated": {}, "name": "secret"}, {"session_id": "b"}]}'\n""")
        os.chmod(fake, 0o755)
        with mock.patch.dict(os.environ, {"HOME": home, "PATH": os.path.dirname(fake) + ":/usr/bin:/bin"}):
            self.assertIsNone(remote_read.tags())  # no view was joined on this machine
            open(view, "w").close()
            self.assertEqual(remote_read.tags(), {"a": True, "b": False})
            with open(fake, "w") as f:
                f.write("#!/bin/sh\nexit 1\n")
            self.assertIsNone(remote_read.tags())

    def test_who_changed_a_tag_is_read_from_the_conversations(self):
        path, a, b = os.path.join(self.tmp.name, "talk.jsonl"), "0a1b2c3d-0000-4000-8000-00000000000a", "0a1b2c3d-0000-4000-8000-00000000000b"

        def result(text, n="t", **more):
            return {"type": "user", "timestamp": "T", "message": {"content": [{"type": "tool_result", "tool_use_id": n, "content": [{"type": "text", "text": text}], **more}]}}

        def start(n, automated):
            return {"type": "assistant", "message": {"content": [{"type": "tool_use", "id": n, "name": "mcp__pooltime-fleet__fleet_start", "input": {"automated": automated}}]}}
        rows = [{"type": "user", "message": {"content": f'"x" (session {a}) is no longer tagged automated'}},
                result(f'"x" (session {a}) is no longer tagged automated.'), result(f'"x (y)" (session {a}) is tagged automated, waiting on CI: kept. Before this call: tagged.'),
                result(f'"x" (session {a}) is not tagged automated, so there is nothing to hold.'), result(f'"x" (session {a}) is a session the user made theirs: only they can tag it automated again.', is_error=True),
                result(f'grep: "x" (session {a}) is no longer tagged automated'),
                start("s1", True), result(f'Started "n" on m (session {b}).', "s1"), start("s2", False), result(f'Started "n" on m (session {a}).', "s2"),
                start("s3", True), result(f'Started "n" on m (session {a}). Tagging it automated failed (x): use fleet_tag.', "s3")]
        with open(path, "w") as f:
            f.writelines(json.dumps(r) + "\n" for r in rows)
        found = [{"session": a, "on": False, "at": "T"}, {"session": a, "on": True, "at": "T"}, {"session": b, "on": True, "at": "T"}]
        calls, again, late = [], [], []
        _, look = remote_read.new_from_owner(path, None, "", calls)
        self.assertEqual(calls, found)
        remote_read.new_from_owner(path, look, "", again)
        self.assertEqual(again, [])
        old = remote_read.new_from_owner(path, None, "")[1]  # a look from before tags were read
        self.assertNotIn("tags", old)
        _, look = remote_read.new_from_owner(path, old, "", late)
        self.assertEqual(late, found)
        remote_read.new_from_owner(path, look, "", again)
        self.assertEqual(again, [])

    def test_an_older_collector_does_not_use_up_the_tags(self):
        home, sid = os.path.join(self.tmp.name, "p"), "0a1b2c3d-0000-4000-8000-00000000000a"
        for folder in ("jobs/j", "projects/x"):
            os.makedirs(os.path.join(home, folder))
        with open(os.path.join(home, "jobs/j/state.json"), "w") as f:
            json.dump({"sessionId": sid, "name": "n", "cwd": home, "state": "done"}, f)
        with open(os.path.join(home, "projects/x", sid + ".jsonl"), "w") as f:
            f.write(json.dumps({"type": "user", "message": {"content": [{"type": "tool_result", "content": f'"n" (session {sid}) is no longer tagged automated.'}]}}) + "\n")
        ask = {"profile": home, "project": "o/shop", "since": "", "looks": {}}
        with mock.patch("remote_read.project_of", lambda _: "o/shop"), mock.patch("remote_read.tags", lambda: {}):
            old = remote_read.read(ask)["sessions"][0]
            self.assertNotIn("tags", old["look"])
            new = remote_read.read({**ask, "tags": True, "looks": {sid: old["look"]}})["sessions"][0]
        self.assertEqual([c["on"] for c in new["tag_calls"]], [False])

    def test_questions_open_and_close(self):
        self.took(session())
        dialog = [{"key": "t1", "questions": [{"question": "Which line?", "options": [{"label": "A"}, {"label": "B"}]}]}]
        self.took(session(state="blocked", needs="input", dialogs=dialog))
        self.took(session(state="blocked", needs="input", dialogs=dialog))
        q = self.s.read("questions.json", [])
        self.assertEqual([(x["text"], x["options"], x["who"], x["open"]) for x in q], [("Which line?", ["A", "B"], "cart", True)])
        self.took(session(), m2=None)
        self.assertFalse(self.s.read("questions.json", [])[0]["open"])
        self.took(session(needs="answer another project's questions"))  # a summary is no question: the assistant judges it
        self.assertFalse(any(q["open"] for q in self.s.read("questions.json", [])))
        self.assertIn("may wait for the owner, by an automatic summary: answer another", self.events()[-1])
        for _ in range(3):
            self.took(session("other"))
        self.assertFalse(any(q["open"] for q in self.s.read("questions.json", [])))

    def test_a_held_answer_goes_on_once_it_can(self):
        dialog = [{"key": "t1", "questions": [{"question": "Which line?", "options": [{"label": "A"}, {"label": "B"}]}]}]
        look = lambda: self.took(session(state="blocked", needs="input", dialogs=dialog))  # noqa: E731
        self.took(session())
        look()
        self.s.hold("Q1", "B")
        look()
        self.assertEqual([q["held"] for q in self.s.held()], ["B"])
        self.s.write("settings.json", {**self.s.settings(), "answers": True})
        look()
        self.assertRegex(self.events()[-1], "answered Q1, .*`fleet_answer`.*\"picked\": ..B")
        look()  # still open there a moment later: neither asked nor told again
        self.assertEqual([(q["open"], q["answer"]) for q in self.s.read("questions.json", [])], [(False, "B")])
        self.assertEqual(sum("fleet_answer" in e for e in self.events()), 1)

    def test_question_stays_while_its_machine_is_away(self):
        dialog = [{"key": "t1", "questions": [{"question": "OK to merge?"}]}]
        self.took(m2={"sessions": [session("far", needs="input", dialogs=dialog)]})
        self.took(m2=None)
        self.assertTrue(self.s.read("questions.json", [])[0]["open"])

    def test_one_left_alone_asks_nothing_here(self):
        self.s.change("proposed", lambda d: d.update(setup={"stages": [], "sessions": {"leave": ["cart"]}}) or [])
        self.took(session())
        dialog = [{"key": "t1", "questions": [{"question": "OK to merge?"}]}]
        self.took(session(needs="input", tempo="idle", dialogs=dialog, owner=[{"key": "u", "at": None, "text": "make it blue", "first": False}]))
        self.assertEqual(self.s.read("questions.json", []), [])
        self.assertEqual(len(self.events()), 1)
        self.assertEqual(self.s.messages()[0]["text"], "make it blue")

    def test_the_owners_answer_is_kept_and_counted(self):
        answer = lambda n, words: [{"key": f"t{n}", "question": "Merge it?", "options": ["Yes", "No"], "answer": words, "at": None}]  # noqa: E731
        self.took(session())
        for n, words in enumerate(("No", "Yes", "yes", "Yes")):
            ask = {"key": f"t{n}", "questions": [{"question": "Merge it?", "options": [{"label": "Yes"}, {"label": "No"}]}]}
            self.took(session(needs="input", dialogs=[ask]))
            asked = self.s.read("questions.json", [])
            asked[-1].update(pick=1, kind="merge")
            self.s.write("questions.json", asked)
            self.assertFalse(any("times in a row" in e for e in self.events()))
            self.took(session(answered=answer(n, words)))
        self.assertEqual(self.s.learned(), {"merge": [3, 4, 3]})
        self.assertIn("the owner answered cart (Q1): Merge it? → No", self.events())
        self.assertIn("3 times in a row for 'merge'", self.events()[-1])

    def test_an_answer_is_found_behind_all_that_was_read_right_after_it(self):
        home, repo, human = os.path.join(self.tmp.name, "home"), os.path.join(self.tmp.name, "repo"), {"kind": "human"}
        for folder in (repo, os.path.join(home, "jobs", "j1"), os.path.join(home, "projects", "p")):
            os.makedirs(folder)
        subprocess.run(["git", "init", "-q", repo], check=True)
        subprocess.run(["git", "-C", repo, "remote", "add", "origin", "https://example.com/o/shop.git"], check=True)
        with open(os.path.join(home, "jobs", "j1", "state.json"), "w") as f:
            json.dump({"sessionId": "s1", "name": "cart", "cwd": repo, "state": "working", "tempo": "active"}, f)
        path = os.path.join(home, "projects", "p", "s1.jsonl")

        def writes(*rows):
            with open(path, "a") as f:
                f.write("".join(json.dumps({"timestamp": stamp(0), **r}) + "\n" for r in rows))

        def stamp(ago):
            return time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime(time.time() - ago))

        def looks():
            seen = self.s.read("collect.json", {"seen": {}})["seen"]
            got = remote_read.read({"profile": home, "project": "o/shop", "since": "2026-01-01", "looks": {k: v["look"] for k, v in seen.items() if v["look"]}})["sessions"]
            self.took(*got)
            return {q["text"]: (q["open"], q["answer"]) for q in self.s.read("questions.json", [])}

        def asks(key, *questions, **more):
            return {"type": "assistant", **more, "message": {"content": [{"type": "tool_use", "id": key, "name": "AskUserQuestion", "input": {
                "questions": [{"question": q, "options": [{"label": "Yes"}, {"label": "No"}]} for q in questions]}}]}}

        def result(key, told, **more):
            return {"type": "user", **more, "message": {"content": [{"type": "tool_result", "tool_use_id": key, "content": "ok"}]}, "toolUseResult": told}
        much = [result(f"r{n}", {"stdout": "x" * 40_000}) for n in range(12)]  # what it read in the half minute after the answer
        writes({"type": "user", "uuid": "a", "origin": human, "message": {"content": "start it"}}, asks("t1", "Look approved?", "And the name?"))
        self.assertEqual(looks(), {"Look approved?": (True, None), "And the name?": (True, None)})
        writes(result("t1", {"answers": {"Look approved?": "Yes", "And the name?": "Call it Cart"}}), *much)
        self.assertEqual(looks(), {"Look approved?": (False, "Yes"), "And the name?": (False, "Call it Cart")})
        self.assertIn("the owner answered cart (Q1): Look approved? → Yes", self.events())

        # What only looks like an answer is none, also that far back: one that was broken off, one of a helper, another tool's, and what the session wrote itself.
        writes(asks("t2", "Ship it?"))
        self.assertEqual(looks()["Ship it?"], (True, None))
        fake = {"answers": {"Ship it?": "Yes"}}
        writes(result("t2", "The user doesn't want to proceed"), result("t2", fake, isSidechain=True), result("t9", fake),
               {"type": "assistant", "message": {"content": [{"type": "text", "text": json.dumps(result("t2", fake))}]}, "toolUseResult": fake},
               {"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "t3", "name": "Bash", "input": {"command": "AskUserQuestion"}}]}}, result("t3", fake), *much)
        self.assertEqual(looks()["Ship it?"], (False, None))

        # One that ended without its answer gets it when the assistant passes the stage with it: from that very dialog, or not at all.
        self.s.write("settings.json", {**self.s.settings(), "profile": home})
        self.s.change("stages", lambda d: d.update(stages=[{"name": "look", "group": "yours"}]) or [])
        rid = self.s.change("added", lambda d: self.s.new(d, {"title": "Cart", "words": "a cart", "own": True, "who": ["cart"]}))["id"]
        asked = self.s.read("questions.json", [])
        self.s.write("questions.json", [{**q, "answer": None, "for": rid} for q in asked])
        env = {**os.environ, "ASKS_DIR": self.tmp.name}
        passes = lambda qid: subprocess.run([os.path.join(HERE, "..", "plugin", "bin", "asks"), "pass", rid, "look", "--by", "owner", "--answer", qid], env=env, capture_output=True, text=True)  # noqa: E731
        no = passes("Q3")
        self.assertIn("no answer of the owner's", no.stdout + no.stderr)
        for change in ({"settled": "Overtaken"}, {"open": True}, {"text": "Look approved now?"}, {"key": "s1:t2:0"}, {"who": "assistant"}):
            self.s.write("questions.json", [{**q, "answer": None, "for": rid, **(change if q["id"] == "Q1" else {})} for q in asked])
            self.assertTrue(passes("Q1").returncode, change)
            self.assertIsNone(self.s.read("questions.json", [])[0]["answer"], change)
        self.s.write("questions.json", [{**q, "answer": None, "for": rid} for q in asked])
        done = passes("Q1")
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.assertEqual([(q["answer"], q["answered_at"] <= a["answered_at"]) for q, a in zip(self.s.read("questions.json", []), asked)], [("Yes", True), (None, True), (None, True)])
        self.assertEqual(self.s.find(self.s.list(), rid)["passed"]["look"]["by"], "owner")

        # A look that comes late doesn't take an old answer for a new one, and it is for no request made after it was given.
        writes(asks("t4", "Look right?"))
        looks()
        writes(result("t4", {"answers": {"Look right?": "Yes"}}, timestamp=stamp(7200)), *much)
        self.assertEqual(looks()["Look right?"], (False, None))
        no = passes("Q4")
        self.assertIn("was not asked about", no.stdout + no.stderr)
        q = self.s.read("questions.json", [])[3]
        self.assertEqual((q["answer"], time.time() - q["answered_at"] > 7000), ("Yes", True))
        self.s.write("sessions.json", {"sessions": []})
        no = passes("Q3")
        self.assertIn("can't be read now", no.stdout + no.stderr)

    def test_a_judged_question_ends_with_its_session(self):
        self.took(session(needs="Which  way?"))
        env = {**os.environ, "ASKS_DIR": self.tmp.name}
        subprocess.run([os.path.join(HERE, "..", "plugin", "bin", "asks"), "question", "Way A?", "--from", "cart", "--nothing-to-see", "t", "--kind", "way"], env=env, check=True)
        self.took(session(needs="Which  way?"))
        self.assertEqual([(q["who"], q["open"]) for q in self.s.read("questions.json", [])], [("cart", True)])
        for _ in range(4):
            self.took()
        self.assertFalse(self.s.read("questions.json", [])[0]["open"])

    def test_what_needs_their_own_yes_the_session_asks_itself(self):
        self.took(session(needs="Build it?"))
        env = {**os.environ, "ASKS_DIR": self.tmp.name}
        ask = lambda kind: subprocess.run([os.path.join(HERE, "..", "plugin", "bin", "asks"), "question", "Build it?", "--from", "cart", "--nothing-to-see", "t", "--kind", kind], env=env, capture_output=True, text=True)  # noqa: E731
        no = ask("Look")
        self.assertTrue(no.returncode)
        self.assertIn("AskUserQuestion", no.stdout + no.stderr)
        self.assertEqual(self.s.read("questions.json", []), [])
        self.s.write("sessions.json", {"sessions": [{**self.s.read("sessions.json", {})["sessions"][0], "prompt": {"what": "Bash"}}]})
        self.assertEqual(ask("look").returncode, 0)  # at a permission prompt it can't ask

    def test_a_dialog_its_conversation_does_not_have_comes_from_its_state(self):
        at = lambda ago: time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime(time.time() - ago))  # noqa: E731
        job = {"tempo": "blocked", "needs": "answer: What may it cost? (A · B)", "updatedAt": at(600), "block": {"questions": [{"question": "What may it cost?", "options": [{"label": "A"}, {"label": "B"}]}]}}
        found = remote_read.unwritten(job, [])
        self.assertEqual([q["question"] for q in found[0]["questions"]], ["What may it cost?"])
        said = [{"question": "What may it cost?", "at": at(10), "answer": "A"}]
        for no, answered in (({**job, "tempo": "active"}, []), ({**job, "needs": "a look"}, []), ({**job, "updatedAt": at(20)}, []), ({**job, "block": None}, []), ({**job, "block": {"questions": "x"}}, []), (job, said)):
            self.assertEqual(remote_read.unwritten(no, answered), [])
        before = [{**said[0], "key": "toolu_1", "at": at(9000)}]
        ids = [remote_read.unwritten(job, a, "s-1")[0]["key"] for a in ([], before)]  # the same question, answered before this one
        self.assertEqual(ids, ["unwritten-" + hashlib.sha256(x.encode()).hexdigest()[:24] for x in ('["s-1",["What may it cost?"],null]', '["s-1",["What may it cost?"],"toolu_1"]')])
        self.took(session(tempo="blocked", needs=job["needs"], running=["local_agent"], dialogs=found, takes=False, there=True))
        q = self.s.asked()[0]
        self.assertEqual((q["text"], q["options"], q["there"], self.s.frees(q)), ("What may it cost?", ["A", "B"], True, False))
        listed = subprocess.run([os.path.join(HERE, "..", "plugin", "bin", "sessions"), "list"], env={**os.environ, "ASKS_DIR": self.tmp.name}, capture_output=True, text=True).stdout
        self.assertIn("waits for the owner", listed)
        self.took(session(tempo="blocked", needs=job["needs"], dialogs=[{"key": "t9", "questions": found[0]["questions"]}], takes=True))  # its conversation has it after all
        q = self.s.asked()[0]
        self.assertEqual((q["id"], q["key"], q["there"], q["stuck"], q["open"]), ("Q1", "id-cart:t9:0", False, False, True))
        self.took(session(tempo="active"))
        self.assertEqual(self.s.asked(), [])

    def test_a_dialog_only_pooltime_knows_takes_the_pick_under_its_id(self):
        self.s.write("settings.json", {**self.s.settings(), "answers": True})
        one = [{"question": "What may it cost?", "options": [{"label": "A"}, {"label": "B"}]}]
        self.took(session(tempo="blocked", needs="answer: x", dialogs=[{"key": "unwritten-old", "questions": one}], takes=False, there=True))
        for _ in range(2):  # pooltime is new enough now: the same question, to be picked here
            self.took(session(tempo="blocked", needs="answer: x", dialogs=[{"key": "unwritten-abc", "questions": one}], takes=True))
        q = self.s.asked()
        self.assertEqual([(x["id"], x["key"], x["there"], x["stuck"]) for x in q], [("Q1", "id-cart:unwritten-abc:0", False, False)])
        self.assertTrue(self.s.answerable(q[0]))
        self.assertFalse(self.s.frees(q[0]))  # its session is never stopped for it
        self.assertEqual(board.covers(q[0]), {"session": "id-cart", "dialog": "unwritten:abc"})
        self.s.hold("Q1", "A")
        said = self.s.hand_over("Q1")
        self.assertIn('"dialog": "unwritten:abc"', said)
        call = {"session": "id-cart", "dialog": "unwritten:abc", "answers": [{"question": "What may it cost?", "picked": ["A"]}]}
        self.assertIsNone(guard.verdict("mcp__x__fleet_answer", call, self.s, self.s.dir))
        self.assertTrue(guard.verdict("mcp__x__fleet_answer", {**call, "answers": [{"question": "What may it cost?", "picked": ["B"]}]}, self.s, self.s.dir))

    def test_what_a_move_left_behind_is_not_the_session(self):
        names = lambda: [(s["name"], s["machine"]) for s in self.s.read("sessions.json", {"sessions": []})["sessions"]]  # noqa: E731
        t = int(time.time())
        old, new = ({**session(), "written": w, "updated": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(w))} for w in (t - 500, t - 100))
        self.took(old)
        self.took(old, m2={"sessions": [new]})
        self.assertEqual(names(), [("cart", "m2")])
        self.took(old, m2=None)  # its machine doesn't answer
        self.assertEqual(names(), [("cart", "m2")])
        for _ in range(4):
            self.took(old, m2={"sessions": []})  # removed there
        self.assertEqual(names(), [])
        self.assertEqual(sum(e == "gone: cart" for e in self.events()), 1)
        self.took({**old, "written": t}, m2={"sessions": []})  # it came back and worked on
        self.assertEqual(names(), [("cart", ".")])

    def test_a_choice_of_look_goes_through_where_the_session_said_so(self):
        self.took(session(needs="1a or 1b?", said="Two drawings: 1a and 1b.\nThe assistant may pass on your words."))
        env = {**os.environ, "ASKS_DIR": self.tmp.name}
        ask = lambda kind, says: subprocess.run([os.path.join(HERE, "..", "plugin", "bin", "asks"), "question", "1a or 1b?", "--from", "cart", "--nothing-to-see", "t", "--kind", kind, "--says", says], env=env, capture_output=True, text=True)  # noqa: E731
        self.assertIn("didn't write that", ask("look", "Merge it when they like").stderr)
        self.assertIn("didn't write that", ask("look", "may pass").stderr)
        self.assertIn("AskUserQuestion", ask("merge", "The assistant may pass on your words").stderr)
        self.assertEqual(ask("look", "the assistant may  pass on your words").returncode, 0)
        self.assertEqual(self.s.read("questions.json", [])[0]["who"], "cart")

    def test_a_question_asked_again_comes_with_what_they_said(self):
        ask = lambda key: {"key": key, "questions": [{"question": "Merge it?", "options": [{"label": "Yes"}, {"label": "No"}]}]}  # noqa: E731
        self.took(session(needs="input", dialogs=[ask("d1")]))
        self.assertNotIn("answered it lately", self.events()[-1])
        self.s.answered("Q1", "Yes")
        self.took(session(needs="input", dialogs=[ask("d2")]))
        self.assertIn("Q1 Merge it? → Yes", self.events()[-1])
        self.assertIn("asks pick Q2 N", self.events()[-1])

    def test_a_session_that_strays_is_seen(self):
        rid = self.s.change("added", lambda d: self.s.new(d, {"title": "Bigger buttons", "words": "x", "own": True}))["id"]
        self.s.change("set", lambda d: self.s.find(d, rid).update(who=["cart"], links=["https://g/pull/1"]) or self.s.find(d, rid))
        self.took(session())
        self.took(session(prs=["https://g/pull/1"]))
        self.assertFalse([e for e in self.events() if "opened" in e])
        self.took(session(prs=["https://g/pull/1", "https://g/pull/2"]))
        self.assertEqual([e for e in self.events() if "opened" in e and "pull/2" in e and "Bigger buttons" in e], [self.events()[-1]])
        self.took(session(prs=["https://g/pull/1", "https://g/pull/2"], look={"offset": 20, "mark": "m", "compacted": 1}))
        self.assertIn("cut down (1 times", self.events()[-1])
        many = len(self.events())
        self.took(session(prs=["https://g/pull/1", "https://g/pull/2"], look={"offset": 30, "mark": "m", "compacted": 1}))
        self.assertEqual(len(self.events()), many)  # each said once
        state = self.s.read("collect.json", {})
        self.s.write("collect.json", {**state, "jobs_at": state["jobs_at"] - 4 * 3600})
        self.took(session(detail="Repainting the search", look={"offset": 30, "mark": "m", "compacted": 1}))
        self.assertIn('cart: "Bigger buttons" / now: Repainting the search', self.events()[-1])

    def test_still(self):
        old = int(time.time()) - 5 * 3600
        self.took(session(tempo="idle", written=old))
        self.took(session(tempo="idle", written=old))
        self.took(session(tempo="idle", written=old))
        self.assertEqual(len([e for e in self.events() if e.startswith("still")]), 1)

    def test_other_assistant_down(self):
        with tempfile.TemporaryDirectory() as other:
            o = Store(other)
            o.write("settings.json", {"assistant": "lab assistant", "on": True})
            self.s.write("settings.json", {"assistant": "shop assistant", "watch_over": [other]})
            c = collect.Collector(self.s)
            o.write("beat.json", {"at": st.now()})
            o.write("waiting.json", {"beat": st.now()})
            o.write("collect.json", {"me": {"state": "done", "at": st.now()}})
            c.others(self.s.read("collect.json", {"said": {}}))
            self.assertEqual(self.events(), [])
            o.write("collect.json", {"me": {"state": "failed", "at": st.now()}})
            state = {"said": {}}
            c.others(state)
            self.assertEqual(self.events(), [])  # it is being started again
            state["down"][other] -= collect.KEPT + 1
            c.others(state)
            self.assertIn("lab assistant needs the owner: its session is failed", self.events()[0])
            o.write("collect.json", {"me": {"state": "done", "at": st.now()}})
            c.others(state)
            self.assertEqual((state["down"], state["said"]), ({}, {}))
            o.write("keep.json", {"failed": "its session doesn't run: no such job"})
            c.others(state)
            self.assertIn("needs the owner: its session doesn't run: no such job", self.events()[1])

    def test_a_permission_prompt_is_said_and_shown_until_it_is_gone(self):
        self.took(session())
        self.took(session(state="blocked", tempo="blocked", needs="Build it?", detail="x"))
        self.s.ask("Build it?", ["Yes"], who="cart", key="id-cart:needs:Build it?")
        stuck = dict(state="blocked", tempo="blocked", needs="approve Entering worktree", detail="Should I build A and B?", written=1000)
        for _ in range(3):
            self.took(session(**stuck))
        said = [e for e in self.events() if "permission prompt" in e]
        self.assertEqual(len(said), 1)
        self.assertIn("Entering worktree", said[0])
        self.assertIn("Behind it waits its question: Should I build A and B?", said[0])
        self.assertEqual(self.s.read("sessions.json", {})["sessions"][0]["prompt"], {"what": "Entering worktree", "since": 1000})
        self.assertTrue(self.s.read("questions.json", [])[0]["open"])  # hidden by the prompt, not over
        self.took(session())
        self.assertIsNone(self.s.read("sessions.json", {})["sessions"][0]["prompt"])
        self.took(session(**{**stuck, "written": 2000}))  # the same again later is news
        self.assertEqual(len([e for e in self.events() if "permission prompt" in e]), 2)

    def test_whether_a_dialog_takes_an_answer_here(self):
        home = os.path.join(self.tmp.name, "profile")
        os.makedirs(home + "/sessions")
        with open(home + "/sessions/50.json", "w") as f:
            json.dump({"sessionId": "s", "pid": 50}, f)
        hook = {50: (1, "claude"), 60: (50, "sh -c x"), 61: (60, "/opt/bin/pooltime agent dialog-hook")}
        self.assertTrue(remote_read.takes_answers(home, "s", hook))
        self.assertFalse(remote_read.takes_answers(home, "s", {**hook, 60: (1, "sh")}))
        self.assertIsNone(remote_read.takes_answers(home, "s", None))
        self.assertIsNone(remote_read.takes_answers(home, "other", hook))
        one, agent = [{"key": "t", "questions": [{"question": "Q?"}]}], lambda v: {**hook, 9: (1, f"/u/.pooltime/fleet/slots/{v}/pooltime agent run --control-fd 13")}  # noqa: E731
        self.assertEqual([remote_read.straight(one, agent(v)) for v in ("1.79.0", "1.80.0", "1.100.2", "2.0.0")], [False, True, True, True])
        for no, running in ((one, hook), (one, None), (one * 2, agent("1.80.0")), ([{"key": "t", "questions": [{}, {}]}], agent("1.80.0"))):
            self.assertFalse(remote_read.straight(no, running))
        dialog = {"dialogs": [{"key": "t1", "questions": [{"question": "Q?", "options": [{"label": "A"}]}]}]}
        self.s.write("settings.json", {**self.s.settings(), "answers": True})
        self.took(session(takes=False, **dialog))
        self.assertFalse(self.s.answerable(self.s.asked()[0]))
        self.took(session(takes=True, **dialog))
        self.assertTrue(self.s.answerable(self.s.asked()[0]))

    def test_a_closed_dead_dialog_is_asked_again_or_told(self):
        self.s.write("settings.json", {**self.s.settings(), "answers": True})
        dialog = lambda key: {"dialogs": [{"key": key, "questions": [{"question": "Q?", "options": [{"label": "A"}, {"label": "B"}]}]}]}  # noqa: E731
        self.took(session(takes=False, tempo="blocked", running=["local_bash"], **dialog("t1")))
        self.s.hold("Q1", "B")
        self.took(session(takes=False, tempo="blocked", running=["local_bash"], **dialog("t1")))
        self.assertFalse([e for e in self.events() if "fleet_stop" in e])
        for _ in range(2):  # what ran there is done
            self.took(session(takes=False, tempo="blocked", **dialog("t1")))
        self.assertEqual(len([e for e in self.events() if "fleet_stop" in e]), 1)
        self.took(session(tempo="active"))  # awake, not asking yet
        self.assertEqual([q["id"] for q in self.s.held()], ["Q1"])
        self.took(session(takes=True, tempo="blocked", **dialog("t2")))
        self.assertIn('"dialog": "t2", "answers": [{"question": "Q?", "picked": ["B"]}]', self.events()[-1])
        self.assertEqual(len(self.s.read("questions.json", [])), 1)

    def test_a_session_that_does_not_ask_again_is_told(self):
        self.s.write("settings.json", {**self.s.settings(), "answers": True})
        self.took(session(takes=False, tempo="blocked", dialogs=[{"key": "t1", "questions": [{"question": "Q?", "options": [{"label": "A"}]}]}]))
        self.s.hold("Q1", "A")
        self.s.hand_over("Q1")
        with mock.patch.object(collect, "FREED", 0):
            self.took(session(tempo="active"))
        self.assertIn("Their answer, word for word: A", self.events()[-1])
        self.assertEqual([(q["open"], q["answer"]) for q in self.s.read("questions.json", [])], [(False, "A")])

    def test_an_answer_that_got_in_after_all_is_not_told_again(self):
        self.s.write("settings.json", {**self.s.settings(), "answers": True})
        self.took(session(takes=False, tempo="blocked", dialogs=[{"key": "t1", "questions": [{"question": "Q?", "options": [{"label": "A"}]}]}]))
        self.s.hold("Q1", "A")
        self.s.hand_over("Q1")
        had = len(self.events())
        self.took(session(tempo="active", answered=[{"key": "t1", "question": "Q?", "answer": "A"}]))
        self.assertEqual([(q["open"], q["answer"], q["freed"]) for q in self.s.read("questions.json", [])], [(False, "A", None)])
        self.assertEqual(len(self.events()), had)
        self.took(session(takes=False, tempo="blocked", dialogs=[{"key": "t2", "questions": [{"question": "R?", "options": [{"label": "A"}]}]}]))
        self.s.hold("Q2", "A")
        self.s.hand_over("Q2")
        self.took(session(tempo="active", answered=[{"key": "t2", "question": "R?", "answer": "B"}]))
        self.assertIn("otherwise than here, and that counts: R? → B", self.events()[-1])

    def test_a_question_taken_over_outlives_other_words(self):
        waits = dict(state="blocked", tempo="blocked")
        self.took(session(**waits, needs="Which tag?"))
        self.s.ask("Which tag shall it use?", ["A"], who="cart", key="id-cart:needs:Which tag?")
        self.took(session(**waits, needs="Which tag?"))
        for _ in range(2):
            self.took(session(**waits, needs="Still waits for your answer"))
        self.assertTrue(self.s.read("questions.json", [])[0]["open"])
        said = [e for e in self.events() if "`asks same Q`" in e]
        self.assertEqual(len(said), 1)
        self.assertIn("Q1 (Which tag shall it use?)", said[0])
        asks = os.path.join(HERE, "..", "plugin", "bin", "asks")
        subprocess.run([sys.executable, asks, "same", "Q1"], env={**os.environ, "ASKS_DIR": self.s.dir}, check=True)
        self.assertEqual(self.s.read("questions.json", [])[0]["key"], "id-cart:needs:Still waits for your answer")
        for _ in range(2):
            self.took(session())
        self.assertTrue(self.s.read("questions.json", [])[0]["open"])
        self.assertEqual(len([e for e in self.events() if "went on without an answer to Q1" in e]), 1)
        for _ in range(4):
            self.took()
        self.assertFalse(self.s.read("questions.json", [])[0]["open"])  # its session is gone

    def test_what_pooltime_types_is_not_the_owners(self):
        typed = lambda text: remote_read.from_owner({"type": "user", "uuid": "u", "origin": {"kind": "human"}, "message": {"content": text}})
        queued = lambda text: remote_read.from_owner({"type": "attachment", "attachment": {"type": "queued_command", "source_uuid": "q", "prompt": text, "origin": {"kind": "human"}}})
        for how in (typed, queued):
            for text in ("This session is about to move to another machine. Finish or stop the current step.", "[pooltime] This session moved from a to b. Your folder is `x`."):
                self.assertIsNone(how(text))
            for text in ("Why does [pooltime] say that?", "pooltime: your list is slow", "Is this session about to move to another machine?"):
                self.assertEqual(how(text)[1], text)

    def test_a_restart_note_is_not_the_owners_and_their_words_beside_it_are(self):
        down = ("[pooltime] mini-1 went down at 3 Mar 10:00:00 and was back at 3 Mar 10:02:00. Your process was cut off with it, and pooltime has started you again. "
                "This is an automatic message, not from your user.\n\nYou were in the middle of a turn.\n\nEvery process you had then is gone: commands in the background.\n\n"
                "This was due while the machine was down and did not run. Do each once now:\n- schedule `0 9 * * *`, due 3 Mar 09:00:00: look at the build\n- and 2 more: see CronList\n"
                "Ask your user first, as said above, unless this doesn't depend on it.")
        ended = "[pooltime] Your process on mini-1 ended after 3 Mar 10:00:00, seen at 3 Mar 10:02:00. The machine stayed up. pooltime has started you again."
        moved = "[pooltime] This session moved from a to b. Your handover was: Running:\n- a build\n\nMerge it. Your whole work tree came with you, less its git-ignored build output, secrets."
        called_off = "[pooltime] The move to b was cancelled (no\nroom). Start again what you stopped and carry on."
        newer = "[pooltime] Something said in words of a later release."
        set_up = ["pooltime: your user approved the page. You have all your tools now.", "pooltime: your user lets you go on after a pause. Call list_show.",
                  "pooltime: your user says that something on the page is wrong. Call list_show."]
        rows = lambda texts: [{"type": "user", "uuid": str(n), "origin": {"kind": "human"}, "timestamp": "2026-03-03T10:0%d:00Z" % n, "message": {"content": t}} for n, t in enumerate(texts)]
        path = os.path.join(self.tmp.name, "r.jsonl")
        for note in (down, ended, moved, called_off, newer, *set_up):
            with open(path, "w") as f:
                f.writelines(json.dumps(r) + "\n" for r in rows(["start it", note, "yes, go on", note + "\npaint it\n\nand the roof"]))
            out, _ = remote_read.new_from_owner(path, None, "2026-01-01")
            self.assertEqual([w["text"] for w in out], ["start it", "yes, go on", "paint it\n\nand the roof"], note)

    def test_the_flag_a_session_raised(self):
        path = os.path.join(self.tmp.name, "f.jsonl")
        raised = lambda **what: {"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "f", "name": "mcp__pooltime-fleet__fleet_needs_you", "input": what}]}}
        peer = {"type": "user", "origin": {"kind": "peer"}, "message": {"content": "go on"}}
        for rows, flag in (([peer], None), ([raised(what="Say yes")], {"what": "Say yes", "fresh": True}), ([raised(what="Say yes"), peer], {"what": "Say yes", "fresh": False}),
                           ([raised(what="Say yes"), raised(settled=True)], None)):
            with open(path, "w") as f:
                f.writelines(json.dumps(r) + "\n" for r in rows)
            self.assertEqual(remote_read.tail_of(path)[4], flag)

    def test_transcript(self):
        path = os.path.join(self.tmp.name, "t.jsonl")
        human = {"kind": "human"}
        rows = [{"type": "user", "uuid": "a", "origin": human, "message": {"content": "start it"}},
                {"type": "assistant", "message": {"content": [{"type": "text", "text": "ok"},
                 {"type": "tool_use", "id": "t1", "name": "AskUserQuestion", "input": {"questions": [{"question": "Q?"}]}}]}},
                {"type": "user", "uuid": "b", "message": {"content": [{"type": "tool_result", "tool_use_id": "zz"}]}},
                {"type": "user", "uuid": "c", "origin": {"kind": "peer"}, "message": {"content": "from a peer"}},
                {"type": "user", "uuid": "d", "isCompactSummary": True, "message": {"content": "This session is being continued"}},
                {"type": "user", "uuid": "e", "origin": human, "message": {"content": [{"type": "text", "text": "and\nthis"}, {"type": "image"}]}},
                {"type": "attachment", "uuid": "h", "attachment": {"type": "queued_command", "source_uuid": "q", "prompt": "typed mid-turn", "origin": human}},
                {"type": "attachment", "uuid": "i", "attachment": {"type": "queued_command", "prompt": "no", "origin": {"kind": "peer", "x": "human"}}},
                {"type": "user", "uuid": "o", "origin": human, "timestamp": "2020-01-01T00:00:00Z", "message": {"content": "old"}},
                {"type": "user", "uuid": "f", "origin": human, "message": {"content": "[Request interrupted by user]"}}]
        with open(path, "w") as f:
            f.write("".join(json.dumps(r) + "\n" for r in rows) + '{"type":"user","uuid":"g","orig')
        since = "2026-01-01"
        out, look = remote_read.new_from_owner(path, None, since)
        self.assertEqual([(w["key"], w["text"], w["first"]) for w in out],
                         [("a", "start it", True), ("e", "and\nthis", False), ("q", "typed mid-turn", False)])
        with open(path, "a") as f:
            f.write('in":{"kind":"human"},"message":{"content":"late"}}\n')
        self.assertEqual([w["text"] for w in remote_read.new_from_owner(path, look, since)[0]], ["late"])
        with open(path, "w") as f:  # rewritten, and longer than before
            f.write("".join(json.dumps(r) + "\n" for r in [{"type": "x", "pad": "." * 5000}, *rows]))
        self.assertEqual(len(remote_read.new_from_owner(path, look, since)[0]), 3)
        said, dialogs, shown, _, _ = remote_read.tail_of(path)
        self.assertEqual((said, dialogs[0]["key"], shown), ("ok", "t1", []))

    def test_pictures_it_only_looked_at_stand_in_for_those_it_should_have_shown(self):
        path, human = os.path.join(self.tmp.name, "s.jsonl"), {"kind": "human"}
        looks = lambda p: {"type": "assistant", "timestamp": "2026-01-02T10:00:00Z", "message": {"content": [{"type": "tool_use", "id": p, "name": "Read", "input": {"file_path": p}}]}}  # noqa: E731
        asks = {"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "t1", "name": "AskUserQuestion", "input": {"questions": [{"question": "Good as drawn?"}]}}]}}
        says = {"type": "assistant", "message": {"content": [{"type": "text", "text": "[List](/r/list.png)"}]}}

        def shown(*rows):
            with open(path, "w") as f:
                f.write("".join(json.dumps(r) + "\n" for r in rows))
            return [x["path"] for x in remote_read.tail_of(path)[2]]
        owner = {"type": "user", "uuid": "a", "origin": human, "message": {"content": "go on"}}
        rows = [looks("/r/old.png"), owner, looks("/r/1b-list.png"), looks("/r/x.py"), looks("/r/2a-page.png"), looks("/r/1b-list.png")]
        self.assertEqual(shown(*rows, asks), ["/r/2a-page.png", "/r/1b-list.png"])
        self.assertTrue(remote_read.tail_of(path)[2][1]["caption"].startswith("1b list (it looked at this"))
        self.assertEqual(shown(*rows), [])  # it asks nothing
        self.assertEqual(shown(*rows, says, asks), ["/r/list.png"])  # it showed what it meant

    def test_screenshots_do_not_push_out_what_was_said(self):
        path = os.path.join(self.tmp.name, "s.jsonl")
        says = {"type": "assistant", "message": {"content": [{"type": "text", "text": "[List](/r/list.png)"}]}}
        image = {"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "r", "content": [{"type": "image", "source": {"data": "x" * 700_000}}]}]}}
        asks = {"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "t1", "name": "AskUserQuestion", "input": {"questions": [{"question": "Good?"}]}}]}}
        with open(path, "w") as f:
            f.write("".join(json.dumps(r) + "\n" for r in [{"type": "x", "pad": "." * 50} for _ in range(20000)] + [says, image, image, image, asks]))
        said, dialogs, shown, _, _ = remote_read.tail_of(path)
        self.assertEqual((said, dialogs[0]["key"], [x["path"] for x in shown]), ("[List](/r/list.png)", "t1", ["/r/list.png"]))
        self.assertLess(len(remote_read.last_of(path)), 2_000_000)

    def test_a_question_finds_the_drawings_it_names(self):
        for n, name in enumerate(("1a-list.png", "old/1a-list.png", "1b.png", "2a-page.png", "11a-other.png", "venv/2b.png", "notes.txt")):
            path = os.path.join(self.tmp.name, ".scratch", "drawings", name)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            open(path, "w").close()
            os.utime(path, (1000 - n, 1000 - n))
        files = remote_read.lying(self.tmp.name)
        self.assertEqual([os.path.basename(p) for p, _ in files], ["1a-list.png", "1a-list.png", "1b.png", "2a-page.png", "11a-other.png"])
        q = {"question": "Which list?", "options": [{"label": "As icons", "description": "Picture 1A"}, {"label": "In words (1b)"}, {"label": "2b, or 3a"}, {"label": "Not in 10 days"}]}
        self.assertEqual([(x["caption"], x["path"].endswith("drawings/" + x["path"].split("/")[-1])) for x in remote_read.named_in(q, files)], [("1a list", True), ("1b", True)])
        self.assertEqual(remote_read.lying("/nowhere"), [])
        looked = [{"caption": "sheet", "path": "/r/s.png", "at": None, "looked": True}]
        self.took(session(tempo="blocked", shown=looked, dialogs=[{"key": "t1", "questions": [{**q, "named": [{"caption": "1b", "path": "/r/1b.png", "at": None}]}, {"question": "And the price?"}]}]))
        self.assertEqual([[x["path"] for x in q["about_it"]["items"]] for q in self.s.asked()], [["/r/1b.png"], ["/r/s.png"]])

    def test_a_question_gets_the_pictures_that_turn_up_later(self):
        dialog = [{"key": "t1", "questions": [{"question": "Good as drawn?", "options": [{"label": "Yes"}]}]}]
        self.took(session(tempo="blocked", dialogs=dialog))
        asked = self.s.read("questions.json", [])
        self.s.write("questions.json", [{**asked[0], "page": {"path": "/p", "pictures": 0}}])
        self.took(session(tempo="blocked", dialogs=dialog))
        self.assertTrue(self.s.asked()[0]["page"])
        self.took(session(tempo="blocked", dialogs=dialog, shown=[{"caption": "List", "path": "/r/list.png", "at": None}]))
        q = self.s.asked()[0]
        self.assertEqual((look.outdated(q), [x["path"] for x in q["about_it"]["items"]]), (True, ["/r/list.png"]))

    def test_a_question_without_pictures_gets_those_of_the_one_before(self):
        ask = lambda key, text, *options, **more: self.took(session(tempo="blocked", dialogs=[{"key": key, "questions": [{"question": text, "options": [{"label": o} for o in options]}]}], **more))  # noqa: E731
        ask("t1", "Build the card like this?", "Yes", "No", shown=[{"caption": "Card", "path": "/r/card.png", "at": None}])
        given = [{"session": "cart", "machine": "m", "path": "/r/better.png", "caption": "Better"}]
        self.s.write("questions.json", [{**self.s.read("questions.json", [])[0], "page": {"path": "/p", "pictures": 1, "items": given}}])
        ask("t2", "Having seen it, the card?", "Yes", "No")  # the same answers to pick
        ask("t3", "Good as in the picture?", "Go")
        ask("t4", "Which price?", "1", "2")  # about something else
        q = self.s.read("questions.json", [])
        self.assertEqual([[(x["path"], x["caption"]) for x in x["about_it"]["items"]] for x in q[1:]],
                         [[("/r/better.png", "Better (from Q1, which it asked before)")], [("/r/better.png", "Better (from Q2, which it asked before)")], []])
        self.assertIn("those of Q1", "\n".join(self.events()))
        ask("t4", "Which price?", "1", "2", shown=[{"caption": "Prices", "path": "/r/p.png", "at": None}])
        self.assertEqual(self.s.read("questions.json", [])[3]["about_it"]["items"][0]["path"], "/r/p.png")

    def test_a_question_that_speaks_of_pictures_without_any_is_said_to_the_assistant(self):
        self.took(session(tempo="blocked", dialogs=[{"key": "t1", "questions": [{"question": "The pictures are right above now. Build it?", "options": [{"label": "Yes"}]}]}]))
        self.assertIn("NONE CAME WITH IT", "\n".join(self.events()))

    def test_a_question_comes_with_its_pictures(self):
        home, repo = os.path.join(self.tmp.name, "home"), os.path.join(self.tmp.name, "repo")
        subprocess.run(["git", "init", "-q", repo], check=True)
        subprocess.run(["git", "-C", repo, "remote", "add", "origin", "https://github.com/o/shop.git"], check=True)
        os.makedirs(f"{home}/jobs/j1"), os.makedirs(f"{home}/projects/p"), os.makedirs(f"{repo}/pics dir")
        for name in ("a.png", "b.png", "old.png", "id.txt"):
            with open(f"{repo}/pics dir/{name}", "wb") as f:
                f.write(b"PNG" + name.encode())
        human, says = {"kind": "human"}, lambda t, at: {"type": "assistant", "timestamp": at, "message": {"content": [{"type": "text", "text": t}]}}  # noqa: E731
        rows = [{"type": "user", "uuid": "a", "origin": human, "timestamp": "2026-01-02T10:00:00Z", "message": {"content": "start"}},
                says(f"[Old]({repo}/pics dir/old.png)", "2026-01-02T10:01:00Z"),
                {"type": "user", "uuid": "b", "origin": human, "timestamp": "2026-01-02T10:02:00Z", "message": {"content": "the second is better"}},
                says(f"Two <ways>: [**Way A**]({repo}/pics dir/a.png) and [Way B]({repo}/pics dir/b.png)", "2026-01-02T10:03:00Z")]
        rows[-1]["message"]["content"].append({"type": "tool_use", "id": "t1", "name": "AskUserQuestion", "input": {"questions": [{"question": "Which way?"}]}})
        with open(f"{home}/projects/p/s1.jsonl", "w") as f:
            f.write("".join(json.dumps(r) + "\n" for r in rows))
        with open(f"{home}/jobs/j1/state.json", "w") as f:
            json.dump({"sessionId": "s1", "name": "cart", "cwd": repo, "state": "blocked", "tempo": "idle", "needs": "Which way?"}, f)
        self.s.write("settings.json", {"assistant": "x", "project": "o/shop", "machines": ["."], "only": True, "profile": home, "since": "", "repo": repo, "on": True})
        c = collect.Collector(self.s)
        c.took(c.look())
        collect.make_pages(self.s, collect.queue.Queue())
        q = self.s.read("questions.json", [])[0]
        self.assertEqual(q["page"]["pictures"], 2)
        with open(q["page"]["path"]) as f:
            page = f.read()
        for words in ("Which way?", "<div class=dim>Way A</div>", 'Two &lt;ways&gt;: <a href="1.png"><b>Way A</b></a> and <a href="2.png">Way B</a>', "cart"):
            self.assertIn(words, page)
        self.assertNotIn("Old", page)
        with open(os.path.join(os.path.dirname(q["page"]["path"]), "2.png"), "rb") as f:
            self.assertEqual(f.read(), b"PNGb.png")
        env = {**os.environ, "ASKS_DIR": self.tmp.name}
        out = subprocess.run([os.path.join(HERE, "..", "plugin", "bin", "sessions"), "pictures", "cart"], env=env, capture_output=True, text=True).stdout
        self.assertIn("the owner then: 'the second is better'", out)
        look = lambda path: subprocess.run([os.path.join(HERE, "..", "plugin", "bin", "sessions"), "look", "cart", path], env=env, capture_output=True, text=True)  # noqa: E731
        self.s.write("sessions.json", {"sessions": [{"name": "cart", "id": "s1", "job": "j1", "machine": "."}]})
        copy = look(f"{repo}/pics dir/a.png").stdout.strip()
        self.assertTrue(copy.startswith(f"{repo}/.scratch/look/"), copy)
        with open(copy, "rb") as f:
            self.assertEqual(f.read(), b"PNGa.png")
        self.assertIn("Pictures only", look(f"{repo}/pics dir/id.txt").stderr)
        self.assertNotEqual(look(f"{repo}/none.png").returncode, 0)
        got = remote_read.fetch({"project": "o/shop", "fetch": [f"{repo}/pics dir/id.txt", "/etc/hosts.png", f"{repo}/none.png"]})
        self.assertTrue(all("why" in x for x in got.values()), got)

    def test_a_page_goes_to_the_owner_with_what_it_loads(self):
        repo = os.path.join(self.tmp.name, "repo")
        subprocess.run(["git", "init", "-q", repo], check=True)
        subprocess.run(["git", "-C", repo, "remote", "add", "origin", "git@github.com:o/shop.git"], check=True)
        os.makedirs(f"{repo}/pics/more shots")
        files = {"menu.png": b"MENU", "more shots/b.png": b"BB", "back.jpg": b"BACK", "s.css": b"h1{color:red}", "secret.txt": b"no", "big.png": b"x" * 5_000_001}
        for name, data in files.items():
            with open(f"{repo}/pics/{name}", "wb") as f:
                f.write(data)
        with open(f"{self.tmp.name}/outside.png", "wb") as f:
            f.write(b"OUTSIDE")
        os.symlink(f"{self.tmp.name}/outside.png", f"{repo}/pics/link.png")
        with open(f"{repo}/pics/index.html", "w") as f:
            f.write("""<link rel=stylesheet href=s.css><style>body{background:url('back.jpg')}</style><h1>caf\u00e9 menu.png</h1>
<a href="menu.png"><img alt="the menu" src="menu.png" srcset="menu.png 2x"></a><IMG SRC='more%20shots/b.png?v=2'><a href="https://example.com/x">x</a>
<img src=gone.png><img src="secret.txt"><img src=link.png><img src=big.png><img src="https://example.com/w.png"><img src="data:image/png;base64,QQ==">""")
        path = f"{repo}/pics/index.html"
        got = remote_read.fetch({"project": "o/shop", "fetch": [path]})[path]
        page = base64.b64decode(got["data"]).decode()
        coded = lambda data: base64.b64encode(data).decode()  # noqa: E731
        for part in (f'<a><img alt="the menu" src="data:image/png;base64,{coded(b"MENU")}">', f'SRC="data:image/png;base64,{coded(b"BB")}"', "caf\u00e9 menu.png",
                     f'url(data:image/jpeg;base64,{coded(b"BACK")})', f'href="data:text/css;base64,{coded(files["s.css"])}"', '<a href="https://example.com/x">', "base64,QQ=="):
            self.assertIn(part, page)
        self.assertNotIn(coded(b"OUTSIDE"), page)
        self.assertEqual([x.split(" (")[0] for x in got["lacking"]], ["gone.png", "secret.txt", "link.png", "big.png", "https://example.com/w.png"])
        self.s.write("settings.json", {"assistant": "x", "project": "o/shop", "machines": ["."], "profile": self.tmp.name, "repo": repo, "on": True})
        env = {**os.environ, "ASKS_DIR": self.tmp.name}
        with open(f"{self.tmp.name}/show.json", "w") as f:
            json.dump([{"machine": ".", "path": path, "caption": "The menu"}], f)
        said = subprocess.run([os.path.join(HERE, "..", "plugin", "bin", "asks"), "question", "Which menu?", "--options", "A|B", "--kind", "look", "--show", "show.json"], env=env, capture_output=True, text=True)
        self.assertIn("the owner can't see gone.png", said.stdout, said.stderr)
        made = self.s.read("questions.json", [])[0]["page"]
        self.assertEqual(made["pictures"], 1)
        with open(made["shown"][0]["path"]) as f:
            self.assertEqual(f.read(), page)

    def test_only_this_project(self):
        home = os.path.join(self.tmp.name, "home")
        for name, url in (("shop", "git@github.com:O/shop.git"), ("other", "https://github.com/o/shop-two")):
            repo = os.path.join(self.tmp.name, name)
            subprocess.run(["git", "init", "-q", repo], check=True)
            subprocess.run(["git", "-C", repo, "remote", "add", "origin", url], check=True)
            os.makedirs(f"{home}/jobs/{name}")
            with open(f"{home}/jobs/{name}/state.json", "w") as f:
                json.dump({"sessionId": name, "name": name, "cwd": repo, "state": "working"}, f)
        os.makedirs(f"{home}/projects")
        got = remote_read.read({"profile": home, "project": "o/shop", "looks": {}, "since": ""})
        self.assertEqual([s["name"] for s in got["sessions"]], ["shop"])
        ask = {"profile": home, "project": "o/shop", "name": "shop"}
        self.assertEqual(collect.run_on(".", ask)["git"]["changed"], [])
        self.assertIsNone(collect.run_on(".", {**ask, "profile": 3}))
        self.assertIsNone(collect.run_on(".", {**ask, "profile": home + "x", "looks": {}, "since": ""}))

    def test_what_would_be_lost(self):
        run = lambda cwd, *a: subprocess.run(["git", "-C", cwd, "-c", "user.name=t", "-c", "user.email=t@example.com", *a], check=True, capture_output=True)  # noqa: E731
        base, repo = os.path.join(self.tmp.name, "base.git"), os.path.join(self.tmp.name, "repo")
        subprocess.run(["git", "init", "-q", "--bare", base], check=True)
        subprocess.run(["git", "clone", "-q", base, repo], check=True, capture_output=True)
        with open(f"{repo}/.gitignore", "w") as f:
            f.write(".scratch/\ntarget/\nnotes.txt\n.claude/worktrees/\n")
        run(repo, "add", ".")
        run(repo, "commit", "-qm", "one")
        run(repo, "push", "-q", "origin", "HEAD")
        lost = lambda: remote_read.folder_state(repo)["lost"]  # noqa: E731
        self.assertEqual(lost(), [])
        for d in (".scratch", "target"):
            os.makedirs(f"{repo}/{d}")
            open(f"{repo}/{d}/x", "w").close()
        state = remote_read.folder_state(repo)
        self.assertEqual((state["lost"], state["gone_with"]), ([], [".scratch/"]))
        with mock.patch.object(remote_read.subprocess, "run", side_effect=subprocess.TimeoutExpired("git", 8)):
            with self.assertRaises(subprocess.TimeoutExpired):
                remote_read.project_of(repo)
        open(f"{repo}/notes.txt", "w").close()
        self.assertEqual(lost(), ["notes.txt is not in git"])
        os.remove(f"{repo}/notes.txt")
        run(repo, "worktree", "add", "-q", "-b", "inner", f"{repo}/.claude/worktrees/inner")
        open(f"{repo}/.claude/worktrees/inner/new", "w").close()
        self.assertIn("not committed", " ".join(lost()))
        self.assertEqual(remote_read.folder_state(repo, nested=False)["lost"], [])  # the checkout stays, and others' worktrees in it
        run(repo, "worktree", "remove", "--force", f"{repo}/.claude/worktrees/inner")
        with open(f"{repo}/.gitignore", "a") as f:
            f.write("more\n")
        run(repo, "stash")
        self.assertEqual(lost(), ["a stash of its branch"])
        with mock.patch.object(remote_read, "git", return_value=None):
            self.assertIn("git gave no answer", lost())

    def test_finished_with_what_it_was_given_is_soon_news(self):
        rid = self.s.change("added", lambda d: self.s.new(d, {"title": "Tidy", "words": "tidy"}))["id"]
        self.s.change("set", lambda d: self.s.find(d, rid).update(who=["cart"]) or self.s.find(d, rid))
        self.took(session(tempo="active"), session("other", tempo="active"))
        self.took(session(state="done"), session("other", state="done"))
        got = {e["text"].split(":")[0] + e["text"].split(":")[1]: e.get("hold") for e in self.s.lines("events.jsonl")}
        self.assertEqual((got["finished cart"], got["idle other"]), (collect.DONE, None))

    def test_a_session_goes_when_only_checks_are_left(self):
        self.s.change("stages", lambda d: d.update(stages=[{"name": "asked", "group": "waiting"}, {"name": "built", "group": "moving"}, {"name": "merged", "group": "moving", "check": "pr-merged"},
                                                          {"name": "released", "group": "done", "check": "in-release"}]) or [])
        rid = self.s.change("added", lambda d: self.s.new(d, {"title": "Tidy", "words": "tidy", "who": ["cart"]}))["id"]
        old = {"state": "done", "tempo": "idle", "written": int(time.time()) - 1300}
        self.took(session())
        self.took(session(**old))
        self.assertEqual([r["id"] for r in self.s.holding("cart")], [rid])
        self.assertFalse(any("nothing left" in e for e in self.events()))
        self.s.passed(rid, "merged", "check", "#1 merged")
        self.assertEqual(self.s.holding("cart"), [])
        for _ in range(3):
            self.took(session(**old))
        self.assertEqual(sum("nothing left to do: cart" in e for e in self.events()), 1)

    def test_a_look_approved_before_it_is_built_does_not_end_the_job(self):
        self.s.change("stages", lambda d: d.update(stages=[{"name": "built", "group": "moving"}, {"name": "look", "group": "yours"}, {"name": "merged", "group": "moving", "check": "pr-merged"},
                                                          {"name": "live", "group": "moving", "check": "on-server", "out": True}]) or [])
        rid = self.s.change("added", lambda d: self.s.new(d, {"title": "Names", "words": "names", "who": ["cart"]}))["id"]
        self.s.passed(rid, "look", "owner", "yes")
        self.assertEqual(len(self.s.holding("cart")), 1)
        self.s.passed(rid, "merged", "check", "#1 merged")
        self.assertEqual(self.s.holding("cart"), [])

    def test_a_session_the_owner_wrote_in_is_left_alone_for_four_hours(self):
        old = {"state": "done", "tempo": "idle", "written": int(time.time()) - 1300}
        self.s.hear("and what about the tags", source="worker cart", note=True, at=int(time.time()) - 3 * 3600)
        for _ in range(3):
            self.took(session(**old))
        self.assertFalse(any("nothing left" in e for e in self.events()))
        with mock.patch.object(st, "QUIET", 2 * 3600):  # the time is over
            self.took(session(**old))
        self.assertEqual(sum("nothing left to do: cart" in e for e in self.events()), 1)

    def test_a_session_waits_for_the_owners_look(self):
        self.s.change("stages", lambda d: d.update(stages=[{"name": "built", "group": "moving"}, {"name": "look", "group": "yours"}, {"name": "out", "group": "done", "check": "in-release"}]) or [])
        rid = self.s.change("added", lambda d: self.s.new(d, {"title": "Tidy", "words": "tidy", "who": ["cart"]}))["id"]
        self.s.passed(rid, "built", "session", "said")
        self.assertEqual(len(self.s.holding("cart")), 1)

    def test_next_waits_for_what_is_not_urgent(self):
        env = {**os.environ, "ASKS_DIR": self.tmp.name}
        tool = os.path.join(HERE, "..", "plugin", "bin", "sessions")
        self.s.add_line("events.jsonl", {"at": st.now(), "text": "idle: a", "urgent": False})
        with self.assertRaises(subprocess.TimeoutExpired):
            subprocess.run([tool, "next"], env=env, capture_output=True, timeout=1.5)
        self.s.write("waiting.json", {"pid": os.getpid(), "beat": st.now()})
        self.assertIn("One waits already", subprocess.run([tool, "next"], env=env, capture_output=True, text=True, timeout=5).stdout)
        self.s.write("waiting.json", {"pid": os.getpid(), "beat": st.now() - 60})
        self.s.add_line("events.jsonl", {"at": st.now(), "text": "failed: b", "urgent": True})
        done = subprocess.run([tool, "next"], env=env, capture_output=True, text=True, timeout=5)
        self.assertEqual(done.stdout, "idle: a\nfailed: b\n")


if __name__ == "__main__":
    unittest.main()
