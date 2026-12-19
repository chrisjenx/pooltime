#!/bin/sh
# name-failed-tests.sh JUNIT_XML
#
# Reads nextest's JUnit report and names each failed test as a GitHub annotation, with the first
# lines of what it printed (the panic message), so a failure can be read without the job's log.
set -eu
xml=${1:?usage: name-failed-tests.sh JUNIT_XML}
[ -f "$xml" ] || { echo "no JUnit report at $xml (did the tests run?)"; exit 0; }
awk '
  function flush() {
    if (failed) {
      gsub(/%/, "%25", text); gsub(/\r/, "", text); gsub(/\n/, "%0A", text)
      printf "::error::failed test %s %s%%0A%s\n", cls, name, text
    }
    failed = 0; text = ""; lines = 0; keep = 0
  }
  /<testcase / {
    flush()
    name = $0; sub(/.* name="/, "", name); sub(/".*/, "", name)
    cls = $0; sub(/.* classname="/, "", cls); sub(/".*/, "", cls)
  }
  /<failure|<error/ { failed = 1 }
  /panicked at|assertion|left:|right:|Error:|error:/ { keep = 1 }
  failed && keep && lines < 25 {
    line = $0; gsub(/<[^>]*>/, "", line)
    gsub(/&lt;/, "<", line); gsub(/&gt;/, ">", line); gsub(/&quot;/, "\"", line); gsub(/&amp;/, "\\&", line)
    if (line != "") { text = text line "\n"; lines++ }
  }
  END { flush() }
' "$xml"
