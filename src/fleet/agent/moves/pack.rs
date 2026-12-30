//! The pack: one `tar` archive, zstd-compressed (level 3), carrying a moved session from the
//! source to the target. Entries: `manifest.json` ([`Manifest`]), `code.bundle` (see
//! [`super::git::bundle`]), `ignored/<path in the checkout>` (the work tree's git-ignored files:
//! [`super::tree`]) and `conversation/<name>` (see [`super::conversation::files`]). Nothing from
//! outside the checkout but the conversation goes; an older source's `home/`, `memory/` and
//! `rules/` entries are passed over ([`older_part`]). The pack is 0600.
//!
//! When the files went to the target with rsync over fleet SSH ([`super::ship`]), the pack holds
//! only the manifest, whose [`Extra::sent`] says so; the files wait in the target's inbox
//! ([`super::inbox`]) in the same layout.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::crons::DurableTask;
use super::git::CodeState;
use super::{clean_rel, create_dirs};
use crate::fleet::claude::activity::LiveCron;
use crate::fleet::proto::Skipped;

/// The biggest pack sent.
pub const PACK_MAX: u64 = 200 << 20;
/// The manifest version this agent writes; it reads no newer one.
pub const VERSION: u32 = 1;
const ZSTD_LEVEL: i32 = 3;

/// What the pack holds, and what the target needs to put the session back.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub move_id: String,
    pub session_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The session's `--effort`, as it was started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub from_machine: String,
    /// The session's folder on the source.
    pub old_cwd: PathBuf,
    /// The checkout's state; `None` for a session outside git.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<CodeState>,
    /// What stayed on the source, and why.
    #[serde(default)]
    pub skipped: Vec<Skipped>,
    /// The conversation files' names in the pack (under `conversation/`).
    #[serde(default)]
    pub conversation: Vec<PathBuf>,
    #[serde(default)]
    pub durable_crons: Vec<DurableTask>,
    /// The session-only crons live at the stop (the transcript brings them back by itself;
    /// kept to check they were).
    #[serde(default)]
    pub session_crons: Vec<LiveCron>,
    #[serde(default)]
    pub in_flight: Vec<InFlightCmd>,
    /// The session's own note for whoever picks it up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handover: Option<String>,
    /// What newer sources carry besides (an older target ignores it).
    #[serde(default, flatten)]
    pub extra: Extra,
}

/// The manifest's later fields, each optional.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Extra {
    /// Crons the session had before the wind-down and cancelled during it: not re-armed by
    /// the transcript, so the resume note asks for them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cancelled_crons: Vec<LiveCron>,
    /// The ids of the durable crons whose file was at the checkout's top (not the session's
    /// folder): the target writes them at its checkout's top too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub durable_top_ids: Vec<String>,
    /// A self-paced loop's wake-up was pending: it does not move.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wakeup_pending: bool,
    /// How many `git stash` entries the source's repo has: they stay there.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub stashes: usize,
    /// The session was pinned in the source's agents view.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// Its colour (`state.json`'s `color`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Its place in its group (`stateOrder`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<u64>,
    /// The files went to the target's inbox with rsync over fleet SSH (only for a target that
    /// takes it: [`crate::fleet::proto::capability::MOVE_RSYNC`]); the pack holds only the
    /// manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent: Option<Sent>,
    /// The whole work tree ([`crate::fleet::proto::capability::MOVE_TREE`]): its git-ignored
    /// files are in the `ignored/` part, and the target checks them by the sizes this declares
    /// ([`super::tree`]). `None` only from an older source, which the target refuses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<super::tree::Tree>,
    /// The commits go with git ([`super::gitssh`]), first this way; the bundle holds the
    /// commits too unless the git remote has them, else only the work-in-progress commit (none
    /// when the work tree is clean). `None` only from an older source, which the target
    /// refuses ([`crate::fleet::proto::capability::MOVE_GIT_SSH`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<crate::fleet::proto::GitWay>,
    /// The conversation that came: the id it ran under on the source, whose transcript the pack
    /// names by the session's first id ([`super::conversation::Ids`]). `None` only from an older
    /// source, which may have packed the conversation the session *began* with: the target
    /// refuses it ([`crate::fleet::proto::capability::MOVE_RESUMED`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// The other ids the session goes by, for the target to find it by too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_ids: Vec<String>,
    /// What `fleet_tune` set for the session, over its own `model` and `effort`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tune: Option<crate::fleet::claude::tune::Carried>,
    /// Only from an older source: what it carried from outside the checkout. Never sent; kept so
    /// the target refuses home folders ([`OlderDeps`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deps: Option<OlderDeps>,
}

/// The part of an older source's `deps` that still matters: the home folders it carried, which it
/// renames, and deletes later, once the move is done. The rest is passed over ([`older_part`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OlderDeps {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<serde_json::Value>,
}

/// What a source copied into the target's inbox with rsync, checked there before it is used.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sent {
    /// The files, the code bundle included.
    pub files: u64,
    /// Their size when they were picked (for people: a file may change size since).
    #[serde(default)]
    pub bytes: u64,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// A command the session left running at the stop: a hint for the resume note.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InFlightCmd {
    /// `bash`, `monitor` or `mcp`.
    pub kind: String,
    pub what: String,
}

/// Exactly `left` bytes of a file, an error when it ends before (a file shrinking while it is
/// packed would otherwise break the archive).
struct Exact<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for Exact<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            return Ok(0);
        }
        let max = buf
            .len()
            .min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let n = self.inner.read(&mut buf[..max])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "a file shrank while it was packed",
            ));
        }
        self.left -= n as u64;
        Ok(n)
    }
}

type Tar = tar::Builder<zstd::Encoder<'static, File>>;

/// The mode a carried file keeps: its own, less group/other write and the special bits, and
/// always readable and writable by its owner.
pub(super) fn carried_mode(mode: u32) -> u32 {
    (mode & 0o755) | 0o600
}

fn header(len: u64, mtime: u64, mode: u32) -> tar::Header {
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(tar::EntryType::Regular);
    h.set_size(len);
    h.set_mode(carried_mode(mode));
    h.set_mtime(mtime);
    h
}

/// Add the file at `from` as `name`; `Ok(None)` when it is gone. `keep_mode` carries the
/// file's mode ([`carried_mode`]); otherwise it is packed 0600.
fn add_file(tar: &mut Tar, from: &Path, name: &Path, keep_mode: bool) -> Result<Option<u64>> {
    use std::os::unix::fs::OpenOptionsExt;
    // Never through a link: a file swapped for one since it was picked could point anywhere
    // (`~/.ssh`). It is left out, as a file gone is.
    let f = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(from)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Ok(None),
        Err(e) => return Err(e).context("opening a file to pack"),
    };
    let meta = f.metadata().context("reading a file to pack")?;
    if !meta.is_file() {
        return Ok(None);
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    // An ignored file's mode is carried (less group/other write): a script stays runnable, a
    // shared doc stays readable and a private file stays private. The conversation and the
    // bundle are always 0600.
    let mode = if keep_mode {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode()
    } else {
        0o600
    };
    let mut h = header(meta.len(), mtime, mode);
    tar.append_data(
        &mut h,
        name,
        Exact {
            inner: f,
            left: meta.len(),
        },
    )
    .context("packing a file")?;
    Ok(Some(meta.len()))
}

/// What part of the pack a conversation file belongs to, for the over-the-cap message.
fn conversation_part(name: &Path) -> &'static str {
    let mut c = name.components().map(|c| c.as_os_str().to_string_lossy());
    match (c.next().as_deref(), c.next(), c.next()) {
        (Some("projects"), Some(_), None) => "transcript",
        (Some("projects"), _, _) => "subagents and tool results",
        (Some("file-history"), _, _) => "file history",
        _ => "tasks",
    }
}

fn mib(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / f64::from(1 << 20))
}

/// Write the pack to `out` (0600, replacing it): the manifest, `bundle` (when there is one),
/// the checkout's files `files` (relative to `top`) in its `ignored/` part (the whole work
/// tree's git-ignored files: [`super::tree`]) and the conversation files `conv` (where they are,
/// their name in the pack). A file gone since it was chosen is left out. The pack's size is
/// returned; one over [`PACK_MAX`] is deleted and the error names its three biggest parts.
pub fn write_files(
    manifest: &Manifest,
    bundle: Option<&Path>,
    top: &Path,
    files: &[PathBuf],
    conv: &[(PathBuf, PathBuf)],
    out: &Path,
) -> Result<u64> {
    write_files_within(manifest, bundle, top, files, conv, out, PACK_MAX)
}

/// [`write_files`] within `cap` bytes (an [`OverCap`] past it).
pub fn write_files_within(
    manifest: &Manifest,
    bundle: Option<&Path>,
    top: &Path,
    files: &[PathBuf],
    conv: &[(PathBuf, PathBuf)],
    out: &Path,
    cap: u64,
) -> Result<u64> {
    write_capped(manifest, bundle, Some(top), files, conv, out, cap)
}

fn write_capped(
    manifest: &Manifest,
    bundle: Option<&Path>,
    top: Option<&Path>,
    files: &[PathBuf],
    conv: &[(PathBuf, PathBuf)],
    out: &Path,
    cap: u64,
) -> Result<u64> {
    let mut parts: BTreeMap<&'static str, u64> = BTreeMap::new();
    let res = (|| -> Result<u64> {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(out)
            .context("creating the pack")?;
        crate::fsutil::ensure_mode(out, 0o600).context("creating the pack")?;
        let enc = zstd::Encoder::new(file, ZSTD_LEVEL).context("starting zstd")?;
        let mut tar = tar::Builder::new(enc);

        let json = serde_json::to_vec_pretty(manifest)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mut h = header(json.len() as u64, now, 0o600);
        tar.append_data(&mut h, "manifest.json", json.as_slice())
            .context("packing the manifest")?;

        if let Some(b) = bundle {
            let n = add_file(&mut tar, b, Path::new("code.bundle"), false)?
                .context("the code bundle is missing")?;
            *parts.entry("code bundle").or_default() += n;
        }
        if !files.is_empty() {
            let top = top.context("ignored files without a checkout")?;
            for rel in files {
                if !clean_rel(rel) {
                    bail!("an ignored file's path is not inside the checkout");
                }
                let n = add_file(
                    &mut tar,
                    &top.join(rel),
                    &Path::new("ignored").join(rel),
                    true,
                )?;
                *parts.entry("ignored files").or_default() += n.unwrap_or(0);
            }
        }
        for (from, name) in conv {
            if !clean_rel(name) {
                bail!("a conversation file's name is not relative");
            }
            let n = add_file(&mut tar, from, &Path::new("conversation").join(name), false)?;
            *parts.entry(conversation_part(name)).or_default() += n.unwrap_or(0);
        }

        let enc = tar.into_inner().context("finishing the pack")?;
        let mut file = enc.finish().context("finishing the pack")?;
        file.flush()?;
        file.sync_all().context("finishing the pack")?;
        let size = file.metadata()?.len();
        if size > cap {
            let mut big: Vec<(&str, u64)> = parts.iter().map(|(k, v)| (*k, *v)).collect();
            big.sort_by_key(|(_, v)| std::cmp::Reverse(*v));
            let list: Vec<String> = big
                .iter()
                .take(3)
                .map(|(k, v)| format!("{k} {}", mib(*v)))
                .collect();
            return Err(OverCap(format!(
                "the pack is {}, over the {} limit; biggest parts (before compression): {}",
                mib(size),
                mib(cap),
                list.join(", ")
            ))
            .into());
        }
        Ok(size)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(out);
    }
    res
}

/// Write a pack holding only `manifest` to `out` (0600, replacing it): the files it names went
/// another way ([`Extra::sent`]). Its size is returned.
pub fn write_manifest(manifest: &Manifest, out: &Path) -> Result<u64> {
    let res = (|| -> Result<u64> {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(out)
            .context("creating the pack")?;
        crate::fsutil::ensure_mode(out, 0o600).context("creating the pack")?;
        let enc = zstd::Encoder::new(file, ZSTD_LEVEL).context("starting zstd")?;
        let mut tar = tar::Builder::new(enc);
        let json = serde_json::to_vec_pretty(manifest)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mut h = header(json.len() as u64, now, 0o600);
        tar.append_data(&mut h, "manifest.json", json.as_slice())
            .context("packing the manifest")?;
        let enc = tar.into_inner().context("finishing the pack")?;
        let mut file = enc.finish().context("finishing the pack")?;
        file.flush()?;
        file.sync_all().context("finishing the pack")?;
        Ok(file.metadata()?.len())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(out);
    }
    res
}

/// A pack over its limit (the move may leave the commits' bundle out and make it again).
#[derive(Debug)]
pub struct OverCap(String);

impl std::fmt::Display for OverCap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for OverCap {}

/// An entry's place: `manifest.json`, `code.bundle`, or under `ignored/` / `conversation/`.
pub(super) fn allowed(p: &Path) -> bool {
    if !clean_rel(p) {
        return false;
    }
    let mut c = p.components();
    match (c.next().and_then(|c| c.as_os_str().to_str()), c.next()) {
        (Some("manifest.json" | "code.bundle"), None) | (Some("conversation"), Some(_)) => true,
        (Some("ignored"), Some(_)) => !has_git_dir(p),
        _ => false,
    }
}

/// Whether `p` is a file an older source carried from outside the checkout (`home/…`,
/// `memory/…`, `rules/…`): passed over here, never written anywhere.
pub(super) fn older_part(p: &Path) -> bool {
    let mut c = p.components();
    clean_rel(p)
        && matches!(
            c.next().and_then(|c| c.as_os_str().to_str()),
            Some("home" | "memory" | "rules")
        )
        && c.next().is_some()
}

/// A `.git` component: an ignored file there would write into the target's repository.
fn has_git_dir(p: &Path) -> bool {
    p.components().any(|c| c.as_os_str() == ".git")
}

/// The most bytes a pack may unpack to, an older source's parts passed over ([`older_part`],
/// up to 1 GiB) included.
pub const UNPACKED_MAX: u64 = 4 * PACK_MAX + (1 << 30);

/// Counts what is written to it.
#[derive(Default)]
struct Counter(u64);

impl Write for Counter {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0 += b.len() as u64;
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// About how big the files `files` are once compressed as a pack compresses them.
pub fn compressed_size<'a>(files: impl IntoIterator<Item = &'a Path>) -> u64 {
    let Ok(mut enc) = zstd::Encoder::new(Counter::default(), ZSTD_LEVEL) else {
        return u64::MAX;
    };
    for f in files {
        if let Ok(mut file) = File::open(f) {
            let _ = io::copy(&mut file, &mut enc);
        }
        // A tar header and padding.
        let _ = enc.write_all(&[0u8; 512]);
    }
    enc.finish().map_or(u64::MAX, |c| c.0)
}

/// Unpack `pack` into the folder `into` (files 0600) and return its manifest. An entry that is
/// not a plain file at one of the pack's places (an absolute path, `..`, a link) is refused, as
/// is a manifest of a newer version or naming paths outside the pack's places.
pub fn read(pack: &Path, into: &Path) -> Result<Manifest> {
    read_capped(pack, into, UNPACKED_MAX)
}

/// [`read`], refusing a pack that unpacks to more than `max` bytes.
fn read_capped(pack: &Path, into: &Path, max: u64) -> Result<Manifest> {
    let mut left = max;
    let file = File::open(pack).context("opening the pack")?;
    let dec = zstd::Decoder::new(file).context("reading the pack")?;
    let mut ar = tar::Archive::new(dec);
    create_dirs(into).context("creating the unpack folder")?;
    for entry in ar.entries().context("reading the pack")? {
        let mut entry = entry.context("reading the pack")?;
        let path = entry.path().context("reading the pack")?.into_owned();
        let kind = entry.header().entry_type();
        if kind.is_dir() && clean_rel(&path) {
            continue;
        }
        let older = older_part(&path);
        if !older && !allowed(&path) {
            bail!("the pack has an entry outside its folders");
        }
        if !kind.is_file() {
            bail!("the pack has an entry that is not a plain file");
        }
        if older {
            let n = io::copy(&mut (&mut entry).take(left + 1), &mut io::sink())
                .context("reading the pack")?;
            if n > left {
                bail!("the pack unpacks to more than {}", mib(max));
            }
            left -= n;
            continue;
        }
        let to = into.join(&path);
        if let Some(parent) = to.parent() {
            create_dirs(parent).context("unpacking")?;
        }
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&to)
            .context("unpacking")?;
        let n = io::copy(&mut (&mut entry).take(left + 1), &mut f).context("unpacking")?;
        if n > left {
            bail!("the pack unpacks to more than {}", mib(max));
        }
        // The source's time.
        if let Ok(t) = entry.header().mtime() {
            let _ = f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(t));
        }
        // An older pack says 0600 or 0700; a newer one the file's own mode.
        let mode = carried_mode(entry.header().mode().unwrap_or(0o600));
        if mode != 0o600 {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(mode))
                .context("unpacking")?;
        }
        left -= n;
    }
    let bytes = std::fs::read(into.join("manifest.json")).context("the pack has no manifest")?;
    let m: Manifest = serde_json::from_slice(&bytes).context("reading the pack's manifest")?;
    if m.version > VERSION {
        bail!(
            "the pack is version {}, newer than this pooltime reads ({VERSION})",
            m.version
        );
    }
    let tree_files = m.extra.tree.iter().flat_map(|t| {
        t.files
            .iter()
            .map(|f| &f.path)
            .chain(t.env_files.iter().map(|e| &e.path))
    });
    let checkout: Vec<&PathBuf> = tree_files.collect();
    if !checkout
        .iter()
        .copied()
        .chain(&m.conversation)
        .all(|p| clean_rel(p))
        || checkout.iter().any(|p| has_git_dir(p))
    {
        bail!("the pack's manifest names a path outside the pack");
    }
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SID: &str = "8e1b4946-9a00-4707-9744-fc42659b67c7";

    fn put(p: &Path, body: &[u8]) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    /// The work tree's files the manifest lists.
    fn files(m: &Manifest) -> Vec<PathBuf> {
        m.extra
            .tree
            .iter()
            .flat_map(|t| t.files.iter().map(|f| f.path.clone()))
            .collect()
    }

    /// `m` listing the work tree's files `paths`.
    fn set_files(m: &mut Manifest, paths: &[&str]) {
        m.extra.tree = Some(super::super::tree::Tree {
            files: paths
                .iter()
                .map(|p| super::super::tree::TreeFile {
                    path: PathBuf::from(p),
                    size: 0,
                })
                .collect(),
            env_files: Vec::new(),
        });
    }

    /// The pack of `m` with the files it lists, read from `top`.
    fn write(
        m: &Manifest,
        bundle: Option<&Path>,
        top: &Path,
        conv: &[(PathBuf, PathBuf)],
        out: &Path,
    ) -> Result<u64> {
        write_files(m, bundle, top, &files(m), conv, out)
    }

    fn manifest() -> Manifest {
        Manifest {
            version: VERSION,
            move_id: "mv-1".into(),
            session_id: SID.into(),
            name: "fix-login".into(),
            model: Some("opus".into()),
            effort: Some("medium".into()),
            from_machine: "laptop".into(),
            old_cwd: "/Users/me/git/demo/.claude/worktrees/w".into(),
            code: Some(CodeState {
                top: PathBuf::new(),
                rel_cwd: "sub".into(),
                branch: Some("worktree-w".into()),
                head: "a".repeat(40),
                upstream: None,
                remote_url: Some("https://example.lan/me/demo.git".into()),
                github: None,
                wip: Some("b".repeat(40)),
                wip_ref: Some(format!("refs/pooltime/moving/{SID}/mv-1")),
                other_unpushed: vec!["stacked".into()],
            }),
            skipped: vec![Skipped {
                path: ".env".into(),
                bytes: 30,
                why: "an env file: never copied".into(),
            }],
            conversation: vec![format!("projects/{SID}.jsonl").into()],
            durable_crons: vec![serde_json::from_value(json!({
                "id": "8a662eff", "cron": "*/2 * * * *", "prompt": "TOCK",
                "createdBySessionId": SID, "createdUnderSignIn": "none"
            }))
            .unwrap()],
            session_crons: vec![LiveCron {
                id: Some("8570e969".into()),
                cron: "* * * * *".into(),
                prompt: "check".into(),
                recurring: true,
                durable: false,
            }],
            in_flight: vec![InFlightCmd {
                kind: "bash".into(),
                what: "npm run dev".into(),
            }],
            handover: Some("halfway through the login fix".into()),
            extra: Extra {
                tree: Some(super::super::tree::Tree {
                    files: ["local.cfg", "docs/plans/p.md"]
                        .map(|p| super::super::tree::TreeFile {
                            path: p.into(),
                            size: 0,
                        })
                        .to_vec(),
                    env_files: Vec::new(),
                }),
                ..Extra::default()
            },
        }
    }

    fn mode(p: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn pack_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().join("top");
        put(&top.join("local.cfg"), b"port = 1\n");
        put(&top.join("docs/plans/p.md"), b"# plan\n");
        let bundle = tmp.path().join("code.bundle");
        put(&bundle, b"bundle bytes");
        let transcript = tmp.path().join("t.jsonl");
        put(&transcript, b"{\"a\":1}\n");
        let conv = vec![(
            transcript.clone(),
            PathBuf::from(format!("projects/{SID}.jsonl")),
        )];
        let out = tmp.path().join("pack.tar.zst");
        let m = manifest();
        let size = write(&m, Some(&bundle), &top, &conv, &out).unwrap();
        assert_eq!(size, std::fs::metadata(&out).unwrap().len());
        assert_eq!(mode(&out), 0o600);

        let into = tmp.path().join("unpacked");
        let got = read(&out, &into).unwrap();
        assert_eq!(got, m);
        assert_eq!(got.code.as_ref().unwrap().top, PathBuf::new());
        assert_eq!(
            std::fs::read(into.join("code.bundle")).unwrap(),
            b"bundle bytes"
        );
        assert_eq!(
            std::fs::read(into.join("ignored/local.cfg")).unwrap(),
            b"port = 1\n"
        );
        assert_eq!(
            std::fs::read(into.join("ignored/docs/plans/p.md")).unwrap(),
            b"# plan\n"
        );
        let t = into.join(format!("conversation/projects/{SID}.jsonl"));
        assert_eq!(std::fs::read(&t).unwrap(), b"{\"a\":1}\n");
        assert_eq!(mode(&t), 0o600);

        // The source's checkout folder is not in the manifest.
        let json = std::fs::read_to_string(into.join("manifest.json")).unwrap();
        assert!(!json.contains(top.to_str().unwrap()));
    }

    #[test]
    fn a_file_swapped_for_a_link_is_never_packed() {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().join("top");
        put(&top.join("local.cfg"), b"port = 1\n");
        put(&top.join("docs/plans/p.md"), b"# plan\n");
        put(&tmp.path().join("key"), b"secret");
        std::os::unix::fs::symlink(tmp.path().join("key"), top.join("docs/swapped.md")).unwrap();
        let mut m = manifest();
        set_files(&mut m, &["local.cfg", "docs/plans/p.md", "docs/swapped.md"]);
        let bundle = tmp.path().join("code.bundle");
        put(&bundle, b"b");
        let out = tmp.path().join("pack.tar.zst");
        write(&m, Some(&bundle), &top, &[], &out).unwrap();
        let into = tmp.path().join("unpacked");
        read(&out, &into).unwrap();
        assert!(into.join("ignored/docs/plans/p.md").is_file());
        assert!(!into.join("ignored/docs/swapped.md").exists());
    }

    #[test]
    fn an_ignored_script_stays_runnable() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().join("top");
        put(&top.join("local.cfg"), b"port = 1\n");
        put(&top.join("docs/plans/p.md"), b"#!/bin/sh\n");
        put(&top.join("docs/notes.md"), b"notes\n");
        put(&top.join("docs/shared.md"), b"shared\n");
        for (rel, m) in [
            ("local.cfg", 0o600),
            ("docs/plans/p.md", 0o755),
            ("docs/notes.md", 0o644),
            ("docs/shared.md", 0o666),
        ] {
            std::fs::set_permissions(top.join(rel), std::fs::Permissions::from_mode(m)).unwrap();
        }
        let transcript = tmp.path().join("t.jsonl");
        put(&transcript, b"{}\n");
        let conv = vec![(transcript, PathBuf::from(format!("projects/{SID}.jsonl")))];
        let out = tmp.path().join("pack.tar.zst");
        let mut m = manifest();
        set_files(
            &mut m,
            &[
                "local.cfg",
                "docs/plans/p.md",
                "docs/notes.md",
                "docs/shared.md",
            ],
        );
        m.extra.pinned = true;
        m.extra.color = Some("green".into());
        m.extra.stashes = 2;
        let bundle = tmp.path().join("code.bundle");
        put(&bundle, b"b");
        write(&m, Some(&bundle), &top, &conv, &out).unwrap();
        let into = tmp.path().join("unpacked");
        let got = read(&out, &into).unwrap();
        assert_eq!(got, m, "the later fields round-trip");
        // The file's own mode is carried, less group/other write.
        assert_eq!(mode(&into.join("ignored/docs/plans/p.md")), 0o755);
        assert_eq!(mode(&into.join("ignored/local.cfg")), 0o600);
        assert_eq!(mode(&into.join("ignored/docs/notes.md")), 0o644);
        assert_eq!(mode(&into.join("ignored/docs/shared.md")), 0o644);
        // An older manifest (without them) still reads.
        let mut v: serde_json::Value = serde_json::to_value(manifest()).unwrap();
        v.as_object_mut().unwrap().remove("pinned");
        let old: Manifest = serde_json::from_value(v).unwrap();
        assert_eq!(old.extra, manifest().extra);
    }

    #[test]
    fn an_older_sources_parts_from_outside_the_checkout_are_passed_over() {
        let tmp = tempfile::tempdir().unwrap();
        let mut m = manifest();
        set_files(&mut m, &["a.md"]);
        // Of what it says of them only the home folders are kept, for the target to refuse.
        let mut json = serde_json::to_value(&m).unwrap();
        json["deps"] = serde_json::json!({
            "folders": [{"path": ".st", "files": 1, "bytes": 2}],
            "home_files": [".st/r.json"],
            "secret_files": [".st/signing"],
            "env_files": [{"path": ".infra.env", "keys": ["A"]}],
            "memory": ["0/MEMORY.md"],
            "rules": ["house.md"],
        });
        let json = json.to_string();
        let out = tmp.path().join("p.tar.zst");
        let enc = zstd::Encoder::new(File::create(&out).unwrap(), 3).unwrap();
        let mut b = tar::Builder::new(enc);
        for (name, body) in [
            ("manifest.json", json.as_bytes()),
            ("home/.st/r.json", b"{}"),
            ("ignored/a.md", b"notes"),
            ("memory/0/MEMORY.md", b"- note"),
            ("rules/house.md", b"a rule"),
        ] {
            let mut h = header(body.len() as u64, 0, 0o644);
            b.append_data(&mut h, name, body).unwrap();
        }
        b.into_inner().unwrap().finish().unwrap();
        let into = tmp.path().join("in");
        let got = read(&out, &into).unwrap();
        assert_eq!(got.extra.deps.as_ref().unwrap().folders.len(), 1);
        // Still there after the target's own copy of the manifest is read back.
        let again: Manifest = serde_json::from_str(&serde_json::to_string(&got).unwrap()).unwrap();
        assert_eq!(again, got);
        m.extra.deps = got.extra.deps.clone();
        assert_eq!(got, m);
        assert_eq!(std::fs::read(into.join("ignored/a.md")).unwrap(), b"notes");
        for part in ["home", "memory", "rules"] {
            assert!(!into.join(part).exists(), "{part}");
        }
        // They still count towards what a pack may unpack to.
        let e = read_capped(&out, &tmp.path().join("in2"), json.len() as u64 + 1).unwrap_err();
        assert!(e.to_string().contains("unpacks to more than"), "{e}");
        // Nothing here makes such an entry.
        assert!(!allowed(Path::new("home/.st/r.json")));
        assert!(!older_part(Path::new("home/../x")) && !older_part(Path::new("home")));
    }

    /// A pack with one entry named `name` (written raw, past tar's own checks).
    fn raw_pack(out: &Path, name: &[u8], kind: tar::EntryType) {
        let enc = zstd::Encoder::new(File::create(out).unwrap(), 3).unwrap();
        let mut b = tar::Builder::new(enc);
        let mut h = tar::Header::new_old();
        h.as_old_mut().name[..name.len()].copy_from_slice(name);
        h.set_entry_type(kind);
        h.set_size(1);
        h.set_mode(0o600);
        h.set_cksum();
        b.append(&h, &b"x"[..]).unwrap();
        b.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn pack_rejects_path_traversal() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("p.tar.zst");
        let into = tmp.path().join("in");
        for name in [
            &b"../evil"[..],
            b"ignored/../../evil",
            b"/tmp/evil",
            b"other/x",
        ] {
            raw_pack(&out, name, tar::EntryType::Regular);
            assert!(
                read(&out, &into).is_err(),
                "{}",
                String::from_utf8_lossy(name)
            );
        }
        assert!(!tmp.path().join("evil").exists());
        raw_pack(
            &out,
            b"ignored/.git/hooks/pre-commit",
            tar::EntryType::Regular,
        );
        assert!(read(&out, &into).is_err(), "nothing into a .git folder");
        raw_pack(&out, b"ignored/link", tar::EntryType::Symlink);
        assert!(read(&out, &into).is_err());

        // A manifest naming a path outside.
        let mut m = manifest();
        set_files(&mut m, &["../x"]);
        assert!(write(&m, None, tmp.path(), &[], &out).is_err());
        let json = serde_json::to_vec(&m).unwrap();
        let enc = zstd::Encoder::new(File::create(&out).unwrap(), 3).unwrap();
        let mut b = tar::Builder::new(enc);
        let mut h = header(json.len() as u64, 0, 0o600);
        b.append_data(&mut h, "manifest.json", json.as_slice())
            .unwrap();
        b.into_inner().unwrap().finish().unwrap();
        assert!(read(&out, &tmp.path().join("in2")).is_err());
    }

    #[test]
    fn pack_unpacking_past_the_limit_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().join("top");
        put(&top.join("a"), &[0u8; 6000]);
        put(&top.join("b"), &[0u8; 6000]);
        let mut m = manifest();
        set_files(&mut m, &["a", "b"]);
        let out = tmp.path().join("p.tar.zst");
        write(&m, None, &top, &[], &out).unwrap();
        let err = read_capped(&out, &tmp.path().join("in"), 10_000).unwrap_err();
        assert!(err.to_string().contains("unpacks to more than"), "{err}");
        assert!(read_capped(&out, &tmp.path().join("in2"), 20_000).is_ok());
        // A manifest naming a file in a .git folder.
        set_files(&mut m, &[".git/config"]);
        put(&top.join(".git/config"), b"x");
        let err =
            write(&m, None, &top, &[], &out).and_then(|_| read(&out, &tmp.path().join("in3")));
        assert!(err.is_err());
    }

    #[test]
    fn pack_over_cap_names_biggest_parts() {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().join("top");
        // Incompressible bytes.
        let noise = |n: usize, seed: u64| {
            let mut x = seed;
            (0..n)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    x as u8
                })
                .collect::<Vec<u8>>()
        };
        put(&top.join("data.bin"), &noise(300_000, 1));
        let bundle = tmp.path().join("b");
        put(&bundle, &noise(200_000, 2));
        let fh = tmp.path().join("fh");
        put(&fh, &noise(100_000, 3));
        let t = tmp.path().join("t");
        put(&t, &noise(10_000, 4));
        let conv = vec![
            (fh, PathBuf::from(format!("file-history/{SID}/x@v1"))),
            (t, PathBuf::from(format!("projects/{SID}.jsonl"))),
        ];
        let mut m = manifest();
        set_files(&mut m, &["data.bin"]);
        let out = tmp.path().join("p.tar.zst");
        let err = write_capped(
            &m,
            Some(&bundle),
            Some(&top),
            &files(&m),
            &conv,
            &out,
            400_000,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("over the"), "{err}");
        let at = |s: &str| err.find(s).unwrap_or_else(|| panic!("{s} in {err}"));
        assert!(at("ignored files") < at("code bundle"));
        assert!(at("code bundle") < at("file history"));
        assert!(!err.contains("transcript"), "only three: {err}");
        assert!(!err.contains("data.bin"), "no file names: {err}");
        assert!(!out.exists(), "an over-cap pack is deleted");
        assert!(write_capped(
            &m,
            Some(&bundle),
            Some(&top),
            &files(&m),
            &conv,
            &out,
            1 << 30
        )
        .is_ok());
    }
}
