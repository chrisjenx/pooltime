#!/usr/bin/env bash
# packaging/homebrew: the bottle's layout, and the formula a release gets. No network, no brew.
set -euo pipefail
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir "$tmp/in"
printf '#!/bin/sh\necho pooltime 9.8.7\n' >"$tmp/in/pooltime"
chmod 755 "$tmp/in/pooltime"
touch "$tmp/in/LICENSE" "$tmp/in/README.md"
tar -C "$tmp/in" -czf "$tmp/rel.tar.gz" pooltime LICENSE README.md
packaging/homebrew/make-bottle.sh 9.8.7 "$tmp/rel.tar.gz" "$tmp/out"
mkdir "$tmp/keg"
tar -C "$tmp/keg" -xzf "$tmp/out/pooltime-9.8.7.arm64_sonoma.bottle.tar.gz"
[ "$("$tmp/keg/pooltime/9.8.7/bin/pooltime")" = "pooltime 9.8.7" ] || fail "the bottle's binary"
[ -f "$tmp/keg/pooltime/9.8.7/LICENSE" ] || fail "the bottle's license"

sum() { printf "%064d" "$1"; }
sums() { # version, with a bottle?
    for t in aarch64-apple-darwin aarch64-unknown-linux-musl x86_64-unknown-linux-musl; do
        echo "$(sum 1)  pooltime-$1-$t.tar.gz"
    done
    [ -z "${2:-}" ] || echo "$(sum "$2")  pooltime-$1.arm64_sonoma.bottle.tar.gz"
}
fill() { # version, with a bottle?
    sums "$@" >"$tmp/sums"
    POOLTIME_SHA256SUMS="$tmp/sums" packaging/homebrew/update-formula.sh "$1" "$tmp/f.rb" >/dev/null
}
cp packaging/homebrew/pooltime.rb "$tmp/f.rb"
fill 9.8.6
cp "$tmp/f.rb" "$tmp/plain.rb"
grep -q 'bottle do' "$tmp/f.rb" && fail "a bottle nobody built"
fill 9.8.7 2
fill 9.8.8 3
[ "$(grep -c 'bottle do' "$tmp/f.rb")" = 1 ] || fail "one bottle block"
grep -q "root_url \"https://github.com/chrisjenx/pooltime/releases/download/v9.8.8\"" "$tmp/f.rb" || fail "root_url"
grep -q "any_skip_relocation, arm64_sonoma: \"$(sum 3)\"" "$tmp/f.rb" || fail "the bottle's sha256"
# Back to a release without one: exactly the formula from before.
fill 9.8.6
diff "$tmp/plain.rb" "$tmp/f.rb" || fail "the block is not removed cleanly"
echo "homebrew formula: ok"
