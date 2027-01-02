#!/usr/bin/env python3
"""check-examples.py [TAG]: the server's and the app's example messages only gain.

The examples in apps/mobile/core/src/commonTest/fixtures/ against those of the newest release tag
(or TAG): a field that is gone, or holds another type, fails, unless docs/removed-fields.txt names
it (`docs/mobile.md`, The messages). An older app or server still reads what that release wrote.
"""

import json
import pathlib
import subprocess
import sys

FIXTURES = "apps/mobile/core/src/commonTest/fixtures"
REMOVED = "docs/removed-fields.txt"


def git(*args):
    return subprocess.run(["git", *args], check=True, capture_output=True, text=True).stdout


def shape(value, at, out):
    """Each place in `value`, with the types found there. A list's entries count as one."""
    if value is None:
        return
    out.setdefault(at, set()).add("number" if type(value) in (int, float) else type(value).__name__)
    if isinstance(value, dict):
        for key, v in value.items():
            shape(v, f"{at}.{key}".lstrip("."), out)
    elif isinstance(value, list):
        for v in value:
            shape(v, f"{at}[]", out)


def fields(name, text):
    value = json.loads(text)
    # What the app sends, by route: one request's field doesn't stand in for another's.
    if name == "sent/requests.json":
        by_route = {}
        for r in value:
            route = f"{r['method']} {r['path'].split('?')[0]}"
            by_route.setdefault(route, []).append(r.get("body"))
        value = by_route
    out = {}
    shape(value, "", out)
    return out


def main():
    if len(sys.argv) > 1:
        tag = sys.argv[1]
    else:
        refs = git("ls-remote", "--tags", "--refs", "--sort=-v:refname", "origin", "v*")
        tag = refs.split()[1].removeprefix("refs/tags/")
        git("fetch", "--quiet", "--no-tags", "--depth=1", "origin", f"refs/tags/{tag}:refs/tags/{tag}")
    root = pathlib.Path(git("rev-parse", "--show-toplevel").strip())
    removed = root / REMOVED
    meant = {
        line.split("#")[0].strip()
        for line in (removed.read_text().splitlines() if removed.exists() else [])
    }
    wrong = []
    for path in git("ls-tree", "-r", "--name-only", "--full-tree", tag, "--", FIXTURES).splitlines():
        name = path.removeprefix(FIXTURES + "/")
        if not name.endswith(".json"):
            continue
        now_file = root / path
        now = fields(name, now_file.read_text()) if now_file.exists() else {}
        for at, types in sorted(fields(name, git("show", f"{tag}:{path}")).items()):
            if not at or types == now.get(at):
                continue
            # A field that is gone takes what was under it along.
            place = f"{name} {at}"
            if any(place == m or place.startswith((m + ".", m + "[]")) for m in meant):
                continue
            what = f"now {'/'.join(sorted(now[at]))}" if at in now else "gone"
            wrong.append(f"{place}  # {'/'.join(sorted(types))} in {tag}, {what}")
    if wrong:
        print(f"The examples of {tag} have what these no longer do:\n")
        print("\n".join(wrong))
        print(f"\nAn older app or server may still read it. If that is meant, add the line to {REMOVED}.")
        return 1
    print(f"examples: everything of {tag} is still there")
    return 0


if __name__ == "__main__":
    sys.exit(main())
