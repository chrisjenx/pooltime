#!/bin/sh
# check-slow-tests.sh JUNIT_XML [WARN_SECS] [FAIL_SECS]
#
# Reads nextest's JUnit report and names slow tests: a warning for each over WARN_SECS (default
# 20), and a failure if any is over FAIL_SECS (default 60). Tests matching SLOW_TESTS_ALLOWED (an
# awk regex; the docs walk-through by default) only warn. Hung tests are killed by nextest itself
# (`.config/nextest.toml`); this keeps tests from quietly creeping towards that.
set -eu
xml=${1:?usage: check-slow-tests.sh JUNIT_XML [WARN_SECS] [FAIL_SECS]}
warn=${2:-20}
fail=${3:-60}
allowed=${SLOW_TESTS_ALLOWED:-docs_commands_run_and_name_real_subcommands}
[ -f "$xml" ] || { echo "no JUnit report at $xml (did the tests run?)"; exit 0; }
awk -v warn="$warn" -v fail="$fail" -v allowed="$allowed" '
  /<testcase / {
    name = $0; sub(/.* name="/, "", name); sub(/".*/, "", name)
    cls = $0; sub(/.* classname="/, "", cls); sub(/".*/, "", cls)
    t = $0; sub(/.*time="/, "", t); sub(/".*/, "", t)
    if (t + 0 > warn + 0) {
      level = (t + 0 > fail + 0 && name !~ allowed) ? "error" : "warning"
      printf "::%s::slow test %s %s took %.1fs (warn over %ss, fail over %ss)\n", level, cls, name, t, warn, fail
      if (level == "error") bad = 1
    }
  }
  END { exit bad }
' "$xml"
