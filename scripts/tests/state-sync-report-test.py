#!/usr/bin/env python3
"""Tries scripts/state-sync-report.py with a made-up `gh`: what it opens, and that it adds to an open one."""

import os
import pathlib
import subprocess
import sys
import tempfile

SCRIPT = pathlib.Path(__file__).resolve().parents[1] / "state-sync-report.py"
FAILING = "Nightly state sync: the app and a real server disagree"
UNFINISHED = "Nightly state sync: the run did not finish"


def xml(*cases):
    out = "".join(
        f'<testcase name="{name}">' + (f'<failure message="{message}">trace</failure>' if message else "") + "</testcase>"
        for name, message in cases
    )
    return f"<testsuite>{out}</testsuite>"


def run(files, open_issues=""):
    """What the made-up `gh` was asked, and the text it was given."""
    with tempfile.TemporaryDirectory() as tmp:
        tmp = pathlib.Path(tmp)
        left = tmp / "left"
        left.mkdir()
        for name, text in files.items():
            (left / name).write_text(text)
        (tmp / "open").write_text(open_issues)
        gh = tmp / "gh"
        gh.write_text(
            "#!/bin/sh\n"
            # With these, gh asks GitHub's search, which did not find the workflow's own issue by its author.
            'case "$*" in *--author*|*--search*) [ "$2" = list ] && exit ;; esac\n'
            f'if [ "$2" = list ]; then cat "{tmp}/open"; exit; fi\n'
            f'echo "$*" > "{tmp}/asked"\n'
            'while [ "$1" != --body-file ]; do shift; done\n'
            f'cat "$2" > "{tmp}/body"\n'
        )
        gh.chmod(0o755)
        env = dict(os.environ, PATH=f"{tmp}{os.pathsep}{os.environ['PATH']}", ISSUES="1",
                   GH_REPO="o/r", RUN_URL="https://example.com/run", SHA="abc123")
        subprocess.run([sys.executable, str(SCRIPT), str(left)], env=env, check=True, capture_output=True)
        return (tmp / "asked").read_text(), (tmp / "body").read_text()


def main():
    failed = {
        "report.txt": "FAILED 7\n  round 0: wrong\n  --\n  12 ask s=s1\nAGAIN 7 did not fail again\n\nFAILED 9\n  round 1: wrong\nRAN 63\n",
        "a.xml": xml(("whatever_happens_the_phone_ends_up_with_what_the_server_has", "2 of 63 seeds"), ("another", None)),
    }
    asked, body = run(failed)
    assert asked.startswith(f"issue create --title {FAILING} "), asked
    for part in ["seed 7: did not fail again", "seed 9: did not get to run again", "POOLTIME_STATE_SYNC_SEEDS=7,9",
                 "git checkout abc123", "12 ask s=s1", "https://example.com/run"]:
        assert part in body, part
    assert "cut off" not in body and "test `whatever" not in body, body

    asked, _ = run(failed, f"3\t{UNFINISHED}\n5\t{FAILING}\n")
    assert asked.startswith("issue comment 5 "), asked

    asked, body = run({"a.xml": xml(("a_question_right_after_a_reply_shows", "expected"))})
    assert asked.startswith(f"issue create --title {FAILING} "), asked
    assert "--tests '*StateSyncTest.a_question_right_after_a_reply_shows'" in body and "SEEDS" not in body, body

    asked, body = run({}, f"5\t{FAILING}\n")
    assert asked.startswith(f"issue create --title {UNFINISHED} "), asked
    assert "nothing is known" in body, body

    # Cut off: seeds failed and the run never got to the end.
    _, body = run({"report.txt": "FAILED 4\n  round 0: wrong\n"})
    assert "cut off" in body and "seed 4: did not get to run again" in body, body
    print("ok")


if __name__ == "__main__":
    main()
