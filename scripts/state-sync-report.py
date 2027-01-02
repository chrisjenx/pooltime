#!/usr/bin/env python3
"""Opens the issue for a failed nightly run of the state sync tests (.github/workflows/state-sync.yml),
or adds to the open one: one for sequences that fail, one for a run that did not finish.

usage: state-sync-report.py DIR

DIR holds what the run left: report.txt (StateSyncTest.kt writes it) and the test results (*.xml).
Either may be missing. It needs GH_REPO, RUN_URL and SHA; without ISSUES=1 it only prints what it
would write."""

import os
import pathlib
import re
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET

FAILING = "Nightly state sync: the app and a real server disagree"
UNFINISHED = "Nightly state sync: the run did not finish"
# The random sequences' own test: report.txt says more about it than its result does.
RANDOM = "whatever_happens_the_phone_ends_up_with_what_the_server_has"
# GitHub takes 65536 characters.
DETAILS = 50000


def read(folder):
    """The failed seeds with their verdicts, the text about them, whether all ran, and the failed tests."""
    seeds, text, ran = {}, [], False
    report = folder / "report.txt"
    if report.is_file():
        for line in report.read_text(errors="replace").splitlines():
            if m := re.fullmatch(r"FAILED (\d+)", line):
                seeds[m[1]] = "did not get to run again"
            elif m := re.fullmatch(r"AGAIN (\d+) (.+)", line):
                seeds[m[1]] = m[2]
            elif re.fullmatch(r"RAN \d+", line):
                ran = True
                continue
            text.append(line)
    tests = {}
    for result in sorted(folder.rglob("*.xml")):
        for case in ET.parse(result).getroot().iter("testcase"):
            failure = case.find("failure")
            if failure is None:
                failure = case.find("error")
            name = case.get("name", "?")
            # With seeds named, its failure says nothing new.
            if failure is not None and not (name == RANDOM and seeds):
                tests[name] = (failure.get("message") or failure.text or "")[:2000]
    return seeds, "\n".join(text).strip(), ran, tests


def fenced(text):
    return f"~~~~\n{text.replace('~~~~', '~~ ~~')}\n~~~~"


def body(seeds, text, ran, tests, run_url, sha):
    out = [f"Run: {run_url}, at {sha}."]
    if not seeds and not tests:
        out.append("It ended before any test failed: nothing is known about the sequences. The run's log says why.")
        return "\n\n".join(out)
    if not ran and seeds:
        out.append("The run was cut off before all sequences were done.")
    if seeds:
        out.append("\n".join(f"- seed {seed}: {verdict}" for seed, verdict in seeds.items()))
    if tests:
        out.append("\n".join(f"- test `{name}` failed" for name in tests))
    only = []
    if seeds:
        only.append(
            f"POOLTIME_STATE_SYNC_MOVES=1 POOLTIME_STATE_SYNC_SEEDS={','.join(seeds)} "
            "./gradlew :core:testAndroidHostTest --rerun --tests '*StateSyncTest.whatever*'"
        )
    only += [f"./gradlew :core:testAndroidHostTest --rerun --tests '*StateSyncTest.{name}'" for name in tests if name != RANDOM]
    if only:
        commands = [
            f"git checkout {sha}",
            "cargo test --test it --no-run    # prints the test program's path",
            "cd apps/mobile",
            "export POOLTIME_STATE_SYNC_RIG=<that path, from the root>",
        ] + only
        out.append("To run it on your own machine (it depends on timing, so try a few times):\n\n" + fenced("\n".join(commands)))
    details = "\n\n".join([text] + [f"{name}\n{message}" for name, message in tests.items()]).strip()
    if len(details) > DETAILS:
        details = details[:DETAILS] + "\n[cut; the run's artifact has all of it]"
    out.append("<details><summary>What was wrong, and the logs</summary>\n\n" + fenced(details) + "\n\n</details>")
    return "\n\n".join(out)


def gh(*args):
    return subprocess.run(["gh", *args], check=True, capture_output=True, text=True).stdout


def main():
    seeds, text, ran, tests = read(pathlib.Path(sys.argv[1]))
    title = FAILING if seeds or tests else UNFINISHED
    said = body(seeds, text, ran, tests, os.environ["RUN_URL"], os.environ["SHA"])
    if os.environ.get("ISSUES") != "1":
        print(f"{title}\n\n{said}")
        return
    # Only the workflow's own: anybody can open an issue with this title. Filtered here, and without
    # gh's search: `gh issue list --author app/github-actions` did not find the workflow's own issue.
    open_ones = gh("issue", "list", "--state", "open", "--limit", "1000", "--json", "number,title,author",
                   "--jq", '.[] | select(.author.login == "app/github-actions") | "\\(.number)\\t\\(.title)"')
    numbers = [n for n, _, t in (line.partition("\t") for line in open_ones.splitlines()) if t == title]
    with tempfile.NamedTemporaryFile("w", suffix=".md") as file:
        file.write(said)
        file.flush()
        if numbers:
            print(gh("issue", "comment", numbers[0], "--body-file", file.name))
        else:
            print(gh("issue", "create", "--title", title, "--body-file", file.name))


if __name__ == "__main__":
    main()
