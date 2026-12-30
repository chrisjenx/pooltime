#!/bin/sh
# pooltime installer: downloads a release binary, checks the release's signatures and the
# binary's sha256, and installs it.
#
#   curl -fsSL https://raw.githubusercontent.com/chrisjenx/pooltime/main/install.sh | sh
#
# Environment:
#   POOLTIME_VERSION       version to install, e.g. 1.0.0 (default: the latest release)
#   POOLTIME_INSTALL_DIR   where to put the binary (default: $HOME/.local/bin)
#   POOLTIME_RELEASE_BASE  release download base URL
#                          (default: https://github.com/chrisjenx/pooltime/releases/download)
#   POOLTIME_ALLOW_UNSIGNED=1
#                          install a release that carries no signatures (releases from before
#                          signing); never needed for current releases
#
# Every release's SHA256SUMS is signed twice, with Ed25519 and with ML-DSA-65 (FIPS 204,
# post-quantum); the public keys are below. The signatures are checked with `openssl` when it
# can: OpenSSL 3.5 or newer checks both, OpenSSL 3.0 to 3.4 only Ed25519, and OpenSSL 1.1.1
# and LibreSSL (macOS's /usr/bin/openssl) neither, in which case the installer says it skipped
# them and relies on HTTPS and the checksum. A signature that is checked and doesn't match stops
# the install. pooltime itself checks both signatures on every update it installs.
#
# Never uses sudo. Supports macOS on Apple silicon, and Linux on arm64/aarch64 and x86_64.
set -eu

REPO="chrisjenx/pooltime"
RELEASE_BASE="${POOLTIME_RELEASE_BASE:-https://github.com/${REPO}/releases/download}"
INSTALL_DIR="${POOLTIME_INSTALL_DIR:-${HOME}/.local/bin}"

# pooltime's release keys (packaging/release-keys/; a test keeps these identical).
ED25519_KEY='-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEAWjWCVC2pvJWgMQF6jdXJp515rsJxDlpMH/NWYohc/N4=
-----END PUBLIC KEY-----'
MLDSA65_KEY='-----BEGIN PUBLIC KEY-----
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
537ScbNo
-----END PUBLIC KEY-----'

say() {
    printf 'pooltime-install: %s\n' "$*"
}

die() {
    printf 'pooltime-install: error: %s\n' "$*" >&2
    exit 1
}

need() {
    command -v "$1" >/dev/null 2>&1 || die "'$1' is required but was not found"
}

detect_target() {
    os=$(uname -s)
    arch=$(uname -m)
    case "$arch" in
        arm64 | aarch64) arch=aarch64 ;;
        x86_64 | amd64) arch=x86_64 ;;
        *) die "unsupported architecture: $arch (supported: arm64/aarch64, x86_64)" ;;
    esac
    # A shell running under Rosetta reports x86_64 on Apple silicon; prefer the native build.
    if [ "$os" = Darwin ] && [ "$arch" = x86_64 ] &&
        [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = 1 ]; then
        arch=aarch64
    fi
    if [ "$os" = Darwin ] && [ "$arch" = x86_64 ]; then
        die "Intel Macs aren't supported: releases are built for Apple silicon only. Build from source with: cargo install --locked --git https://github.com/chrisjenx/pooltime pooltime"
    fi
    case "$os" in
        Darwin) echo "${arch}-apple-darwin" ;;
        Linux) echo "${arch}-unknown-linux-musl" ;;
        *) die "unsupported OS: $os (supported: macOS, Linux)" ;;
    esac
}

download() {
    # $1 = URL, $2 = output file. https only, except for an explicit http:// URL (local dry runs).
    if command -v curl >/dev/null 2>&1; then
        case "$1" in
            http://*) proto='=https,http' ;;
            *) proto='=https' ;;
        esac
        curl -fsSL --proto "$proto" --proto-redir "$proto" -o "$2" "$1"
    elif command -v wget >/dev/null 2>&1; then
        wget -q -O "$2" "$1"
    else
        die "'curl' or 'wget' is required"
    fi
}

latest_version() {
    tag=
    if command -v curl >/dev/null 2>&1; then
        # /releases/latest redirects to /releases/tag/<tag>; this avoids the rate-limited API.
        final=$(curl -fsSLI --proto '=https' --proto-redir '=https' -o /dev/null -w '%{url_effective}' \
            "https://github.com/${REPO}/releases/latest" 2>/dev/null || true)
        case "${final##*/}" in
            v[0-9]* | [0-9]*) tag="${final##*/}" ;;
        esac
    fi
    if [ -z "$tag" ]; then
        api="https://api.github.com/repos/${REPO}/releases/latest"
        json="$tmp/latest.json"
        download "$api" "$json" || die "could not query the latest release ($api); set POOLTIME_VERSION"
        tag=$(sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$json" | head -n 1)
    fi
    [ -n "$tag" ] || die "could not find the latest release tag; set POOLTIME_VERSION"
    echo "${tag#v}"
}

# Download the release's signature $1 to $2. Returns 1 when the release has no such file (HTTP
# 404: a release from before signing); dies when it can't be fetched (the network, a server
# error), since a signature that can't be fetched is not the same as no signature.
fetch_sig() {
    sig_url="${base}/$1"
    if command -v curl >/dev/null 2>&1; then
        case "$sig_url" in
            http://*) proto='=https,http' ;;
            *) proto='=https' ;;
        esac
        rc=0
        code=$(curl -sSL --proto "$proto" --proto-redir "$proto" -o "$2" -w '%{http_code}' "$sig_url") || rc=$?
        [ "$rc" = 0 ] || die "couldn't fetch ${sig_url} (curl error ${rc}); not installing"
        case "$code" in
            2??) return 0 ;;
            404) return 1 ;;
            *) die "couldn't fetch ${sig_url} (HTTP ${code}); not installing" ;;
        esac
    elif command -v wget >/dev/null 2>&1; then
        rc=0
        wget -q -O "$2" "$sig_url" || rc=$?
        case "$rc" in
            0) return 0 ;;
            8) return 1 ;; # the server answered with an error, most likely a 404
            *) die "couldn't fetch ${sig_url} (wget error ${rc}); not installing" ;;
        esac
    else
        die "'curl' or 'wget' is required"
    fi
}

# Whether this openssl can check $1 signatures (an openssl algorithm name) the way the release
# has them, raw over the whole file: OpenSSL 1.1.1 has no `pkeyutl -rawin`, LibreSSL no Ed25519
# and OpenSSL before 3.5 no ML-DSA. It signs a message with a throwaway key and checks that, so
# what's probed is the capability itself, not a version number.
can_verify() {
    p="$tmp/probe-$2"
    printf 'pooltime signature check\n' > "$tmp/probe.msg"
    openssl genpkey -algorithm "$1" -out "$p.key" >/dev/null 2>&1 &&
        openssl pkey -in "$p.key" -pubout -out "$p.pub" >/dev/null 2>&1 &&
        openssl pkeyutl -sign -inkey "$p.key" -rawin -in "$tmp/probe.msg" -out "$p.sig" >/dev/null 2>&1 &&
        openssl pkeyutl -verify -pubin -inkey "$p.pub" -rawin -in "$tmp/probe.msg" -sigfile "$p.sig" >/dev/null 2>&1
}

# Check the signature $3 of file $2 with the public key text $1 ($4: the openssl algorithm name,
# $5: a short name for files): sets checked to "ok", or to "skipped" when this openssl can't
# check that algorithm; dies when it can and the signature doesn't match.
check_sig() {
    printf '%s\n' "$1" > "$tmp/key-$5.pem"
    checked=skipped
    command -v openssl >/dev/null 2>&1 || return 0
    can_verify "$4" "$5" || return 0
    openssl pkey -pubin -in "$tmp/key-$5.pem" -noout >/dev/null 2>&1 || return 0
    openssl pkeyutl -verify -pubin -inkey "$tmp/key-$5.pem" -rawin -in "$2" -sigfile "$3" >/dev/null 2>&1 ||
        die "the release's $4 signature does not match pooltime's release key; not installing"
    checked=ok
}

verify_signatures() {
    if ! fetch_sig SHA256SUMS.ed25519.sig "$tmp/ed25519.sig" ||
        ! fetch_sig SHA256SUMS.mldsa65.sig "$tmp/mldsa65.sig"; then
        [ "${POOLTIME_ALLOW_UNSIGNED:-}" = 1 ] ||
            die "pooltime ${version} is not signed; not installing (POOLTIME_ALLOW_UNSIGNED=1 installs it anyway)"
        say "warning: pooltime ${version} is not signed; installing it because POOLTIME_ALLOW_UNSIGNED=1"
        return 0
    fi
    check_sig "$ED25519_KEY" "$1" "$tmp/ed25519.sig" Ed25519 ed25519
    ed=$checked
    check_sig "$MLDSA65_KEY" "$1" "$tmp/mldsa65.sig" ML-DSA-65 mldsa65
    case "$ed/$checked" in
        ok/ok) say "signatures verified (Ed25519 and ML-DSA-65)" ;;
        ok/*) say "Ed25519 signature verified; ML-DSA-65 skipped (this openssl can't check it: it needs OpenSSL 3.5+; pooltime checks both on update)" ;;
        */ok) say "ML-DSA-65 signature verified; Ed25519 skipped (this openssl can't check it)" ;;
        *) say "signatures skipped (no openssl here can check them; pooltime checks them on every update): checksum only, over HTTPS" ;;
    esac
}

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print $1}'
    else
        die "'sha256sum' or 'shasum' is required to verify the download"
    fi
}

main() {
    need uname
    need tar
    need mktemp

    target=$(detect_target)

    tmp=$(mktemp -d 2>/dev/null || mktemp -d -t pooltime)
    trap 'rm -rf "$tmp"' EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM

    if [ -n "${POOLTIME_VERSION:-}" ]; then
        version="${POOLTIME_VERSION#v}"
    else
        version=$(latest_version)
    fi

    asset="pooltime-${version}-${target}.tar.gz"
    url="${RELEASE_BASE}/v${version}/${asset}"

    say "downloading pooltime ${version} for ${target}"
    download "$url" "$tmp/$asset" || die "download failed: $url"
    base="${RELEASE_BASE}/v${version}"
    download "${base}/SHA256SUMS" "$tmp/SHA256SUMS" || die "download failed: ${base}/SHA256SUMS"
    verify_signatures "$tmp/SHA256SUMS"

    expected=$(awk -v a="$asset" '$2 == a || $2 == "*" a {print $1; exit}' "$tmp/SHA256SUMS")
    [ -n "$expected" ] || die "SHA256SUMS of ${version} does not list ${asset}; not installing"
    printf '%s\n' "$expected" | grep -Eq '^[0-9a-f]{64}$' ||
        die "malformed checksum for ${asset}: expected a 64-character lowercase hex sha256"
    actual=$(sha256_of "$tmp/$asset")
    if [ "$expected" != "$actual" ]; then
        die "checksum mismatch for ${asset} (expected ${expected}, got ${actual}); not installing"
    fi
    say "checksum verified"

    mkdir "$tmp/unpack"
    tar -xzf "$tmp/$asset" -C "$tmp/unpack" pooltime 2>/dev/null || die "${asset} does not contain a pooltime binary"
    [ -f "$tmp/unpack/pooltime" ] && [ ! -L "$tmp/unpack/pooltime" ] || die "${asset} does not contain a pooltime binary"

    mkdir -p "$INSTALL_DIR"
    # Copy then rename so a running pooltime is never overwritten in place.
    cp "$tmp/unpack/pooltime" "$INSTALL_DIR/.pooltime.tmp.$$"
    chmod 755 "$INSTALL_DIR/.pooltime.tmp.$$"
    mv -f "$INSTALL_DIR/.pooltime.tmp.$$" "$INSTALL_DIR/pooltime"
    say "installed $("$INSTALL_DIR/pooltime" --version) to $INSTALL_DIR/pooltime"

    case ":${PATH}:" in
        *":${INSTALL_DIR}:"*) ;;
        *)
            say "warning: $INSTALL_DIR is not on your PATH; add it, e.g."
            say "  export PATH=\"$INSTALL_DIR:\$PATH\""
            ;;
    esac

    say "next: run 'pooltime setup'"
}

main "$@"
