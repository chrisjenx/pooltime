#!/usr/bin/env bash
# Prints a new signing key for the phone app on one line: base64 of a PEM file with the private key
# (EC P-256, PKCS#8) and its self-signed certificate. Android knows an app by that certificate, so
# the two belong together and are kept together.
#
# The line is a secret. save-app-key.sh uses this and keeps the line to itself; don't run it for a real
# key. There is no second chance: an app signed with a lost key can never be updated again, only
# removed and installed anew.
set -euo pipefail
[ "${1:-}" = --print-the-secret ] || { echo "new-app-key.sh prints a private key: save-app-key.sh makes and saves one" >&2; exit 2; }
openssl=${OPENSSL:-openssl}
# macOS's own (LibreSSL) makes an old kind of certificate, which can't be changed later.
[[ $("$openssl" version) == OpenSSL\ [3-9]* ]] || { echo "new-app-key.sh: needs OpenSSL 3 or newer (OPENSSL=<path>)" >&2; exit 2; }
# Through pipes only (a here-string would be a temporary file), so nothing is left behind.
pem=$("$openssl" genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -pkeyopt ec_param_enc:named_curve)
cert=$(printf '%s\n' "$pem" \
  | "$openssl" req -x509 -new -key /dev/stdin -sha256 -days 36500 -subj "/CN=pooltime app")
text=$(printf '%s\n' "$cert" | "$openssl" x509 -noout -text)
for want in 'Version: 3' 'prime256v1' 'ecdsa-with-SHA256' 'Subject: CN *= *pooltime app'; do
  grep -Eq "$want" <<<"$text" || { echo "new-app-key.sh: the certificate lacks: $want" >&2; exit 1; }
done
# Still valid in 90 years.
printf '%s\n' "$cert" | "$openssl" x509 -noout -checkend $((90 * 365 * 86400)) > /dev/null
printf '%s\n%s\n' "$pem" "$cert" | base64 | tr -d '\n'
echo
