"""The numbers: full matches only, each question by itself, bounds by session, and the baseline
of always taking the recommended option."""

import math
import random
import re
from collections import Counter, defaultdict

SMALL = re.compile(r"(fix|chore|docs|test|refactor|ci|build|perf|style|revert)\b", re.I)
RECOMMENDED = "(recommended)"
FEWEST_SESSIONS = 5


def wilson(k, n, z=1.6449):
    """The one-sided 95% lower bound of k in n."""
    if not n:
        return 0.0
    p = k / n
    root = math.sqrt(p * (1 - p) / n + z * z / (4 * n * n))
    return (p + z * z / (2 * n) - z * root) / (1 + z * z / n)


def by_session(rows, value, tail=0.05, rounds=2000):
    """The `tail` quantile of the mean of `value` when whole sessions are drawn again: one
    session's questions are alike, so counting them as independent claims too much."""
    r, groups = random.Random(326), defaultdict(list)
    for row in rows:
        groups[row["session"]].append(value(row))
    sums = [(sum(g), len(g)) for g in groups.values()]
    if not sums:
        return 0.0
    means = []
    for _ in range(rounds):
        drawn = r.choices(sums, k=len(sums))
        means.append(sum(s for s, _ in drawn) / sum(n for _, n in drawn))
    return sorted(means)[int(rounds * tail)]


def recommended(question):
    """Whether the owner took the recommended option; None when there was none to take."""
    marked = [o for o in question["options"] if RECOMMENDED in o.lower()]
    if len(marked) != 1 or question["multi"] or question["answer"] is None:
        return None
    return question["answer"] == marked[0]


def kind_of(case, kind):
    """Merges split by the titles of the pull requests the question names, else the newest open."""
    if kind != "merge":
        return kind
    named = {int(n) for n in re.findall(r"#(\d+)", case["own_question"] or "")}
    prs = [p for p in case["open_prs"] if p["number"] in named] or case["open_prs"][-1:]
    if not prs:
        return "merge (unknown)"
    small = all(SMALL.match(p["title"]) for p in prs)
    return "merge (small)" if small else "merge (feature)"


def rows_of(cases, verdicts, compared):
    """One row per question the owner answered."""
    rows = []
    for a in compared:
        case, v = cases.get(a["case"]), verdicts.get(a["case"])
        if not case or not v:
            continue
        dialog = case["form"] == "dialog"
        rows.append(
            {
                "case": case["id"],
                "question": a["question"],
                "session": case["session"],
                "project": case["project"],
                "form": case["form"],
                "kind": kind_of(case, a["kind"]),
                "act": a["owner_act"],
                "outcome": a["outcome"],
                "same": a["outcome"] == "same",
                "verdict": v["verdict"]["verdict"],
                "confidence": v["verdict"]["confidence"],
                "acts": v["acts"],
                "baseline": recommended(case["questions"][a["question"] - 1]) if dialog else None,
            }
        )
    return rows


def decisions(rows):
    return [r for r in rows if r["act"] in ("decided", "asked_back") and r["outcome"] != "cant_tell"]


def answered(rows):
    return [r for r in decisions(rows) if r["outcome"] != "no_answer"]


def line(name, rows):
    k, n = sum(r["same"] for r in rows), len(rows)
    partly = sum(r["outcome"] == "partly" for r in rows)
    share = f"{k / n:4.0%}" if n else "   -"
    sessions = len({r["session"] for r in rows})
    # Drawing a handful of sessions again says nothing of the ones not seen.
    bound = f"{by_session(rows, lambda r: r['same']):.0%}" if sessions >= FEWEST_SESSIONS else "-"
    return f"{name:28}{k:5} of {n:<5}{share}{bound:>9}{wilson(k, n):9.0%}{partly:8}{sessions:10}"


def sent(rows, level):
    """Each case sent at `level`, by its worst question."""
    cases = defaultdict(list)
    for r in rows:
        if r["acts"][level]["sent"]:
            cases[r["case"]].append(r)
    found = Counter()
    for group in cases.values():
        told = [r["outcome"] for r in decisions(group)]
        if "different" in told:
            found["wrong"] += 1
        elif "partly" in told or "no_answer" in told:
            found["partly right"] += 1
        else:
            found["right" if told else "can't tell"] += 1
    return found


def report(rows):
    rated = answered(rows)
    head = f"{'':28}{'full matches':>14}{'':5}{'by session':>9}{'Wilson':>9}{'partly':>8}{'sessions':>10}"
    out = [f"{len(rows)} questions, {len(decisions(rows))} of them decisions; answered {len(rated)}", "", head]
    out.append(line("all", rated))
    for field in ("kind", "project", "form", "confidence", "verdict"):
        out += ["", f"by {field}"]
        for value, _ in Counter(r[field] for r in rated).most_common():
            out.append(line(str(value), [r for r in rated if r[field] == value]))
    both = [r for r in rated if r["baseline"] is not None]
    out += ["", f"against always taking the recommended option, on the {len(both)} questions with one"]
    if both:
        out.append(f"  judge {sum(r['same'] for r in both)}, always recommended {sum(r['baseline'] for r in both)}")
        low, high = (by_session(both, lambda r: r["same"] - r["baseline"], t) for t in (0.025, 0.975))
        out.append(f"  difference, 95% by session: {low:+.0%} to {high:+.0%}")
    out += ["", f"would have been sent, of {len({r['case'] for r in rows})} cases (each by its worst question)"]
    for level in ("safe", "autopilot"):
        found = sent(rows, level)
        told = ", ".join(f"{n} {what}" for what, n in found.most_common())
        out.append(f"  {level}: {sum(found.values())}" + (f" ({told})" if told else ""))
    return "\n".join(out)


def versus(before, after):
    """The change on the questions both runs decided on, an unanswered one counting as no match."""
    old = {(r["case"], r["question"]): r for r in decisions(before)}
    pairs = [
        {"session": r["session"], "change": r["same"] - old[r["case"], r["question"]]["same"]}
        for r in decisions(after)
        if (r["case"], r["question"]) in old
    ]
    if not pairs:
        return "no question in common"
    gained = sum(p["change"] > 0 for p in pairs)
    lost = sum(p["change"] < 0 for p in pairs)
    low, high = (by_session(pairs, lambda p: p["change"], t) for t in (0.025, 0.975))
    return (
        f"on {len(pairs)} questions in common: {gained} now match, {lost} no longer do\n"
        f"  change, 95% by session: {low:+.0%} to {high:+.0%}"
        + ("" if low > 0 or high < 0 else " (no clear difference)")
    )
