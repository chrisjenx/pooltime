"""Shared pieces: the output folder, the Rust helper and `claude -p` runs."""

import json
import os
import re
import subprocess
import tempfile
from pathlib import Path

# Every run's folder, always empty. One for all: Claude Code keeps a folder per working folder.
WORK = Path(tempfile.gettempdir()).resolve() / "pooltime-assistant"
HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent


def read_jsonl(path):
    path = Path(path)
    if not path.exists():
        return []
    with path.open(encoding="utf-8") as f:
        return [json.loads(line) for line in f if line.strip()]


def write_jsonl(path, rows):
    with Path(path).open("w", encoding="utf-8") as f:
        for r in rows:
            f.write(json.dumps(r, separators=(",", ":")) + "\n")


def build_helper():
    """Build pooltime's side of the backtest from this checkout and say where it is."""
    subprocess.run(
        ["cargo", "build", "-q", "--example", "assistant-backtest"], cwd=REPO, check=True
    )
    target = Path(os.environ.get("CARGO_TARGET_DIR") or REPO / "target")
    return str(target / "debug" / "examples" / "assistant-backtest")


def ask(helper, requests):
    """One answer of the helper per request."""
    sent = "".join(json.dumps(r) + "\n" for r in requests)
    out = subprocess.run([helper], input=sent, capture_output=True, text=True, check=True)
    answers = [json.loads(line) for line in out.stdout.split("\n") if line]
    if len(answers) != len(requests):
        raise RuntimeError("the helper gave fewer answers than it was asked for")
    return answers


def claude_env(base):
    """The environment of a run: nothing of the calling session's, and none of today's CLAUDE.md,
    rules or memory, which may already hold the answer."""
    env = {k: v for k, v in base.items() if k != "CLAUDECODE" and not k.startswith("CLAUDE_")}
    if base.get("CLAUDE_CONFIG_DIR"):
        env["CLAUDE_CONFIG_DIR"] = base["CLAUDE_CONFIG_DIR"]
    env["CLAUDE_CODE_DISABLE_CLAUDE_MDS"] = "1"
    env["CLAUDE_CODE_DISABLE_AUTO_MEMORY"] = "1"
    return env


def alone(args):
    """`args` for a run that knows only its case. Git state is left out of the prompt: today's
    commits may hold the answer. The judge's own `--restricted` keeps it to the folders it is given,
    whatever the profile allows. Every event is printed, so what was read can be checked."""
    args = list(args)
    at = args.index("--settings") + 1
    if "--restricted" not in args[:at]:
        raise SystemExit("the judge's flags no longer keep it to its case: not running")
    args[at] = json.dumps({**json.loads(args[at]), "includeGitInstructions": False})
    args[args.index("--output-format") + 1] = "stream-json"
    return [args[0], "--verbose", *args[1:]]


def told(stdout):
    """The result event of a run, and each file or folder it looked at: (tool, path, pattern, went),
    where `went` is "read", "refused" (by Claude Code's permissions, and nothing else) or "failed"."""
    calls, went, result = {}, {}, {}
    for line in stdout.split("\n"):
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if event.get("type") == "result":
            result = event
        message = event.get("message")
        content = message.get("content") if isinstance(message, dict) else None
        for block in content if isinstance(content, list) else []:
            if not isinstance(block, dict):
                continue
            if block.get("type") == "tool_use" and block.get("name") in ("Read", "Grep", "Glob"):
                given = block.get("input") or {}
                path = given.get("file_path") or given.get("path") or "."
                calls[block["id"]] = (block["name"], path, given.get("pattern") or "")
            elif block.get("type") == "tool_result":
                went[block.get("tool_use_id")] = "failed" if block.get("is_error") else "read"
    for denial in result.get("permission_denials") or []:
        if went.get(denial.get("tool_use_id")) != "read":
            went[denial.get("tool_use_id")] = "refused"
    return result, [(*call, went.get(i, "failed")) for i, call in calls.items()]


def outside(looks, folders, cwd):
    """The looks that were let through beyond `folders` and the run's own empty folder."""
    roots = [Path(f).resolve() for f in (*folders, cwd)]

    def within(path):
        path = (Path(cwd) / Path(path).expanduser()).resolve()
        return any(path == r or r in path.parents for r in roots)

    return [
        look
        for look in looks
        if look[3] == "read"
        and not (
            within(look[1])
            # A Glob's pattern can name another folder by itself.
            and (look[0] != "Glob" or within(re.split(r"[*?\[{]", look[2])[0] or "."))
        )
    ]


def own_output(cwd):
    """Where Claude Code saves a run's own long tool results, which it then reads back."""
    config = Path(os.environ.get("CLAUDE_CONFIG_DIR") or "~/.claude").expanduser()
    return config / "projects" / re.sub(r"[^A-Za-z0-9]", "-", str(cwd))


def claude(args, folders=(), timeout=600):
    """Run `claude` in an empty folder; its structured answer (None when it failed),
    why it failed, and what it looked at. An answer that looked beyond `folders` is an error."""
    WORK.mkdir(exist_ok=True)
    if any(WORK.iterdir()):
        raise SystemExit(f"{WORK} must be empty: the judge can read what is in it")
    try:
        run = subprocess.run(
            ["claude", *alone(args)],
            cwd=WORK,
            env=claude_env(os.environ),
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired:
        return None, "timed out", []
    out, looks = told(run.stdout)
    if outside(looks, (*folders, own_output(WORK)), WORK):
        raise SystemExit("a run read files outside its case: its answer can't be trusted")
    if out.get("is_error") or not isinstance(out.get("structured_output"), dict):
        return None, f"claude gave no answer (exit {run.returncode})", looks
    return out["structured_output"], None, looks
