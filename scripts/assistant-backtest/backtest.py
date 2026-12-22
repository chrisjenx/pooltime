#!/usr/bin/env python3
"""Measure the Assistant's judge against what the owner really answered. See README.md."""

import argparse
from pathlib import Path

import cases
import score
from common import HERE, build_helper, read_jsonl
from runs import Run, asked, judge_says, owner_says


def rows_of_run(out, name):
    run = out / "runs" / name
    by_id = {c["id"]: c for of in ("tune", "heldout") for c in read_jsonl(out / f"{of}.jsonl")}
    verdicts = {v["id"]: v for v in read_jsonl(run / "verdicts.jsonl")}
    rows = score.rows_of(by_id, verdicts, read_jsonl(run / "compared.jsonl"))
    if not rows:
        raise SystemExit(f"nothing to score in run {name}")
    return rows


def show(out, name, only):
    """Cases of a run, to read. Never held-out ones: a prompt changed after reading them would be
    tuned on them."""
    tune = {c["id"]: c for c in read_jsonl(out / "tune.jsonl")}
    helper = build_helper()
    verdicts = {v["id"]: v["verdict"] for v in read_jsonl(out / "runs" / name / "verdicts.jsonl")}
    shown = 0
    for a in read_jsonl(out / "runs" / name / "compared.jsonl"):
        case = tune.get(a["case"])
        if not case or (only and a["outcome"] != only):
            continue
        shown += 1
        v = verdicts[a["case"]]
        texts = (asked(case)[-900:], owner_says(case)[a["question"] - 1][-600:], judge_says(v)[:600])
        clean = cases.ask(helper, [{"op": "redact", "text": t} for t in texts])
        print(f"\n#### {a['case']} question {a['question']}: {a['outcome']} ({a['kind']}, {a['owner_act']})")
        for label, t in zip(("ASKED", "OWNER", f"JUDGE {v['verdict']}/{v['confidence']}"), clean):
            print(f"{label}: {t['text']}")
        print(f"WHY: {a['why']}")
    if not shown:
        print("no tuning case to show in this run (held-out cases are never shown)")


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--out", type=Path, default=HERE / "out", help="private output folder (default: out/ here)")
    sub = p.add_subparsers(dest="do", required=True)
    c = sub.add_parser("collect", help="find the cases in a profile's transcripts")
    c.add_argument("--profile", required=True, help="the Claude Code config folder to read, and no other")
    c.add_argument("--since", help="only answers from this date on (YYYY-MM-DD)")
    c.add_argument("--skip", help="regex of transcript folders to leave out (automated or test sessions)")
    c.add_argument("--no-github", action="store_true", help="don't look pull requests up with gh")
    c = sub.add_parser("split", help="freeze the held-out and the tuning set, once")
    c.add_argument("--heldout", type=int, default=200)
    c.add_argument("--tune", type=int, default=200)
    c.add_argument("--used", help="file of case ids that were already read or tuned on")
    c.add_argument("--per-session", type=int, default=8)
    c.add_argument("--seed", type=int, default=326)
    c.add_argument("--keep-mb", type=int, default=20, help="how much of each transcript's end to keep")
    c = sub.add_parser("run", help="judge a set with this checkout's prompt, and compare")
    c.add_argument("--set", choices=("tune", "heldout"), required=True)
    c.add_argument("--name", required=True, help="a name for the run, such as a commit")
    c.add_argument("--model", help="the judge's model (default: pooltime's)")
    c.add_argument("--compare-model", default="opus")
    c.add_argument("--rules", type=Path, help="a rules file to use instead of the seeded one")
    c.add_argument("--workers", type=int, default=4)
    c.add_argument("--limit", type=int, help="only the first so many cases")
    c = sub.add_parser("score", help="the numbers of a run")
    c.add_argument("name")
    c.add_argument("--against", help="an earlier run on the same set")
    c = sub.add_parser("show", help="read a run's tuning cases")
    c.add_argument("name")
    c.add_argument("--only", choices=("same", "partly", "different", "cant_tell", "no_answer"))
    a = p.parse_args()

    out = a.out.expanduser().resolve()
    out.mkdir(parents=True, exist_ok=True)
    (out / ".gitignore").write_text("*\n")  # Private wherever it is.
    if a.do == "collect":
        cases.collect(a.profile, out, build_helper(), a.since, a.skip, not a.no_github)
    elif a.do == "split":
        cases.split(out, a.heldout, a.tune, a.used, a.per_session, a.seed, a.keep_mb)
    elif a.do == "run":
        picked = read_jsonl(out / f"{a.set}.jsonl")[: a.limit]
        run = Run(out, a.name, build_helper())
        run.start(a.set, a.model, a.compare_model, a.rules)
        run.judge(picked, a.model, a.workers)
        run.compare(picked, a.compare_model, a.workers)
    elif a.do == "score":
        rows = rows_of_run(out, a.name)
        print(score.report(rows))
        if a.against:
            print(f"\n{a.name} against {a.against}")
            print(score.versus(rows_of_run(out, a.against), rows))
    elif a.do == "show":
        show(out, a.name, a.only)


if __name__ == "__main__":
    main()
