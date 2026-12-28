#!/usr/bin/env python3
"""Checks the tests that pull requests leave out on macOS (`profile.ci-macos` in
`.config/nextest.toml`): none of the files they are in may have code for macOS, and every part named
there must exist, so that a renamed one doesn't go unnoticed."""

import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
FOR_MACOS = re.compile(r"target_os|target_vendor|consts::OS")


def module(path, top):
    """The module path of a source file, with `::` at its end."""
    parts = list(path.relative_to(ROOT / top).with_suffix("").parts)
    if parts[-1] == "mod":
        parts.pop()
    return "::".join(parts) + "::"


def names(regex):
    """The parts a `^(a|b::(c|d))::` regex names."""
    body = regex.removeprefix("^(").removesuffix(")::")
    flat = re.sub(
        r"([\w:]+)\(([^)]*)\)",
        lambda m: "|".join(m[1] + x for x in m[2].split("|")),
        body,
    )
    return [n + "::" for n in flat.split("|")]


def main():
    config = (ROOT / ".config/nextest.toml").read_text()
    skipped = config.split("[profile.ci-macos]", 1)[1]
    bad = []
    for kind, top in (("lib", "src"), ("test", "tests/it")):
        found = re.search(rf"kind\({kind}\) and test\(/(.*?)/\)", skipped)
        if not found:
            sys.exit(f"check-macos-skips: no {kind} filter in .config/nextest.toml")
        files = {p: module(p, top) for p in (ROOT / top).rglob("*.rs")}
        for name in names(found[1]):
            mine = [p for p, m in files.items() if m.startswith(name)]
            if not mine:
                bad.append(f"{name.removesuffix('::')} is listed but has no file")
            for p in mine:
                if FOR_MACOS.search(p.read_text()):
                    bad.append(
                        f"{p.relative_to(ROOT)} has code for one system, "
                        "so its tests have to run on macOS too"
                    )
    for line in sorted(bad):
        print(f"check-macos-skips: {line}")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
