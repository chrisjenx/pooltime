//! Installing a pooltime release from its GitHub assets, without the install script: the
//! tarball for this platform (`pooltime-X.Y.Z-<target>.tar.gz`), checked against the release's
//! `SHA256SUMS`, unpacked, run once (`--version` must name the release) and only then renamed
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
/// The kept binary an update replaced.
pub const PREVIOUS: &str = "pooltime.previous";
/// An asset is at most this big (a release tarball is about 15 MB).
const MAX_ASSET: usize = 200 << 20;

/// The release target this binary was built for, as asset names spell it.
pub fn this_target() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        ("macos", "x86_64") => Some("x86_64-apple-darwin"),
        ("linux", "aarch64") => Some("aarch64-unknown-linux-musl"),
        ("linux", "x86_64") => Some("x86_64-unknown-linux-musl"),
        _ => None,
    }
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
                // A slow link still gets a 15 MB tarball through.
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

/// The release tarball of `version` for `target`, checked against the release's `SHA256SUMS`.
/// A tarball whose sum differs, or that the list doesn't name, is refused.
pub async fn download_verified(
    fetch: &dyn Fetch,
    base: &str,
    version: &Version,
    target: &str,
) -> anyhow::Result<Vec<u8>> {
    let asset = asset_name(version, target);
    let sums = fetch
        .get(&format!("{base}/v{version}/{SUMS}"))
        .await
        .with_context(|| format!("downloading {SUMS} of {version}"))?;
    let sums = String::from_utf8_lossy(&sums);
    let want = listed_sum(&sums, &asset)
        .ok_or_else(|| anyhow!("{SUMS} of {version} does not list {asset}; not installing"))?;
    let tarball = fetch
        .get(&format!("{base}/v{version}/{asset}"))
        .await
        .with_context(|| format!("downloading {asset}"))?;
    let got = sha256_hex(&tarball);
    if got != want {
        bail!("checksum mismatch for {asset} (expected {want}, got {got}); not installing");
    }
    Ok(tarball)
}

/// What `pooltime --version` says a binary is ([`probe_version`] runs it).
pub type Probe<'a> = &'a (dyn Fn(&Path) -> Option<Version> + Sync);

/// Run `bin --version` ("pooltime 1.2.3").
pub fn probe_version(bin: &Path) -> Option<Version> {
    let out = std::process::Command::new(bin)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .nth(1)
        .and_then(Version::parse)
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
    dir: &Path,
    version: &Version,
    probe: Probe<'_>,
) -> anyhow::Result<Installed> {
    let target = this_target().ok_or_else(|| anyhow!("no release builds for this platform"))?;
    let tarball = download_verified(fetch, base, version, target).await?;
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
        f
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
        let e = download_verified(&f, "B", &v("1.2.3"), "t")
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("checksum mismatch"), "{e:#}");

        // A list that doesn't name the asset is refused too.
        let mut f = release("1.2.3", &tarball, None);
        f.bodies
            .insert("B/v1.2.3/SHA256SUMS".into(), b"nothing here\n".to_vec());
        let e = download_verified(&f, "B", &v("1.2.3"), "t")
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("does not list"), "{e:#}");

        let f = release("1.2.3", &tarball, None);
        assert_eq!(
            download_verified(&f, "B", &v("1.2.3"), "t").await.unwrap(),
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
        let done = install_release(&f, "B", dir.path(), &v("1.2.3"), &probe_version)
            .await
            .unwrap();
        assert_eq!(done.previous, None);
        assert_eq!(probe_version(&done.bin), Some(v("1.2.3")));
    }
}
