#!/bin/sh
# ci-needs-macos.sh [--pull-request | --ios] BASE HEAD, or ci-needs-macos.sh --files < list
#
# Prints whether macOS runners are needed for the files changed between two commits. They are few
# (five at a time for the whole account), so CI asks this first. `true` also when the change can't
# be read. Linux always runs everything.
#
# Without a flag, for the Rust checks of `main` and for clippy for macOS (which runs on Linux):
# `false` only when every changed file is known not to matter there:
# - the docs: scripts/check-docs.sh runs their commands on Linux, and on macOS with the next change
#   that needs it, so before a release. Keep `sh run` blocks to what works on both;
# - the phone app: its Rust side (tests/it/mobile_fixtures.rs) compares files, the same on Linux,
#   and the app has its own macOS job (mobile.yml);
# - workflows that say nothing about the Rust checks;
# - a release commit: versions and the changelog only, on top of a commit that was checked. The
#   release workflow builds it on macOS and runs the binary.
#
# --pull-request, for the macOS tests of a pull request: also `false` for Rust code without anything
# for macOS in it, before the change and after it (`MAC` below, searched when this runs). A test
# can depend on the system without saying so; `main` runs everything on Macs and shows that.
# Anything else, such as dependencies, scripts or a file that isn't Rust, is `true`.
#
# --ios, for the iPhone job of a pull request (.github/workflows/mobile.yml): `false` only when
# no changed file is part of the iPhone app or its build.
set -eu

# Code for one system, Apple's tools and folders, programs that differ there (its rsync is another),
# process lists and calls to the system. Portable calls that behave differently on macOS, such as
# resolving a path behind a link or a socket, aren't searched for: they are in too many files.
MAC='target_os|target_vendor|consts::OS|os::(linux|macos|darwin)|"Darwin"|"macos"'
MAC="$MAC|launchctl|launchd|LaunchAgents|/usr/bin/security|[Kk]eychain|sandbox-exec|osascript"
MAC="$MAC|pmset|vm_stat|sw_vers|caffeinate|memory_pressure|codesign|diskutil|plutil|xcrun|xcodebuild"
MAC="$MAC|/opt/homebrew|Cellar|/private/|/var/folders|/proc/|Library/(Developer|Caches)|TCC|privacy_folder"
MAC="$MAC|rsync|/bin/ps|Command::new\\(\"(/[a-z/]*/)?(ps|lsof)\"\\)"
MAC="$MAC|libproc|sysctl|libc::|setsid|process_group|killpg"

# Kotlin with another half on iOS.
IOS='^[[:space:]]*((public|internal|private)[[:space:]]+)?expect[[:space:]]'

answer() {
    echo "$1"
    exit 0
}

mode=main
case ${1:-} in
--pull-request)
    mode="pr"
    shift
    ;;
--ios)
    mode=ios
    shift
    ;;
esac

if [ "${1:-}" = --files ]; then
    # Only the names: nothing to search.
    [ "$mode" = main ] || answer true
    files=$(cat)
else
    base=${1:-}
    head=${2:-HEAD}
    if [ -z "$base" ] || ! files=$(git diff --name-only --no-renames "$base" "$head" 2>/dev/null); then
        answer true
    fi
    # A link or a submodule has no text to search.
    if [ "$mode" != main ] && git diff --raw --no-renames "$base" "$head" | grep -Eq '^:(1[26]0000|[0-9]+ 1[26]0000) '; then
        answer true
    fi
fi
[ -n "$files" ] || answer true

# has REGEX FILE: whether FILE matches before or after the change, or can't be searched.
has() {
    for rev in "$base" "$head"; do
        status=0
        git grep -qE -e "$1" "$rev" -- ":(top,literal)$2" 2>/dev/null || status=$?
        [ "$status" = 1 ] || return 0
    done
    return 1
}

# The modules declared for one system, whose files needn't say so themselves; `?` if the search
# fails.
gated_modules() {
    for rev in "$base" "$head"; do
        status=0
        found=$(git grep -h -A4 -E 'target_(os|vendor)' "$rev" -- ':(top)*.rs' 2>/dev/null) || status=$?
        [ "$status" -le 1 ] || echo '?'
        printf '%s\n' "$found" | awk '
            /target_(os|vendor)/ { n = 5 }
            n > 0 {
                n--
                # Only what stands right after: the next statement ends the search.
                if ($0 ~ /^[ \t]*(pub(\([a-z]+\))?[ \t]+)?mod[ \t]+[a-z0-9_]+;/) {
                    s = $0
                    sub(/;.*/, "", s)
                    sub(/.*mod[ \t]+/, "", s)
                    print s
                    n = 0
                }
                if (match($0, /path[ \t]*=[ \t]*"[^"]+\.rs"/)) {
                    s = substr($0, RSTART, RLENGTH)
                    sub(/\.rs"$/, "", s)
                    sub(/.*[\/"]/, "", s)
                    print s
                }
                if ($0 ~ /[;{}]/) n = 0
            }'
    done
}

# Whether a Rust file has code for macOS, or belongs to a module that has.
mac_code() {
    has "$MAC" "$1" && return 0
    for m in $gated; do
        case /$1 in
        */"$m"/* | */"$m".rs) return 0 ;;
        esac
    done
    return 1
}

if [ "$mode" = ios ]; then
    printf '%s\n' "$files" | {
        while IFS= read -r f; do
            case $f in
            .github/workflows/mobile.yml) answer true ;;
            # The build puts it into the app's code.
            src/fleet/view/cc_commands.json) answer true ;;
            apps/mobile/*.gradle.kts | apps/mobile/gradle* | apps/mobile/*/iosMain/* | apps/mobile/*/iosTest/*) answer true ;;
            apps/mobile/androidApp/* | apps/mobile/*/src/androidMain/* | apps/mobile/*/src/androidHostTest/*) ;;
            apps/mobile/*/src/commonMain/*.kt | apps/mobile/*/src/commonTest/*.kt)
                ! has "$IOS" "$f" || answer true
                ;;
            apps/mobile/*.md) ;;
            # What the app sends: only the Android tests and the server's read it.
            apps/mobile/core/src/commonTest/fixtures/sent/*) ;;
            apps/mobile/*) answer true ;;
            # What isn't the app's is none of the iPhone job's business.
            *) ;;
            esac
        done
        echo false
    }
    exit 0
fi

gated=
if [ "$mode" = pr ]; then
    gated=$(gated_modules)
    case $gated in
    *'?'*) answer true ;;
    esac
fi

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
            [ "$release" = true ] || answer true
            ;;
        *)
            [ "$mode" = pr ] || answer true
            case $f in
            build.rs | */build.rs) answer true ;;
            src/*.rs | tests/*.rs | crates/*.rs | harness/*.rs) ! mac_code "$f" || answer true ;;
            *) answer true ;;
            esac
            ;;
        esac
    done
    echo false
}
