#!/usr/bin/env bash
# Android's proof that the key an app was signed with hands over to the release key:
#   rotate-app-key.sh <old.keystore> <app-signing.crt> <lineage out>
#
# Runs once, on the machine that has the old key, for a phone whose app was built there (a debug
# build: the keystore is ~/.android/debug.keystore). It needs only the new key's certificate, which
# is public, and so is the file it writes. $OLD_ALIAS and $OLD_PASS default to a debug keystore's.
#
# The old key keeps only what the update itself needs: what it installed may be updated by the new key,
# and the app's own permission stays the app's. It can't put its builds over the new key's again.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
sdk=${ANDROID_HOME:?ANDROID_HOME (the Android SDK) is not set}
jar=$(printf '%s\n' "$sdk"/build-tools/*/lib/apksigner.jar | sort -V | tail -1)
OLD_ALIAS=${OLD_ALIAS:-androiddebugkey} OLD_PASS=${OLD_PASS:-android} \
  java -cp "$jar" "$here/RotateAppKey.java" "$1" "$2" "$3"
