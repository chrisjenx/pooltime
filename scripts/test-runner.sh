#!/bin/sh
# test-runner.sh PROGRAM [ARG...]
#
# Cargo runs every program it starts through this (`.cargo/config.toml`). Test programs get settings
# that keep a Mac or a laptop usable while they run: on a run with a thread per core, 45,000 short
# processes and hundreds of threads pushed the load far past the cores. Anything else (`cargo run`)
# starts as it is. Whatever is set already stays as it is.
set -eu
case "$1" in
*/deps/*-* | */out/*-*) ;;
*) exec "$@" ;;
esac

# Homebrew's git asks macOS for the user's language at every start, which takes as long as the rest
# of it and makes all of them wait for one service. Naming the two it asks for avoids that.
export LC_MESSAGES="${LC_MESSAGES:-C}" LC_TIME="${LC_TIME:-C}"

# A commit starts git's maintenance in the background. It takes a worktree that is being added at
# that moment for a broken one and removes it, and it writes to folders whose age a test has set.
# This way it is off for the git that a test or its pooltime starts, unless that clears `GIT_*` from
# its environment: then it needs `-c maintenance.auto=false -c gc.auto=0`.
n="${GIT_CONFIG_COUNT:-0}"
export "GIT_CONFIG_KEY_$n=maintenance.auto" "GIT_CONFIG_VALUE_$n=false"
export "GIT_CONFIG_KEY_$((n + 1))=gc.auto" "GIT_CONFIG_VALUE_$((n + 1))=0"
export GIT_CONFIG_COUNT=$((n + 2))

# CI's machines have nothing else to do.
[ -z "${CI:-}" ] || exec "$@"

# Each pooltime that a test starts would have a thread per core.
export TOKIO_WORKER_THREADS="${TOKIO_WORKER_THREADS:-4}"
if [ -z "${RUST_TEST_THREADS:-}" ]; then
    # The integration tests each run several programs; the unit tests mostly wait.
    case "$1" in
    */it-*)
        cores=$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)
        export RUST_TEST_THREADS=$((cores / 2 > 2 ? cores / 2 : 2))
        ;;
    esac
fi
exec nice -n 10 "$@"
