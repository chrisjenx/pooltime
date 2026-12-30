#!/bin/sh
# Verify the documentation against the real binary:
#
# 1. Every fenced ```sh block whose info string includes `run` (```sh run) in README.md,
#    AGENTS.md, llms.txt and docs/*.md is executed with `sh -eu`, each in a fresh temp
#    POOLTIME_HOME and HOME, with the freshly built `pooltime` first on PATH, browsers and the
#    release check disabled, and a port nothing listens on. Any non-zero exit fails.
#    Only offline-safe blocks may be tagged `run` (no network, browser, service or real home).
#    Fences may be indented (inside list items).
# 2. Every `pooltime <subcommand>` named in a code span or a sh/bash/plain code block is a real
#    subcommand (from `pooltime --help`, run with a clean environment), and for the command
#    groups also a real second-level subcommand. Flags are not checked.
# 3. Every relative link in those files (and harness/README.md) points at a file that exists,
#    and its `#anchor` at a heading of that file.
# 4. Every config key in `src/config.rs` is named in its table's section of
#    docs/configuration.md.
#
# Usage: scripts/check-docs.sh        (builds target/debug/pooltime first)
#        POOLTIME_BIN=/path/to/pooltime scripts/check-docs.sh
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)

if [ -n "${POOLTIME_BIN:-}" ]; then
    case $POOLTIME_BIN in
    /*) bin=$POOLTIME_BIN ;;
    *) bin=$(pwd)/$POOLTIME_BIN ;;
    esac
    cd "$root"
else
    cd "$root"
    cargo build -q -p pooltime --bin pooltime
    bin=$root/target/debug/pooltime
fi
[ -x "$bin" ] || {
    echo "check-docs: no pooltime binary at $bin" >&2
    exit 2
}

work=$(mktemp -d "${TMPDIR:-/tmp}/pooltime-docs.XXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 130' INT TERM
mkdir -p "$work/bin" "$work/blocks"
ln -s "$bin" "$work/bin/pooltime"

files="README.md AGENTS.md llms.txt"
for f in docs/*.md; do
    files="$files $f"
done

failed=0

# ---- 1. run the `sh run` blocks -------------------------------------------------------------
# Each block becomes $work/blocks/<file#>-<block#>.sh; its first line names file:line.
i=0
for f in $files; do
    i=$((i + 1))
    awk -v dir="$work/blocks" -v src="$f" -v fi="$i" '
        # Fences may be indented (inside list items).
        !inb && /^[ \t]*```sh[ \t]/ {
            info = $0
            sub(/^[ \t]*```sh/, "", info)
            if (info !~ /(^|[ \t])run([ \t]|$)/) next
            inb = 1
            n++
            out = sprintf("%s/%04d-%04d.sh", dir, fi, n)
            printf "# %s:%d\n", src, NR > out
            next
        }
        inb && /^[ \t]*```[ \t]*$/ { inb = 0; close(out); next }
        inb { print > out }
    ' "$f"
done

ran=0
for b in "$work"/blocks/*.sh; do
    [ -e "$b" ] || continue
    where=$(head -n 1 "$b" | sed 's/^# //')
    t="$work/run.$ran"
    mkdir -p "$t/home" "$t/pooltime" "$t/tmp"
    if (cd "$t" && env -i \
        HOME="$t/home" \
        POOLTIME_HOME="$t/pooltime" \
        POOLTIME_PORT=1 \
        POOLTIME_NO_BROWSER=1 \
        POOLTIME_NO_VERSION_CHECK=1 \
        TMPDIR="$t/tmp" \
        PATH="$work/bin:/usr/bin:/bin" \
        sh -eu "$b" >"$t/out" 2>&1); then
        :
    else
        echo "check-docs: FAILED block at $where:" >&2
        sed 's/^/    /' "$b" >&2
        echo "  output:" >&2
        sed 's/^/    /' "$t/out" >&2
        failed=1
    fi
    ran=$((ran + 1))
done
echo "check-docs: ran $ran \`sh run\` blocks"

# ---- 2. every named subcommand exists -------------------------------------------------------
# `pooltime [group] --help` in a clean environment (nothing from the caller's shell or home).
help() {
    # shellcheck disable=SC2086 # $1 is a single optional word
    env -i HOME="$work/help-home" PATH=/usr/bin:/bin "$bin" ${1:-} --help
}
subcommands() {
    # The names listed under "Commands:" in `pooltime [group] --help`.
    # shellcheck disable=SC2086 # $1 is a single optional word
    help "$1" | awk '/^Commands:/ { f = 1; next } f && /^[^ ]/ { f = 0 } f && NF { print $1 }'
}
top=$(subcommands "")
groups=""
for g in $top; do
    [ "$g" = help ] && continue
    if help "$g" | grep '^Commands:' >/dev/null; then
        groups="$groups $g"
        subcommands "$g" >"$work/sub.$g"
    fi
done

# `pooltime word [word]` inside code blocks, and in inline code spans elsewhere.
mentions() {
    awk '
        function scan(s, re,   m) {
            while (match(s, re)) {
                m = substr(s, RSTART, RLENGTH)
                sub(/^[^p]*pooltime /, "", m)
                print FILENAME ":" FNR ": " m
                s = substr(s, RSTART + RLENGTH)
            }
        }
        /^[ \t]*```/ {
            if (fence) { fence = 0; shell = 0; next }
            lang = $0
            sub(/^[ \t]*```/, "", lang)
            fence = 1
            shell = (lang ~ /^(sh|bash|shell)?([ \t]|$)/)
            next
        }
        fence && shell { scan($0, "(^|[^A-Za-z0-9_./-])pooltime [a-z][a-z-]*( [a-z][a-z-]*)?"); next }
        fence { next }
        { scan($0, "`pooltime [a-z][a-z-]*( [a-z][a-z-]*)?") }
    ' "$@"
}

# shellcheck disable=SC2086 # $files is a list of paths without spaces
mentions $files >"$work/mentions"
checked=0
while IFS= read -r line; do
    where=${line%%: *}
    words=${line#*: }
    first=${words%% *}
    second=""
    [ "$first" != "$words" ] && second=${words#* }
    checked=$((checked + 1))
    if ! printf '%s\n' "$top" | grep -qx "$first"; then
        echo "check-docs: $where: \`pooltime $first\` is not a pooltime subcommand" >&2
        failed=1
        continue
    fi
    case " $groups " in
    *" $first "*)
        if [ -n "$second" ] && ! grep -qx "$second" "$work/sub.$first"; then
            echo "check-docs: $where: \`pooltime $first $second\` is not a pooltime subcommand" >&2
            failed=1
        fi
        ;;
    esac
done <"$work/mentions"
echo "check-docs: checked $checked \`pooltime <subcommand>\` mentions"

# ---- 3. every relative link and anchor resolves ---------------------------------------------
# The lines of a Markdown file outside its fences, each as "<line number>:<text>".
prose() {
    awk '/^[ \t]*```/ { fence = !fence; next } !fence { print FNR ":" $0 }' "$1"
}
# The anchors GitHub makes for a file's headings: lowercase, punctuation dropped, spaces to
# hyphens, "-1", "-2" for repeats. Byte-wise (LC_ALL=C), so that every awk does the same.
# And those written out as `<a id="...">` or `<a name="...">`.
# shellcheck disable=SC1112 # the curly quotes are punctuation to drop
anchors() {
    prose "$1" | LC_ALL=C awk '
        {
            s = $0
            while (match(s, /<a (id|name)="[^"]+"/)) {
                t = substr(s, RSTART, RLENGTH - 1)
                sub(/^[^"]*"/, "", t)
                print t
                s = substr(s, RSTART + RLENGTH)
            }
        }
        /^[0-9]+:#+[ \t]/ {
            sub(/^[0-9]+:#+[ \t]+/, "")
            sub(/[ \t]+$/, "")
            while (match($0, /\]\([^)]*\)/)) $0 = substr($0, 1, RSTART) substr($0, RSTART + RLENGTH)
            s = tolower($0)
            gsub(/§|—|–|…|→|←|↑|↓|“|”|‘|’|•|·|×|≥|≤|⚠|✓/, "", s)
            gsub(/[]!"#$%&\047()*+,.\/:;<=>?@[\\^`{|}~]/, "", s)
            gsub(/ /, "-", s)
            n = seen[s]++
            print (n ? s "-" n : s)
        }'
}

links=0
for f in $files harness/README.md; do
    # Inline code spans are not links. One may wrap onto the next lines of its paragraph, list
    # item or quote, so whether a span is open is carried from line to line until a new one starts.
    prose "$f" | awk '
        {
            n = $0
            sub(/:.*/, "", n)
            line = $0
            sub(/^[0-9]+:/, "", line)
            if (n + 0 != last + 1 || line ~ /^[ \t]*$/ || line ~ /^[ \t]*([-*+#|]|[0-9]+\.)[ \t]/) open = 0
            last = n + 0
            # The parts between backticks take turns: text, code, text, ...
            parts = split(line, part, "`")
            s = ""
            for (i = 1; i <= parts; i++) {
                if (i > 1) open = !open
                s = s (open ? "code" : part[i])
            }
            while (match(s, /\]\([^) ]+[^)]*\)/)) {
                t = substr(s, RSTART + 2, RLENGTH - 3)
                sub(/ .*/, "", t)
                print n, t
                s = substr(s, RSTART + RLENGTH)
            }
        }' >"$work/links"
    while read -r line target; do
        case $target in
        *://* | mailto:*) continue ;;
        esac
        links=$((links + 1))
        path=${target%%#*}
        anchor=""
        [ "$path" != "$target" ] && anchor=${target#*#}
        if [ -z "$path" ]; then
            dest=$f
        else
            dest=$(dirname "$f")/$path
        fi
        if [ ! -e "$dest" ]; then
            echo "check-docs: $f:$line: broken link: $target" >&2
            failed=1
            continue
        fi
        case $dest in
        *.md) ;;
        *) continue ;;
        esac
        [ -n "$anchor" ] || continue
        anchors "$dest" >"$work/anchors"
        if ! grep -qxF -e "$anchor" "$work/anchors"; then
            echo "check-docs: $f:$line: no heading for the anchor: $target" >&2
            failed=1
        fi
    done <"$work/links"
done
echo "check-docs: checked $links relative links"

# ---- 4. every config key is documented ------------------------------------------------------
# "<struct> <key>" for each field that config.toml can set.
config_keys() {
    awk '
        /^#\[derive\(/ { serde = /Deserialize/; next }
        /^pub struct [A-Za-z]+ \{/ { if (serde) name = $3; serde = 0; skip = 0; rename = ""; next }
        /^}/ { name = ""; next }
        !name { next }
        /^    #\[serde\(/ {
            if ($0 ~ /[(, ]skip[,)]/) skip = 1
            if (match($0, /rename = "[^"]+"/)) rename = substr($0, RSTART + 10, RLENGTH - 11)
            next
        }
        /^    pub [a-z0-9_]+:/ {
            key = $2
            sub(/:$/, "", key)
            if (!skip) print name, (rename ? rename : key)
            skip = 0
            rename = ""
        }
    ' src/config.rs
}
# The text of docs/configuration.md under the heading `$1`, up to the next heading.
section() {
    awk -v want="$1" '
        /^```/ { fence = !fence }
        !fence && /^##/ { on = ($0 == want); next }
        on { print }
    ' docs/configuration.md
}

keys=0
config_keys >"$work/keys"
while read -r struct key; do
    prefix=""
    # shellcheck disable=SC2016 # the backticks are Markdown, not commands
    case $struct in
    Config) heading='## Top level' ;;
    Timeouts) heading='## `[timeouts]`' ;;
    RoutingCfg) heading='## `[routing]`' ;;
    RetentionCfg) heading='## `[retention]`' ;;
    AlertsCfg) heading='## `[alerts]`' ;;
    FleetCfg) heading='## `[fleet]`' ;;
    PushCfg | AndroidPushCfg) heading='### `[fleet.push]`' ;;
    ProfileRef) heading='## `[[profiles]]`' ;;
    AnthropicCfg) heading='## `[anthropic]` and `[openai]`' prefix=anthropic. ;;
    OpenAiCfg) heading='## `[anthropic]` and `[openai]`' prefix=openai. ;;
    # The removed Assistant (#482): its keys load and do nothing.
    AssistantCfg | ProfileCfg) continue ;;
    # Its one key is a table, named with `machines` under [fleet].
    MachineCfg) continue ;;
    *)
        echo "check-docs: src/config.rs: $struct: say in scripts/check-docs.sh which section of docs/configuration.md names its keys" >&2
        failed=1
        continue
        ;;
    esac
    keys=$((keys + 1))
    # A table is named by its own section's heading.
    table=""
    case $struct in
    Config) table=$key ;;
    FleetCfg) table=fleet.$key ;;
    esac
    if [ -n "$table" ] && grep -qE "^##+ .*\`\[\[?$table\]\]?\`" docs/configuration.md; then
        continue
    fi
    # As `key` in the text, or set in an example.
    if ! section "$heading" | grep -qE "\`$prefix$key\`|^$key = "; then
        echo "check-docs: docs/configuration.md: \`$prefix$key\` ($struct) is not named under \"$heading\"" >&2
        failed=1
    fi
done <"$work/keys"
[ "$keys" -gt 0 ] || {
    echo "check-docs: found no config keys in src/config.rs" >&2
    failed=1
}
echo "check-docs: checked $keys config keys"

if [ "$failed" -ne 0 ]; then
    echo "check-docs: FAILED" >&2
    exit 1
fi
echo "check-docs: ok"
