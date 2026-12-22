#!/usr/bin/env python3
"""Measure the Assistant's judge against what the owner really answered. See README.md."""

import argparse
import json
import re
from pathlib import Path

import cases
import score
from common import HERE, build_helper, read_jsonl
from runs import Run, asked, judge_says, owner_says, recommended_says


def scored(out, name):
    """What `score.report` needs of a run (its rows, how many cases its set has, how many were
    judged, how many lack a baseline), and what it ran on."""
    run = out / "runs" / name
    if not (run / "run.json").exists():
        raise SystemExit(f"no run {name}")
    about = json.loads((run / "run.json").read_text())
    if not {"set", "cases", "judge", "code", "compare_model"} <= set(about):
        raise SystemExit(f"{name} was made by an older version of this script: run it again")
    ids = set(about["cases"])
    by_id = {c["id"]: c for c in read_jsonl(out / f"{about['set']}.jsonl") if c["id"] in ids}
    verdicts = {v["id"]: v for v in read_jsonl(run / "verdicts.jsonl")}
    compared, baseline = (read_jsonl(run / f"{f}.jsonl") for f in ("compared", "baseline"))
    rows = score.rows_of(by_id, verdicts, compared, baseline)
    marked = {i for i, c in by_id.items() if recommended_says(c)}
    return (rows, len(ids), len(verdicts), len(marked - {a["case"] for a in baseline})), about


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
    ignore = out / ".gitignore"
    if not ignore.exists():
        ignore.write_text("*\n")  # Private wherever it is.
    elif "*" not in ignore.read_text().split():
        raise SystemExit(f"{out} has a .gitignore of its own: use an empty folder for --out")
    if not re.fullmatch(r"[\w.-]*", getattr(a, "name", "")):
        raise SystemExit("a run's name is letters, digits, dots, dashes and underscores")
    if a.do == "collect":
        cases.collect(a.profile, out, build_helper(), a.since, a.skip, not a.no_github)
    elif a.do == "split":
        cases.split(out, a.heldout, a.tune, a.used, a.per_session, a.seed, a.keep_mb)
    elif a.do == "run":
        picked = read_jsonl(out / f"{a.set}.jsonl")[: a.limit]
        run = Run(out, a.name, build_helper())
        run.start(a.set, picked, a.model, a.compare_model, a.rules)
        run.judge(picked, a.model, a.workers)
        run.compare_judge(picked, a.compare_model, a.workers)
        run.compare_baseline(picked, a.compare_model, a.workers)
    elif a.do == "score":
        found, about = scored(out, a.name)
        print(f"{a.name}: {about['set']} set, judge {about['judge']}, code {about['code']}")
        print(score.report(*found))
        if a.against:
            before, other = scored(out, a.against)
            if [other[k] for k in ("set", "cases")] != [about[k] for k in ("set", "cases")]:
                raise SystemExit("the two runs are not on the same cases")
            if other["compare_model"] != about["compare_model"]:
                raise SystemExit("the two runs were compared by different models")
            print(f"\n{a.name} against {a.against}")
            print(score.versus(before[0], found[0]))
    elif a.do == "show":
        show(out, a.name, a.only)


if __name__ == "__main__":
    main()
