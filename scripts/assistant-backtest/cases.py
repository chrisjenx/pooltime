"""Find the cases: points where a session stopped and the owner's own words or pick came next.

Transcripts are only read. A case's id is a hash of the reply's row id, so it is the same on
every run and names nothing.
"""

import gzip
import hashlib
import json
import os
import random
import re
import subprocess
import tempfile
from collections import Counter, defaultdict, deque
from concurrent.futures import ProcessPoolExecutor
from datetime import datetime
from pathlib import Path

from common import ask, read_jsonl, write_jsonl

# The rows a judge would read. The rest is Claude Code's bookkeeping, and some of it (the queue,
# the last prompt) can hold the reply before it was sent.
KEPT = ('"type":"user"', '"type":"assistant"', '"type":"system"', '"type":"attachment"')
NAMES = {"ai-title": "aiTitle", "custom-title": "customTitle", "agent-name": "agentName"}
READ = (*KEPT[:2], '"type":"pr-link"', *(f'"type":"{n}"' for n in NAMES))
NOT_TYPED = ("/", "!", "<command-", "<local-command", "<bash-", "<system", "<cross-session", "<task-")
# As much as pooltime's own peek reads.
PEEK_BYTES = 2_000_000
# An answer sooner than this was typed before the stop was read.
SOONEST_SECS = 10


def case_id(row_id):
    return hashlib.sha256(row_id.encode()).hexdigest()[:16]


def millis(stamp):
    return int(datetime.fromisoformat(stamp.replace("Z", "+00:00")).timestamp() * 1000)


def words(content):
    if isinstance(content, str):
        return content.strip()
    blocks = [b for b in content or [] if isinstance(b, dict) and b.get("type") == "text"]
    return "\n".join(b.get("text", "") for b in blocks).strip()


def only_pictures(text):
    return not re.sub(r"\[Image[^\]]*\]", "", text).strip()


def scan(path):
    """The cases in one transcript, and why other owner messages were passed over."""
    found, passed = [], Counter()
    name, prs, dialogs, stopped = "", [], {}, None
    typed, broken, between, automated = 0, False, False, False
    with open(path, encoding="utf-8", errors="replace") as f:
        for at, line in enumerate(f):
            if not any(k in line for k in READ):
                continue
            try:
                row = json.loads(line)
            except ValueError:
                continue
            if not isinstance(row, dict) or row.get("isSidechain"):
                continue
            kind = row.get("type")
            if kind in NAMES:
                name = row.get(NAMES[kind]) or name
            elif kind == "pr-link":
                url = row.get("prUrl") or row.get("url")
                if url and url not in prs:
                    prs.append(url)
            elif kind == "assistant":
                if row.get("isApiErrorMessage"):
                    broken = True
                    continue
                stopped, broken, between = (at, row), False, False
                for block in row["message"].get("content") or []:
                    if block.get("type") == "tool_use" and block.get("name") == "AskUserQuestion":
                        dialogs[block["id"]] = (at, row)
            if kind != "user":
                continue
            automated = automated or row.get("entrypoint") == "sdk-cli"
            content = row["message"].get("content")
            result = row.get("toolUseResult")
            case = {
                "id": case_id(row.get("uuid") or ""),
                "file": str(path),
                "session": row.get("sessionId"),
                "cwd": row.get("cwd") or "",
                "at": row.get("timestamp"),
                "name": name,
                "prs": prs[-12:],
            }
            if isinstance(result, dict) and "answers" in result and "questions" in result:
                call = next((b.get("tool_use_id") for b in content if "tool_use_id" in b), None)
                if call in dialogs and not automated:
                    cut, asked = dialogs[call]
                    notes = result.get("annotations") or {}
                    case.update(
                        form="dialog",
                        cut=cut,
                        cut_at=asked["timestamp"],
                        questions=[
                            {
                                "question": q["question"],
                                "options": [o["label"] for o in q.get("options") or []],
                                "multi": bool(q.get("multiSelect")),
                                "answer": result["answers"].get(q["question"]),
                                "note": (notes.get(q["question"]) or {}).get("notes"),
                            }
                            for q in result["questions"]
                        ],
                    )
                    found.append(case)
                continue
            origin = row.get("origin")
            origin = origin.get("kind") if isinstance(origin, dict) else None
            text = words(content)
            if origin != "human":
                if "[Request interrupted" in text:
                    broken = True
                elif origin or (isinstance(content, str) and not row.get("isMeta")):
                    between = True
                continue
            typed += 1
            why = None
            if typed == 1 or stopped is None:
                why = "first message"
            elif automated or row.get("isMeta"):
                why = "automated"
            elif not text or text.startswith(NOT_TYPED):
                why = "a command"
            elif only_pictures(text):
                why = "only pictures"
            elif broken:
                why = "interrupted"
            elif between:
                why = "something else came between"
            else:
                said = stopped[1]["message"].get("content") or []
                sent = row.get("sentAtMs") or millis(row["timestamp"])
                if any(b.get("type") == "tool_use" for b in said) or not words(said):
                    why = "mid-turn"
                elif sent - millis(stopped[1]["timestamp"]) < SOONEST_SECS * 1000:
                    why = "typed before the stop was read"
            broken = False
            between = True  # A second message before any answer is no reply of its own.
            if why:
                passed[why] += 1
                continue
            case.update(form="text", cut=stopped[0], cut_at=stopped[1]["timestamp"], reply=text)
            found.append(case)
    return found, passed


def cuts(path, cases, size):
    """Each case of one transcript with the transcript up to and including the row the session
    stopped on: its last `size` bytes, in whole rows. The file is read once, however many."""
    stops = defaultdict(list)
    for c in cases:
        stops[c["cut"]].append(c)
    rows, held = deque(), 0
    with open(path, encoding="utf-8", errors="replace") as f:
        for at, line in enumerate(f):
            if any(k in line for k in KEPT):
                rows.append(line)
                held += len(line)
                while held > size and len(rows) > 1:
                    held -= len(rows.popleft())
            for c in stops.pop(at, ()):
                yield c, "".join(rows)
            if not stops:
                return


def by_file(cases):
    files = defaultdict(list)
    for c in cases:
        files[c["file"]].append(c)
    return files.items()


def pull_requests(cases):
    """Every pull request of the repositories the cases link, by URL, from GitHub."""
    query = """query($o:String!,$n:String!,$endCursor:String){repository(owner:$o,name:$n){
      pullRequests(first:100,after:$endCursor){nodes{number url title createdAt closedAt mergedAt}
      pageInfo{hasNextPage endCursor}}}}"""
    urls = {u for c in cases for u in c["prs"]}
    repos = {m[1] for m in (re.match(r"https://github\.com/([^/]+/[^/]+)/pull/", u) for u in urls) if m}
    found = {}
    for repo in sorted(repos):
        owner, name = repo.split("/")
        jq = ".data.repository.pullRequests.nodes[] | @json"
        args = ["gh", "api", "graphql", "--paginate", "-f", f"query={query}"]
        args += ["-f", f"o={owner}", "-f", f"n={name}", "--jq", jq]
        out = subprocess.run(args, capture_output=True, text=True)
        if out.returncode != 0:
            print("  one repository's pull requests can't be read; its merges stay unsplit")
        for line in out.stdout.split("\n"):
            if line:
                pr = json.loads(line)
                found[pr["url"].lower()] = pr
    return found


def open_then(case, prs):
    """The case's pull requests that were open when the session stopped."""
    then = case["cut_at"]
    linked = [prs[u.lower()] for u in case["prs"] if u.lower() in prs]
    return [
        {"number": p["number"], "title": p["title"]}
        for p in linked
        if p["createdAt"] <= then and not (p["closedAt"] and p["closedAt"] <= then)
    ]


def project_of(cwd, known):
    """`owner/repo` of the checkout `cwd` is or was in (its worktree may be gone)."""
    root = cwd.split("/.claude/")[0]
    if root not in known:
        out = subprocess.run(
            ["git", "-C", root or "/", "remote", "get-url", "origin"], capture_output=True, text=True
        )
        m = re.search(r"([^/:]+/[^/]+?)(\.git)?\s*$", out.stdout)
        known[root] = m[1] if m else os.path.basename(root)
    return known[root]


def look(helper, path, cases, scratch):
    """What pooltime sees in each case of one transcript, by case id."""
    seen = {}
    for c, text in cuts(path, cases, PEEK_BYTES):
        with tempfile.NamedTemporaryFile("w", dir=scratch, suffix=".jsonl", encoding="utf-8") as f:
            f.write(text)
            f.flush()
            request = {"op": "look", "path": f.name, "open_pr": bool(c["open_prs"])}
            seen[c["id"]] = ask(helper, [request])[0]
    return seen


def freeze(folder, path, cases, size):
    """Keep the cases' transcripts; the ids of those kept (none when the file is gone)."""
    kept = []
    try:
        for c, text in cuts(path, cases, size):
            with gzip.open(folder / f"{c['id']}.gz", "wt", encoding="utf-8", compresslevel=6) as f:
                f.write(text)
            kept.append(c["id"])
    except FileNotFoundError:
        pass
    return kept


def collect(profile, out, helper, since=None, skip=None, github=True):
    files = sorted(Path(profile).expanduser().glob("projects/*/*.jsonl"))
    if skip:
        files = [f for f in files if not re.search(skip, f.parent.name)]
    passed, found = Counter(), {}
    with ProcessPoolExecutor(8) as pool:
        for cases, why in pool.map(scan, files):
            passed += why
            for c in cases:
                # A moved or forked session copies its rows, ids and all.
                if c["at"] and (not since or c["at"] >= since):
                    found.setdefault(c["id"], c)
    cases = sorted(found.values(), key=lambda c: c["at"])
    prs = pull_requests(cases) if github else {}
    known = {}
    for c in cases:
        c["open_prs"] = open_then(c, prs)
        c["project"] = project_of(c["cwd"], known)
    seen = {}
    with tempfile.TemporaryDirectory(dir=out) as scratch, ProcessPoolExecutor(8) as pool:
        for job in [pool.submit(look, helper, p, cs, scratch) for p, cs in by_file(cases)]:
            seen.update(job.result())
    for c in cases:
        c.update(seen.get(c["id"], {}))
    stalls = [c for c in cases if c.get("stall")]
    write_jsonl(out / "cases.jsonl", stalls)
    print(f"{len(files)} transcripts, {len(cases)} answers after a stop, {len(stalls)} stalls")
    print("passed over:", dict(passed.most_common()))


def spread(cases, per_session, seed):
    """The cases in a fixed random order that visits every project, month and stall, big groups
    more often, with at most `per_session` of any one session."""
    r = random.Random(seed)
    cases = sorted(cases, key=lambda c: c["id"])
    r.shuffle(cases)
    taken, groups = Counter(), defaultdict(list)
    for c in cases:
        if taken[c["session"]] < per_session:
            taken[c["session"]] += 1
            groups[c["project"], c["at"][:7], c["form"], c["stall"]].append(c)
    keys = sorted(groups)
    share = {k: len(groups[k]) ** 0.5 for k in keys}
    due, order = {k: r.random() for k in keys}, []
    while keys:
        for k in keys:
            due[k] += share[k]
        k = max(keys, key=lambda k: due[k])
        due[k] -= sum(share[j] for j in keys)
        order.append(groups[k].pop())
        keys = [j for j in keys if groups[j]]
    return order


def split(out, heldout, tune, used, per_session, seed, keep_mb):
    """Freeze the two sets, transcripts and all, once: runs on them stay comparable even after
    Claude Code cleans its transcripts up."""
    if (out / "heldout.jsonl").exists():
        raise SystemExit("the held-out set is already frozen; use another --out for a new one")
    cases = read_jsonl(out / "cases.jsonl")
    used = set(Path(used).read_text(encoding="utf-8").split()) if used else set()
    fresh = spread([c for c in cases if c["id"] not in used], per_session, seed)
    held = fresh[:heldout]
    names = {c["id"] for c in held}
    # What was tuned on before is the best thing to go on tuning on.
    rest = [c for c in cases if c["id"] not in names]
    known = spread([c for c in rest if c["id"] in used], per_session, seed)
    picked = {c["id"] for c in known}
    more = spread([c for c in rest if c["id"] not in picked], per_session, seed)
    sets = {"heldout": held, "tune": (known + more)[:tune]}
    (out / "transcripts").mkdir(exist_ok=True)

    # The held-out set last: once it is there, the split is done.
    for name in ("tune", "heldout"):
        with ProcessPoolExecutor(8) as pool:
            jobs = [
                pool.submit(freeze, out / "transcripts", p, cs, keep_mb * 1_000_000)
                for p, cs in by_file(sets[name])
            ]
            kept = {i for job in jobs for i in job.result()}
        frozen = [c for c in sets[name] if c["id"] in kept]
        write_jsonl(out / f"{name}.jsonl", frozen)
        print(f"{name}: {len(frozen)} cases of {len({c['session'] for c in frozen})} sessions")
