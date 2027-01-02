//! Installing a pooltime release from its GitHub assets, without the install script: the
//! tarball for this platform (`pooltime-X.Y.Z-<target>.tar.gz`), checked against the release's
//! `SHA256SUMS`, whose signatures must check against the release keys built into this binary
//! ([`ReleaseKeys`]), unpacked, run once (`--version` must name the release) and only then renamed
//! over the installed binary. The binary it replaces is kept beside it as `pooltime.previous`,
//! so an update that turns out bad can be undone ([`rollback`]).
//!
//! Used by fleet agents following their server's version and by `pooltime server self-update`.
//! Every download goes through [`Fetch`], so tests need no network.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use async_trait::async_trait;

use crate::version::Version;

/// Where release assets are downloaded from (`{base}/v{version}/{asset}`), as in `install.sh`.
pub const RELEASE_BASE: &str = "https://github.com/chrisjenx/pooltime/releases/download";
/// The checksum list every release carries.
pub const SUMS: &str = "SHA256SUMS";
/// The release's Ed25519 signature of [`SUMS`] (raw, 64 bytes).
pub const SUMS_ED25519_SIG: &str = "SHA256SUMS.ed25519.sig";
/// The release's ML-DSA-65 (FIPS 204) signature of [`SUMS`] (raw).
pub const SUMS_MLDSA65_SIG: &str = "SHA256SUMS.mldsa65.sig";
/// The first release whose [`SUMS`] is signed. Every earlier release has no signatures, so this
/// binary can't install it: going back below this version takes `install.sh` with
/// `POOLTIME_ALLOW_UNSIGNED=1`. (Signing ships in the release after 1.27.0; it adds features,
/// so release-please makes it 1.28.0.)
pub const FIRST_SIGNED_RELEASE: &str = "1.28.0";
/// The kept binary an update replaced.
pub const PREVIOUS: &str = "pooltime.previous";
/// An asset is at most this big (a release tarball is about 30 MB).
const MAX_ASSET: usize = 200 << 20;
/// Held by whatever replaces the binary in a directory ([`try_lock`]).
pub const LOCK_FILE: &str = ".pooltime.update.lock";
/// `pooltime --version` answers within this, or the binary counts as not running.
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// The update lock for the binary in `dir` (`dir/.pooltime.update.lock`, or in `fallback` when
/// `dir` can't hold it): taken around an install, the service moves after it and a rollback, so
/// two updaters (an agent and `server self-update`, the timer and a manual run) never interleave
/// and the second can't overwrite `pooltime.previous` with the first one's new binary.
/// `Ok(None)`: another updater holds it now.
pub fn try_lock(dir: &Path, fallback: &Path) -> anyhow::Result<Option<crate::fsutil::FileLock>> {
    match crate::fsutil::FileLock::try_acquire(&dir.join(LOCK_FILE)) {
        Ok(l) => Ok(l),
        Err(_) => {
            crate::fsutil::create_private_dir(fallback)
                .with_context(|| format!("creating {}", fallback.display()))?;
            crate::fsutil::FileLock::try_acquire(&fallback.join(LOCK_FILE))
                .with_context(|| format!("locking {}", fallback.join(LOCK_FILE).display()))
        }
    }
}

/// The release target this binary was built for, as asset names spell it. `None` where releases
/// have no build, Intel Macs included (releases are built for Apple silicon only).
pub fn this_target() -> Option<&'static str> {
    target_for(std::env::consts::OS, std::env::consts::ARCH)
}

fn target_for(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        ("linux", "aarch64") => Some("aarch64-unknown-linux-musl"),
        ("linux", "x86_64") => Some("x86_64-unknown-linux-musl"),
        _ => None,
    }
}

/// [`this_target`], or why there is no release to install here.
pub fn require_target() -> anyhow::Result<&'static str> {
    require_target_for(std::env::consts::OS, std::env::consts::ARCH)
}

fn require_target_for(os: &str, arch: &str) -> anyhow::Result<&'static str> {
    target_for(os, arch).ok_or_else(|| match (os, arch) {
        ("macos", "x86_64") => anyhow!(
            "Intel Macs aren't supported: releases are built for Apple silicon only. Build from \
             source with: {}",
            crate::cli::update::CARGO_INSTALL
        ),
        _ => anyhow!("no release builds for this platform ({os} {arch})"),
    })
}

/// `pooltime-1.2.3-aarch64-unknown-linux-musl.tar.gz`.
pub fn asset_name(version: &Version, target: &str) -> String {
    format!("pooltime-{version}-{target}.tar.gz")
}

/// The download base: `POOLTIME_RELEASE_BASE` (as `install.sh` takes it), else GitHub.
pub fn release_base() -> String {
    std::env::var("POOLTIME_RELEASE_BASE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| RELEASE_BASE.to_owned())
        .trim_end_matches('/')
        .to_owned()
}

/// The sha256 `SHA256SUMS` lists for `asset` (lowercase hex), from `sha256sum`'s lines
/// (`<hex>  <name>`, or `<hex> *<name>` in binary mode).
pub fn listed_sum(sums: &str, asset: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hex, name) = line.trim().split_once(char::is_whitespace)?;
        let name = name.trim_start();
        let name = name.strip_prefix('*').unwrap_or(name);
        let ok = hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit());
        (ok && name == asset).then(|| hex.to_ascii_lowercase())
    })
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(bytes))
}

/// Downloads, for the release flow.
#[async_trait]
pub trait Fetch: Send + Sync {
    /// The body at `url`; an error for anything but a 2xx.
    async fn get(&self, url: &str) -> anyhow::Result<Vec<u8>>;
}

/// [`Fetch`] over HTTPS.
pub struct HttpFetch {
    client: reqwest::Client,
}

impl HttpFetch {
    pub fn new() -> anyhow::Result<HttpFetch> {
        Ok(HttpFetch {
            client: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                // A slow link still gets a 30 MB tarball through.
                .timeout(Duration::from_secs(10 * 60))
                .build()?,
        })
    }
}

#[async_trait]
impl Fetch for HttpFetch {
    async fn get(&self, url: &str) -> anyhow::Result<Vec<u8>> {
        let resp = self
            .client
            .get(url)
            .header(
                http::header::USER_AGENT,
                concat!("pooltime/", env!("CARGO_PKG_VERSION")),
            )
            .send()
            .await
            .map_err(|e| anyhow!("download failed ({})", e.without_url()))?;
        if !resp.status().is_success() {
            bail!("{url}: HTTP {}", resp.status().as_u16());
        }
        if resp.content_length().unwrap_or(0) as usize > MAX_ASSET {
            bail!("{url} is too big");
        }
        let body = resp
            .bytes()
            .await
            .map_err(|e| anyhow!("download failed ({})", e.without_url()))?;
        if body.len() > MAX_ASSET {
            bail!("{url} is too big");
        }
        Ok(body.to_vec())
    }
}

/// The public keys every release's [`SUMS`] is signed with: an Ed25519 key and an ML-DSA-65 key
/// (FIPS 204, safe against a quantum computer). A release is installed only when **both**
/// signatures check, so neither a broken classical algorithm nor a flaw in the newer
/// post-quantum one is enough to get a forged release installed. The keys are built into the
/// binary (`packaging/release-keys/`), so the download site, the network or a compromised
/// GitHub release can't change them; the private halves only sign, in the release workflow.
pub struct ReleaseKeys {
    /// `SubjectPublicKeyInfo` DER.
    ed25519: Vec<u8>,
    /// `SubjectPublicKeyInfo` DER.
    mldsa65: Vec<u8>,
}

impl ReleaseKeys {
    /// The keys pooltime's releases are signed with.
    pub fn official() -> ReleaseKeys {
        const ED25519: &str = include_str!("../packaging/release-keys/ed25519.pub.pem");
        const MLDSA65: &str = include_str!("../packaging/release-keys/mldsa65.pub.pem");
        ReleaseKeys {
            ed25519: pem_der(ED25519).expect("the built-in Ed25519 release key is PEM"),
            mldsa65: pem_der(MLDSA65).expect("the built-in ML-DSA-65 release key is PEM"),
        }
    }

    /// Keys from `SubjectPublicKeyInfo` DER (tests sign with their own).
    pub fn from_der(ed25519: Vec<u8>, mldsa65: Vec<u8>) -> ReleaseKeys {
        ReleaseKeys { ed25519, mldsa65 }
    }

    /// Whether `ed25519_sig` and `mldsa65_sig` both sign `msg` with these keys.
    pub fn verify(&self, msg: &[u8], ed25519_sig: &[u8], mldsa65_sig: &[u8]) -> anyhow::Result<()> {
        use aws_lc_rs::signature::{UnparsedPublicKey, ED25519, ML_DSA_65};
        UnparsedPublicKey::new(&ED25519, &self.ed25519)
            .verify(msg, ed25519_sig)
            .map_err(|_| anyhow!("its Ed25519 signature does not match pooltime's release key"))?;
        UnparsedPublicKey::new(&ML_DSA_65, &self.mldsa65)
            .verify(msg, mldsa65_sig)
            .map_err(|_| {
                anyhow!("its ML-DSA-65 signature does not match pooltime's release key")
            })?;
        Ok(())
    }
}

/// Why `version` can't be installed by this binary when it predates signing
/// ([`FIRST_SIGNED_RELEASE`]): it has no signatures to check.
pub fn unsigned_release(version: &Version) -> Option<String> {
    let floor = Version::parse(FIRST_SIGNED_RELEASE).expect("valid");
    (*version < floor).then(|| {
        format!(
            "{version} is older than {floor}, the first signed release: pooltime installs only \
             signed releases (install.sh with POOLTIME_ALLOW_UNSIGNED=1 can still install it)"
        )
    })
}

/// The DER of the first PEM block in `text`.
fn pem_der(text: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    let body = text.split("-----").nth(2)?;
    let b64: String = body.split_whitespace().collect();
    base64::engine::general_purpose::STANDARD.decode(b64).ok()
}

/// `pooltime-1.2.3-android.apk`: the phone app that belongs to a release.
pub fn app_asset_name(version: &Version) -> String {
    format!("pooltime-{version}-android.apk")
}

/// The SHA-256 of the certificate the phone app is signed with, as Android names a signer.
pub fn app_signer() -> String {
    const CRT: &str = include_str!("../packaging/android/app-signing.crt");
    sha256_hex(&pem_der(CRT).expect("the app's certificate is PEM"))
}

/// The `SHA256SUMS` of `version`, once both its signatures check against `keys`. A list without
/// both signatures, or whose signatures don't check, is refused.
pub async fn signed_sums(
    fetch: &dyn Fetch,
    base: &str,
    keys: &ReleaseKeys,
    version: &Version,
) -> anyhow::Result<String> {
    let sums = fetch
        .get(&format!("{base}/v{version}/{SUMS}"))
        .await
        .with_context(|| format!("downloading {SUMS} of {version}"))?;
    let mut sigs = Vec::new();
    for name in [SUMS_ED25519_SIG, SUMS_MLDSA65_SIG] {
        sigs.push(
            fetch
                .get(&format!("{base}/v{version}/{name}"))
                .await
                .with_context(|| {
                    format!("pooltime {version} has no signature ({name}); not installing")
                })?,
        );
    }
    keys.verify(&sums, &sigs[0], &sigs[1]).with_context(|| {
        format!("{SUMS} of {version} is not signed by pooltime; not installing")
    })?;
    Ok(String::from_utf8_lossy(&sums).into_owned())
}

/// `asset` of `version`, refused when its sum is not `want` (from [`signed_sums`]).
pub async fn download_listed(
    fetch: &dyn Fetch,
    base: &str,
    version: &Version,
    asset: &str,
    want: &str,
) -> anyhow::Result<Vec<u8>> {
    let bytes = fetch
        .get(&format!("{base}/v{version}/{asset}"))
        .await
        .with_context(|| format!("downloading {asset}"))?;
    let got = sha256_hex(&bytes);
    if got != want {
        bail!("checksum mismatch for {asset} (expected {want}, got {got}); not installing");
    }
    Ok(bytes)
}

/// The release tarball of `version` for `target`, checked against the release's `SHA256SUMS`
/// ([`signed_sums`]). A tarball whose sum differs or that the list doesn't name is refused.
pub async fn download_verified(
    fetch: &dyn Fetch,
    base: &str,
    keys: &ReleaseKeys,
    version: &Version,
    target: &str,
) -> anyhow::Result<Vec<u8>> {
    let asset = asset_name(version, target);
    let sums = signed_sums(fetch, base, keys, version).await?;
    let want = listed_sum(&sums, &asset)
        .ok_or_else(|| anyhow!("{SUMS} of {version} does not list {asset}; not installing"))?;
    download_listed(fetch, base, version, &asset, &want).await
}

/// What `pooltime --version` says a binary is ([`probe_version`] runs it).
pub type Probe<'a> = &'a (dyn Fn(&Path) -> Option<Version> + Sync);

/// Run `bin --version` ("pooltime 1.2.3"); a binary that hangs is killed after 20 seconds.
pub fn probe_version(bin: &Path) -> Option<Version> {
    use std::io::Read;
    let mut child = crate::util::spawn_retrying(
        std::process::Command::new(bin)
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null()),
    )
    .ok()?;
    let mut stdout = child.stdout.take()?;
    let status =
        crate::util::wait_with_deadline(&mut child, PROBE_TIMEOUT, Duration::from_millis(20))
            .ok()??;
    if !status.success() {
        return None;
    }
    let mut out = String::new();
    stdout.read_to_string(&mut out).ok()?;
    out.split_whitespace().nth(1).and_then(Version::parse)
}

/// Remove staging files an earlier, interrupted install left in `dir` (`.pooltime.tmp.*`,
/// `.pooltime.previous.*`). Called with the update lock held, so none is in use.
pub fn clean_stale(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".pooltime.tmp.") || name.starts_with(".pooltime.previous.") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// What [`install_tarball`] did.
#[derive(Debug, PartialEq, Eq)]
pub struct Installed {
    /// The binary now at `dir/pooltime`.
    pub bin: PathBuf,
    /// Where the binary it replaced was kept (none was there).
    pub previous: Option<PathBuf>,
}

/// Unpack `tarball` (a release's, already verified) and install its `pooltime` as
/// `dir/pooltime`, but only once `probe` says the new binary runs and is `version`. The old
/// binary is kept as `dir/pooltime.previous`. The swap is a rename in `dir`: a running pooltime
/// is never written over.
pub fn install_tarball(
    dir: &Path,
    tarball: &[u8],
    version: &Version,
    probe: Probe<'_>,
) -> anyhow::Result<Installed> {
    let tmp = tempfile::tempdir().context("creating a temporary directory")?;
    let archive = tmp.path().join("pooltime.tar.gz");
    std::fs::write(&archive, tarball).context("saving the download")?;
    let unpack = tmp.path().join("unpack");
    std::fs::create_dir(&unpack)?;
    let out = std::process::Command::new("tar")
        .arg("-xzf")
        .arg(&archive)
        .arg("-C")
        .arg(&unpack)
        .arg("pooltime")
        .stdin(std::process::Stdio::null())
        .output()
        .context("running tar")?;
    let new = unpack.join("pooltime");
    let meta = std::fs::symlink_metadata(&new);
    if !out.status.success() || !meta.as_ref().is_ok_and(|m| m.file_type().is_file()) {
        bail!("the release tarball has no pooltime binary");
    }
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))?;
    }
    match probe(&new) {
        Some(v) if v == *version => {}
        Some(v) => bail!("the downloaded binary says it is {v}, not {version}; not installing"),
        None => bail!("the downloaded binary does not run on this machine; not installing"),
    }
    clean_stale(dir);
    // Staged in `dir` itself, so the swap is one rename on one filesystem.
    let staged = dir.join(format!(".pooltime.tmp.{}", std::process::id()));
    std::fs::copy(&new, &staged).with_context(|| format!("writing {}", staged.display()))?;
    let bin = dir.join("pooltime");
    let previous = match keep_previous(dir, &bin) {
        Ok(p) => p,
        Err(e) => {
            let _ = std::fs::remove_file(&staged);
            return Err(e);
        }
    };
    if let Err(e) = std::fs::rename(&staged, &bin) {
        let _ = std::fs::remove_file(&staged);
        return Err(e).with_context(|| format!("replacing {}", bin.display()));
    }
    let _ = crate::fsutil::fsync_dir(dir);
    Ok(Installed { bin, previous })
}

/// Keep `bin` as `dir/pooltime.previous` (a hard link, else a copy), replacing an older one.
fn keep_previous(dir: &Path, bin: &Path) -> anyhow::Result<Option<PathBuf>> {
    if !bin.is_file() {
        return Ok(None);
    }
    let previous = dir.join(PREVIOUS);
    let staged = dir.join(format!(".pooltime.previous.{}", std::process::id()));
    let _ = std::fs::remove_file(&staged);
    if std::fs::hard_link(bin, &staged).is_err() {
        std::fs::copy(bin, &staged).with_context(|| format!("keeping {}", bin.display()))?;
    }
    std::fs::rename(&staged, &previous)
        .with_context(|| format!("keeping {}", previous.display()))?;
    Ok(Some(previous))
}

/// Put `dir/pooltime.previous` back as `dir/pooltime`. Errors when there is none.
pub fn rollback(dir: &Path) -> anyhow::Result<PathBuf> {
    let previous = dir.join(PREVIOUS);
    anyhow::ensure!(
        previous.is_file(),
        "no earlier binary kept at {}",
        previous.display()
    );
    let bin = dir.join("pooltime");
    std::fs::rename(&previous, &bin)
        .with_context(|| format!("restoring {}", previous.display()))?;
    let _ = crate::fsutil::fsync_dir(dir);
    Ok(bin)
}

/// Download `version` for this platform, check it and install it into `dir`.
pub async fn install_release(
    fetch: &dyn Fetch,
    base: &str,
    keys: &ReleaseKeys,
    dir: &Path,
    version: &Version,
    probe: Probe<'_>,
) -> anyhow::Result<Installed> {
    let target = require_target()?;
    // Already there (an earlier run installed it, then couldn't restart): installing again would
    // keep the new binary as `pooltime.previous` and lose the one to go back to.
    let bin = dir.join("pooltime");
    if probe(&bin).as_ref() == Some(version) {
        let previous = dir.join(PREVIOUS);
        return Ok(Installed {
            bin,
            previous: previous.is_file().then_some(previous),
        });
    }
    let tarball = download_verified(fetch, base, keys, version, target).await?;
    install_tarball(dir, &tarball, version, probe)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn release_targets_are_apple_silicon_and_linux_musl() {
        assert_eq!(target_for("macos", "aarch64"), Some("aarch64-apple-darwin"));
        assert_eq!(
            target_for("linux", "aarch64"),
            Some("aarch64-unknown-linux-musl")
        );
        assert_eq!(
            target_for("linux", "x86_64"),
            Some("x86_64-unknown-linux-musl")
        );
        assert_eq!(target_for("macos", "x86_64"), None);
        assert_eq!(target_for("windows", "x86_64"), None);
    }

    #[test]
    fn an_intel_mac_is_told_to_build_from_source() {
        let e = require_target_for("macos", "x86_64")
            .unwrap_err()
            .to_string();
        assert!(e.contains("Intel Macs aren't supported"), "{e}");
        assert!(e.contains("cargo install --locked --git"), "{e}");
        let e = require_target_for("windows", "x86_64")
            .unwrap_err()
            .to_string();
        assert!(e.contains("no release builds for this platform"), "{e}");
    }

    /// Serves fixed bodies by URL and records what was asked for.
    #[derive(Default)]
    pub(crate) struct FakeFetch {
        pub bodies: HashMap<String, Vec<u8>>,
        pub asked: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl Fetch for FakeFetch {
        async fn get(&self, url: &str) -> anyhow::Result<Vec<u8>> {
            self.asked.lock().unwrap().push(url.to_owned());
            self.bodies
                .get(url)
                .cloned()
                .ok_or_else(|| anyhow!("{url}: HTTP 404"))
        }
    }

    /// A release tarball holding a `pooltime` script that prints `pooltime <says>`.
    pub(crate) fn fake_tarball(says: &str) -> Vec<u8> {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("pooltime");
        std::fs::write(&bin, format!("#!/bin/sh\necho 'pooltime {says}'\n")).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let out = d.path().join("t.tar.gz");
        let st = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&out)
            .arg("-C")
            .arg(d.path())
            .arg("pooltime")
            .status()
            .unwrap();
        assert!(st.success());
        std::fs::read(out).unwrap()
    }

    /// A release signer with its own keys, standing in for the release workflow's.
    pub(crate) struct Signer {
        ed: aws_lc_rs::signature::Ed25519KeyPair,
        ml: aws_lc_rs::signature::PqdsaKeyPair,
    }

    impl Signer {
        pub(crate) fn new() -> Signer {
            use aws_lc_rs::signature::{Ed25519KeyPair, PqdsaKeyPair, ML_DSA_65_SIGNING};
            Signer {
                ed: Ed25519KeyPair::generate().unwrap(),
                ml: PqdsaKeyPair::generate(&ML_DSA_65_SIGNING).unwrap(),
            }
        }

        pub(crate) fn keys(&self) -> ReleaseKeys {
            use aws_lc_rs::encoding::AsDer;
            use aws_lc_rs::signature::KeyPair;
            ReleaseKeys::from_der(
                self.ed.public_key().as_der().unwrap().as_ref().to_vec(),
                self.ml.public_key().as_der().unwrap().as_ref().to_vec(),
            )
        }

        /// `(Ed25519, ML-DSA-65)` signatures of `msg`.
        pub(crate) fn sign(&self, msg: &[u8]) -> (Vec<u8>, Vec<u8>) {
            let mut ml = vec![0u8; 8192];
            let n = self.ml.sign(msg, &mut ml).unwrap();
            ml.truncate(n);
            (self.ed.sign(msg).as_ref().to_vec(), ml)
        }

        /// Sign the `SHA256SUMS` `f` serves for `version` under base `B`.
        pub(crate) fn sign_release(&self, f: &mut FakeFetch, version: &str) {
            let (ed, ml) = self.sign(&f.bodies[&format!("B/v{version}/{SUMS}")]);
            f.bodies
                .insert(format!("B/v{version}/{SUMS_ED25519_SIG}"), ed);
            f.bodies
                .insert(format!("B/v{version}/{SUMS_MLDSA65_SIG}"), ml);
        }
    }

    /// One signer for every test here (generating ML-DSA keys isn't free).
    pub(crate) fn signer() -> &'static Signer {
        static S: std::sync::OnceLock<Signer> = std::sync::OnceLock::new();
        S.get_or_init(Signer::new)
    }

    fn release(version: &str, tarball: &[u8], listed: Option<&str>) -> FakeFetch {
        let asset = asset_name(&v(version), "t");
        let sum = listed.map_or_else(|| sha256_hex(tarball), str::to_owned);
        let mut f = FakeFetch::default();
        f.bodies.insert(
            format!("B/v{version}/SHA256SUMS"),
            format!("{}  other.tar.gz\n{sum}  {asset}\n", "0".repeat(64)).into_bytes(),
        );
        f.bodies
            .insert(format!("B/v{version}/{asset}"), tarball.to_vec());
        signer().sign_release(&mut f, version);
        f
    }

    #[test]
    fn the_built_in_release_keys_load_and_refuse_what_they_did_not_sign() {
        let keys = ReleaseKeys::official();
        // SubjectPublicKeyInfo: 12 + 32 bytes for Ed25519, 22 + 1952 for ML-DSA-65.
        assert_eq!(keys.ed25519.len(), 44);
        assert_eq!(keys.mldsa65.len(), 1974);
        let (ed, ml) = signer().sign(b"SUMS");
        assert!(keys.verify(b"SUMS", &ed, &ml).is_err());
    }

    #[test]
    fn releases_from_before_signing_are_named_as_such() {
        let e = unsigned_release(&v("1.27.0")).unwrap();
        assert!(
            e.contains("older than 1.28.0, the first signed release"),
            "{e}"
        );
        assert!(unsigned_release(&v("1.20.0")).is_some());
        assert_eq!(unsigned_release(&v(FIRST_SIGNED_RELEASE)), None);
        assert_eq!(unsigned_release(&v("1.28.1")), None);
        assert_eq!(unsigned_release(&v("2.0.0")), None);
    }

    #[test]
    fn install_sh_carries_the_same_release_keys() {
        let script = include_str!("../install.sh");
        for key in [
            include_str!("../packaging/release-keys/ed25519.pub.pem"),
            include_str!("../packaging/release-keys/mldsa65.pub.pem"),
        ] {
            assert!(script.contains(key.trim()), "install.sh lacks {key}");
        }
    }

    #[tokio::test]
    async fn a_release_whose_signatures_do_not_check_is_refused() {
        let tarball = fake_tarball("1.2.3");
        let keys = signer().keys();
        let refused = |f: FakeFetch| {
            let keys = &keys;
            async move {
                format!(
                    "{:#}",
                    download_verified(&f, "B", keys, &v("1.2.3"), "t")
                        .await
                        .unwrap_err()
                )
            }
        };

        // No signatures at all (a release from before signing, or stripped).
        let mut f = release("1.2.3", &tarball, None);
        f.bodies.remove(&format!("B/v1.2.3/{SUMS_MLDSA65_SIG}"));
        let e = refused(f).await;
        assert!(e.contains("has no signature"), "{e}");

        // The list changed after signing (a tarball swapped along with its sum).
        let mut f = release("1.2.3", &tarball, None);
        let sums = f.bodies.get_mut("B/v1.2.3/SHA256SUMS").unwrap();
        sums[0] = b'1';
        let e = refused(f).await;
        assert!(e.contains("not signed by pooltime"), "{e}");

        // Signed by someone else's keys.
        let mut f = release("1.2.3", &tarball, None);
        Signer::new().sign_release(&mut f, "1.2.3");
        let e = refused(f).await;
        assert!(e.contains("Ed25519 signature does not match"), "{e}");

        // One good signature isn't enough: both algorithms must check.
        let mut f = release("1.2.3", &tarball, None);
        let other = Signer::new();
        let (_, ml) = other.sign(&f.bodies["B/v1.2.3/SHA256SUMS"]);
        f.bodies.insert(format!("B/v1.2.3/{SUMS_MLDSA65_SIG}"), ml);
        let e = refused(f).await;
        assert!(e.contains("ML-DSA-65 signature does not match"), "{e}");
    }

    #[test]
    fn sums_lists_name_the_asset_exactly() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        let sums = format!("{a}  pooltime-1.0.0-x.tar.gz\n{b} *pooltime-1.0.0-y.tar.gz\n");
        assert_eq!(listed_sum(&sums, "pooltime-1.0.0-x.tar.gz"), Some(a));
        assert_eq!(
            listed_sum(&sums, "pooltime-1.0.0-y.tar.gz"),
            Some("b".repeat(64))
        );
        assert_eq!(listed_sum(&sums, "pooltime-1.0.0"), None);
        assert_eq!(
            listed_sum("xyz  pooltime-1.0.0-x.tar.gz", "pooltime-1.0.0-x.tar.gz"),
            None
        );
    }

    #[tokio::test]
    async fn a_tarball_whose_checksum_differs_is_refused() {
        let tarball = fake_tarball("1.2.3");
        let f = release("1.2.3", &tarball, Some(&"f".repeat(64)));
        let e = download_verified(&f, "B", &signer().keys(), &v("1.2.3"), "t")
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("checksum mismatch"), "{e:#}");

        // A list that doesn't name the asset is refused too.
        let mut f = release("1.2.3", &tarball, None);
        f.bodies
            .insert("B/v1.2.3/SHA256SUMS".into(), b"nothing here\n".to_vec());
        signer().sign_release(&mut f, "1.2.3");
        let e = download_verified(&f, "B", &signer().keys(), &v("1.2.3"), "t")
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("does not list"), "{e:#}");

        let f = release("1.2.3", &tarball, None);
        assert_eq!(
            download_verified(&f, "B", &signer().keys(), &v("1.2.3"), "t")
                .await
                .unwrap(),
            tarball
        );
    }

    #[test]
    fn install_checks_the_new_binary_runs_and_keeps_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("pooltime");
        std::fs::write(&bin, "old").unwrap();

        // It says another version: nothing changes.
        let e = install_tarball(
            dir.path(),
            &fake_tarball("9.9.9"),
            &v("1.2.3"),
            &probe_version,
        )
        .unwrap_err();
        assert!(e.to_string().contains("not 1.2.3"), "{e}");
        assert_eq!(std::fs::read(&bin).unwrap(), b"old");
        assert!(!dir.path().join(PREVIOUS).exists());

        // It doesn't run: nothing changes.
        let e = install_tarball(dir.path(), &fake_tarball("1.2.3"), &v("1.2.3"), &|_| None)
            .unwrap_err();
        assert!(e.to_string().contains("does not run"), "{e}");
        assert_eq!(std::fs::read(&bin).unwrap(), b"old");

        let done = install_tarball(
            dir.path(),
            &fake_tarball("1.2.3"),
            &v("1.2.3"),
            &probe_version,
        )
        .unwrap();
        assert_eq!(done.bin, bin);
        assert_eq!(probe_version(&bin), Some(v("1.2.3")));
        assert_eq!(std::fs::read(dir.path().join(PREVIOUS)).unwrap(), b"old");
        // No staging files left behind.
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");

        rollback(dir.path()).unwrap();
        assert_eq!(std::fs::read(&bin).unwrap(), b"old");
        assert!(rollback(dir.path()).is_err());
    }

    #[tokio::test]
    async fn install_release_downloads_this_platforms_asset() {
        let Some(target) = this_target() else { return };
        let dir = tempfile::tempdir().unwrap();
        let tarball = fake_tarball("1.2.3");
        let asset = asset_name(&v("1.2.3"), target);
        let mut f = FakeFetch::default();
        f.bodies.insert(
            "B/v1.2.3/SHA256SUMS".into(),
            format!("{}  {asset}\n", sha256_hex(&tarball)).into_bytes(),
        );
        f.bodies.insert(format!("B/v1.2.3/{asset}"), tarball);
        signer().sign_release(&mut f, "1.2.3");
        let done = install_release(
            &f,
            "B",
            &signer().keys(),
            dir.path(),
            &v("1.2.3"),
            &probe_version,
        )
        .await
        .unwrap();
        assert_eq!(done.previous, None);
        assert_eq!(probe_version(&done.bin), Some(v("1.2.3")));

        // A second run for the same version downloads nothing and keeps `pooltime.previous`.
        std::fs::write(dir.path().join(PREVIOUS), "older").unwrap();
        let asked = f.asked.lock().unwrap().len();
        let again = install_release(
            &f,
            "B",
            &signer().keys(),
            dir.path(),
            &v("1.2.3"),
            &probe_version,
        )
        .await
        .unwrap();
        assert_eq!(f.asked.lock().unwrap().len(), asked);
        assert_eq!(again.previous, Some(dir.path().join(PREVIOUS)));
        assert_eq!(std::fs::read(dir.path().join(PREVIOUS)).unwrap(), b"older");
    }

    #[test]
    fn concurrent_updaters_take_turns_and_the_second_does_not_go_ahead() {
        let dir = tempfile::tempdir().unwrap();
        let fallback = tempfile::tempdir().unwrap();
        let first = try_lock(dir.path(), fallback.path()).unwrap();
        assert!(first.is_some());
        // Another updater, on another thread (its own open file), finds it taken.
        let d = dir.path().to_path_buf();
        let fb = fallback.path().to_path_buf();
        let second = std::thread::spawn(move || try_lock(&d, &fb).unwrap().is_some())
            .join()
            .unwrap();
        assert!(!second);
        drop(first);
        let again = try_lock(dir.path(), fallback.path()).unwrap();
        assert!(again.is_some());

        // A directory it can't write: the fallback holds the lock instead.
        let missing = dir.path().join("no-such-dir");
        let held = try_lock(&missing, fallback.path()).unwrap();
        assert!(held.is_some());
        assert!(fallback.path().join(LOCK_FILE).exists());
        assert!(try_lock(&missing, fallback.path()).unwrap().is_none());
    }

    #[test]
    fn staging_files_from_a_crashed_install_are_cleaned_first() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".pooltime.tmp.12345"), "half").unwrap();
        std::fs::write(dir.path().join(".pooltime.previous.12345"), "half").unwrap();
        std::fs::write(dir.path().join("pooltime"), "old").unwrap();
        install_tarball(
            dir.path(),
            &fake_tarball("1.2.3"),
            &v("1.2.3"),
            &probe_version,
        )
        .unwrap();
        let mut names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["pooltime", "pooltime.previous"]);
    }

    #[test]
    fn a_binary_that_hangs_counts_as_not_running() {
        // Only the timeout path's plumbing: a binary that exits non-zero.
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("pooltime");
        std::fs::write(&bin, "#!/bin/sh\nexit 3\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(probe_version(&bin), None);
        assert_eq!(probe_version(&d.path().join("missing")), None);
    }
}
