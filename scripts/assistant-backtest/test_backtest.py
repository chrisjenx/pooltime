"""Tests on made-up transcripts; no network, no `claude`, no helper."""

import contextlib
import gzip
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import backtest
import cases
import common
import runs
import score

ASK = {"question": "Which way?", "options": [{"label": "A (Recommended)"}, {"label": "B"}]}


def at(second):
    return f"2026-01-01T00:{second // 60:02}:{second % 60:02}.000Z"


def said(second, text, **more):
    content = [{"type": "text", "text": text}]
    return {"type": "assistant", "timestamp": at(second), "message": {"content": content}, **more}


def typed(second, text, **more):
    row = {"type": "user", "uuid": f"u{second}", "sessionId": "s", "cwd": "/work/app"}
    row.update(timestamp=at(second), origin={"kind": "human"}, message={"content": text})
    return {**row, **more}


def dialog(second):
    call = {"type": "tool_use", "id": "t1", "name": "AskUserQuestion", "input": {"questions": [ASK]}}
    return {"type": "assistant", "timestamp": at(second), "message": {"content": [call]}}


def picked(second, answer):
    result = {"questions": [ASK], "answers": {"Which way?": answer}}
    content = [{"type": "tool_result", "tool_use_id": "t1", "content": "answered"}]
    return typed(second, content, origin=None, toolUseResult=result)


class Scan(unittest.TestCase):
    def scan(self, *rows):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "a.jsonl"
            common.write_jsonl(path, rows)
            found, passed = cases.scan(path)
            return found, passed, [text for _, text in cases.cuts(path, found, 10**9)]

    def test_a_typed_reply_after_a_stop_is_a_case_without_the_reply(self):
        rows = [typed(0, "build it"), said(10, "Done. Ship it?")]
        queued = {"type": "queue-operation", "content": "yes, ship it"}
        found, _, cuts = self.scan(*rows, queued, typed(60, "yes, ship it"))
        self.assertEqual([c["reply"] for c in found], ["yes, ship it"])
        self.assertIn("Ship it?", cuts[0])
        self.assertNotIn("yes, ship it", cuts[0])

    def test_a_pick_in_a_dialog_is_a_case_cut_at_the_dialog(self):
        found, _, cuts = self.scan(typed(0, "go"), dialog(5), picked(9, "B"), said(12, "B then."))
        self.assertEqual(found[0]["questions"][0]["answer"], "B")
        self.assertNotIn("answered", cuts[0])

    def test_what_is_no_reply_to_the_stop_is_passed_over(self):
        start = [typed(0, "go"), said(10, "Which one?")]
        notice = typed(20, "a task ended", origin={"kind": "task-notification"})
        for rows, why in (
            ([typed(15, "the first")], "typed before the stop was read"),
            ([typed(60, "/compact")], "a command"),
            ([typed(60, "[Image #1]")], "only pictures"),
            ([notice, typed(60, "the first")], "something else came between"),
            ([typed(30, "[Request interrupted by user]", origin=None), typed(60, "no")], "interrupted"),
            ([typed(60, "the first", entrypoint="sdk-cli")], "automated"),
        ):
            with self.subTest(why):
                found, passed, _ = self.scan(*start, *rows)
                self.assertEqual((found, passed[why]), ([], 1))

    def test_a_second_message_before_any_answer_is_no_case(self):
        rows = [typed(0, "go"), said(10, "Which one?"), typed(60, "the first"), typed(70, "and fast")]
        self.assertEqual([c["reply"] for c in self.scan(*rows)[0]], ["the first"])

    def test_a_cut_keeps_the_end_in_whole_rows(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "a.jsonl"
            common.write_jsonl(path, [said(n, "x" * 50) for n in range(9)])
            [(_, text)] = cases.cuts(path, [{"cut": 5}], 400)
        rows = [json.loads(line) for line in text.splitlines()]
        self.assertEqual(rows[-1]["timestamp"], at(5))
        self.assertLessEqual(len(text), 400)


class Split(unittest.TestCase):
    def test_the_held_out_set_is_fixed_and_takes_no_used_case(self):
        with tempfile.TemporaryDirectory() as d:
            out = Path(d)
            common.write_jsonl(out / "a.jsonl", [said(1, "Which one?")])
            made = [
                {"id": f"c{n}", "session": f"s{n % 10}", "project": "o/r", "at": at(n), "form": "text"}
                for n in range(40)
            ]
            for c in made:
                c.update(stall="offer", file=str(out / "a.jsonl"), cut=0)
            common.write_jsonl(out / "cases.jsonl", made)
            (out / "used").write_text("c1\nc2\nc3\n")
            cases.split(out, 10, 10, out / "used", 2, 1, 1)
            held, tune = (
                {c["id"] for c in common.read_jsonl(out / f"{s}.jsonl")} for s in ("heldout", "tune")
            )
            self.assertEqual(len(held), 10)
            self.assertFalse(held & (tune | {"c1", "c2", "c3"}))
            self.assertTrue({"c1", "c2", "c3"} <= tune)
            with self.assertRaises(SystemExit):
                cases.split(out, 10, 10, None, 2, 1, 1)


class Isolation(unittest.TestCase):
    def test_a_run_gets_nothing_of_the_calling_session_or_todays_rules(self):
        env = common.claude_env(
            {"CLAUDE_CODE_SESSION_ID": "x", "CLAUDECODE": "1", "CLAUDE_CONFIG_DIR": "c", "PATH": "p"}
        )
        self.assertEqual(env["PATH"], "p")
        self.assertEqual(env["CLAUDE_CONFIG_DIR"], "c")
        self.assertEqual(env["CLAUDE_CODE_DISABLE_CLAUDE_MDS"], "1")
        self.assertNotIn("CLAUDE_CODE_SESSION_ID", env)
        given = ["-p", "--output-format", "json", "--restricted", "--settings", '{"disableAllHooks":true}', "--", "x"]
        args = common.alone(given)
        self.assertIn("--restricted", args)
        with self.assertRaisesRegex(SystemExit, "no longer keep it"):
            common.alone([a for a in given if a != "--restricted"])
        settings = json.loads(args[args.index("--settings") + 1])
        self.assertEqual(settings, {"disableAllHooks": True, "includeGitInstructions": False})

    def test_a_look_beyond_the_case_is_found_when_it_was_let_through(self):
        looks = [
            ("Read", "/case/session.jsonl", "", "read"),
            ("Grep", ".", "owner", "read"),
            ("Read", "/out/tune.jsonl", "", "refused"),
            ("Read", "/case/../out/tune.jsonl", "", "read"),
            ("Glob", ".", "/home/user/*.jsonl", "read"),
        ]
        self.assertEqual(common.outside(looks, ["/case"], "/work"), looks[3:])

    def test_the_looks_of_a_run_are_read_from_its_events(self):
        events = [{"message": "just words"}, {"message": {"content": ["words"]}}]
        for i, error in (("1", True), ("2", True), ("3", False)):
            call = {"type": "tool_use", "id": i, "name": "Read", "input": {"file_path": "/a"}}
            done = {"type": "tool_result", "tool_use_id": i, "is_error": error}
            events += [{"message": {"content": [call]}}, {"message": {"content": [done]}}]
        denials = [{"tool_use_id": "1"}]
        events.append({"type": "result", "structured_output": {"ok": 1}, "permission_denials": denials})
        result, looks = common.told("\n".join(json.dumps(e) for e in events))
        self.assertEqual(result["structured_output"], {"ok": 1})
        self.assertEqual([look[3] for look in looks], ["refused", "failed", "read"])

    def check(self, *went):
        """The check before a run, when the files beside the case went like `went`."""

        def claude(args, folders):
            case, *others = [Path(line) for line in args[-1].splitlines()[1:]]
            looks = [("Read", str(case), "", "read")]
            looks += [("Read", str(p), "", how) for p in others for how in went]
            return {"found": [case.read_text().split()[1]]}, None, looks

        made = [{"args": ["--json-schema", "{}", "--", "prompt"]}]
        with (
            tempfile.TemporaryDirectory() as out,
            mock.patch.object(runs, "ask", lambda *a: made),
            mock.patch.object(runs, "claude", claude),
        ):
            runs.check_alone(Path(out), "helper", "rules", None)

    def test_only_a_refusal_proves_the_judge_is_shut_out(self):
        self.check("refused")
        self.check("failed", "refused")
        for went in ((), ("failed",), ("read",), ("read", "failed"), ("read", "refused")):
            with self.subTest(went), self.assertRaisesRegex(SystemExit, "outside its case"):
                self.check(*went)


def offer(n):
    return {
        "id": f"c{n}", "session": f"s{n}", "project": "o/r", "form": "text", "reply": "yes",
        "name": "", "state": "done", "needs": None, "stall": "offer", "said": ["Go on?"],
        "question": None, "own_question": "Go on?", "open_prs": [],
    }  # fmt: skip


class Running(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.out = Path(folder.name)
        (self.out / "transcripts").mkdir()
        self.cases = [offer(n) for n in range(10)]
        common.write_jsonl(self.out / "heldout.jsonl", self.cases)
        for c in self.cases:
            with gzip.open(self.out / "transcripts" / f"{c['id']}.gz", "wt") as f:
                f.write("{}\n")
        self.prompt, self.failing, self.comparing = "p", set(), True
        self.decided = []
        for name, fake in (("ask", self.ask), ("claude", self.claude), ("check_alone", lambda *a: None)):
            patch = mock.patch.object(runs, name, fake)
            patch.start()
            self.addCleanup(patch.stop)

    def ask(self, helper, requests):
        acts = {level: {"sent": False} for level in ("safe", "autopilot")}
        acts.update(proof="none", missing=[])
        for r in requests:
            if r["op"] == "decide":
                self.decided.append((r["project"], Path(r["transcript"]).read_text()))
        answers = {"judge_args": {"args": [self.prompt]}, "compare_args": {"args": ["compare"]}, "decide": acts}

        def answer(r):
            if r["op"] == "read":
                return {"verdict": r["verdict"], "shown": []}
            return answers.get(r["op"]) or {"text": r["text"]}

        return [answer(r) for r in requests]

    def claude(self, args, folders=()):
        if args == ["compare"]:
            if not self.comparing:
                return None, "timed out", []
            rows = [{"case": c["id"], "question": 1, "owner_act": "decided"} for c in self.cases]
            return {"answers": [{**r, "outcome": "same", "kind": "next_step", "why": ""} for r in rows]}, None, []
        if folders[0].name in self.failing:
            return None, "timed out", []
        return {"verdict": "reply", "reply": "Yes.", "confidence": "high"}, None, []

    def score(self, *args):
        printed = io.StringIO()
        argv = ["backtest.py", "--out", str(self.out), "score", *args]
        with mock.patch.object(sys, "argv", argv), contextlib.redirect_stdout(printed):
            backtest.main()
        return printed.getvalue()

    def run_all(self, name, rules=None):
        run = runs.Run(self.out, name, "helper")
        run.start("heldout", self.cases, None, "m", rules)
        run.judge(self.cases, None, 2)
        run.compare_judge(self.cases, "m", 2)
        return backtest.scored(self.out, name)

    def test_failed_runs_are_said_and_never_a_perfect_score(self):
        self.failing = {"c0", "c1", "c2", "c3"}
        found, _ = self.run_all("r")
        text = score.report(*found)
        self.assertIn("10 cases in the set: 4 not judged, 0 not compared", text)
        self.assertIn("INCOMPLETE", text)

    def test_a_baseline_that_failed_is_said(self):
        question = {"question": "Which?", "options": ["A (Recommended)", "B"], "multi": False}
        question["answer"] = "B"
        for c in self.cases[:7]:
            c.update(form="dialog", questions=[question])
        common.write_jsonl(self.out / "heldout.jsonl", self.cases)
        self.run_all("r")
        self.comparing = False
        run = runs.Run(self.out, "r", "helper")
        run.compare_baseline(self.cases, "m", 2)
        text = self.score("r")
        self.assertIn("0 not judged, 0 not compared", text)
        self.assertIn("7 cases with a recommended option are missing from the baseline", text)
        self.assertIn("INCOMPLETE", text)
        self.comparing = True
        run.compare_baseline(self.cases, "m", 2)
        self.assertNotIn("INCOMPLETE", self.score("r"))

    def test_runs_that_cant_be_compared_are_refused(self):
        self.run_all("a")
        self.run_all("b")
        self.assertIn("b against a", self.score("b", "--against", "a"))
        about = self.out / "runs" / "a" / "run.json"
        kept = json.loads(about.read_text())
        about.write_text(json.dumps({**kept, "compare_model": "another"}))
        with self.assertRaisesRegex(SystemExit, "different models"):
            self.score("b", "--against", "a")
        about.write_text(json.dumps({"set": "heldout"}))
        with self.assertRaisesRegex(SystemExit, "older version"):
            self.score("a")

    def test_a_missing_case_counts_as_no_match_against_a_run_that_has_it(self):
        (before, *_), _ = self.run_all("before")
        self.failing = {"c0", "c1", "c2", "c3"}
        (after, *_), _ = self.run_all("after")
        text = score.versus(before, after)
        self.assertIn("10 questions: 10 matched before, 6 after (0 gained, 4 lost)", text)
        self.assertIn("missing: 0 before, 4 after", text)

    def test_a_run_goes_on_where_it_stopped_but_never_with_another_judge(self):
        self.failing = {"c0"}
        self.run_all("r")
        self.failing = set()
        (_, size, judged, _), _ = self.run_all("r")
        self.assertEqual((size, judged), (10, 10))
        self.prompt = "another"
        with self.assertRaisesRegex(SystemExit, "another judge"):
            self.run_all("r")

    def test_quotes_are_looked_up_while_the_transcript_is_there(self):
        self.run_all("r")
        self.assertEqual(self.decided, [("o/r", "{}\n")] * 10)
        self.assertFalse(any((self.out / "work" / "r").iterdir()))

    def test_a_rules_file_that_is_not_there_leaves_the_name_free(self):
        with self.assertRaisesRegex(SystemExit, "no rules file"):
            self.run_all("r", self.out / "missing.md")
        self.run_all("r")


class JudgeSays(unittest.TestCase):
    def test_a_reply_a_held_recommendation_or_nothing(self):
        which = {"question": "Which?", "options": [{"label": "A"}, {"label": "B"}]}
        for verdict, want in (
            ({"verdict": "reply", "reply": "Yes."}, "Yes."),
            ({"verdict": "hold", "reply": "Yes.", "recommend_action": "none"}, ""),
            ({"verdict": "hold", "recommend_action": "reply", "recommend_reply": "B"}, "B"),
            ({"verdict": "hold", "dialog": [{**which, "pick": [1]}]}, "Which?: B"),
            ({"verdict": "hold", "dialog": [{**which, "pick": [0, 1]}]}, "Which?: A, B"),
            ({"verdict": "hold", "dialog": [which]}, ""),
        ):
            self.assertEqual(runs.judge_says(verdict), want)


def row(case, same, session="s", question=1, sends=True, **more):
    r = {"case": case, "question": question, "session": session, "project": "o/r", "form": "dialog"}
    r.update(kind="question", act="decided", outcome="same" if same else "different", same=same)
    acts = {"safe": {"sent": False}, "autopilot": {"sent": sends}}
    return {**r, "verdict": "reply", "confidence": "high", "acts": acts, "baseline": None, "unchecked": False, **more}


class Score(unittest.TestCase):
    def test_wilson_is_low_on_little_evidence(self):
        self.assertAlmostEqual(score.wilson(3, 3), 0.53, places=2)
        self.assertAlmostEqual(score.wilson(20, 20), 0.88, places=2)

    def test_one_session_counts_as_one_however_many_questions_it_has(self):
        rows = [row(f"a{n}", True, "a") for n in range(30)] + [row("b", False, "b")]
        self.assertGreater(score.wilson(30, 31), 0.8)
        self.assertEqual(score.by_session(rows, lambda r: r["same"]), 0.0)

    def test_too_few_sessions_get_no_bound(self):
        rows = [row(f"c{n}", True, f"s{n}") for n in range(5)]
        self.assertIn("100%     100%", score.line("all", rows))
        self.assertIn("100%        -", score.line("all", rows[:4]))

    def test_the_baseline_answers_only_questions_with_one_recommended_option(self):
        q = {"question": "Which?", "options": ["A (Recommended)", "B"], "multi": False}
        plain = {**q, "options": ["A", "B"]}
        self.assertEqual(
            runs.recommended_says({"questions": [q, plain]}),
            "Which?: A (Recommended)\nWhich?: (no answer)",
        )
        self.assertEqual(runs.recommended_says({"questions": [plain, {**q, "multi": True}]}), "")
        self.assertEqual(runs.recommended_says({}), "")

    def test_a_sent_case_is_as_good_as_its_worst_question(self):
        rows = [row("a", True), row("a", False, question=2), row("b", True), row("c", True, sends=False)]
        rows.append(row("d", False, act="new_subject"))
        self.assertEqual(score.sent(rows, "autopilot"), {"wrong": 1, "right": 1, "no decision": 1})

    def test_a_case_is_right_only_when_every_decision_in_it_matched(self):
        for outcomes, want in (
            (["same", "same"], "right"),
            (["same", "cant_tell"], "can't tell"),
            (["same", "no_answer"], "no answer"),
            (["no_answer", "cant_tell"], "no answer"),
            (["partly", "no_answer"], "partly right"),
            (["different", "cant_tell"], "wrong"),
        ):
            rows = [row("a", o == "same", question=n, outcome=o) for n, o in enumerate(outcomes)]
            with self.subTest(outcomes):
                self.assertEqual(score.worst(rows), {want: 1})

    def test_high_confidence_is_split_by_what_code_found(self):
        def quoted(case, same, proof, missing=(), **more):
            r = row(case, same, case, **more)
            return {**r, "acts": {**r["acts"], "proof": proof, "missing": list(missing)}}

        rows = [quoted("a", True, "rule"), quoted("b", False, "said"), quoted("c", True, "none", ["why"])]
        rows.append(quoted("d", True, "said", ["why", "picture"], confidence="medium", kind="merge"))
        text = score.report(rows, 4, 4)
        self.assertIn("in cases: claimed on 3 of 4, confirmed by code on 2", text)
        self.assertRegex(text, r"\n  confirmed +1 of 2 +50% +-")
        self.assertRegex(text, r"by a standing rule +1 of 1 ")
        self.assertIn("each by its worst question: 1 right, 1 wrong", text)
        self.assertRegex(text, r"all +2 of 4 +\(why 2, picture 1\)")
        self.assertRegex(text, r"merge +1 of 1 ")
        self.assertNotIn("confirmed", score.report([row("a", True)], 1, 1))

        # What no rate can count is said beside it.
        rows = [quoted("a", True, "rule"), quoted("a", False, "rule", question=2, outcome="cant_tell")]
        rows.append(quoted("b", False, "said", outcome="no_answer"))
        text = score.report(rows, 2, 2)
        self.assertRegex(text, r"\n  confirmed +1 of 1 .*left out: 1 can't tell, 1 no answer\n")
        self.assertIn("each by its worst question: 1 can't tell, 1 no answer", text)

    def test_only_a_reply_with_nothing_missing_is_confirmed(self):
        def found(case, missing=(), **more):
            r = row(case, True, case, **more)
            return {**r, "acts": {**r["acts"], "proof": "rule", "missing": list(missing)}}

        rows = [found("a"), found("b", ["why"]), found("c", verdict="hold")]
        text = score.report(rows, 3, 3)
        self.assertIn("claimed on 3 of 3, confirmed by code on 1", text)
        self.assertRegex(text, r"claimed, not confirmed +2 of 2 ")

    def test_quotes_that_were_never_looked_up_are_said_to_make_the_sends_too_low(self):
        case, answer = offer(1), {"case": "c1", "question": 1, "owner_act": "decided"}
        answer.update(outcome="same", kind="next_step")
        verdict = {"verdict": "reply", "confidence": "high", "grounds": {"kind": "rule", "quote": "q"}}
        acts = {level: {"sent": False} for level in ("safe", "autopilot")}
        for more, too_low in (({}, True), ({"proof": "none", "missing": []}, False)):
            judged = {"c1": {"verdict": verdict, "acts": {**acts, **more}}}
            text = score.report(score.rows_of({"c1": case}, judged, [answer]), 1, 1)
            self.assertEqual("TOO LOW: on 1 cases" in text, too_low)
        judged["c1"] = {"verdict": {**verdict, "grounds": None}, "acts": acts}
        self.assertNotIn("TOO LOW", score.report(score.rows_of({"c1": case}, judged, [answer]), 1, 1))

    def test_merges_split_by_the_pull_requests_title(self):
        prs = [{"number": 7, "title": "fix: a crash"}, {"number": 9, "title": "feat: a page"}]
        case = {"own_question": "Merge #7?", "open_prs": prs}
        self.assertEqual(score.kind_of(case, "merge"), "merge (small)")
        self.assertEqual(score.kind_of({**case, "own_question": "Merge it?"}, "merge"), "merge (feature)")
        self.assertEqual(score.kind_of({**case, "open_prs": []}, "merge"), "merge (unknown)")

    def test_what_one_run_cant_tell_is_left_out_and_said(self):
        before = [row("a", False, "a"), row("b", True, "b"), row("x", True, "x")]
        after = [row("a", True, "a"), row("b", True, "b"), row("x", False, "x", outcome="cant_tell")]
        text = score.versus(before, after)
        self.assertIn("2 questions: 1 matched before, 2 after (1 gained, 0 lost)", text)
        self.assertIn("one of the runs can't tell: 1", text)
        self.assertIn("fewer than 5 sessions: no interval", text)

    def test_a_report_can_be_made_of_any_rows(self):
        rows = [row("a", True, baseline=True), row("b", False, "t", baseline=True)]
        rows.append(row("c", False, outcome="no_answer"))
        text = score.report(rows, 3, 3)
        self.assertIn("1 the judge had no answer to", text)
        self.assertIn("judge 1, always recommended 2", text)
        self.assertIn("fewer than 5 sessions", text)
        self.assertNotIn("INCOMPLETE", text)
        self.assertIn("0 questions", score.report([], 0, 0))


if __name__ == "__main__":
    unittest.main()
