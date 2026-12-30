#!/bin/sh
# Fill a formula with a release's URLs and sha256s. The release workflow runs it on the tap's
# Formula/pooltime.rb after each release; by hand, give it a checkout of chrisjenx/homebrew-tap:
#
#   packaging/homebrew/update-formula.sh <version> [formula]
#
# (the default formula, packaging/homebrew/pooltime.rb, is only the template).
#
# The checksums come from the release's SHA256SUMS asset, fetched from
# $POOLTIME_RELEASE_BASE/v<version>/SHA256SUMS (default base:
# https://github.com/chrisjenx/pooltime/releases/download), or read from the local file
# $POOLTIME_SHA256SUMS when that is set. Fails unless all three targets are listed (macOS on Apple
# silicon, Linux musl on arm64 and x86_64; there is no Intel Mac build).
#
# A formula from before Intel Macs were dropped (an on_macos block with on_arm and on_intel) gets
# its on_macos block replaced with the template's shape: the Apple silicon url and sha256, and
# `depends_on arch: :arm64`.
#
# The macOS bottle (make-bottle.sh) goes in a `bottle do` block after the license when the release
# has one; a release without one gets a formula without the block.
set -eu

die() {
    printf 'update-formula: error: %s\n' "$*" >&2
    exit 1
}

if [ $# -lt 1 ] || [ $# -gt 2 ]; then
    die "usage: $0 <version> [formula]"
fi
version="${1#v}"
case "$version" in
    '' | *[!0-9A-Za-z.+-]*) die "invalid version: $1" ;;
esac
formula="${2:-$(dirname "$0")/pooltime.rb}"
[ -f "$formula" ] || die "formula not found: $formula"

base="${POOLTIME_RELEASE_BASE:-https://github.com/chrisjenx/pooltime/releases/download}"
tmp=$(mktemp -d 2>/dev/null || mktemp -d -t pooltime-formula)
trap 'rm -rf "$tmp"' EXIT

if [ -n "${POOLTIME_SHA256SUMS:-}" ]; then
    cp "$POOLTIME_SHA256SUMS" "$tmp/SHA256SUMS"
else
    # Retry briefly (a 404 included): right after a release is published the asset may not be visible yet.
    curl -fsSL --retry 6 --retry-delay 5 --retry-all-errors -o "$tmp/SHA256SUMS" "${base}/v${version}/SHA256SUMS" ||
        die "could not download ${base}/v${version}/SHA256SUMS"
fi

for target in aarch64-apple-darwin aarch64-unknown-linux-musl x86_64-unknown-linux-musl; do
    asset="pooltime-${version}-${target}.tar.gz"
    sum=$(awk -v a="$asset" '$2 == a || $2 == "*" a { print $1 }' "$tmp/SHA256SUMS")
    printf '%s' "$sum" | grep -Eq '^[0-9a-f]{64}$' || die "no sha256 for $asset in SHA256SUMS"
    printf '%s %s\n' "$target" "$sum" >>"$tmp/sums"
done

# The bottle block of the release before goes (its root_url is a release URL too), with the blank
# line above it; this release's own is added at the end.
awk '
    $0 == "  bottle do" { skip = 1; held = 0; next }
    skip { if ($0 == "  end") skip = 0; next }
    held { print ""; held = 0 }
    $0 == "" { held = 1; next }
    { print }
' "$formula" >"$tmp/unbottled.rb"

# Drop the Intel Mac build from an older formula: its on_macos block (two-space indent, as
# `brew style` keeps it) becomes the Apple silicon url and sha256 (filled below) and the arm64
# requirement. A formula already in that shape passes through unchanged.
if grep -q 'x86_64-apple-darwin\.tar\.gz"' "$tmp/unbottled.rb"; then
    awk '
        $0 == "  on_macos do" {
            print
            print "    url \"https://github.com/chrisjenx/pooltime/releases/download/v0/pooltime-0-aarch64-apple-darwin.tar.gz\""
            print "    sha256 \"\" # sha256 filled by release"
            print ""
            print "    depends_on arch: :arm64"
            skip = 1
            replaced = 1
            next
        }
        skip && $0 == "  end" { skip = 0 }
        !skip { print }
        END { if (!replaced) exit 1 }
    ' "$tmp/unbottled.rb" >"$tmp/migrated.rb" || die "$formula names an Intel Mac build but has no '  on_macos do' block to replace"
    grep -q 'x86_64-apple-darwin' "$tmp/migrated.rb" && die "could not drop the Intel Mac build from $formula"
    src="$tmp/migrated.rb"
else
    src="$tmp/unbottled.rb"
fi

# Rewrite every release URL (the formula's version comes from them), then the sha256 that follows each URL
# (matched by the target in that URL).
awk -v version="$version" -v sums="$tmp/sums" '
    BEGIN {
        while ((getline line < sums) > 0) {
            split(line, f, " ")
            sha[f[1]] = f[2]
        }
    }
    /url "https:\/\/github.com\/chrisjenx\/pooltime\/releases\/download\// {
        target = ""
        for (t in sha) if (index($0, "-" t ".tar.gz\"")) target = t
        if (target == "") {
            print "update-formula: error: no known target in: " $0 > "/dev/stderr"
            bad = 1
            exit 1
        }
        sub(/download\/v[^\/]*\/pooltime-[^"]*\.tar\.gz/, \
            "download/v" version "/pooltime-" version "-" target ".tar.gz")
        pending = target
    }
    /sha256 "[0-9a-f]*"/ && pending != "" {
        sub(/sha256 "[0-9a-f]*"/, "sha256 \"" sha[pending] "\"")
        filled++
        pending = ""
    }
    { print }
    END {
        if (bad) exit 1
        if (filled != 3) {
            print "update-formula: error: filled " filled + 0 " sha256 lines, expected 3" > "/dev/stderr"
            exit 1
        }
    }
' "$src" >"$tmp/pooltime.rb" || die "could not update $formula"

tag=arm64_sonoma
bottle=$(awk -v a="pooltime-${version}.${tag}.bottle.tar.gz" '$2 == a || $2 == "*" a { print $1 }' "$tmp/SHA256SUMS")
if [ -n "$bottle" ]; then
    printf '%s' "$bottle" | grep -Eq '^[0-9a-f]{64}$' || die "bad sha256 for the bottle in SHA256SUMS"
fi
awk -v root="https://github.com/chrisjenx/pooltime/releases/download/v${version}" -v tag="$tag" -v sum="$bottle" '
    { print }
    /^  license / && sum != "" {
        printf "\n  bottle do\n    root_url \"%s\"\n    sha256 cellar: :any_skip_relocation, %s: \"%s\"\n  end\n", root, tag, sum
        done = 1
    }
    END { if (sum != "" && !done) exit 1 }
' "$tmp/pooltime.rb" >"$tmp/bottled.rb" || die "$formula has no license line to put the bottle after"

cp "$tmp/bottled.rb" "$formula"
printf 'update-formula: %s now installs pooltime %s\n' "$formula" "$version"
