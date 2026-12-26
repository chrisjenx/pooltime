#!/bin/sh
# Repack a macOS release tarball as a Homebrew bottle, which `brew` unpacks instead of running the
# formula's install step (that step hung on a Mac after the old version was unlinked, and left it
# without `pooltime`; with a bottle only a short step comes after that; see
# docs/superpowers/specs/2026-12-25-safe-upgrades-design.md):
#
#   packaging/homebrew/make-bottle.sh <version> <pooltime-VERSION-aarch64-apple-darwin.tar.gz> <dir>
#
# Writes <dir>/pooltime-<version>.arm64_sonoma.bottle.tar.gz. Homebrew takes a bottle of an older
# macOS on a newer one, so the tag is the oldest macOS it is for.
set -eu

[ $# -eq 3 ] || { echo "usage: $0 <version> <tarball> <dir>" >&2; exit 1; }
version="${1#v}"
tmp=$(mktemp -d 2>/dev/null || mktemp -d -t pooltime-bottle)
trap 'rm -rf "$tmp"' EXIT
keg="$tmp/pooltime/$version"
mkdir -p "$keg/bin" "$3"
tar -xzf "$2" -C "$keg"
mv "$keg/pooltime" "$keg/bin/pooltime"
# No "._" files for macOS's extended attributes.
COPYFILE_DISABLE=1 tar -C "$tmp" -czf "$3/pooltime-$version.arm64_sonoma.bottle.tar.gz" pooltime
