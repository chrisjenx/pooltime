#!/bin/sh
# Tests for scripts/check-private-info.sh: every pattern in private-info/bad.txt is reported with
# its category, nothing in private-info/good.txt is, private terms are reported by number only,
# the diff modes look at added lines only, and who commits are by is checked without ever printing
# an address. Offline; works in temp dirs only.
#
# Usage: scripts/tests/check-private-info-test.sh
set -eu

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
check=$root/scripts/check-private-info.sh
allow=$root/.private-info-allow
work=$(mktemp -d "${TMPDIR:-/tmp}/pooltime-private-info.XXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 130' INT TERM

# Never read the developer's own private-terms file.
POOLTIME_PRIVATE_TERMS_FILE=$work/no-terms
PRIVATE_TERMS=
GITHUB_ACTIONS=
export POOLTIME_PRIVATE_TERMS_FILE PRIVATE_TERMS GITHUB_ACTIONS
# Nor their git identity.
GIT_CONFIG_GLOBAL=/dev/null
GIT_CONFIG_NOSYSTEM=1
export GIT_CONFIG_GLOBAL GIT_CONFIG_NOSYSTEM
unset EMAIL CHECK_AUTHORS GIT_AUTHOR_NAME GIT_AUTHOR_EMAIL GIT_COMMITTER_NAME GIT_COMMITTER_EMAIL

failures=0
fail() {
    echo "FAIL: $*" >&2
    failures=$((failures + 1))
}

cp "$here"/private-info/*.txt "$work/"
cd "$work"

# 1. Every bad pattern is found, with its category, and nothing else.
status=0
"$check" --allow-file "$allow" bad.txt >out 2>err || status=$?
[ "$status" = 1 ] || fail "bad.txt: exit $status, want 1"
diff -u "$here/private-info/bad.expected" out >&2 || fail "bad.txt: findings differ from bad.expected"

# 2. Placeholders and well-known values pass.
status=0
"$check" --allow-file "$allow" good.txt >out 2>err || status=$?
[ "$status" = 0 ] || fail "good.txt: exit $status, want 0"
[ ! -s out ] || {
    cat out >&2
    fail "good.txt: unexpected findings"
}

# 3. Private terms: case-insensitive, numbered by their line in the list, never printed, and not
#    exempted by the per-line marker.
terms='# a comment line
Contoso-Lab

  widgetnet  '
status=0
PRIVATE_TERMS=$terms "$check" --allow-file "$allow" terms.txt >out 2>err || status=$?
[ "$status" = 1 ] || fail "terms.txt: exit $status, want 1"
printf '%s\n' 'terms.txt:2: matches private term #2' 'terms.txt:3: matches private term #4' \
    'terms.txt:4: matches private term #2' >want
diff -u want out >&2 || fail "terms.txt: findings differ"
if grep -qi -e contoso -e widgetnet out err; then
    fail "a private term was printed"
fi

# 4. A path containing a private term is withheld, not printed.
cp good.txt contoso-lab-notes.txt
status=0
PRIVATE_TERMS=$terms "$check" --allow-file "$allow" contoso-lab-notes.txt >out 2>err || status=$?
[ "$status" = 1 ] || fail "term in path: exit $status, want 1"
grep -q 'file path matches private term #2' out || fail "term in path: not reported"
if grep -qi contoso out err; then
    fail "term in path: the path was printed"
fi

# 5. No terms: a warning by default, exit 2 with --require-terms (CI on main and same-repo PRs).
status=0
"$check" --allow-file "$allow" good.txt >out 2>err || status=$?
[ "$status" = 0 ] || fail "no terms: exit $status, want 0"
grep -q 'no private terms configured' err || fail "no terms: no warning"
status=0
"$check" --require-terms --allow-file "$allow" good.txt >out 2>err || status=$?
[ "$status" = 2 ] || fail "--require-terms without terms: exit $status, want 2"
status=0
PRIVATE_TERMS='# only a comment' "$check" --require-terms --allow-file "$allow" good.txt >out 2>err ||
    status=$?
[ "$status" = 2 ] || fail "--require-terms with only comments: exit $status, want 2"

# 5b. In documents, the owner quoted word for word is reported; an `owner:` field is not.
cat >quotes.md <<'EOF'
Owner: "make the buttons bigger please"
The owner, 2026-01-02: “keep it simple and fast”
The owner's request: "no more of that thing"
**The owner:** "keep the icons as they are"
The owner wants "something with less to read"
The user said "do it like the first one"
owner: "acme"
Decided: "Yes" comes first. The owner said yes: build it as drawn.
user: "fix the login bug in the app"
Shown to the user: "Sign in again to continue"
Machine owner: "not signed in to the pool"
The user said "yes"
EOF
status=0
"$check" --allow-file "$allow" quotes.md >out 2>err || status=$?
[ "$status" = 1 ] || fail "quotes.md: exit $status, want 1"
printf 'quotes.md:%s: the owner quoted word for word (quote)\n' 1 2 3 4 5 6 >want
diff -u want out >&2 || fail "quotes.md: findings differ"

# 6. --staged and --base check added lines only, with their new line numbers.
git init -q repo
cd repo
git config user.name test
git config user.email test@example.com
git config commit.gpgsign false
printf 'one\nold 10.1.2.3\nthree\n' >a.txt
git add a.txt
git commit -q -m base
printf 'one\nnew 192.168.7.7\nold 10.1.2.3\nthree\nmail jane.doe@gmail.com\n' >a.txt
printf 'fresh /Users/jdoe/x\n' >b.txt
git add a.txt b.txt
status=0
"$check" --staged --allow-file "$allow" >../out 2>../err || status=$?
[ "$status" = 1 ] || fail "--staged: exit $status, want 1"
printf '%s\n' 'a.txt:2: private IP address (ip)' 'a.txt:5: email address (email)' \
    'b.txt:1: home directory path (home)' >../want
diff -u ../want ../out >&2 || fail "--staged: findings differ"
git commit -q -m change
status=0
"$check" --base HEAD~1 --allow-file "$allow" >../out 2>../err || status=$?
[ "$status" = 1 ] || fail "--base: exit $status, want 1"
diff -u ../want ../out >&2 || fail "--base: findings differ"
status=0
"$check" --base HEAD --allow-file "$allow" >../out 2>../err || status=$?
[ "$status" = 0 ] || fail "--base HEAD: exit $status, want 0"
cd ..

# 7. Who commits are by. `expect NAME STATUS COMMAND...` runs it and wants that exit status, and no
#    address in the output, whatever it is.
expect() {
    name=$1 want=$2
    shift 2
    status=0
    "$@" >"$work/out" 2>"$work/err" || status=$?
    [ "$status" = "$want" ] || {
        cat "$work/out" "$work/err" >&2
        fail "$name: exit $status, want $want"
    }
    if grep -q '@' "$work/out" "$work/err"; then
        fail "$name: an address was printed"
    fi
}
says() {
    grep -q -e "$1" "$work/out" "$work/err" || fail "$name: does not say '$1'"
}
# staged [VAR=VALUE...]; through env, as sh may keep what is set in front of a function.
staged() { env "$@" "$check" --staged --allow-file "$allow"; }
authors() { CHECK_AUTHORS=true "$check" --base "$1" --allow-file "$allow"; }
# commit SUBJECT AUTHOR AUTHOR-ADDRESS [COMMITTER-ADDRESS]
commit() {
    GIT_AUTHOR_NAME=$2 GIT_AUTHOR_EMAIL=$3 GIT_COMMITTER_NAME=$2 GIT_COMMITTER_EMAIL=${4:-$3} \
        git -c commit.gpgsign=false commit -q --allow-empty -m "$1"
}

# 7a. --staged: the next commit needs an address that was given to git; any will do.
git init -q authors
cd authors
expect 'no identity' 1 staged
says 'next commit: git has no configured name or address for the author (author)'
says 'next commit: git has no configured name or address for the committer (author)'
says 'Set up a checkout'
git config user.name Someone
expect 'name only, address made up' 1 staged
git config user.useConfigOnly true
expect 'name only, useConfigOnly' 1 staged
expect 'EMAIL that useConfigOnly refuses' 1 staged EMAIL=someone@contributor.example
git config user.useConfigOnly false
expect 'EMAIL' 0 staged EMAIL=someone@contributor.example
git config user.email ''
expect 'empty address' 1 staged
git config --unset user.email
expect 'author only' 1 staged GIT_AUTHOR_EMAIL=someone@contributor.example
says 'address for the committer'
if grep -q 'for the author' "$work/out"; then fail 'author only: author reported too'; fi
expect 'addresses from the environment' 0 staged GIT_AUTHOR_EMAIL=someone@contributor.example \
    GIT_COMMITTER_EMAIL=someone@contributor.example
git config author.email someone@contributor.example
git config committer.email someone@contributor.example
expect 'author.email and committer.email' 0 staged
git config --unset author.email
git config --unset committer.email
git config user.email someone@contributor.example
git config user.useConfigOnly true
expect "a contributor's own address" 0 staged

# 7b. --base with CHECK_AUTHORS: GitHub's addresses and the project's. The project's are the
#     authors of squash merges, not of whatever else main holds.
commit 'made on a machine' Old old@machine.local
commit 'pushed, looks merged (#1)' Old other@machine.local
commit 'feat: one (#2)' Owner owner@project.example noreply@github.com
commit 'web edit' Else else@elsewhere.example noreply@github.com
commit 'chore: release (#3)' 'robot[bot]' robot@bots.example noreply@github.com
commit 'feat: outside help (#4)' Helper helper@contributor.example noreply@github.com
commit 'chore: release (#5)' 'robot[bot]' '1+robot[bot]@users.noreply.github.com' noreply@github.com
main=$(git rev-parse HEAD)
try() { # NAME STATUS AUTHOR-ADDRESS [COMMITTER-ADDRESS]
    git checkout -q --detach "$main"
    commit 'work' Someone "$3" "${4:-$3}"
    expect "$1" "$2" authors "$main"
}
try "the project's address, after an outside contribution" 0 owner@project.example
try "the project's address, other case" 0 Owner@Project.example
try "a part of the project's address" 1 owner@project.exam
try "GitHub's noreply address" 0 1+someone@users.noreply.github.com
try "a bot's commit" 0 '1+robot[bot]@users.noreply.github.com' noreply@github.com
try 'an edit on the website' 0 owner@project.example noreply@github.com
try 'a made-up author' 1 login@machine.local owner@project.example
says "^commit $(git rev-parse --short HEAD): author address is neither"
if grep -q 'committer address' "$work/out"; then fail 'a made-up author: committer reported too'; fi
try 'a made-up committer' 1 owner@project.example login@machine.local
says "^commit $(git rev-parse --short HEAD): committer address is neither"
try 'an address from an old commit on main' 1 old@machine.local
try 'an address from a pushed commit that looks merged' 1 other@machine.local
try 'an address from a commit that is no squash merge' 1 else@elsewhere.example
try "a bot's address outside GitHub" 1 robot@bots.example
GITHUB_ACTIONS=true
try 'in CI' 1 login@machine.local
GITHUB_ACTIONS=
says '^::error::commit '
expect 'without CHECK_AUTHORS (forks, locally)' 0 "$check" --base "$main" --allow-file "$allow"
commit 'a good one on top' Someone owner@project.example
expect 'a made-up one further down' 1 authors "$main"
expect 'nothing new' 0 authors HEAD

# 7c. Without the merges on main the project's address is unknown: say so, don't guess.
git checkout -q --detach "$main"
commit 'feat: two (#6)' Owner owner@project.example noreply@github.com
commit 'work' Someone owner@project.example
git branch -f work
cd ..
git clone -q --depth 1 --branch work "file://$work/authors" shallow
cd shallow
expect 'shallow clone without the base' 2 authors "$main"
cd ..
git init -q unrelated
cd unrelated
commit 'first' Someone someone@contributor.example
commit 'second' Someone someone@contributor.example
expect 'no history of main' 2 authors HEAD~1
says 'fetch all of main'
commit 'third' Someone 1+someone@users.noreply.github.com
expect "no history of main, GitHub's address" 0 authors HEAD~1
cd ..

if [ "$failures" -gt 0 ]; then
    echo "check-private-info tests: $failures failure(s)" >&2
    exit 1
fi
echo "check-private-info tests: ok"
