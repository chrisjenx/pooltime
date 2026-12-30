#!/bin/sh
# Tests for scripts/check-private-info.sh: every pattern in private-info/bad.txt is reported with
# its category, nothing in private-info/good.txt is, private terms are reported by number only,
# and the diff modes look at added lines only. Offline; works in temp dirs only.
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

if [ "$failures" -gt 0 ]; then
    echo "check-private-info tests: $failures failure(s)" >&2
    exit 1
fi
echo "check-private-info tests: ok"
