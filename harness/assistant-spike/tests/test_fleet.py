import os, subprocess, sys, tempfile, unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path[:0] = [os.path.join(HERE, "..", "plugin", "lib"), HERE]
import collect, fleet, store as st  # noqa: E402
from store import Store  # noqa: E402
from test_collect import session  # noqa: E402

HOUR = 3600


class Fleet(unittest.TestCase):
    """The collector on a made-up fleet: `there` is what the fleet lists, `runs` what runs on a machine that answers."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.s = Store(self.tmp.name)
        self.s.write("settings.json", {"assistant": "shop assistant", "project": "o/shop", "profile": "~/p", "since": "", "machines": [".", "m1"], "on": True,
                                       "backup": "~/copy", "backup_on": "m1", "model": "opus"})
        self.t, self.there, self.runs, self.asked, self.full, self.bare, self.copies = 1_800_000_000, {"m1": "K1"}, {".": [session()], "m1": [session("far")]}, 0, set(), set(), []
        for where, name, fake in ((fleet, "listed", self.listed), (collect, "run_on", self.run_on), (collect, "send_copy", self.send_copy)):
            patch = mock.patch.object(where, name, fake)
            patch.start()
            self.addCleanup(patch.stop)
        for where in (fleet, collect, st):
            patch = mock.patch.object(where, "now", lambda: self.t)
            patch.start()
            self.addCleanup(patch.stop)

    def listed(self):
        self.asked += 1
        return None if self.there is None else {n: {"key": k, "local": n == "laptop"} for n, k in self.there.items()}

    def run_on(self, machine, ask, limit=20):
        return {"sessions": self.runs[machine], **({"bare": True} if machine in self.bare else {})} if machine in self.runs else None

    def send_copy(self, store, machine):
        if machine in self.full or machine not in self.runs:
            raise OSError(f"the copy to {machine} failed")
        self.copies.append(machine)

    def look(self, times=1, every=60):
        for _ in range(times):
            c = collect.Collector(self.s)
            c.took(c.look())
            self.t += every

    def events(self):
        return [e["text"] for e in self.s.lines("events.jsonl")]

    def sessions(self):
        return {s["name"]: s["machine"] for s in self.s.read("sessions.json", {})["sessions"]}

    def machines(self):
        return self.s.settings()["machines"]

    def test_one_that_joins_is_taken_in(self):
        self.look(3)
        self.there["m3"], self.runs["m3"] = "K3", [session("resume", owner=[{"key": "u", "at": None, "text": "go on", "first": False}])]
        self.look(4)
        self.assertEqual((self.machines(), self.sessions()["resume"]), ([".", "m1", "m3"], "m3"))
        self.assertEqual([e for e in self.events() if "new session" in e], [])  # what it had before is no news
        self.runs["m3"].append(session("later"))
        self.look()
        self.assertEqual([e for e in self.events() if "new session" in e], ["new session: later: tests run"])
        self.assertEqual({k: v for k, v in self.s.settings().items() if k != "machines"}["model"], "opus")

    def test_one_that_is_away_is_told_once(self):
        self.look()
        far = self.runs.pop("m1")
        self.look(3 * 24, HOUR)
        self.assertEqual(self.events(), ["can't reach m1: its sessions show as they were"])
        self.assertEqual((self.sessions()["far"], self.machines()), ("m1", [".", "m1"]))
        self.runs["m1"] = far
        self.look(3)
        self.assertEqual(len(self.events()), 1)

    def test_a_renamed_one_keeps_its_sessions(self):
        words = [{"key": "u1", "at": None, "text": "make it blue", "first": False}]
        self.runs["m1"] = [session("far", owner=words, dialogs=[{"key": "d", "questions": [{"question": "Which?", "options": [{"label": "A"}]}]}],
                                   shown=[{"path": "/x/a.png", "caption": "A"}])]
        self.look()
        before = self.events()
        self.there, self.runs = {"new": "K1"}, {".": self.runs["."], "new": self.runs["m1"]}
        self.look(4)
        self.assertEqual((self.events(), self.machines(), self.sessions()["far"]), (before, [".", "new"], "new"))
        self.assertEqual([m["text"] for m in self.s.messages()], ["make it blue"])
        q, = self.s.read("questions.json", [])
        self.assertEqual((q["open"], q["about_it"]["items"][0]["machine"]), (True, "new"))
        self.assertEqual(self.s.read("collect.json", {})["seen"]["id-far"]["machine"], "new")
        self.runs["new"] = []  # and what ends there is still gone
        self.look(3)
        self.assertEqual(self.events()[len(before):], ["gone: far"])

    def test_renamed_while_away_and_told_so_already(self):
        self.look()
        self.runs = {".": [session()], "new": []}
        del self.runs["new"]
        self.look(5)
        self.there = {"new": "K1"}
        self.look(5)
        self.assertEqual(self.events(), ["can't reach m1: its sessions show as they were"])
        self.assertEqual(self.sessions()["far"], "new")

    def test_two_that_change_names_and_a_new_one_with_an_old_name(self):
        self.there, self.runs["m2"] = {"m1": "K1", "m2": "K2"}, [session("two")]
        self.look()
        self.there, self.runs = {"m2": "K1", "m3": "K2", "m1": "K9"}, {".": [session()], "m2": [session("far")], "m3": [session("two")], "m1": []}
        self.look(4)
        self.assertEqual((self.events(), self.sessions()), ([], {"cart": ".", "far": "m2", "two": "m3"}))
        self.assertEqual(sorted(self.machines()), [".", "m1", "m2", "m3"])

    def test_renamed_before_its_key_was_ever_seen(self):
        self.s.write("collect.json", {"seen": {}, "said": {}, "missed": {}, "looks": 0})
        c = collect.Collector(self.s)
        c.took({".": {"sessions": [session()]}, "m1": {"sessions": [session("far")]}})
        self.there, self.runs = {"new": "K1", "m3": "K3"}, {".": [session()], "new": [session("far")], "m3": [session("other")]}
        self.look(4)
        self.assertEqual((self.events(), self.machines(), self.sessions()["far"]), ([], [".", "new", "m3"], "new"))
        self.assertEqual(collect.lies(self.s)["on"], "new")

    def test_renamed_before_its_key_was_seen_with_only_the_copy_on_it(self):
        self.there, self.runs = {"m3": "K3", "new": "K1"}, {".": [], "new": [], "m3": []}
        ran = lambda command, **more: subprocess.CompletedProcess(command, 0 if command[2] == "new" else 1)  # noqa: E731
        with mock.patch.object(collect.subprocess, "run", ran):
            self.look()
        self.assertEqual((self.machines(), collect.lies(self.s)["on"]), ([".", "new", "m3"], "new"))

    def test_one_that_left_is_dropped_after_a_day(self):
        self.look()
        self.there, self.runs = {}, {".": [session()]}
        self.look(20 * 6, 600)
        self.assertEqual((self.events(), self.sessions()["far"]), (["can't reach m1: its sessions show as they were"], "m1"))
        self.there = None  # nobody could say: that doesn't count
        self.look(100, 600)
        self.assertEqual(self.machines(), [".", "m1"])
        self.there = {}
        self.look(5 * 6, 600)
        self.assertEqual((self.machines(), self.sessions()), (["."], {"cart": "."}))
        self.assertEqual(self.events()[1:], ["m1 is no longer in the fleet, and what ran there is gone: far"])
        self.there, self.runs["m1"] = {"m1": "K1"}, [session("far")]  # and it comes back
        self.look(4)
        self.assertEqual((len(self.events()), self.sessions()["far"]), (2, "m1"))

    def test_missing_on_the_list_for_a_moment(self):
        self.look()
        self.there = {}
        self.look(10)
        self.there = {"m1": "K1"}
        self.look(10)
        self.assertEqual((self.events(), self.machines()), ([], [".", "m1"]))
        self.assertNotIn("lacking", self.s.read("machines.json", {})["machines"][0])

    def test_one_whose_name_another_took_has_left(self):
        self.there, self.runs["m2"] = {"m1": "K1", "m2": "K2"}, [session("two")]
        self.look()
        self.there, self.runs = {"m1": "K2"}, {".": [session()], "m1": [session("two")]}
        self.look(4)
        self.assertEqual((self.events(), self.sessions()), (["m1 is no longer in the fleet, and what ran there is gone: far"], {"cart": ".", "two": "m1"}))

    def test_one_that_joined_again_and_has_both_names_for_a_while(self):
        self.look()
        self.there, self.runs = {"m1": "K1", "new": "K1"}, {".": [session()], "new": [session("far")]}
        self.look(5)
        self.there = {"new": "K1"}
        self.look(4)
        self.assertEqual((self.events(), self.sessions()["far"]), (["can't reach m1: its sessions show as they were"], "new"))
        self.assertEqual((self.machines(), collect.lies(self.s)["on"]), ([".", "new"], "new"))

    def test_one_without_the_profile_is_not_out_of_reach(self):
        self.there["light"], self.runs["light"] = "K5", []
        self.bare = {"light"}
        self.look(5)
        self.assertEqual((self.events(), fleet.others(self.s, "m1")), ([], ["light"]))
        self.runs["m1"], self.bare = [], {"light", "m1"}
        self.look(5)
        self.assertEqual((self.events(), self.sessions()["far"]), (["can't reach m1: its sessions show as they were"], "m1"))

    def test_a_look_up_that_fails_changes_nothing(self):
        self.there = None
        self.look(5)
        self.assertEqual((self.events(), self.machines()), ([], [".", "m1"]))
        self.s.set(only=True)
        self.asked = 0
        self.look(3, HOUR)
        self.assertEqual(self.asked, 0)

    def test_the_copy_follows_and_moves_on(self):
        self.there, self.runs = {"m1": "K1", "laptop": "KL", "m2": "K2"}, {".": [], "m1": [], "laptop": [], "m2": []}
        self.look()
        self.assertIsNone(collect.back_up(self.s))
        self.there, self.runs = {"new": "K1", "laptop": "KL", "m2": "K2"}, {".": [], "new": [], "laptop": [], "m2": []}
        self.look(4)
        self.assertIsNone(collect.back_up(self.s))
        self.assertEqual((self.copies, self.s.read("copy.json", {})["on"]), (["m1", "new"], "new"))
        self.full = {"new"}
        for _ in range(5 * 6):
            self.assertRaises(OSError, collect.back_up, self.s)
            self.t += 600
        self.assertIn("goes to m2 now", collect.back_up(self.s))  # not to the owner's own while there is another
        self.assertIsNone(collect.back_up(self.s))
        self.assertEqual((self.copies[2:], collect.lies(self.s)), (["m2", "m2"], {"on": "m2", "at": self.t, "failing": None, "before": ["new"]}))
        self.assertEqual(self.s.settings()["backup_on"], "m1")


class Listed(unittest.TestCase):
    def test_what_pooltime_says(self):
        with tempfile.TemporaryDirectory(prefix="with space ") as home:
            for name, text in (("config", "# Written by pooltime\n# pooltime fleet machines: a b me\n# pooltime local machines: b\n\nHost a a.pooltime\n"),
                               ("known_hosts", "a.pooltime ssh-ed25519 KA\nb.pooltime ssh-ed25519 KB\n")):
                with open(f"{home}/{name}", "w") as f:
                    f.write(text)
            with open(f"{home}/pooltime", "w") as f:
                f.write(f'#!/bin/sh\n[ "$1 $2" = "ssh config" ] || exit 9\n[ -e "{home}/down" ] && exit 1\necho "wrote {home}/config"\necho "  a: ssh a"\n')
            os.chmod(f"{home}/pooltime", 0o755)
            with mock.patch.dict(os.environ, {"PATH": f"{home}:{os.environ['PATH']}"}):
                self.assertEqual(fleet.listed(), {"a": {"key": "KA", "local": False}, "b": {"key": "KB", "local": True}})
                open(f"{home}/down", "w").close()
                self.assertIsNone(fleet.listed())


if __name__ == "__main__":
    unittest.main()
