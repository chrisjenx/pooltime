#!/usr/bin/env bash
# Makes the phone app's signing key and saves it, once: in the owner's Bitwarden, then in the
# repository's Actions secrets, then its public certificate in app-signing.crt. Shows only what it does
# and the certificate's fingerprint, never the key.
#
#   save-app-key.sh <owner/repo> <collection> [command to reach the owner's laptop...]
#   save-app-key.sh chrisjenx/pooltime <collection> pooltime ssh <laptop> --
#
# With the owner there: Touch ID comes twice on their laptop, to save the key and to check what was saved.
# The key exists only in this process until Bitwarden has it, so give it time (no short time limit), and
# let it try again rather than start over: a second run makes another key.
set -euo pipefail
set +x
here=$(cd "$(dirname "$0")" && pwd)
repo=$1 collection=$2
shift 2
laptop=("$@")
name=POOLTIME_APP_SIGNING_KEY
# An Actions environment only `main` can use, so a workflow pushed to another branch can't read it.
env=app-signing
crt=$here/app-signing.crt
pause=${RETRY_AFTER:-20}

[ ! -e "$crt" ] || { echo "$crt is there: this app has its key already" >&2; exit 1; }
# What can fail does so before there is a key.
[ "$(gh api "repos/$repo/environments/$env/deployment-branch-policies" --jq '[.branch_policies[].name] | join(",")')" = main ] \
  || { echo "$repo has no environment $env for main only" >&2; exit 1; }
[ -z "$(gh secret list -R "$repo" --env "$env" --json name --jq ".[] | select(.name == \"$name\") | .name")" ] \
  || { echo "$repo has a $name already" >&2; exit 1; }
${laptop[@]+"${laptop[@]}"} pooltime secrets add --help > /dev/null

key=$("$here/new-app-key.sh" --print-the-secret)
pem() { printf '%s\n' "$key" | base64 -d; }
# The two halves belong together.
[ "$(pem | openssl pkey -pubout)" = "$(pem | openssl x509 -noout -pubkey)" ] || { echo "the key and its certificate differ" >&2; exit 1; }
if [ -n "${TRY_APK:-}" ]; then
  # It signs an app, and the check of what came out passes.
  try=$(mktemp -d)
  trap 'rm -rf "${try:?}"' EXIT
  pem | openssl x509 > "$try/crt"
  POOLTIME_APP_SIGNING_KEY=$key "$here/sign-apk.sh" "$TRY_APK" "$try/signed.apk" "$try/crt"
fi

# add: "added", or "is in ... already; left as it is" for this very value (it compares hashes).
add() { printf '%s\n' "$key" | ${laptop[@]+"${laptop[@]}"} pooltime secrets add "$collection" "$name" 2>&1; }
saved=
for try_no in 1 2 3 4 5; do
  echo "Bitwarden, try $try_no: approve Touch ID on the laptop"
  if out=$(add); then said=0; else said=$?; fi
  printf '%s\n' "$out"
  # Only a second look proves it: the first one says what was sent, not what is there.
  if [ $said = 0 ] && [[ $out == *"$name is in $collection already; left as it is"* ]]; then
    saved=1
    break
  fi
  # Asking again wouldn't help.
  [[ $out != *"no collection named"* && $out != *"more than one collection"* && $out != *"different value"* ]] || break
  if [ $said = 0 ]; then echo "Added. Once more, to check what Bitwarden has"; else sleep "$pause"; fi
done
[ -n "$saved" ] || { echo "not saved for sure: nothing else was changed; look for $name in $collection in Bitwarden before trying again" >&2; exit 1; }

# From here on the key can't be lost. The certificate first: it needs nobody.
pem | openssl x509 > "$crt"
echo "certificate: $(openssl x509 -in "$crt" -outform DER | openssl dgst -sha256 -r | cut -d' ' -f1)"
for try_no in 1 2 3 4 5 6 7 8 9 10; do
  if printf '%s' "$key" | gh secret set "$name" -R "$repo" --env "$env"; then
    echo "saved in Bitwarden ($collection) and in the $env environment of $repo"
    exit 0
  fi
  sleep "$pause"
done
echo "Bitwarden has the key, GitHub doesn't. The owner, on their laptop: bw get password $name | gh secret set $name -R $repo --env $env" >&2
exit 1
