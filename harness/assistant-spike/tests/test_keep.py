import json, os, subprocess, sys, tempfile, time, unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path[:0] = [os.path.join(HERE, "..", "plugin", "lib"), os.path.join(HERE, "..", "plugin", "hooks")]
import keep, stop  # noqa: E402
from store import Store, now  # noqa: E402

SESSIONS = os.path.join(HERE, "..", "plugin", "bin", "sessions")
JOB, SID = "ab12cd34", "ab12cd34-0000-4000-8000-000000000000"


def ended():
    """The number of a process that has ended."""
    p = subprocess.Popen(["true"])
    p.wait()
    return p.pid


class Keep(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.home, self.plugin = os.path.join(self.tmp.name, "home"), os.path.join(self.tmp.name, "plugin")
        for d in ("sessions", f"jobs/{JOB}", "projects/x"):
            os.makedirs(os.path.join(self.home, d))
        for f in keep.ROLE:
            os.makedirs(os.path.dirname(os.path.join(self.plugin, f)), exist_ok=True)
            open(os.path.join(self.plugin, f), "w").close()
        self.s = Store(os.path.join(self.tmp.name, "shop"))
        self.s.write("settings.json", {"on": True, "job": JOB, "profile": self.home, "assistant": "shop assistant", "repo": self.tmp.name})
        self.ran, self.fails = [], False
        patch = mock.patch.object(keep, "run", self.run_)
        patch.start()
        self.addCleanup(patch.stop)
        self.up()

    def run_(self, command, **more):
        if command[0] == "ps":
            return subprocess.CompletedProcess(command, 0, "", "")
        self.ran.append(command)
        return subprocess.CompletedProcess(command, int(self.fails), "", "no such job" if self.fails else "")

    def put(self, path, value):
        with open(os.path.join(self.home, path), "w") as f:
            json.dump(value, f)

    def up(self, status="shell", job=(), here=(), waits=True, started=60):
        me = os.getpid()
        self.put("sessions/1.json", {"pid": me, "jobId": JOB, "sessionId": SID, "status": status, "startedAt": (time.time() + started) * 1000})
        self.put(f"jobs/{JOB}/state.json", {"sessionId": SID, "fan": [{"label": "sessions next"}], "inFlight": {"tasks": 1}, **dict(job)})
        self.s.write("here.json", {"at": now(), "pid": me, "busy": False, "draft": False, "used": 0, **dict(here)})
        self.s.write("waiting.json", {"pid": me, "beat": now() if waits else now() - 1000, "of": me})

    def gone(self):
        self.put("sessions/1.json", {"pid": ended(), "jobId": JOB, "sessionId": SID, "status": "shell", "startedAt": 0})

    def look(self, later=0):
        with mock.patch.object(keep, "now", lambda: now() + later):
            return keep.look(self.s, lambda store, sid: self.ran.append(["resume", sid]), self.plugin)

    def test_up_is_left_alone(self):
        self.assertIsNone(self.look())
        self.assertEqual(self.ran, [])

    def test_down_is_started_again_once_claude_code_did_not(self):
        self.gone()
        self.assertIsNone(self.look())  # Claude Code brings back one that crashed by itself
        self.assertIn("doesn't run", self.look(60))
        self.assertEqual(self.ran, [["claude", "respawn", JOB]])
        self.look(120)
        self.assertEqual(len(self.ran), 1)  # it may take a moment
        self.up()
        self.look(180)
        self.assertEqual((self.s.read("keep.json", {})["tries"], self.s.lines("keep.log")[-1]["what"]), ([], "up again, and it waits for news"))

    def test_a_number_that_is_another_process_now(self):
        self.put("sessions/1.json", {"pid": os.getpid(), "jobId": JOB, "procStart": "Tue Dec 29 22:46:58 2020"})
        with mock.patch.object(keep, "run", lambda *a, **k: subprocess.CompletedProcess(a, 0, "Tue Dec 29 22:46:59 2026\n", "")):
            self.assertIsNone(keep.process(self.home, JOB))

    def test_a_removed_job_comes_back_from_its_conversation(self):
        self.look()
        self.gone()
        os.remove(os.path.join(self.home, f"jobs/{JOB}/state.json"))
        self.look()
        self.look(60)
        self.assertEqual(self.ran, [["resume", SID]])

    def test_off_or_moved_is_left_alone(self):
        self.gone()
        self.s.write("collect.json", {"me": {"machine": "m2"}})
        self.look(), self.look(60)
        self.s.write("collect.json", {})
        self.s.write("keep.json", {"job": JOB, "sid": SID})
        self.put("sessions/9.json", {"pid": os.getpid(), "sessionId": SID, "pooltimePeer": True})
        self.look(), self.look(60)
        os.remove(os.path.join(self.home, "sessions/9.json"))
        self.s.write("settings.json", {**self.s.settings(), "on": False})
        self.look(), self.look(60)
        self.assertEqual(self.ran, [])

    def test_the_owner_hears_of_it_once_and_only_when_it_did_not_work(self):
        self.gone()
        self.fails = True
        for minute in range(60):
            self.look(60 * minute)
        told = [c for c in self.ran if c[1] == "--bg"]
        self.assertEqual(len(told), 1)  # nobody could be told while `claude` itself fails: again in an hour
        self.assertIsNone(self.s.read("keep.json", {})["told"])
        self.look(3600 * 2)
        self.assertEqual(len([c for c in self.ran if c[1] == "--bg"]), 2)
        self.ran.clear()
        self.s.write("keep.json", {})
        self.fails = False
        for minute in range(60):
            self.look(60 * minute)
        told = [c for c in self.ran if c[1] == "--bg"]
        self.assertEqual(len(told), 1)
        self.assertIn("doesn't run", told[0][-1])
        self.assertEqual(self.ran.index(told[0]), 3)
        self.assertLessEqual(len(self.ran), 6)  # then hourly
        self.up()
        self.look(3700)
        self.assertIsNone(self.s.read("keep.json", {})["failed"])

    def test_the_other_assistant_tells_it_when_it_is_up(self):
        other = Store(os.path.join(self.tmp.name, "lab"))
        self.put("sessions/2.json", {"pid": os.getpid(), "jobId": "11112222", "status": "shell"})
        other.write("settings.json", {"on": True, "job": "11112222", "profile": self.home})
        other.write("waiting.json", {"pid": os.getpid(), "beat": now(), "of": os.getpid()})
        self.s.write("settings.json", {**self.s.settings(), "watch_over": [other.dir]})
        self.assertEqual((keep.tell(self.s, "x"), self.ran), ("the other assistant", []))
        other.write("waiting.json", {})
        self.assertEqual(keep.tell(self.s, "x"), "a session of its own")

    def test_one_that_no_longer_waits(self):
        self.up(status="idle", waits=False)
        self.look()
        self.look(600)
        self.assertEqual(self.ran, [])  # its own part starts it to wait again
        self.up(status="idle", waits=False, here={"draft": True})
        self.look(1000)
        self.assertEqual(self.ran, [])
        self.up(status="idle", waits=False)
        self.assertIn("doesn't wait", self.look(1000))
        for status in ("busy", "waiting"):
            self.up(status=status, waits=False)
            self.look(5000)
        self.assertEqual(len(self.ran), 1)

    def test_a_new_role_waits_for_a_quiet_moment(self):
        old = {"started": -60}
        for why, more in {"turn": {"status": "busy"}, "dialog": {"status": "waiting"}, "it is in": {"here": {"busy": True}}, "open": {"job": {"needs": "answer: Which?"}},
                          "a dialog": {"job": {"block": {"questions": []}, "needs": "approve Bash"}}, "typed": {"here": {"draft": True}}, "owner is at it": {"here": {"used": now() - 60}},
                          "doesn't say": {"here": {"at": now() - 100}}, "say what": {"here": {"pid": 1}}, "something else": {"job": {"fan": [{"label": "sessions next"}, {"label": "gh"}]}},
                          "else runs": {"job": {"inFlight": {"tasks": 2}}}}.items():
            self.up(**{**old, **more})
            self.assertIsNone(self.look(), why)
            self.assertIn(why, self.s.read("keep.json", {})["not_now"])
        self.up(**old)
        with open(os.path.join(self.home, f"projects/x/{SID}.jsonl"), "w"):
            pass
        self.look()
        self.assertIn("just now", self.s.read("keep.json", {})["not_now"])
        os.utime(os.path.join(self.home, f"projects/x/{SID}.jsonl"), (1, 1))
        mid, _ = self.s.hear("Fix the cart")
        self.look()
        self.assertIn("owner is at it", self.s.read("keep.json", {})["not_now"])
        with mock.patch.object(keep, "LEFT", 0):
            self.look()
            self.assertIn("isn't sorted", self.s.read("keep.json", {})["not_now"])
            self.s.sort(mid, {"left_out": [{"quote": "Fix the cart", "why": "test"}]})
            self.assertEqual(self.ran, [])
            self.assertIn("new role", self.look())
            self.assertIsNone(self.look(60))
        self.assertEqual(self.ran, [["claude", "respawn", JOB]])
        self.up()
        self.look()
        self.assertIsNone(self.s.read("keep.json", {})["old"])

    def test_a_role_that_never_gets_there_is_said_once(self):
        self.up(started=-60, status="busy")
        self.look()
        for hours in (10, 25, 26, 40):
            self.look(hours * 3600)
        self.assertEqual(len(self.ran), 1)
        self.assertIn("new role doesn't reach it: it is in a turn", self.ran[0][-1])


class Listening(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.s = Store(self.tmp.name)
        self.s.write("settings.json", {"on": True})
        self.session = subprocess.Popen(["sleep", "60"])
        self.addCleanup(self.session.wait)
        self.addCleanup(self.session.kill)

    def next(self, of=None, wait=True):
        env = {**os.environ, "ASKS_DIR": self.tmp.name, "CLAUDE_PID": str(of or self.session.pid)}
        p = subprocess.Popen([sys.executable, "-I", SESSIONS, "next"], env=env, stdout=subprocess.PIPE, text=True)
        self.addCleanup(p.stdout.close)
        self.addCleanup(p.wait)
        self.addCleanup(p.kill)
        return p.communicate(timeout=20)[0] if wait else p

    def news(self, text):
        self.s.add_line("events.jsonl", {"at": now(), "text": text, "urgent": True})

    def listening(self, p):
        for _ in range(100):
            if self.s.read("waiting.json", {}).get("pid") == p.pid:
                return
            time.sleep(0.05)
        self.fail("it doesn't wait")

    def test_what_waited_for_an_ended_session_takes_no_news(self):
        old = self.next(wait=False)
        self.listening(old)
        self.session.kill()
        self.session.wait()
        self.news("banana")
        self.assertFalse(self.s.waits(os.getpid()))
        self.assertIn("banana", self.next(of=os.getpid()))  # at once, though the old one is still there
        said = old.communicate(timeout=20)[0]
        self.assertIn("has ended", said)
        self.assertNotIn("banana", said)

    def test_news_a_session_died_with_is_given_again_and_read_news_is_not(self):
        self.news("one")
        self.assertIn("one", self.next())
        self.news("two")
        self.assertEqual(self.next().strip(), "two")
        self.news("three")
        said = self.next(of=os.getpid()).splitlines()
        self.assertEqual((said[0][:12], said[1:]), ("Some of this", ["two", "three"]))

    def test_a_second_one_of_the_same_session_leaves(self):
        first = self.next(wait=False)
        self.listening(first)
        self.assertIn("One waits already", self.next())

    def test_here_says_whether_anybody_waits_for_this_session(self):
        def here(of):
            return subprocess.run([sys.executable, "-I", SESSIONS, "here", "idle", "empty", "5"], env={**os.environ, "ASKS_DIR": self.tmp.name, "CLAUDE_PID": str(of)}).returncode
        self.assertEqual(here(os.getpid()), 3)
        self.s.write("waiting.json", {"pid": os.getpid(), "beat": now(), "of": os.getpid()})
        self.assertEqual((here(os.getpid()), here(self.session.pid)), (0, 3))
        self.assertEqual({**self.s.read("here.json", {}), "at": 0}, {"at": 0, "pid": self.session.pid, "busy": False, "draft": False, "used": 5})

    def test_the_end_of_a_turn_asks_for_one_of_this_session(self):
        self.s.write("waiting.json", {"pid": os.getpid(), "beat": now(), "of": self.session.pid})
        for of, want in ((self.session.pid, None), (os.getpid(), "watch")):
            with mock.patch.dict(os.environ, {"CLAUDE_PID": str(of)}):
                self.assertEqual(stop.reason(self.s, False, None)[0], want)


if __name__ == "__main__":
    unittest.main()
