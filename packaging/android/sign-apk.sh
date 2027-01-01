#!/usr/bin/env bash
# Signs the phone app: sign-apk.sh <unsigned.apk> <signed.apk> <app-signing.crt> [<lineage>]
#
# The key comes in $POOLTIME_APP_SIGNING_KEY (what new-app-key.sh printed) and is never written to
# disk. Its certificate must be the one given (packaging/android/app-signing.crt), and so must the
# one the signed app carries: an app signed with any other key could never update the installed one.
#
# <lineage> (rotate-app-key.sh) is Android's proof that an older key handed over to this one: an app
# installed with that older key takes this build as its update (Android 9 and later only).
set -euo pipefail
in=$1 out=$2 crt=$3 lineage=${4:-}
key=${POOLTIME_APP_SIGNING_KEY:?the signing key of the app is not set}
export -n POOLTIME_APP_SIGNING_KEY
unset POOLTIME_APP_SIGNING_KEY

if [ -z "${APKSIGNER:-}" ]; then
  sdk=${ANDROID_HOME:?ANDROID_HOME (the Android SDK) is not set}
  APKSIGNER=$(printf '%s\n' "$sdk"/build-tools/*/apksigner | sort -V | tail -1)
fi

die() { echo "sign-apk.sh: $*" >&2; exit 1; }
fingerprint() { openssl x509 -outform DER | openssl dgst -sha256 -r | cut -d' ' -f1; }
# A pipe, not a here-string: that would be a temporary file.
pem() { printf '%s\n' "$key" | base64 -d; }

want=$(fingerprint < "$crt")
[ "$(pem | fingerprint)" = "$want" ] || die "the signing key is not the one of $crt"

# Without a lineage: v2 and v3 signatures. With one: v3 only, as older schemes know no rotation.
args=(--v1-signing-enabled false --v4-signing-enabled false)
if [ -n "$lineage" ]; then
  # From one older key to this one, and nothing the older one could do to the app afterwards: with
  # "rollback" a build of its own could replace the app again.
  said=$("$APKSIGNER" lineage --in "$lineage" --print-certs)
  signers=$(sed -n 's/^Signer #.* certificate SHA-256 digest: //p' <<<"$said")
  [ "$(wc -l <<<"$signers" | tr -d ' ')" = 2 ] && [ "$(tail -1 <<<"$signers")" = "$want" ] \
    || die "the lineage does not lead from one key to the one of $crt"
  older=$(sed '/^Signer #2/,$d' <<<"$said")
  for right in 'shared UID' rollback auth; do
    grep -Eq "^Has $right capability *: false$" <<<"$older" || die "the lineage leaves the older key its $right capability"
  done
  args+=(--v2-signing-enabled false --v3-signing-enabled true --min-sdk-version 28
    --rotation-min-sdk-version 28 --lineage "$lineage")
fi
part=$out.part
trap 'rm -f "$part"' EXIT
"$APKSIGNER" sign "${args[@]}" --debuggable-apk-permitted false \
  --key <(pem | openssl pkcs8 -topk8 -nocrypt -outform DER) --cert "$crt" \
  --in "$in" --out "$part"

# What came out, as Android will see it.
got=$("$APKSIGNER" verify --print-certs ${lineage:+--min-sdk-version 28} "$part" \
  | sed -n 's/^.*certificate SHA-256 digest: //p' | sort -u)
[ "$got" = "$want" ] || die "the app is not signed with the key of $crt alone"
mv "$part" "$out"
echo "signed $(basename "$out") with $want"
