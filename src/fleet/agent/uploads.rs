//! Files a view uploaded for a session, fetched from the fleet server into the session's folder:
//! `<folder>/.pooltime-uploads/<name>`. A file is written under a hidden temporary name and only
//! given its own once its size and SHA-256 check out, so a session never sees half a file. In a
//! git checkout the folder is listed in the repo's local `.git/info/exclude` (never committed);
//! files older than [`KEEP`] are deleted whenever another arrives.
//!
//! Files fetched from another machine (`fleet_fetch`) arrive the same way into
//! `<folder>/.pooltime-fetched/` ([`Incoming::begin_in`]), excluded from git too but kept. The
//! file is never written through a link: the folder must be a plain one, and the name is taken
//! with a hard link that fails on anything there, a planted symlink included.

use std::fs::File;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{bail, Context};
use sha2::{Digest, Sha256};

/// The folder uploads go to, inside the session's folder.
pub const DIR: &str = ".pooltime-uploads";

/// Uploads older than this are deleted when the next one arrives.
pub const KEEP: Duration = Duration::from_secs(7 * 24 * 3600);

/// The line [`exclude`] adds to a repo's `info/exclude` for [`DIR`].
#[cfg(test)]
const EXCLUDE_LINE: &str = ".pooltime-uploads/";

/// Temporary files start with this (hidden, and never a sanitized name, which has no leading dot).
const TEMP_PREFIX: &str = ".incoming-";

/// Longest name kept, in bytes.
const MAX_NAME: usize = 200;

/// `name` as a plain file name: its last path component only, no control characters, no leading
/// dots (so never `..` or a hidden file), at most [`MAX_NAME`] bytes; empty when nothing is left.
pub fn plain_name(name: &str) -> String {
    let base = name
        .rsplit(['/', '\\'])
        .find(|s| !s.trim().is_empty())
        .unwrap_or("");
    let clean: String = base.chars().filter(|c| !c.is_control()).collect();
    let clean = clean.trim().trim_start_matches('.').trim();
    let mut out = String::new();
    for c in clean.chars() {
        if out.len() + c.len_utf8() > MAX_NAME {
            break;
        }
        out.push(c);
    }
    out.trim_end().to_owned()
}

/// [`plain_name`], or `upload` when nothing is left.
pub fn sanitize(name: &str) -> String {
    let out = plain_name(name);
    if out.is_empty() {
        "upload".into()
    } else {
        out
    }
}

/// `name`, then `stem (2).ext`, `stem (3).ext`, … for when it is taken.
fn candidates(name: &str) -> impl Iterator<Item = String> + '_ {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    std::iter::once(name.to_owned()).chain((2..).map(move |n| format!("{stem} ({n}){ext}")))
}

/// In a git checkout, list `folder/<sub>` (a folder name such as [`DIR`]) in the repo's
/// `info/exclude` as `<sub>/` unless it is there already. Whether it was added. Not a checkout:
/// nothing to do.
pub fn exclude(folder: &Path, sub: &str) -> anyhow::Result<bool> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(["rev-parse", "--git-path", "info/exclude"])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    let Ok(out) = out else { return Ok(false) };
    if !out.status.success() {
        return Ok(false);
    }
    let rel = String::from_utf8_lossy(&out.stdout)
        .trim_end_matches(['\n', '\r'])
        .to_owned();
    if rel.is_empty() {
        return Ok(false);
    }
    let path = folder.join(rel);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    let line = format!("{sub}/");
    let rooted = format!("/{sub}/");
    if text.lines().any(|l| {
        let l = l.trim();
        l == line || l == sub || l == rooted
    }) {
        return Ok(false);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    let sep = if text.is_empty() || text.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let what = if sub == DIR {
        "Files uploaded from the pooltime app"
    } else {
        "Files pooltime fetched from other fleet machines"
    };
    write!(f, "{sep}# {what} (local only)\n{line}\n")
        .with_context(|| format!("write {}", path.display()))?;
    Ok(true)
}

/// Delete the files in `dir` last changed more than `keep` before `now` (temporary ones too).
/// How many went.
pub fn sweep(dir: &Path, now: SystemTime, keep: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut gone = 0;
    for e in entries.flatten() {
        let Ok(meta) = e.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let old = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age > keep);
        if old && std::fs::remove_file(e.path()).is_ok() {
            gone += 1;
        }
    }
    gone
}

/// A file arriving in a session's folder: written to a hidden temporary file, hashed as it comes,
/// named only by [`Incoming::finish`]. Dropped unfinished, the temporary file goes.
pub struct Incoming {
    dir: PathBuf,
    /// `dir`'s name in the session's folder.
    sub: String,
    temp: PathBuf,
    file: Option<File>,
    hasher: Sha256,
    written: u64,
    size: u64,
}

impl Incoming {
    /// Get `folder/.pooltime-uploads` ready for a file of `size` bytes: made if missing, old
    /// uploads deleted, excluded from git.
    pub fn begin(folder: &Path, size: u64, now: SystemTime) -> anyhow::Result<Incoming> {
        Incoming::begin_in(folder, DIR, size, now)
    }

    /// Get `folder/<sub>` (a plain folder name) ready for a file of `size` bytes: made if
    /// missing (never through a link: one there is refused), excluded from git, and for
    /// [`DIR`] old uploads deleted.
    pub fn begin_in(
        folder: &Path,
        sub: &str,
        size: u64,
        now: SystemTime,
    ) -> anyhow::Result<Incoming> {
        if !folder.is_dir() {
            bail!("the session's folder {} is not there", folder.display());
        }
        let dir = folder.join(sub);
        // `mkdir` never follows a link; whatever is there is checked next.
        match std::fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).with_context(|| format!("create {}", dir.display())),
        }
        plain_folder(&dir)?;
        if sub == DIR {
            sweep(&dir, now, KEEP);
        }
        if let Err(e) = exclude(folder, sub) {
            tracing::warn!("could not exclude {sub} from git: {e:#}");
        }
        let temp = dir.join(format!("{TEMP_PREFIX}{}.part", crate::util::random_hex(8)));
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temp)
            .with_context(|| format!("create {}", temp.display()))?;
        Ok(Incoming {
            dir,
            sub: sub.to_owned(),
            temp,
            file: Some(file),
            hasher: Sha256::new(),
            written: 0,
            size,
        })
    }

    /// Bytes written so far (where a cut fetch picks up).
    pub fn written(&self) -> u64 {
        self.written
    }

    pub fn write(&mut self, bytes: &[u8]) -> anyhow::Result<()> {
        if self.written + bytes.len() as u64 > self.size {
            bail!("the server sent more than the file's {} bytes", self.size);
        }
        let f = self.file.as_mut().context("already finished")?;
        f.write_all(bytes)
            .with_context(|| format!("write {}", self.temp.display()))?;
        self.hasher.update(bytes);
        self.written += bytes.len() as u64;
        Ok(())
    }

    /// Check the size and `sha256`, then give the file its name (`name`, sanitized; ` (2)` and on
    /// when taken, by anything, a link included: nothing there is replaced or followed). The path
    /// relative to the session's folder.
    pub fn finish(mut self, name: &str, sha256: &str) -> anyhow::Result<String> {
        if self.written != self.size {
            bail!("got {} of the file's {} bytes", self.written, self.size);
        }
        let got = hex::encode(std::mem::take(&mut self.hasher).finalize());
        if !got.eq_ignore_ascii_case(sha256) {
            bail!("the fetched file's sha256 does not match; not kept");
        }
        let f = self.file.take().context("already finished")?;
        f.sync_all()
            .with_context(|| format!("sync {}", self.temp.display()))?;
        drop(f);
        // The folder was checked when the file began; check again right before naming it.
        plain_folder(&self.dir)?;
        let sub = &self.sub;
        for cand in candidates(&sanitize(name)).take(10_000) {
            let target = self.dir.join(&cand);
            // A hard link never replaces what is there (nor follows a link there): the name is
            // free or it fails.
            match hard_link(&self.temp, &target) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&self.temp);
                    return Ok(format!("{sub}/{cand}"));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) if std::fs::symlink_metadata(&target).is_err() => {
                    // No hard links here (some network or FAT volumes): take the name with a new
                    // file (fails on anything there, a link included), then rename onto it.
                    match std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .custom_flags(libc::O_NOFOLLOW)
                        .open(&target)
                    {
                        Ok(_) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                        Err(e) => {
                            return Err(e).with_context(|| format!("name {}", target.display()))
                        }
                    }
                    if let Err(e) = rename(&self.temp, &target) {
                        // No empty file is left under the real name.
                        let _ = std::fs::remove_file(&target);
                        return Err(e).with_context(|| format!("name {}", target.display()));
                    }
                    return Ok(format!("{sub}/{cand}"));
                }
                Err(_) => continue,
            }
        }
        bail!("no free name for {name} in {}", self.dir.display())
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: make [`hard_link`] fail as on a volume without hard links.
    static NO_HARD_LINKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Tests: make [`rename`] fail.
    static FAIL_RENAME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// [`std::fs::hard_link`] (failing in tests that ask, as with no hard links).
fn hard_link(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if NO_HARD_LINKS.with(|c| c.get()) {
        return Err(std::io::Error::from_raw_os_error(libc::EPERM));
    }
    std::fs::hard_link(from, to)
}

/// [`std::fs::rename`] (failing in tests that ask).
fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if FAIL_RENAME.with(|c| c.get()) {
        return Err(std::io::Error::from_raw_os_error(libc::EIO));
    }
    std::fs::rename(from, to)
}

/// `dir` is a plain folder: not a link, not a file.
fn plain_folder(dir: &Path) -> anyhow::Result<()> {
    let meta =
        std::fs::symlink_metadata(dir).with_context(|| format!("check {}", dir.display()))?;
    if !meta.is_dir() {
        bail!(
            "{} is not a plain folder (a link or a file); not writing through it",
            dir.display()
        );
    }
    Ok(())
}

impl Drop for Incoming {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.temp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(b: &[u8]) -> String {
        hex::encode(Sha256::digest(b))
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .map(|r| {
                r.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    fn receive(folder: &Path, name: &str, data: &[u8]) -> anyhow::Result<String> {
        let mut inc = Incoming::begin(folder, data.len() as u64, SystemTime::now())?;
        inc.write(data)?;
        inc.finish(name, &sha(data))
    }

    #[test]
    fn names_are_plain_file_names() {
        for (raw, want) in [
            ("clip.mp4", "clip.mp4"),
            ("../x", "x"),
            ("../../etc/passwd", "passwd"),
            ("a/b/../c.txt", "c.txt"),
            ("C:\\Users\\x\\movie.mov", "movie.mov"),
            (".env", "env"),
            ("...hidden", "hidden"),
            ("..", "upload"),
            ("/", "upload"),
            ("", "upload"),
            // Control characters are dropped.
            ("bad\u{0}na\u{1b}[31mme\n.txt", "badna[31mme.txt"),
            ("  spaced .txt  ", "spaced .txt"),
        ] {
            assert_eq!(sanitize(raw), want, "{raw:?}");
        }
        let long = "é".repeat(300) + ".mp4";
        let s = sanitize(&long);
        assert!(s.len() <= MAX_NAME && !s.is_empty());
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(
            receive(d.path(), "clip.mp4", b"one").unwrap(),
            ".pooltime-uploads/clip.mp4"
        );
        assert_eq!(
            receive(d.path(), "clip.mp4", b"two").unwrap(),
            ".pooltime-uploads/clip (2).mp4"
        );
        assert_eq!(
            receive(d.path(), "../clip.mp4", b"three").unwrap(),
            ".pooltime-uploads/clip (3).mp4"
        );
        assert_eq!(
            receive(d.path(), "Makefile", b"m").unwrap(),
            ".pooltime-uploads/Makefile"
        );
        assert_eq!(
            receive(d.path(), "Makefile", b"m2").unwrap(),
            ".pooltime-uploads/Makefile (2)"
        );
        let dir = d.path().join(DIR);
        assert_eq!(std::fs::read(dir.join("clip.mp4")).unwrap(), b"one");
        assert_eq!(std::fs::read(dir.join("clip (2).mp4")).unwrap(), b"two");
        assert_eq!(
            files(&dir),
            [
                "Makefile",
                "Makefile (2)",
                "clip (2).mp4",
                "clip (3).mp4",
                "clip.mp4"
            ]
        );
    }

    #[test]
    fn a_wrong_sha256_or_size_leaves_no_file() {
        let d = tempfile::tempdir().unwrap();
        let mut inc = Incoming::begin(d.path(), 5, SystemTime::now()).unwrap();
        inc.write(b"hello").unwrap();
        let e = inc.finish("a.txt", &sha(b"other")).unwrap_err();
        assert!(e.to_string().contains("sha256"), "{e}");
        assert!(files(&d.path().join(DIR)).is_empty());
        let mut inc = Incoming::begin(d.path(), 5, SystemTime::now()).unwrap();
        inc.write(b"hel").unwrap();
        assert!(inc.write(b"lo!").is_err(), "more than the size");
        assert!(inc.finish("a.txt", &sha(b"hello")).is_err());
        assert!(files(&d.path().join(DIR)).is_empty());
    }

    #[test]
    fn the_file_only_takes_its_name_once_complete() {
        let d = tempfile::tempdir().unwrap();
        let mut inc = Incoming::begin(d.path(), 6, SystemTime::now()).unwrap();
        inc.write(b"abc").unwrap();
        let dir = d.path().join(DIR);
        let listed = files(&dir);
        assert_eq!(listed.len(), 1);
        assert!(listed[0].starts_with(TEMP_PREFIX), "{listed:?}");
        inc.write(b"def").unwrap();
        assert_eq!(inc.written(), 6);
        inc.finish("x.bin", &sha(b"abcdef")).unwrap();
        assert_eq!(files(&dir), ["x.bin"]);
        // Dropped halfway (a failed fetch): nothing stays.
        let mut inc = Incoming::begin(d.path(), 6, SystemTime::now()).unwrap();
        inc.write(b"abc").unwrap();
        drop(inc);
        assert_eq!(files(&dir), ["x.bin"]);
    }

    #[test]
    fn uploads_older_than_a_week_go_when_the_next_arrives() {
        let d = tempfile::tempdir().unwrap();
        receive(d.path(), "old.mp4", b"old").unwrap();
        receive(d.path(), "new.mp4", b"new").unwrap();
        let dir = d.path().join(DIR);
        let eight_days = SystemTime::now() - Duration::from_secs(8 * 24 * 3600);
        File::options()
            .write(true)
            .open(dir.join("old.mp4"))
            .unwrap()
            .set_modified(eight_days)
            .unwrap();
        let six_days = SystemTime::now() - Duration::from_secs(6 * 24 * 3600);
        File::options()
            .write(true)
            .open(dir.join("new.mp4"))
            .unwrap()
            .set_modified(six_days)
            .unwrap();
        receive(d.path(), "next.mp4", b"next").unwrap();
        assert_eq!(files(&dir), ["new.mp4", "next.mp4"]);
    }

    const FETCHED: &str = ".pooltime-fetched";

    fn receive_in(folder: &Path, name: &str, data: &[u8]) -> anyhow::Result<String> {
        let mut inc = Incoming::begin_in(folder, FETCHED, data.len() as u64, SystemTime::now())?;
        inc.write(data)?;
        inc.finish(name, &sha(data))
    }

    #[test]
    fn fetching_the_same_name_twice_keeps_both() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(
            receive_in(d.path(), "a.txt", b"one").unwrap(),
            ".pooltime-fetched/a.txt"
        );
        assert_eq!(
            receive_in(d.path(), "a.txt", b"two").unwrap(),
            ".pooltime-fetched/a (2).txt"
        );
        let dir = d.path().join(FETCHED);
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"one");
        assert_eq!(std::fs::read(dir.join("a (2).txt")).unwrap(), b"two");
        assert_eq!(files(&dir), ["a (2).txt", "a.txt"]);
        assert!(!d.path().join(DIR).exists(), "uploads' folder untouched");
    }

    #[test]
    fn a_planted_symlink_in_the_fetched_folder_is_not_followed() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join(FETCHED);
        std::fs::create_dir(&dir).unwrap();
        std::os::unix::fs::symlink("../outside.txt", dir.join("a.txt")).unwrap();
        assert_eq!(
            receive_in(d.path(), "a.txt", b"data").unwrap(),
            ".pooltime-fetched/a (2).txt"
        );
        assert!(!d.path().join("outside.txt").exists(), "link followed");
        assert_eq!(std::fs::read(dir.join("a (2).txt")).unwrap(), b"data");
        assert!(std::fs::symlink_metadata(dir.join("a.txt"))
            .unwrap()
            .file_type()
            .is_symlink());
    }

    /// Runs `f` as on a volume without hard links (and, with `fail_rename`, failing renames).
    fn without_hard_links<T>(fail_rename: bool, f: impl FnOnce() -> T) -> T {
        NO_HARD_LINKS.with(|c| c.set(true));
        FAIL_RENAME.with(|c| c.set(fail_rename));
        let out = f();
        NO_HARD_LINKS.with(|c| c.set(false));
        FAIL_RENAME.with(|c| c.set(false));
        out
    }

    #[test]
    fn without_hard_links_a_file_still_never_replaces_or_follows() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join(FETCHED);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("b.txt"), b"keep").unwrap();
        std::os::unix::fs::symlink("../outside.txt", dir.join("a.txt")).unwrap();
        let (a, b) = without_hard_links(false, || {
            (
                receive_in(d.path(), "a.txt", b"new a").unwrap(),
                receive_in(d.path(), "b.txt", b"new b").unwrap(),
            )
        });
        assert_eq!(a, ".pooltime-fetched/a (2).txt");
        assert_eq!(b, ".pooltime-fetched/b (2).txt");
        assert!(!d.path().join("outside.txt").exists(), "link followed");
        assert_eq!(std::fs::read(dir.join("b.txt")).unwrap(), b"keep");
        assert_eq!(std::fs::read(dir.join("a (2).txt")).unwrap(), b"new a");
        assert_eq!(std::fs::read(dir.join("b (2).txt")).unwrap(), b"new b");
        assert_eq!(files(&dir), ["a (2).txt", "a.txt", "b (2).txt", "b.txt"]);
    }

    #[test]
    fn a_failed_rename_leaves_no_empty_file_under_the_name() {
        let d = tempfile::tempdir().unwrap();
        let e = without_hard_links(true, || receive_in(d.path(), "c.txt", b"data")).unwrap_err();
        assert!(e.to_string().contains("c.txt"), "{e}");
        // Neither the probe nor the temporary file stays.
        assert!(files(&d.path().join(FETCHED)).is_empty());
    }

    #[test]
    fn a_fetched_folder_that_is_a_link_or_file_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let elsewhere = d.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let folder = d.path().join("repo");
        std::fs::create_dir(&folder).unwrap();
        std::os::unix::fs::symlink(&elsewhere, folder.join(FETCHED)).unwrap();
        let e = receive_in(&folder, "a.txt", b"x").unwrap_err();
        assert!(e.to_string().contains("not a plain folder"), "{e}");
        assert!(files(&elsewhere).is_empty());
        let other = d.path().join("other");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join(FETCHED), "").unwrap();
        assert!(receive_in(&other, "a.txt", b"x").is_err());
    }

    #[test]
    fn a_git_checkout_excludes_the_fetched_folder() {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        receive_in(&repo, "a.txt", b"a").unwrap();
        receive_in(&repo, "b.txt", b"b").unwrap();
        let text = std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
        assert_eq!(text.matches(".pooltime-fetched/").count(), 1, "{text}");
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["status", "--porcelain", "--untracked-files=all"])
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).trim().is_empty());
    }

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn a_git_checkout_excludes_the_folder_once() {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repo");
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        git(&repo, &["init", "-q"]);
        let ex = repo.join(".git/info/exclude");
        std::fs::create_dir_all(ex.parent().unwrap()).unwrap();
        std::fs::write(&ex, "*.log").unwrap();
        // A session in a subfolder: the repo's own exclude file.
        receive(&repo.join("sub"), "a.mp4", b"a").unwrap();
        receive(&repo, "b.mp4", b"b").unwrap();
        let text = std::fs::read_to_string(&ex).unwrap();
        assert_eq!(text.matches(EXCLUDE_LINE).count(), 1, "{text}");
        assert!(text.starts_with("*.log\n"), "{text}");
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["status", "--porcelain", "--untracked-files=all"])
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).trim().is_empty());
        // Not a checkout: nothing written anywhere.
        let plain = d.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert!(!exclude(&plain, DIR).unwrap());
        assert!(!plain.join(".git").exists());
    }
}
