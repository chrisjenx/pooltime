#!/bin/sh
# Tests of scripts/ci-needs-macos.sh.
set -eu
cd "$(dirname "$0")/../.."
bad=0
# check WANT FILE...
check() {
    want=$1
    shift
    got=$(printf '%s\n' "$@" | sh scripts/ci-needs-macos.sh --files)
    [ "$got" = "$want" ] || {
        echo "FAIL: $* gave $got, not $want"
        bad=1
    }
}
check false docs/fleet.md
check false docs/a/b.md README.md AGENTS.md llms.txt
check false apps/mobile/core/src/commonMain/kotlin/A.kt docs/mobile.md
check false .github/workflows/mobile.yml
check false .release-please-manifest.json CHANGELOG.md Cargo.lock Cargo.toml crates/pooltime-plugin/Cargo.toml
check true src/main.rs
check true docs/fleet.md src/fleet/view/mod.rs
check true docs/fleet.md tests/it/docs.rs docs/mobile.md
check true Cargo.lock
check true Cargo.toml CHANGELOG.md
check true .release-please-manifest.json CHANGELOG.md Cargo.toml src/lib.rs
check true .github/workflows/ci.yml
check true .github/workflows/tests.yml
check true scripts/cross-macos/cc
check true scripts/check-docs.sh
check true src/docs/x.md
check true install.sh
check true ""

# From commits: a file moved out of src counts as a change there, and an unknown base runs macOS.
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
script=$(pwd)/scripts/ci-needs-macos.sh
cd "$tmp"
git init -q
commit() { git add -A && git -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false commit -qm "$1"; }
mkdir src docs
echo "some text" >src/a.md && commit one
echo "more" >docs/b.md && commit two
git mv src/a.md docs/a.md && commit three
same() {
    [ "$2" = "$3" ] || {
        echo "FAIL: $1 gave $2, not $3"
        bad=1
    }
}
same "a docs commit" "$(sh "$script" HEAD~2 HEAD~1)" false
same "a move out of src" "$(sh "$script" HEAD~1 HEAD)" true
same "an unknown base" "$(sh "$script" 0000000000000000000000000000000000000000 HEAD)" true
same "no base" "$(sh "$script" "" HEAD)" true
[ "$bad" = 0 ] && echo "ci-needs-macos: ok"
exit "$bad"
