"""Tests on made-up transcripts; no network, no `claude`, no helper."""

import json
import tempfile
import unittest
from pathlib import Path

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
        args = common.without_git(["-p", "--settings", '{"disableAllHooks":true}', "--", "x"])
        self.assertEqual(json.loads(args[2]), {"disableAllHooks": True, "includeGitInstructions": False})


class JudgeSays(unittest.TestCase):
    def test_a_reply_a_held_recommendation_or_nothing(self):
        for verdict, want in (
            ({"verdict": "reply", "reply": "Yes."}, "Yes."),
            ({"verdict": "hold", "reply": "Yes.", "recommend_action": "none"}, ""),
            ({"verdict": "hold", "recommend_action": "reply", "recommend_reply": "B"}, "B"),
            ({"verdict": "hold", "parts": [{"ask": "Which?", "options": ["A", "B"], "pick": 1}]}, "Which?: B"),
            ({"verdict": "hold", "parts": [{"ask": "Which?", "options": ["A", "B"]}]}, ""),
        ):
            self.assertEqual(runs.judge_says(verdict), want)


def row(case, same, session="s", question=1, sends=True, **more):
    r = {"case": case, "question": question, "session": session, "project": "o/r", "form": "dialog"}
    r.update(kind="question", act="decided", outcome="same" if same else "different", same=same)
    acts = {"safe": {"sent": False}, "autopilot": {"sent": sends}}
    return {**r, "verdict": "reply", "confidence": "high", "acts": acts, "baseline": None, **more}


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

    def test_the_baseline_needs_one_recommended_option(self):
        q = {"options": ["A (Recommended)", "B"], "multi": False, "answer": "A (Recommended)"}
        self.assertIs(score.recommended(q), True)
        self.assertIs(score.recommended({**q, "answer": "A, but later"}), False)
        self.assertIsNone(score.recommended({**q, "options": ["A", "B"]}))
        self.assertIsNone(score.recommended({**q, "multi": True}))

    def test_a_sent_case_is_as_good_as_its_worst_question(self):
        rows = [row("a", True), row("a", False, question=2), row("b", True), row("c", True, sends=False)]
        rows.append(row("d", False, act="new_subject"))
        self.assertEqual(score.sent(rows, "autopilot"), {"wrong": 1, "right": 1, "can't tell": 1})

    def test_merges_split_by_the_pull_requests_title(self):
        prs = [{"number": 7, "title": "fix: a crash"}, {"number": 9, "title": "feat: a page"}]
        case = {"own_question": "Merge #7?", "open_prs": prs}
        self.assertEqual(score.kind_of(case, "merge"), "merge (small)")
        self.assertEqual(score.kind_of({**case, "own_question": "Merge it?"}, "merge"), "merge (feature)")
        self.assertEqual(score.kind_of({**case, "open_prs": []}, "merge"), "merge (unknown)")

    def test_two_runs_are_compared_on_the_questions_they_share(self):
        before = [row("a", False, "a"), row("b", True, "b"), row("x", True, "x")]
        after = [row("a", True, "a"), row("b", True, "b")]
        self.assertIn("2 questions in common: 1 now match, 0 no longer do", score.versus(before, after))

    def test_a_report_can_be_made_of_any_rows(self):
        rows = [row("a", True, baseline=True), row("b", False, "t", baseline=True)]
        rows.append(row("c", False, outcome="no_answer"))
        text = score.report(rows)
        self.assertIn("3 questions, 3 of them decisions; answered 2", text)
        self.assertIn("judge 1, always recommended 2", text)
        self.assertIn("0 questions", score.report([]))


if __name__ == "__main__":
    unittest.main()
