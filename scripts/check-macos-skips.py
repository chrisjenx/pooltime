#!/usr/bin/env python3
"""Checks the tests that pull requests leave out on macOS (`profile.ci-macos` in
`.config/nextest.toml`): none of the files they are in may have code for one system, nor may the
parts of pooltime that a listed integration test names. Every part listed must exist, so that a
renamed one doesn't go unnoticed. It can't see what the tests' code calls further down."""

import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
FOR_MACOS = re.compile(r"target_os|target_vendor|consts::OS")
# What an integration test names of pooltime: a module, or something in one.
USES = re.compile(r"\bpooltime::([a-z_]+(?:::[a-z_]+)*)")


def module(path, top):
    """The module path of a source file, with `::` at its end."""
    parts = list(path.relative_to(ROOT / top).with_suffix("").parts)
    if parts[-1] == "mod":
        parts.pop()
    return "::".join(parts) + "::"


def files(name, top, exact=False):
    """The files of a part: its module and, unless `exact`, those below and beside it
    (`x_tests.rs`)."""
    beside = name.removesuffix("::") + "_tests::"
    return [
        p
        for p in (ROOT / top).rglob("*.rs")
        if (m := module(p, top)) == name
        or (not exact and (m.startswith(name) or m == beside))
    ]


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
        found = re.findall(rf"kind\({kind}\) and test\(/(.*?)/\)", skipped)
        if not found:
            sys.exit(f"check-macos-skips: no {kind} filter in .config/nextest.toml")
        for name in [n for regex in found for n in names(regex)]:
            mine = files(name, top)
            if not mine:
                bad.append(f"{name.removesuffix('::')} is listed but has no file")
            if kind == "test":
                for used in {u for p in mine for u in USES.findall(p.read_text())}:
                    parts = used.split("::")
                    for end in range(len(parts), 0, -1):
                        module_files = files("::".join(parts[:end]) + "::", "src", exact=True)
                        if module_files:
                            mine += module_files
                            break
            for p in mine:
                if FOR_MACOS.search(p.read_text()):
                    bad.append(
                        f"{p.relative_to(ROOT)} has code for one system, "
                        f"so the tests of {name.removesuffix('::')} have to run on macOS too"
                    )
    for line in sorted(bad):
        print(f"check-macos-skips: {line}")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
