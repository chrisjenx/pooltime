#!/bin/sh
# ci-needs-macos.sh BASE HEAD, or ci-needs-macos.sh --files < list
#
# Prints whether the Rust checks have to run on macOS for the files changed between two commits:
# `false` only when every one of them is known not to matter there, `true` for anything else, also
# when the change can't be read. macOS runners are few (five at a time for the whole account), so
# CI (`.github/workflows/ci.yml`) asks this first. Linux always runs everything.
#
# Not needed on macOS:
# - the docs: scripts/check-docs.sh runs their commands on Linux, and on macOS with the next change
#   that needs it, so before a release. Keep `sh run` blocks to what works on both;
# - the phone app: its Rust side (tests/it/mobile_fixtures.rs) compares files, the same on Linux,
#   and the app has its own macOS job (mobile.yml);
# - workflows that say nothing about the Rust checks;
# - a release commit: versions and the changelog only, on top of a commit that was checked. The
#   release workflow builds it on macOS and runs the binary.
set -eu

if [ "${1:-}" = --files ]; then
    files=$(cat)
else
    base=${1:-}
    head=${2:-HEAD}
    if [ -z "$base" ] || ! files=$(git diff --name-only --no-renames "$base" "$head" 2>/dev/null); then
        echo true
        exit 0
    fi
fi
[ -n "$files" ] || {
    echo true
    exit 0
}

# Only release-please changes the manifest, together with the versions.
release=false
if printf '%s\n' "$files" | grep -qx '\.release-please-manifest\.json'; then
    release=true
fi

printf '%s\n' "$files" | {
    while IFS= read -r f; do
        case $f in
        docs/* | apps/mobile/* | README.md | AGENTS.md | CLAUDE.md | CHANGELOG.md | llms.txt | LICENSE) ;;
        .github/workflows/mobile.yml | .github/workflows/leak-check.yml | .github/workflows/pr-title.yml) ;;
        .release-please-manifest.json) ;;
        Cargo.toml | Cargo.lock | crates/*/Cargo.toml | harness/Cargo.toml)
            [ "$release" = true ] || {
                echo true
                exit 0
            }
            ;;
        *)
            echo true
            exit 0
            ;;
        esac
    done
    echo false
}
