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
root=$(pwd)
script=$root/scripts/ci-needs-macos.sh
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

# The macOS tests of a pull request (--pull-request) and the iPhone job (--ios), each from one commit.
# try WANT NAME COMMAND...: commits what COMMAND changes, and asks about that commit.
try() {
    want=$1 name=$2
    shift 2
    "$@"
    commit "$name"
    same "$mode: $name" "$(sh "$script" "$mode" HEAD~1 HEAD)" "$want"
}
write() {
    mkdir -p "$(dirname "$1")"
    printf '%s\n' "$2" >>"$1"
}
# shellcheck disable=SC2317,SC2329 # called through try
writes() {
    for f in "$@"; do write "$f" "more"; done
}
mkdir -p src/os tests/it
write src/plain.rs 'fn plain() {}'
write src/mac.rs '#[cfg(target_os = "macos")] fn mac() {}'
write src/os/mod.rs '#[cfg(target_os = "macos")]
mod gated;
mod open;'
write src/os/gated.rs 'fn quiet() {}'
write src/os/open.rs 'fn quiet() {}'
commit files

mode=--pull-request
try false "other Rust code" write src/plain.rs 'fn more() {}'
try false "other Rust code in a test" write tests/it/new.rs 'fn t() {}'
try false "docs and other Rust code" writes docs/c.md src/plain.rs
try false "a module beside a gated one" write src/os/open.rs 'fn more() {}'
try false "docs" write docs/c.md 'more'
try false "a release" writes .release-please-manifest.json CHANGELOG.md Cargo.lock Cargo.toml
try true "Mac code" write src/mac.rs 'fn more() {}'
try true "a module that is for macOS" write src/os/gated.rs 'fn more() {}'
try true "Mac code added" write src/plain.rs 'fn ps() { Command::new("ps"); }'
echo "fn plain() {}" >src/plain.rs.new
try true "Mac code taken out" mv src/plain.rs.new src/plain.rs
try true "a process list by its path" write src/ps.rs 'Command::new("/bin/ps")'
try true "a program that differs there" write src/copy.rs 'Command::new("rsync")'
try true "one of Apple's folders" write src/caches.rs 'join("Library/Developer/Xcode")'
try true "a file with Mac code deleted" git rm -q src/mac.rs
try true "dependencies" write Cargo.lock 'more'
try true "a crate's dependencies" write crates/x/Cargo.toml 'more'
try true "a build script" write crates/x/build.rs 'fn main() {}'
try true "a workflow" write .github/workflows/tests.yml 'more'
try true "a script" write scripts/cross-macos/cc 'more'
try true "the test settings" write .config/nextest.toml 'more'
try true "a file that isn't Rust" write web/app.js 'more'
try true "Rust code beside something else" writes src/plain.rs install.sh
try true "a name git quotes" write 'src/ü.rs' 'fn t() {}'
try true "a link" ln -s plain.rs src/link.rs
same "$mode: an unknown base" "$(sh "$script" $mode 0000000000000000000000000000000000000000 HEAD)" true
same "$mode: no base" "$(sh "$script" $mode "" HEAD)" true
same "$mode: only names" "$(echo docs/a.md | sh "$script" $mode --files)" true
same "$mode: no change" "$(sh "$script" $mode HEAD HEAD)" true

mode=--ios
app=apps/mobile/core/src
try false "shared Kotlin" write $app/commonMain/kotlin/A.kt 'fun a() {}'
try false "Android" writes apps/mobile/androidApp/src/main/AndroidManifest.xml $app/androidMain/kotlin/B.kt $app/androidHostTest/kotlin/C.kt
try false "the server and the app" writes src/plain.rs docs/c.md $app/commonTest/kotlin/D.kt
try true "iPhone code" write $app/iosMain/kotlin/E.kt 'fun e() {}'
try true "iPhone tests" write $app/iosTest/kotlin/F.kt 'fun f() {}'
try true "the Xcode project" write apps/mobile/iosApp/project.yml 'more'
try true "the build" write apps/mobile/core/build.gradle.kts 'more'
try true "the build of the Android app" write apps/mobile/androidApp/build.gradle.kts 'more'
try true "versions" write apps/mobile/gradle/libs.versions.toml 'more'
try true "what the build takes from the server" write src/fleet/view/cc_commands.json '[]'
try true "its workflow" write .github/workflows/mobile.yml 'more'
try false "what the app sends" write $app/commonTest/fixtures/sent/requests.json '[]'
try true "something new in the app" write apps/mobile/new/x 'more'
try true "shared Kotlin with an iPhone half" write $app/commonMain/kotlin/G.kt 'internal expect fun g()'
same "$mode: an unknown base" "$(sh "$script" $mode 0000000000000000000000000000000000000000 HEAD)" true
# What `all checks` (ci.yml) makes of its jobs' results.
filter=$(sed -n "/jq -e '\$/,/'\$/p" "$root/.github/workflows/ci.yml" | sed -e '1s/.*//' -e "\$s/'\$//")
# all WANT NAME MACOS CLIPPY RESULT-OF-MACOS RESULT-OF-CLIPPY [RESULT-OF-LINT [RESULT-OF-PLAN]]
all() {
    got=green
    jq -en --arg macos "$3" --arg clippy "$4" --arg m "$5" --arg c "$6" --arg l "${7:-success}" --arg p "${8:-success}" \
        '{plan: {result: $p, outputs: {macos: $macos, "clippy-macos": $clippy}},
          macos: {result: $m}, "clippy-macos": {result: $c}, lint: {result: $l}}' |
        jq -e "$filter" >/dev/null || got=red
    same "all checks: $2" "$got" "$1"
}
all green "everything ran" true true success success
all green "the Mac tests skipped" false true skipped success
all green "nothing for macOS" false false skipped skipped
all red "a needed Mac job failed" true true failure success
all red "a needed Mac job is missing" true true skipped success
all red "a needed Mac job was cancelled" true true cancelled success
all red "clippy for macOS failed" false true skipped failure
all red "clippy for macOS is missing" false true skipped skipped
all red "a Mac job failed though none was needed" false false failure skipped
all red "another job skipped" false false skipped skipped skipped
all red "plan failed" "" "" skipped skipped success failure
all red "plan said nothing" "" "" skipped skipped

[ "$bad" = 0 ] && echo "ci-needs-macos: ok"
exit "$bad"
