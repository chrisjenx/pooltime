"""Shared pieces: the output folder, the Rust helper and `claude -p` runs."""

import json
import os
import subprocess
from pathlib import Path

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


def without_git(args):
    """`args` with git state left out of the prompt: today's commits may hold the answer too."""
    args = list(args)
    at = args.index("--settings") + 1
    args[at] = json.dumps({**json.loads(args[at]), "includeGitInstructions": False})
    return args


def claude(args, workdir, timeout=600):
    """Run `claude`; its structured answer (None when it failed) and why it failed."""
    Path(workdir).mkdir(parents=True, exist_ok=True)
    try:
        run = subprocess.run(
            ["claude", *without_git(args)],
            cwd=workdir,
            env=claude_env(os.environ),
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
        out = json.loads(run.stdout)
    except subprocess.TimeoutExpired:
        return None, "timed out"
    except ValueError:
        return None, f"no JSON (exit {run.returncode})"
    if isinstance(out, list):
        out = next((o for o in reversed(out) if o.get("type") == "result"), {})
    if out.get("is_error") or not isinstance(out.get("structured_output"), dict):
        return None, "claude gave no answer"
    return out["structured_output"], None
