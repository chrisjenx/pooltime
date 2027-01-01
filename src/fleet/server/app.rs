//! The phone app that belongs to this server's release, for the phones joined to it: fetched from
//! the release the first time a phone asks, checked against the release's signed `SHA256SUMS`
//! ([`crate::release`]), kept in the fleet dir and handed out in parts. The phone checks once more
//! that it is signed as the app it runs, and so does Android.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use serde::Serialize;

use crate::release::{self, Fetch, ReleaseKeys};
use crate::version::Version;

/// After a failed download, a phone's question starts another one no sooner than this.
const RETRY: Duration = Duration::from_secs(10 * 60);
/// The most one request gets of the app.
pub const MAX_PART: u64 = 4 << 20;

/// Where the app comes from and where it is kept.
#[derive(Clone)]
pub struct AppSource {
    pub dir: PathBuf,
    /// This server's release: a phone is only ever given the app of the same one.
    pub version: Version,
    /// As [`release::release_base`].
    pub base: String,
    pub keys: Arc<ReleaseKeys>,
    pub fetch: Arc<dyn Fetch>,
    /// The SHA-256 of the certificate the app is signed with.
    pub signer: String,
}

impl std::fmt::Debug for AppSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AppSource({})", self.version)
    }
}

impl AppSource {
    /// The app of the release this binary is, kept in `dir`.
    pub fn official(dir: PathBuf) -> anyhow::Result<AppSource> {
        Ok(AppSource {
            dir,
            version: Version::parse(env!("CARGO_PKG_VERSION")).context("own version")?,
            base: release::release_base(),
            keys: Arc::new(ReleaseKeys::official()),
            fetch: Arc::new(release::HttpFetch::new()?),
            signer: release::app_signer(),
        })
    }
}

/// The app a phone can have.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AppRelease {
    pub version: String,
    /// Android's number for the version, as `apps/mobile/androidApp/build.gradle.kts` makes it.
    pub code: u64,
    pub size: u64,
    /// Its certificate's SHA-256, so that an app with another key (one built on somebody's machine)
    /// offers no update that couldn't be installed over it.
    pub signer: String,
}

/// What a phone hears when it asks.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct AppAnswer {
    pub app: Option<AppRelease>,
    /// It is being fetched: worth asking again shortly.
    pub preparing: bool,
}

enum State {
    /// Not asked for yet, or a try that failed then.
    Idle(Option<Instant>),
    Fetching,
    Ready(AppRelease),
    /// This release has none.
    Without,
}

pub struct AppFiles {
    source: Option<AppSource>,
    state: Mutex<State>,
}

impl AppFiles {
    pub fn new(source: Option<AppSource>) -> AppFiles {
        AppFiles {
            source,
            state: Mutex::new(State::Idle(None)),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The app for a phone, if it is here; the first question has it fetched, in the background.
    pub fn answer(self: &Arc<Self>) -> AppAnswer {
        let Some(source) = &self.source else {
            return AppAnswer::default();
        };
        let mut state = self.state();
        match &*state {
            State::Ready(app) => {
                return AppAnswer {
                    app: Some(app.clone()),
                    preparing: false,
                }
            }
            State::Without => return AppAnswer::default(),
            State::Idle(Some(failed)) if failed.elapsed() < RETRY => return AppAnswer::default(),
            State::Fetching => {}
            State::Idle(_) => {
                *state = State::Fetching;
                let (me, source) = (self.clone(), source.clone());
                tokio::spawn(async move {
                    // In a task of its own, so that a panic there doesn't leave "being fetched".
                    let got = tokio::spawn(async move { obtain(&source).await }).await;
                    *me.state() = match got {
                        Ok(Ok(Some(app))) => State::Ready(app),
                        Ok(Ok(None)) => State::Without,
                        Ok(Err(e)) => {
                            tracing::warn!("the phone app of this release: {e:#}");
                            State::Idle(Some(Instant::now()))
                        }
                        Err(_) => State::Idle(Some(Instant::now())),
                    };
                });
            }
        }
        AppAnswer {
            app: None,
            preparing: true,
        }
    }

    /// At most `len` bytes of the app of `version` from `offset`, and its whole size. `None`: this
    /// server has another one, or none.
    pub fn part(
        &self,
        version: &str,
        offset: u64,
        len: u64,
    ) -> anyhow::Result<Option<(Vec<u8>, u64)>> {
        let size = match &*self.state() {
            State::Ready(app) if app.version == version => app.size,
            _ => return Ok(None),
        };
        let Some(source) = &self.source else {
            return Ok(None);
        };
        let mut file = std::fs::File::open(path_of(source))?;
        anyhow::ensure!(file.metadata()?.len() == size, "the kept app changed");
        file.seek(SeekFrom::Start(offset.min(size)))?;
        let mut out = Vec::new();
        file.take(len.min(MAX_PART)).read_to_end(&mut out)?;
        Ok(Some((out, size)))
    }

    /// The kept file is gone or not what it was: the next question fetches it anew.
    pub fn forget(&self) {
        *self.state() = State::Idle(None);
    }
}

fn path_of(source: &AppSource) -> PathBuf {
    source.dir.join(release::app_asset_name(&source.version))
}

/// The checked app of `source`'s release, on disk. `Ok(None)`: the release has none.
async fn obtain(source: &AppSource) -> anyhow::Result<Option<AppRelease>> {
    if release::unsigned_release(&source.version).is_some() {
        return Ok(None);
    }
    let asset = release::app_asset_name(&source.version);
    let sums =
        release::signed_sums(&*source.fetch, &source.base, &source.keys, &source.version).await?;
    let Some(want) = release::listed_sum(&sums, &asset) else {
        return Ok(None);
    };
    let path = path_of(source);
    // From before a restart: as good as a new download when the signed list says the same of it.
    let kept = std::fs::read(&path)
        .ok()
        .filter(|b| release::sha256_hex(b) == want);
    let size = match kept {
        Some(b) => b.len(),
        None => {
            let bytes = release::download_listed(
                &*source.fetch,
                &source.base,
                &source.version,
                &asset,
                &want,
            )
            .await?;
            crate::fsutil::create_private_dir(&source.dir)?;
            crate::fsutil::atomic_write_relaxed(&path, &bytes, 0o600)
                .with_context(|| format!("saving {asset}"))?;
            bytes.len()
        }
    };
    clear_others(&source.dir, &asset);
    Ok(Some(AppRelease {
        version: source.version.to_string(),
        code: source.version.android_code(),
        size: size as u64,
        signer: source.signer.clone(),
    }))
}

/// Remove the apps of other releases.
fn clear_others(dir: &Path, keep: &str) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name != keep && name.starts_with("pooltime-") && name.ends_with("-android.apk") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::release::tests::{signer, FakeFetch};

    const APK: &[u8] = b"an app, signed elsewhere";

    /// A release `B/v1.90.0` whose signed list says `listed` of the app (`None`: names no app).
    fn source(dir: &Path, listed: Option<&str>) -> AppSource {
        let mut f = FakeFetch::default();
        let asset = "pooltime-1.90.0-android.apk";
        let mut sums = format!("{}  pooltime-1.90.0-t.tar.gz\n", "0".repeat(64));
        if let Some(sum) = listed {
            sums += &format!("{sum}  {asset}\n");
        }
        f.bodies
            .insert("B/v1.90.0/SHA256SUMS".into(), sums.into_bytes());
        f.bodies.insert(format!("B/v1.90.0/{asset}"), APK.to_vec());
        signer().sign_release(&mut f, "1.90.0");
        AppSource {
            dir: dir.join("app"),
            version: Version::parse("1.90.0").unwrap(),
            base: "B".into(),
            keys: Arc::new(signer().keys()),
            fetch: Arc::new(f),
            signer: "ab".repeat(32),
        }
    }

    async fn settled(app: &Arc<AppFiles>) -> AppAnswer {
        loop {
            let a = app.answer();
            if !a.preparing {
                return a;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn the_first_question_fetches_the_app_and_it_comes_in_parts() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("app")).unwrap();
        let old = d.path().join("app/pooltime-1.89.0-android.apk");
        std::fs::write(&old, "old").unwrap();
        let app = Arc::new(AppFiles::new(Some(source(
            d.path(),
            Some(&release::sha256_hex(APK)),
        ))));
        assert_eq!(app.part("1.90.0", 0, 9).unwrap(), None, "nothing asked yet");
        assert!(app.answer().preparing);
        let got = settled(&app).await.app.unwrap();
        assert_eq!(
            (got.version.as_str(), got.code, got.size),
            ("1.90.0", 1_090_000, APK.len() as u64)
        );
        assert!(!old.exists(), "another release's app goes");
        let (a, size) = app.part("1.90.0", 0, 6).unwrap().unwrap();
        let (b, _) = app.part("1.90.0", 6, 1_000).unwrap().unwrap();
        assert_eq!(([a, b].concat(), size), (APK.to_vec(), APK.len() as u64));
        assert_eq!(app.part("1.90.0", 9_999, 9).unwrap().unwrap().0, b"");
        assert_eq!(app.part("1.89.0", 0, 9).unwrap(), None, "another version");
        // Cut short on the disk: an error, never a shorter app.
        std::fs::write(d.path().join("app/pooltime-1.90.0-android.apk"), "an").unwrap();
        assert!(app.part("1.90.0", 0, 9).is_err());
    }

    #[tokio::test]
    async fn a_kept_app_is_used_again_only_when_the_signed_list_still_says_so() {
        let d = tempfile::tempdir().unwrap();
        let sum = release::sha256_hex(APK);
        let path = d.path().join("app/pooltime-1.90.0-android.apk");
        obtain(&source(d.path(), Some(&sum)))
            .await
            .unwrap()
            .unwrap();
        // The release's own file is gone: the kept one serves.
        let mut s = source(d.path(), Some(&sum));
        let mut f = FakeFetch::default();
        f.bodies.insert(
            "B/v1.90.0/SHA256SUMS".into(),
            format!("{sum}  pooltime-1.90.0-android.apk\n").into_bytes(),
        );
        signer().sign_release(&mut f, "1.90.0");
        s.fetch = Arc::new(f);
        obtain(&s).await.unwrap().unwrap();
        // Changed on the disk: not handed out, and fetched anew when it can be.
        std::fs::write(&path, "something else").unwrap();
        assert!(obtain(&s).await.is_err());
        obtain(&source(d.path(), Some(&sum)))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), APK);
    }

    #[tokio::test]
    async fn what_the_signed_list_does_not_vouch_for_is_never_offered() {
        let d = tempfile::tempdir().unwrap();
        // A release from before there was an app.
        let app = Arc::new(AppFiles::new(Some(source(d.path(), None))));
        assert_eq!(settled(&app).await, AppAnswer::default());
        // Another file than the list says.
        let app = Arc::new(AppFiles::new(Some(source(d.path(), Some(&"f".repeat(64))))));
        assert_eq!(settled(&app).await, AppAnswer::default());
        // A list signed by someone else.
        let mut s = source(d.path(), Some(&release::sha256_hex(APK)));
        s.keys = Arc::new(ReleaseKeys::official());
        let app = Arc::new(AppFiles::new(Some(s)));
        assert_eq!(settled(&app).await, AppAnswer::default());
        assert!(!d.path().join("app").exists(), "nothing was kept");
        // No source: no question to anyone.
        assert_eq!(Arc::new(AppFiles::new(None)).answer(), AppAnswer::default());
    }
}
