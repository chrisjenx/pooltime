#!/bin/sh
# Stop private information from reaching this public repository. Checks the lines a change adds
# (or, with --all, every tracked file) for:
#
#   ip        private IPv4 addresses (10/8, 172.16/12, 192.168/16) and CGNAT/tailnet ones
#             (100.64/10). Network addresses (`.0`, or followed by `/prefix`) are fine; use the
#             RFC 5737 ranges (192.0.2.0/24, 198.51.100.0/24, 203.0.113.0/24) in examples.
#   home      absolute home directories (`/Users/<name>`, `/home/<name>`) other than placeholders
#             such as `/Users/me` or `/home/user`; write `~` or `$HOME` instead.
#   email     email addresses other than example/placeholder ones (`user@example.com`).
#   mac       MAC addresses (RFC 7042's 00:00:5e:00:53:xx documentation range is fine).
#   jwt       JSON Web Tokens.
#   entropy   long random-looking strings outside tests: mixed-case base64-ish strings, pooltime
#             keys (`ptk_`/`ptf_`/`ptc_` + hex) and long hex strings next to a secret-ish word.
#   quote     in documents (`.md`, `.html`), the owner's words copied (`Owner: "make the ..."`): write
#             what was decided, in plain words.
#   term      the owner's private terms (machine, host, project and account names, domains): a
#             newline-separated, case-insensitive list from $PRIVATE_TERMS (the `PRIVATE_TERMS`
#             Actions secret in CI) or, locally, the file $POOLTIME_PRIVATE_TERMS_FILE
#             (default ~/.config/pooltime/private-terms). Blank lines and `#` lines are ignored.
#             A match prints only `file:line: matches private term #N`, never the term.
#   author    who the commits are by, as every commit publishes an address. --staged: refuses when
#             git has no configured address and would fail or make one up from the login and machine
#             name; any configured one passes. --base, only with CHECK_AUTHORS=true (CI, for pull
#             requests from this repository): each commit's author and committer must have one of
#             GitHub's addresses or the project's, which are the authors of the squash merges that
#             <ref> holds, bots aside. Never prints an address.
#
# Repository-wide exceptions (placeholder values, files a check does not apply to) live in
# `.private-info-allow`. A single line is exempt from the checks above, except `term`, when it
# carries the marker `pooltime-allow-private: <reason>` (the reason is required).
#
# Usage: scripts/check-private-info.sh --staged          lines added in the index (pre-commit)
#        scripts/check-private-info.sh --base <ref>      lines added since the merge base with <ref>
#        scripts/check-private-info.sh --all             every line of every tracked text file
#        scripts/check-private-info.sh FILE...           every line of the given files
#   --require-terms   fail (exit 2) when no private terms are configured instead of warning
#   --allow-file F    use F instead of `.private-info-allow` at the repository root
#
# Exit status: 0 nothing found, 1 findings, 2 usage or configuration error.
set -eu

usage() {
    sed -n '2,/^set -eu/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//' >&2
    exit 2
}

mode=
base=
require_terms=0
allow_file=
while [ $# -gt 0 ]; do
    case $1 in
    --staged) mode=staged ;;
    --all) mode=all ;;
    --base)
        [ $# -ge 2 ] || usage
        mode=base
        base=$2
        shift
        ;;
    --require-terms) require_terms=1 ;;
    --allow-file)
        [ $# -ge 2 ] || usage
        allow_file=$2
        shift
        ;;
    -h | --help) usage ;;
    --) shift; break ;;
    -*) usage ;;
    *) break ;;
    esac
    shift
done
if [ -z "$mode" ]; then
    [ $# -gt 0 ] || usage
    mode=files
elif [ $# -gt 0 ]; then
    usage
fi

if [ "$mode" != files ]; then
    root=$(git rev-parse --show-toplevel)
    cd "$root"
fi
if [ -z "$allow_file" ]; then
    allow_file=$(git rev-parse --show-toplevel 2>/dev/null || pwd)/.private-info-allow
fi
[ -f "$allow_file" ] || allow_file=/dev/null

# Private terms come from the environment (CI) or a local file. Never echo them.
if [ -z "${PRIVATE_TERMS:-}" ]; then
    terms_file=${POOLTIME_PRIVATE_TERMS_FILE:-${XDG_CONFIG_HOME:-${HOME:-}/.config}/pooltime/private-terms}
    if [ -f "$terms_file" ]; then
        PRIVATE_TERMS=$(cat "$terms_file")
    fi
fi
PRIVATE_TERMS=${PRIVATE_TERMS:-}
export PRIVATE_TERMS
if ! printf '%s\n' "$PRIVATE_TERMS" | grep -q '^[[:space:]]*[^#[:space:]]'; then
    if [ "$require_terms" = 1 ]; then
        echo "check-private-info: no private terms configured: set the PRIVATE_TERMS secret" >&2
        [ "${GITHUB_ACTIONS:-}" = true ] &&
            echo "::error::PRIVATE_TERMS is empty or missing, so private terms were not checked"
        exit 2
    fi
    echo "check-private-info: warning: no private terms configured; only the generic checks ran" >&2
    [ "${GITHUB_ACTIONS:-}" = true ] &&
        echo "::warning::PRIVATE_TERMS is not available here (fork or Dependabot PR): private terms were not checked"
fi

# Whether the next commit's $1 (AUTHOR or COMMITTER) has an address git was given, not one it made up.
# user.useConfigOnly makes git refuse $EMAIL, and a missing name too: `git var` has the last word.
has_address() {
    case $1 in
    AUTHOR) given=${GIT_AUTHOR_EMAIL:-$(git config author.email || true)} ;;
    *) given=${GIT_COMMITTER_EMAIL:-$(git config committer.email || true)} ;;
    esac
    [ -n "${given:-$(git config user.email || true)}${EMAIL:-}" ] || return 1
    # Its error message can name the login and the machine.
    git var "GIT_$1_IDENT" >/dev/null 2>&1
}

author_finding() {
    author_findings=1
    echo "$1"
    [ "${GITHUB_ACTIONS:-}" != true ] || echo "::error::$1"
}

author_findings=0
if [ "$mode" = staged ]; then
    for who in AUTHOR COMMITTER; do
        has_address "$who" ||
            author_finding "next commit: git has no configured name or address for the $(echo "$who" | tr '[:upper:]' '[:lower:]') (author)"
    done
elif [ "$mode" = base ] && [ "${CHECK_AUTHORS:-}" = true ]; then
    # Only GitHub's own squash merges, `title (#N)`: their author is the address of a GitHub
    # account. Other commits on main can hold any address.
    project=$(git log --fixed-strings --committer='<noreply@github.com>' --format='%ae%x09%an%x09%s' "$base" --) || exit 2
    project=$(printf '%s\n' "$project" |
        awk -F '\t' '$1 != "" && $2 !~ /\[bot\]$/ && $3 ~ /\(#[0-9]+\)$/ { print $1 }' | sort -u)
    commits=$(git log --format='%h author %ae%n%h committer %ce' "$base..HEAD" --) || exit 2
    while read -r id who address; do
        case $address in
        noreply@github.com | *@users.noreply.github.com) continue ;;
        esac
        [ -n "$id" ] || continue
        if [ -z "$project" ]; then
            echo "check-private-info: no squash merge in the history of the base, so the project's" \
                "address is unknown: fetch all of main (a shallow clone?)" >&2
            exit 2
        fi
        printf '%s\n' "$project" | grep -Fxiq -e "$address" ||
            author_finding "commit $id: $who address is neither GitHub's nor the project's (author)"
    done <<EOF
$commits
EOF
fi
if [ "$author_findings" = 1 ]; then
    echo "check-private-info: set up git in this checkout as AGENTS.md says (\"Set up a checkout\");" \
        "in a fork your own address is fine. Refused commits: put the branch's whole change into one" \
        "commit on a new branch from origin/main, with a message of your own (git merge --squash <old branch>," \
        "then git commit -m)." >&2
fi

# Produce `path<TAB>line<TAB>text` records for the lines to check.
records() {
    case $mode in
    staged | base)
        if [ "$mode" = staged ]; then
            set -- --cached
        else
            set -- "$base...HEAD"
        fi
        git -c core.quotePath=false diff --no-color --no-ext-diff --no-renames -U0 --src-prefix=a/ --dst-prefix=b/ \
            --diff-filter=d "$@" | awk '
            /^\+\+\+ / && left == 0 {
                path = substr($0, 5)
                if (path == "/dev/null") path = ""
                else sub(/^b\//, "", path)
                next
            }
            /^@@ / && left == 0 {
                # @@ -a[,b] +c[,d] @@
                h = $3
                sub(/^\+/, "", h)
                n = split(h, p, ",")
                line = p[1] + 0
                left = (n > 1) ? p[2] + 0 : 1
                next
            }
            left > 0 && /^\+/ {
                if (path != "") printf "%s\t%d\t%s\n", path, line, substr($0, 2)
                line++
                left--
                next
            }
            # Context and removed lines do not occur with -U0; "\ No newline" is skipped.
        '
        ;;
    all)
        git -c core.quotePath=false ls-files -z | xargs -0 grep -I -n -H -e '' -- 2>/dev/null |
            awk '{
                i = index($0, ":"); path = substr($0, 1, i - 1); rest = substr($0, i + 1)
                j = index(rest, ":"); printf "%s\t%s\t%s\n", path, substr(rest, 1, j - 1), substr(rest, j + 1)
            }' || true
        ;;
    files)
        for f in "$@"; do
            awk -v path="$f" '{ printf "%s\t%d\t%s\n", path, FNR, $0 }' "$f"
        done
        ;;
    esac
}

status=0
records "$@" | awk -v allow_file="$allow_file" -v gha="${GITHUB_ACTIONS:-}" '
function glob_re(g,    r, i, c) {
    r = "^"
    for (i = 1; i <= length(g); i++) {
        c = substr(g, i, 1)
        if (c == "*") r = r ".*"
        else if (c == "?") r = r "."
        else if (index("\\^$.[]|()+{}/", c)) r = r "\\" c
        else r = r c
    }
    return r "$"
}
function allowed(check, value,    i) {
    value = tolower(value)
    for (i = 1; i <= nallow; i++)
        if (allow_check[i] == check && value ~ allow_re[i]) return 1
    return 0
}
function skipped(check, path,    i) {
    for (i = 1; i <= nskip; i++)
        if ((skip_check[i] == check || skip_check[i] == "all") && path ~ skip_re[i]) return 1
    return 0
}
function report(path, line, msg) {
    findings++
    if (line == "") printf "%s: %s\n", path, msg
    else printf "%s:%s: %s\n", path, line, msg
    if (gha == "true") {
        if (line == "") printf "::error file=%s::%s\n", path, msg
        else printf "::error file=%s,line=%s::%s\n", path, line, msg
    }
}
function is_alnum(c) { return c ~ /^[A-Za-z0-9]$/ }
function entropy(s,    n, i, c, cnt, h, k, p) {
    n = length(s)
    for (i = 1; i <= n; i++) cnt[substr(s, i, 1)]++
    h = 0
    for (k in cnt) { p = cnt[k] / n; h -= p * log(p) / log(2) }
    return h
}

function check_ip(path, line, s,    rest, off, m, before, after, n, o, i, bad, priv, a, b) {
    rest = s; off = 0
    while (match(rest, /[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+/)) {
        m = substr(rest, RSTART, RLENGTH)
        before = (off + RSTART > 1) ? substr(s, off + RSTART - 1, 1) : ""
        after = substr(s, off + RSTART + RLENGTH, 2)
        off += RSTART + RLENGTH - 1
        rest = substr(rest, RSTART + RLENGTH)
        if (before ~ /[0-9.]/ || after ~ /^\.?[0-9]/) continue
        n = split(m, o, ".")
        bad = 0
        for (i = 1; i <= 4; i++) if (length(o[i]) > 3 || o[i] + 0 > 255) bad = 1
        if (bad) continue
        a = o[1] + 0; b = o[2] + 0
        priv = (a == 10) || (a == 172 && b >= 16 && b <= 31) || (a == 192 && b == 168) ||
            (a == 100 && b >= 64 && b <= 127)
        if (!priv) continue
        if (o[4] + 0 == 0 || after ~ /^\/[0-9]/) continue   # a network, not a host
        if (allowed("ip", m)) continue
        report(path, line, "private IP address (ip)")
    }
}
function check_home(path, line, s,    rest, off, m, before, name) {
    rest = s; off = 0
    while (match(rest, /\/(Users|home)\/[A-Za-z0-9][A-Za-z0-9_-]*/)) {
        m = substr(rest, RSTART, RLENGTH)
        before = (off + RSTART > 1) ? substr(s, off + RSTART - 1, 1) : ""
        off += RSTART + RLENGTH - 1
        rest = substr(rest, RSTART + RLENGTH)
        if (before ~ /[A-Za-z0-9_.-]/) continue
        name = m
        sub(/^\/(Users|home)\//, "", name)
        if (allowed("home", name)) continue
        report(path, line, "home directory path (home)")
    }
}
function check_email(path, line, s,    rest, off, m, before, at, local, domain, n, lab, tld, i, ok) {
    rest = s; off = 0
    while (match(rest, /[A-Za-z0-9._%+-]+@[A-Za-z0-9][A-Za-z0-9.-]*\.[A-Za-z][A-Za-z]+/)) {
        m = substr(rest, RSTART, RLENGTH)
        off += RSTART + RLENGTH - 1
        rest = substr(rest, RSTART + RLENGTH)
        at = index(m, "@")
        local = tolower(substr(m, 1, at - 1))
        domain = tolower(substr(m, at + 1))
        sub(/^[._%+-]+/, "", local)
        if (local == "") continue
        n = split(domain, lab, ".")
        tld = lab[n]
        ok = allowed("email-local", local) || tld == "test" || tld == "invalid" ||
            tld == "example" || tld == "localhost"
        for (i = 1; i <= n && !ok; i++) if (lab[i] == "example") ok = 1
        for (i = 1; i <= n && !ok; i++) {
            # the domain itself or any parent domain
            if (allowed("email-domain", join_from(lab, i, n))) ok = 1
        }
        if (ok) continue
        report(path, line, "email address (email)")
    }
}
function join_from(a, i, n,    r) {
    r = a[i]
    for (i = i + 1; i <= n; i++) r = r "." a[i]
    return r
}
function check_mac(path, line, s,    rest, off, m, before, after, h) {
    h = "[0-9A-Fa-f][0-9A-Fa-f]"
    rest = s; off = 0
    while (match(rest, h "[:-]" h "[:-]" h "[:-]" h "[:-]" h "[:-]" h)) {
        m = substr(rest, RSTART, RLENGTH)
        before = (off + RSTART > 1) ? substr(s, off + RSTART - 1, 1) : ""
        after = substr(s, off + RSTART + RLENGTH, 1)
        off += RSTART + RLENGTH - 1
        rest = substr(rest, RSTART + RLENGTH)
        if (before ~ /[0-9A-Za-z:-]/ || after ~ /[0-9A-Za-z:-]/) continue
        gsub(/-/, ":", m)
        if (allowed("mac", m)) continue
        report(path, line, "MAC address (mac)")
    }
}
function check_jwt(path, line, s,    rest, m, n, seg) {
    rest = s
    while (match(rest, /eyJ[A-Za-z0-9_-]+\.eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]*/)) {
        m = substr(rest, RSTART, RLENGTH)
        rest = substr(rest, RSTART + RLENGTH)
        n = split(m, seg, ".")
        if (length(seg[1]) < 10 || length(seg[2]) < 10) continue
        if (allowed("jwt", m)) continue
        report(path, line, "JSON Web Token (jwt)")
    }
}
function check_quote(path, line, s,    low) {
    low = tolower(s)
    gsub(/“|”/, "\"", low)   # curly quotes
    # `Owner: "..."`, also bold or with a date, where a sentence, item or cell starts
    if (low ~ /(^|[.(|*>-] *|the )\**owner(.s (own )?(words|ask|request|feedback|report|rule))?\**(, [0-9a-z ,-]*)?:\** *"[^" ]+ [^" ]+ [^" ]+ [^"]*"/ ||
        low ~ /the (owner|user) (said|asked|wrote|wants|wanted)[,:]? *"[^" ]+ [^" ]+ [^"]*"/)
        report(path, line, "the owner quoted word for word (quote)")
}
function check_entropy(path, line, s,    rest, t, low, secretish, n, i, seg) {
    low = tolower(s)
    secretish = low ~ /(key|token|secret|passw|bearer|credential|auth)/ &&
        low !~ /(sha|checksum|digest|hash|commit|integrity|fingerprint|pin)/
    rest = s
    while (match(rest, /[A-Za-z0-9+\/_-]+/)) {
        t = substr(rest, RSTART, RLENGTH)
        rest = substr(rest, RSTART + RLENGTH)
        if (length(t) < 32) continue
        if (t ~ /\/.*\//) {
            # A path or URL: check each segment on its own.
            n = split(t, seg, "/")
            for (i = 1; i <= n; i++) entropy_token(path, line, seg[i], secretish)
        } else entropy_token(path, line, t, secretish)
    }
}
function entropy_token(path, line, t, secretish) {
    if (length(t) < 32 || allowed("entropy", t)) return
    # Subresource-integrity hashes, alphabets and counting runs are not secrets.
    if (t ~ /^sha(256|384|512)-/ || t ~ /(ABCDEF|abcdef|012345)/) return
    if (t ~ /pt[a-z]_[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]/) {
        report(path, line, "pooltime key (entropy)")
        return
    }
    if (t ~ /^[0-9a-fA-F]+$/) {
        # Hashes and commit ids are hex too: only flag hex next to a secret-ish word.
        if (secretish && entropy(t) >= 3.5) report(path, line, "hex secret (entropy)")
        return
    }
    if (t !~ /[0-9]/ || t !~ /[a-z]/ || t !~ /[A-Z]/) return
    if (entropy(t) >= 4.5) report(path, line, "high-entropy string (entropy)")
}

BEGIN {
    FS = "\t"
    while ((getline l < allow_file) > 0) {
        sub(/\r$/, "", l)
        if (l ~ /^[ \t]*(#|$)/) continue
        nf = split(l, f, /[ \t]+/)
        if (nf < 3) continue
        if (f[1] == "allow") {
            nallow++; allow_check[nallow] = f[2]; allow_re[nallow] = glob_re(tolower(f[3]))
        } else if (f[1] == "skip") {
            nskip++; skip_check[nskip] = f[2]; skip_re[nskip] = glob_re(f[3])
        }
    }
    close(allow_file)
    nterms = split(ENVIRON["PRIVATE_TERMS"], raw, "\n")
    k = 0
    for (i = 1; i <= nterms; i++) {
        t = raw[i]
        sub(/\r$/, "", t); sub(/^[ \t]+/, "", t); sub(/[ \t]+$/, "", t)
        if (t == "" || t ~ /^#/) continue
        k++; term[k] = tolower(t); term_no[k] = i
    }
    nterm = k
}
{
    rpath = path = $1; line = $2
    text = substr($0, length($1) + length($2) + 3)
    low = tolower(text)
    if (!(path in shown)) {
        # A path that contains a private term is never printed, only the term number.
        shown[path] = path
        lp = tolower(path)
        for (i = 1; i <= nterm; i++)
            if (index(lp, term[i])) {
                shown[path] = "(a path matching private term #" term_no[i] ")"
                report(shown[path], "", "file path matches private term #" term_no[i])
                break
            }
    }
    path = shown[path]
    for (i = 1; i <= nterm; i++)
        if (index(low, term[i])) report(path, line, "matches private term #" term_no[i])

    if (!skipped("all", rpath) && match(text, /pooltime-allow-private[:]/)) {
        reason = substr(text, RSTART + RLENGTH)
        if (reason ~ /[A-Za-z0-9]/) next
        report(path, line, "pooltime-allow-private marker without a reason")
    }
    if (!skipped("ip", rpath)) check_ip(path, line, text)
    if (!skipped("home", rpath)) check_home(path, line, text)
    if (!skipped("email", rpath)) check_email(path, line, text)
    if (!skipped("mac", rpath)) check_mac(path, line, text)
    if (!skipped("jwt", rpath)) check_jwt(path, line, text)
    if (rpath ~ /\.(md|html)$/ && !skipped("quote", rpath)) check_quote(path, line, text)
    if (!skipped("entropy", rpath)) check_entropy(path, line, text)
}
END {
    if (findings > 0) {
        printf "check-private-info: %d finding(s). Replace private values with placeholders " \
            "(user@example.com, /Users/me, 192.0.2.10, acct-a); see the header of " \
            "scripts/check-private-info.sh for exceptions.\n", findings > "/dev/stderr"
        exit 1
    }
    printf "check-private-info: %d line(s) checked, nothing found\n", NR > "/dev/stderr"
}' || status=$?
[ "$status" != 0 ] || status=$author_findings
exit "$status"
