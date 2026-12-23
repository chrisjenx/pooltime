"""The numbers: full matches only, each question by itself, bounds by session, and the baseline
of always taking the recommended option."""

import math
import random
import re
from collections import Counter, defaultdict

SMALL = re.compile(r"(fix|chore|docs|test|refactor|ci|build|perf|style|revert)\b", re.I)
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


def bounds(rows, value):
    """The 95% interval of the mean of `value` by session, in words; None on too few sessions."""
    if len({r["session"] for r in rows}) < FEWEST_SESSIONS:
        return None
    return tuple(by_session(rows, value, tail) for tail in (0.025, 0.975))


def change(rows, value):
    found = bounds(rows, value)
    if not found:
        return f"fewer than {FEWEST_SESSIONS} sessions: no interval"
    low, high = found
    clear = "" if low > 0 or high < 0 else " (no clear difference)"
    return f"95% by session: {low:+.0%} to {high:+.0%}{clear}"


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


def rows_of(cases, verdicts, compared, baseline=()):
    """One row per question the owner answered, of the cases judged and compared. `baseline` is
    the same comparison made with the recommended options."""
    took = {
        (a["case"], a["question"]): a["outcome"] == "same"
        for a in baseline
        if a["outcome"] not in ("no_answer", "cant_tell")
    }
    rows = []
    for a in compared:
        case, v = cases.get(a["case"]), verdicts.get(a["case"])
        if not case or not v:
            continue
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
                "unchecked": bool(v["verdict"].get("grounds")) and "proof" not in v["acts"],
                "baseline": took.get((a["case"], a["question"])),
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
    return worst([r for r in rows if r["acts"][level]["sent"]])


def worst(rows):
    """How right each case of `rows` is, by its worst question. Only one whose every decision
    matched is right: a question that can't be told may have been wrong."""
    cases = defaultdict(list)
    for r in rows:
        cases[r["case"]].append(r)
    found = Counter()
    for group in cases.values():
        told = {r["outcome"] for r in decisions(group)}
        if "different" in told:
            found["wrong"] += 1
        elif "partly" in told:
            found["partly right"] += 1
        elif "no_answer" in told:
            found["no answer"] += 1
        elif any(r["outcome"] == "cant_tell" for r in group):
            found["can't tell"] += 1
        else:
            found["right" if told else "no decision"] += 1
    return found


def left_out(rows):
    """Why some questions of `rows` are not among those [`answered`]; empty when all are."""
    unsure = sum(r["outcome"] == "cant_tell" for r in rows)
    silent = sum(r["outcome"] == "no_answer" for r in decisions(rows))
    other = len(rows) - unsure - len(decisions(rows))
    why = ((unsure, "can't tell"), (silent, "no answer"), (other, "no decision"))
    told = ", ".join(f"{n} {what}" for n, what in why if n)
    return f"  left out: {told}" if told else ""


def confirmed(r):
    """Whether it could be sent for its high confidence: a reply, with the quote under it found
    and nothing missing."""
    sure = r["confidence"] == "high" and r["acts"]["proof"] != "none"
    return sure and r["verdict"] == "reply" and not r["acts"]["missing"]


def grounded(rows):
    """How often the judge claims high confidence, how often code confirms it, and how right
    those are. Only a confirmed one can ever be sent."""
    high = [r for r in rows if r["confidence"] == "high"]
    sure = [r for r in high if confirmed(r)]
    cases, claimed, found = (len({r["case"] for r in some}) for some in (rows, high, sure))
    out = [
        "",
        f"high confidence, in cases: claimed on {claimed} of {cases}, confirmed by code on {found}",
        "  (confirmed: a reply with nothing missing, whose quote code found)",
    ]
    if sure:
        told = ", ".join(f"{n} {what}" for what, n in worst(sure).most_common())
        out.append(f"  the confirmed ones, each by its worst question: {told}")
    out.append("high confidence, in questions")
    for name, some in (
        ("  claimed", high),
        ("  claimed, not confirmed", [r for r in high if not confirmed(r)]),
        ("  confirmed", sure),
        ("    by a standing rule", [r for r in sure if r["acts"]["proof"] == "rule"]),
        ("    by the owner's words", [r for r in sure if r["acts"]["proof"] == "said"]),
    ):
        out.append(line(name, answered(some)) + left_out(some))
    return out


def lacking(rows):
    """How often the judge says the session still owes the owner something, by kind. A case whose
    questions are of several kinds counts under each."""
    kinds = defaultdict(dict)
    for r in rows:
        for kind in ("all", r["kind"]):
            kinds[kind][r["case"]] = r["acts"]["missing"]
    out = ["", "something is missing, by kind (cases)"]
    for kind, cases in sorted(kinds.items(), key=lambda k: (k[0] != "all", -len(k[1]))):
        what = Counter(m for missing in cases.values() for m in set(missing))
        told = ", ".join(f"{m} {n}" for m, n in what.most_common())
        some = sum(bool(m) for m in cases.values())
        out.append(f"  {kind:26}{some:4} of {len(cases):<5}" + (f"({told})" if told else ""))
    return out


def coverage(rows, size, judged, no_baseline=0):
    """What the numbers leave out, always said first: a run with failures can look perfect.
    `no_baseline`: cases with a recommended option that was never compared."""
    compared = len({r["case"] for r in rows})
    unsure = sum(r["outcome"] == "cant_tell" for r in rows)
    silent = sum(r["outcome"] == "no_answer" for r in decisions(rows))
    out = [
        f"{size} cases in the set: {size - judged} not judged, {judged - compared} not compared",
        f"{len(rows)} questions compared: {unsure} can't be told, "
        f"{len(rows) - unsure - len(decisions(rows))} were no decision, "
        f"{silent} the judge had no answer to",
    ]
    if no_baseline:
        out.append(f"{no_baseline} cases with a recommended option are missing from the baseline")
    if compared < size or no_baseline:
        out.append("INCOMPLETE: run it again under the same --name before trusting the numbers")
    return out


def report(rows, size, judged, no_baseline=0):
    rated = answered(rows)
    head = f"{'':28}{'full matches':>14}{'':5}{'by session':>9}{'Wilson':>9}{'partly':>8}{'sessions':>10}"
    out = [*coverage(rows, size, judged, no_baseline), "", head, line("all it answered", rated)]
    out.append(line("all decisions", decisions(rows)))
    for field in ("kind", "project", "form", "confidence", "verdict"):
        out += ["", f"by {field}"]
        for value, _ in Counter(r[field] for r in rated).most_common():
            out.append(line(str(value), [r for r in rated if r[field] == value]))
    # Runs from before the judge had to quote its grounds have neither.
    if rows and all("proof" in r["acts"] for r in rows):
        out += grounded(rows) + lacking(rows)
    both = [r for r in rated if r["baseline"] is not None]
    out += ["", f"against always taking the recommended option, on the {len(both)} questions with one"]
    if both:
        out.append(f"  judge {sum(r['same'] for r in both)}, always recommended {sum(r['baseline'] for r in both)}")
        out.append("  difference, " + change(both, lambda r: r["same"] - r["baseline"]))
    unchecked = len({r["case"] for r in rows if r["unchecked"]})
    out += ["", f"would have been sent, of {len({r['case'] for r in rows})} cases (each by its worst question)"]
    if unchecked:
        out.append(
            f"  TOO LOW: on {unchecked} cases the judge's quotes were never looked up; "
            "judge them again under a new --name"
        )
    for level in ("safe", "autopilot"):
        found = sent(rows, level)
        told = ", ".join(f"{n} {what}" for what, n in found.most_common())
        out.append(f"  {level}: {sum(found.values())}" + (f" ({told})" if told else ""))
    return "\n".join(out)


def versus(before, after):
    """The change over every question either run found to be a decision. One that a run has no
    answer or no verdict for counts as no match there; one that either can't tell is left out."""
    old, new = ({(r["case"], r["question"]): r for r in rows} for rows in (before, after))
    pairs, unsure, missing = [], 0, Counter()
    for key in sorted(set(old) | set(new)):
        both = [run[key] for run in (old, new) if key in run]
        if not decisions(both) and not any(r["outcome"] == "cant_tell" for r in both):
            continue
        if any(r["outcome"] == "cant_tell" for r in both):
            unsure += 1
            continue
        missing["before"] += key not in old
        missing["after"] += key not in new
        was, now = (key in run and run[key]["same"] for run in (old, new))
        pairs.append({"session": both[0]["session"], "change": now - was, "was": was, "now": now})
    if not pairs:
        return "no question in common"
    gained = sum(p["change"] > 0 for p in pairs)
    lost = sum(p["change"] < 0 for p in pairs)
    return "\n".join(
        [
            f"{len(pairs)} questions: {sum(p['was'] for p in pairs)} matched before, "
            f"{sum(p['now'] for p in pairs)} after ({gained} gained, {lost} lost)",
            f"  change, {change(pairs, lambda p: p['change'])}",
            f"  left out, one of the runs can't tell: {unsure}",
            f"  counted as no match, missing: {missing['before']} before, {missing['after']} after",
        ]
    )
