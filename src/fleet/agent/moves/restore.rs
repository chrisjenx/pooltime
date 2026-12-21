//! The target's side of a moved session's dependencies ([`super::deps`]): the carried home
//! folders merged in (a newer copy here is kept; one replaced is backed up for an abort),
//! project memory and rules merged without losing an entry of either side (a file that differs
//! here is kept, the session's copy written beside it), the session's secrets restored from
//! Bitwarden's Deploy collection where it expects them (never copied over the fleet), and what
//! is missing here (build output, toolchains) said in the resume note.
//!
//! Secrets are checked before anything is unpacked: one missing from Deploy fails the move
//! before its commit, naming what is missing (never a value) and the one command that adds it
//! from the source machine.
//!
//! Every change is written to a [`Journal`] before it is made, so an abort, or an agent restart
//! in the middle, undoes exactly what was done ([`undo_journal`]): files made, files replaced
//! (back with their mode and time), keys merged into env files (out again, the file's mode back),
//! lines appended, folders made.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use super::clean_rel;
use super::deps::{folder_of, Deps, EnvNeed, PRIVATE_LEFT};
use crate::fleet::agent::files::sensitive;
use crate::fleet::proto::Skipped;
use crate::secrets::{envfile, file_item_name, valid_name, Entries, Secret, DEPLOY};

/// What restoring did, for the resume note (what it changed is in the [`Journal`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Written {
    /// Carried files left because this machine's copy is newer.
    #[serde(default)]
    pub kept_newer: usize,
    /// Files replaced by the session's newer copy (each kept for an abort).
    #[serde(default)]
    pub replaced: usize,
    /// Memory and rules files that differ here: the session's copies, by these names
    /// (`memory/<name>.from-<machine>.md`, `rules.from-<machine>/…` in the profile folder).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub copies: Vec<PathBuf>,
    /// Secret files restored, keys restored (by file), for the note.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_files: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_keys: Vec<(PathBuf, Vec<String>)>,
    /// Env files whose keys were not restored here, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_skipped: Vec<(PathBuf, String)>,
    /// Env files in the session's checkout (relative to it) whose keys were restored, when its
    /// whole work tree moved ([`super::tree`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checkout_env: Vec<(PathBuf, Vec<String>)>,
}

/// One change a restore makes, journaled before it is made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Step {
    /// A folder about to be made.
    Dir { path: PathBuf },
    /// A file about to be made (none was there).
    Created { path: PathBuf },
    /// A file about to be replaced; its old copy (mode and time kept) is at `keep`.
    Replaced { path: PathBuf, keep: PathBuf },
    /// An env file about to get keys merged in (a block marked with the move's id); its mode
    /// before.
    EnvMerged { path: PathBuf, mode: u32 },
    /// A file about to get `text` appended (memory index lines, never a secret); its length
    /// before.
    Appended {
        path: PathBuf,
        len: u64,
        text: String,
    },
}

/// The temporary file a write to `to` goes through (fixed, so an undo or the next try removes
/// one a crash left).
fn temp_of(to: &Path) -> PathBuf {
    let name = to
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    to.with_file_name(format!(".{name}.pooltime-move"))
}

/// Write `bytes` to `to` (mode `mode`) through [`temp_of`], synced before the rename.
fn write_file(to: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = temp_of(to);
    let _ = std::fs::remove_file(&tmp);
    let res = (|| -> Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        f.sync_all()?;
        std::fs::rename(&tmp, to)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res.with_context(|| format!("writing {}", to.display()))
}

/// The changes a restore made, one JSON line each, each written (and synced) before its change.
pub struct Journal {
    file: std::fs::File,
}

impl Journal {
    /// The journal at `path` (0600), appended to.
    pub fn open(path: &Path) -> Result<Journal> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(path)
            .context("opening the move's journal")?;
        Ok(Journal { file })
    }

    fn log(&mut self, step: &Step) -> Result<()> {
        let mut line = serde_json::to_vec(step)?;
        line.push(b'\n');
        self.file
            .write_all(&line)
            .and_then(|()| self.file.sync_data())
            .context("writing the move's journal")
    }
}

/// Undo what the journal at `path` says was done (`tag`: the move's id), last change first,
/// then delete it. Nothing there: nothing to do, `true`. When a replaced file could not be put
/// back the journal is kept (and `false` said), so its old copy is not lost.
pub fn undo_journal(path: &Path, tag: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return true;
    };
    let steps: Vec<Step> = text
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let mut ok = true;
    for step in steps.iter().rev() {
        match step {
            Step::Dir { path } => {
                // Only when empty: something else may have put files in it since.
                let _ = std::fs::remove_dir(path);
            }
            Step::Created { path } => {
                let _ = std::fs::remove_file(temp_of(path));
                if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
                    let _ = std::fs::remove_file(path);
                }
            }
            Step::Replaced { path, keep } => {
                let _ = std::fs::remove_file(temp_of(path));
                let _ = std::fs::remove_file(temp_of(keep));
                if keep.is_file() && std::fs::rename(keep, path).is_err() {
                    ok = false;
                }
            }
            Step::EnvMerged { path, mode } => {
                let _ = std::fs::remove_file(temp_of(path));
                match std::fs::read_to_string(path)
                    .ok()
                    .and_then(|t| envfile::unmerge(&t, tag))
                {
                    Some(text) => {
                        if write_file(path, text.as_bytes(), *mode).is_err() {
                            ok = false;
                        }
                    }
                    None => {
                        let _ =
                            std::fs::set_permissions(path, std::fs::Permissions::from_mode(*mode));
                    }
                }
            }
            Step::Appended { path, len, text } => {
                // Only its own lines come out: whatever was added after them stays.
                if let Ok(now) = std::fs::read_to_string(path) {
                    let at = usize::try_from(*len).unwrap_or(usize::MAX);
                    let cut = if now.get(at..).is_some_and(|t| t.starts_with(text.as_str())) {
                        Some(at)
                    } else {
                        now.rfind(text.as_str())
                    };
                    if let Some(at) = cut {
                        let mode = std::fs::metadata(path)
                            .map(|m| m.permissions().mode() & 0o7777)
                            .unwrap_or(0o644);
                        let rest = format!("{}{}", &now[..at], &now[at + text.len()..]);
                        if write_file(path, rest.as_bytes(), mode).is_err() {
                            ok = false;
                        }
                    }
                }
            }
        }
    }
    if ok {
        let _ = std::fs::remove_file(path);
    }
    ok
}

/// What a restore works with.
pub struct Run<'a> {
    pub journal: &'a mut Journal,
    /// Set by an abort: the restore stops before its next file.
    pub cancel: &'a AtomicBool,
    pub written: &'a mut Written,
    /// Where replaced files are kept until the move is done.
    pub backup: &'a Path,
}

impl Run<'_> {
    fn go_on(&self) -> Result<()> {
        if self.cancel.load(Ordering::SeqCst) {
            bail!("the move was aborted");
        }
        Ok(())
    }

    /// Make `dir` and its missing parents (0700), each journaled first.
    fn make_dirs(&mut self, dir: &Path) -> Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        let mut missing = Vec::new();
        let mut at = Some(dir);
        while let Some(d) = at.filter(|d| std::fs::symlink_metadata(d).is_err()) {
            missing.push(d.to_path_buf());
            at = d.parent();
        }
        for d in missing.iter().rev() {
            self.journal.log(&Step::Dir { path: d.clone() })?;
            match std::fs::DirBuilder::new().mode(0o700).create(d) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e).with_context(|| format!("creating {}", d.display())),
            }
        }
        Ok(())
    }

    /// Make the file `to` (none is there) as a copy of `from`, mode `mode`.
    pub(super) fn create_copy(&mut self, from: &Path, to: &Path, mode: u32) -> Result<()> {
        if let Some(parent) = to.parent() {
            self.make_dirs(parent)?;
        }
        self.journal.log(&Step::Created {
            path: to.to_path_buf(),
        })?;
        copy_file(from, to, mode).context("writing a carried file")
    }

    /// Replace the file `to` (its metadata `tm`) with a copy of `from` (mode `mode`), its old
    /// copy kept with its own mode and time.
    pub(super) fn replace(
        &mut self,
        from: &Path,
        to: &Path,
        tm: &std::fs::Metadata,
        mode: u32,
    ) -> Result<()> {
        crate::fsutil::create_private_dir(self.backup).context("keeping a replaced file")?;
        let keep = self.backup.join(self.written.replaced.to_string());
        self.written.replaced += 1;
        self.journal.log(&Step::Replaced {
            path: to.to_path_buf(),
            keep: keep.clone(),
        })?;
        copy_file(to, &keep, tm.permissions().mode() & 0o7777)
            .context("keeping a replaced file")?;
        copy_file(from, to, mode).context("writing a carried file")
    }

    /// Make the file `to` (none is there) with `bytes`, mode `mode`.
    fn create_with(&mut self, to: &Path, bytes: &[u8], mode: u32) -> Result<()> {
        if let Some(parent) = to.parent() {
            self.make_dirs(parent)?;
        }
        self.journal.log(&Step::Created {
            path: to.to_path_buf(),
        })?;
        write_file(to, bytes, mode)
    }

    /// Append the lines of `lines` that `to` lacks (made when it is not there).
    fn append_missing(&mut self, to: &Path, lines: &[String]) -> Result<()> {
        let existing = std::fs::read_to_string(to).ok();
        let have: BTreeSet<&str> = existing
            .as_deref()
            .map(|t| t.lines().map(str::trim).collect())
            .unwrap_or_default();
        let mut add: Vec<&str> = Vec::new();
        for l in lines {
            let t = l.trim();
            if !t.is_empty() && !have.contains(t) && !add.contains(&t) {
                add.push(t);
            }
        }
        if add.is_empty() {
            return Ok(());
        }
        let mut text = String::new();
        match existing {
            None => {
                for l in add {
                    text.push_str(l);
                    text.push('\n');
                }
                self.create_with(to, text.as_bytes(), 0o644)
            }
            Some(t) => {
                if !t.is_empty() && !t.ends_with('\n') {
                    text.push('\n');
                }
                for l in add {
                    text.push_str(l);
                    text.push('\n');
                }
                self.journal.log(&Step::Appended {
                    path: to.to_path_buf(),
                    len: t.len() as u64,
                    text: text.clone(),
                })?;
                let mut f = std::fs::OpenOptions::new()
                    .append(true)
                    .open(to)
                    .with_context(|| format!("appending to {}", to.display()))?;
                f.write_all(text.as_bytes())
                    .and_then(|()| f.sync_data())
                    .with_context(|| format!("appending to {}", to.display()))
            }
        }
    }
}

/// The path `rel` under `root`, refused when it leaves it, names a `.git` folder, or goes
/// through a link here (which could point anywhere).
pub fn safe_dest(root: &Path, rel: &Path) -> Result<PathBuf> {
    if !clean_rel(rel) || rel.components().any(|c| c.as_os_str() == ".git") {
        bail!("a carried file has a bad path");
    }
    let mut at = root.to_path_buf();
    let n = rel.components().count();
    for (i, c) in rel.components().enumerate() {
        at.push(c);
        match std::fs::symlink_metadata(&at) {
            Ok(m) if m.is_symlink() => bail!("{} is a link here; not written", at.display()),
            Ok(m) if i + 1 < n && !m.is_dir() => bail!("{} is not a folder here", at.display()),
            _ => {}
        }
    }
    Ok(at)
}

/// Where the session's dependencies go here.
pub struct Here<'a> {
    pub home: &'a Path,
    /// Every Claude Code profile folder here: never written as a home folder.
    pub profiles: &'a [PathBuf],
}

/// Whether the home-relative `rel` is a file in one of the folders `deps` carries (or, for a
/// `secret`, one whose secrets are restored though its files were left out).
fn in_carried_folder(rel: &Path, deps: &Deps, secret: bool) -> bool {
    folder_of(rel).is_ok_and(|f| {
        f != rel
            && (deps.folders.iter().any(|d| d.path == f)
                || (secret && deps.secret_folders.contains(&f)))
    })
}

/// Whether the folder `a` is, holds or is in one of `profiles`.
fn in_profile(a: &Path, profiles: &[PathBuf]) -> bool {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let a = canon(a);
    profiles
        .iter()
        .map(|p| canon(p))
        .any(|p| a.starts_with(&p) || p.starts_with(&a))
}

/// A home-relative path a move may write: a file in one of the folders the manifest carries
/// (never in a profile folder here), not [`sensitive`] unless `secret`.
fn home_dest(here: &Here<'_>, rel: &Path, deps: &Deps, secret: bool) -> Result<PathBuf> {
    if !clean_rel(rel) || !in_carried_folder(rel, deps, secret) {
        bail!("~/{} is not a place a move writes", rel.display());
    }
    if !secret && sensitive(rel) {
        bail!(
            "~/{} is a sensitive file; a move never carries it",
            rel.display()
        );
    }
    let folder = folder_of(rel).unwrap_or_default();
    if in_profile(&here.home.join(folder), here.profiles) {
        bail!("~/{} is in a Claude Code profile here", rel.display());
    }
    safe_dest(here.home, rel)
}

/// Where the env file `e` the session uses is here (its real file, when it is a link to one in
/// the home folder, as with stow or chezmoi), else why its keys are not restored: an env file
/// directly in the home folder with an env file's name, or one in a carried folder, with valid
/// key names.
fn env_dest(here: &Here<'_>, e: &EnvNeed, deps: &Deps) -> Result<PathBuf, String> {
    let rel = &e.path;
    let name = rel
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let single = rel.components().count() == 1;
    let placed = clean_rel(rel)
        && ((single && envfile::env_name(&name))
            || (!single && in_carried_folder(rel, deps, true)));
    if !placed {
        return Err("not a place a move writes".into());
    }
    if let Some(k) = e.keys.iter().find(|k| !valid_name(k)) {
        return Err(format!("{k:?} is not a variable name"));
    }
    if let Some(parent) = rel.parent().filter(|p| !p.as_os_str().is_empty()) {
        safe_dest(here.home, parent).map_err(|e| format!("{e:#}"))?;
    }
    let at = here.home.join(rel);
    if in_profile(&at, here.profiles) {
        return Err("in a Claude Code profile here".into());
    }
    let Ok(m) = std::fs::symlink_metadata(&at) else {
        return Ok(at);
    };
    if m.is_file() {
        return Ok(at);
    }
    if !m.is_symlink() {
        return Err("not a file here".into());
    }
    // A link: followed to its real file when that is in the home folder, in no place a move
    // never writes.
    let real = at
        .canonicalize()
        .map_err(|_| "a link to a file that is not there".to_owned())?;
    let home = here
        .home
        .canonicalize()
        .unwrap_or_else(|_| here.home.to_path_buf());
    let real_rel = real
        .strip_prefix(&home)
        .map_err(|_| "a link to outside the home folder".to_owned())?;
    let never = matches!(folder_of(real_rel), Err(None))
        || real_rel.components().any(|c| c.as_os_str() == ".git")
        || in_profile(&real, here.profiles);
    if never {
        return Err("a link to a place a move never writes".into());
    }
    if !std::fs::metadata(&real).is_ok_and(|m| m.is_file()) {
        return Err("a link to something that is not a file".into());
    }
    Ok(real)
}

/// Copy `from` to `to` (mode `mode`, its modification time kept) through a temporary file
/// beside it.
fn copy_file(from: &Path, to: &Path, mode: u32) -> Result<()> {
    let tmp = temp_of(to);
    let _ = std::fs::remove_file(&tmp);
    let res = (|| -> Result<()> {
        std::fs::copy(from, &tmp)?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
        let f = std::fs::File::options().write(true).open(&tmp)?;
        if let Ok(t) = std::fs::metadata(from).and_then(|m| m.modified()) {
            f.set_modified(t)?;
        }
        f.sync_all()?;
        std::fs::rename(&tmp, to)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

fn same_bytes(a: &Path, b: &Path) -> bool {
    matches!((std::fs::read(a), std::fs::read(b)), (Ok(x), Ok(y)) if x == y)
}

/// Merge the carried home files `rels` from `src` (each placed with `place`): a missing one is
/// written, the same one left, one older here replaced (the old copy kept, its mode and time
/// too), one newer here kept.
fn merge_home(
    src: &Path,
    rels: &[PathBuf],
    place: &dyn Fn(&Path) -> Result<PathBuf>,
    run: &mut Run<'_>,
) -> Result<()> {
    for rel in rels {
        run.go_on()?;
        let from = src.join(rel);
        let Ok(fm) = std::fs::metadata(&from) else {
            continue;
        };
        let to = place(rel)?;
        let mode = super::pack::carried_mode(fm.permissions().mode());
        match std::fs::symlink_metadata(&to) {
            Ok(tm) if tm.is_file() => {
                if same_bytes(&to, &from) {
                    continue;
                }
                let newer_here = match (tm.modified(), fm.modified()) {
                    (Ok(t), Ok(f)) => t >= f,
                    _ => true,
                };
                if newer_here {
                    run.written.kept_newer += 1;
                    continue;
                }
                run.replace(&from, &to, &tm, mode)?;
            }
            Ok(_) => bail!("{} is not a file here; not replaced", to.display()),
            Err(_) => run.create_copy(&from, &to, mode)?,
        }
    }
    Ok(())
}

/// `machine` as a file name's part.
fn name_part(machine: &str) -> String {
    let s: String = machine
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if s.is_empty() {
        "elsewhere".into()
    } else {
        s
    }
}

/// The name of the session's `n`th different copy (from 0) of the memory file `rel` from
/// `machine`: `notes.md` → `notes.from-laptop.md` (then `notes.from-laptop-2.md`). One per
/// machine and copy, updated by a later move.
fn copy_name(rel: &Path, machine: &str, n: usize) -> PathBuf {
    let name = rel
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_owned(), Some(e.to_owned())),
        _ => (name.clone(), None),
    };
    let m = name_part(machine);
    let mut new = if n == 0 {
        format!("{stem}.from-{m}")
    } else {
        format!("{stem}.from-{m}-{}", n + 1)
    };
    if let Some(e) = ext {
        new.push('.');
        new.push_str(&e);
    }
    rel.with_file_name(new)
}

/// The folder in the profile `cfg` where the rules from `machine` that differ from this
/// machine's are kept: beside `rules/`, not in it, so Claude Code loads only this machine's.
pub fn rules_copies(cfg: &Path, machine: &str) -> PathBuf {
    cfg.join(format!("rules.from-{}", name_part(machine)))
}

const INDEX: &str = "MEMORY.md";

/// Merge carried memory or rules files (`rels` from `src` into `dest`; for memory each is
/// `<n>/<file>`) without losing an entry of either side: a missing one is written, the same one
/// left, and one that differs here is kept, the session's copy written (or updated) in `copies`:
/// for memory beside it ([`copy_name`]) with a line in the index (`MEMORY.md`, which itself
/// gets the session's lines it lacks), for rules at the same path under [`rules_copies`].
fn merge_profile(
    src: &Path,
    rels: &[PathBuf],
    dest: &Path,
    copies: &Path,
    memory: bool,
    from: &str,
    run: &mut Run<'_>,
) -> Result<()> {
    let kind = if memory { "memory" } else { "rules" };
    let mut index: Vec<String> = Vec::new();
    for packed in rels {
        run.go_on()?;
        let (n, rel): (usize, PathBuf) = if memory {
            let mut c = packed.components();
            let n = c
                .next()
                .and_then(|c| c.as_os_str().to_str()?.parse().ok())
                .unwrap_or(0);
            (n, c.collect())
        } else {
            (0, packed.clone())
        };
        if !clean_rel(&rel) {
            bail!("a carried {kind} file has a bad path");
        }
        let from_file = src.join(packed);
        let Ok(fm) = std::fs::metadata(&from_file) else {
            continue;
        };
        let to = safe_dest(dest, &rel)?;
        let mode = super::pack::carried_mode(fm.permissions().mode());
        match std::fs::symlink_metadata(&to) {
            Err(_) => run.create_copy(&from_file, &to, mode)?,
            Ok(m) if !m.is_file() => bail!("{} is not a file here", to.display()),
            Ok(_) if same_bytes(&to, &from_file) => {}
            Ok(_) if memory && rel == Path::new(INDEX) => {
                let text = std::fs::read_to_string(&from_file).unwrap_or_default();
                let lines: Vec<String> = text.lines().map(str::to_owned).collect();
                run.append_missing(&to, &lines)?;
            }
            Ok(_) => {
                let name = if memory {
                    copy_name(&rel, from, n)
                } else {
                    rel.clone()
                };
                let at = safe_dest(copies, &name)?;
                match std::fs::symlink_metadata(&at) {
                    Err(_) => run.create_copy(&from_file, &at, mode)?,
                    Ok(m) if !m.is_file() => bail!("{} is not a file here", at.display()),
                    Ok(_) if same_bytes(&at, &from_file) => {}
                    Ok(m) => run.replace(&from_file, &at, &m, mode)?,
                }
                let shown = if memory {
                    Path::new("memory").join(&name)
                } else {
                    PathBuf::from(
                        copies
                            .file_name()
                            .map(|f| f.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                    )
                    .join(&name)
                };
                if !run.written.copies.contains(&shown) {
                    run.written.copies.push(shown);
                }
                if memory {
                    index.push(format!(
                        "- [{} from {from}]({}): {from}'s copy, which differs from this \
                         machine's",
                        rel.display(),
                        name.display()
                    ));
                }
            }
        }
    }
    if memory && !index.is_empty() {
        let at = safe_dest(dest, Path::new(INDEX))?;
        run.append_missing(&at, &index)?;
    }
    Ok(())
}

/// Where the carried parts go.
pub struct Dests<'a> {
    pub here: Here<'a>,
    /// The project memory folder here.
    pub memory: &'a Path,
    /// The profile's folder here.
    pub cfg: &'a Path,
}

/// Merge the pack's `home/`, `memory/` and `rules/` (unpacked in `dir`) in, from the machine
/// `from`.
pub fn merge_carried(
    deps: &Deps,
    dir: &Path,
    to: &Dests<'_>,
    from: &str,
    run: &mut Run<'_>,
) -> Result<()> {
    merge_home(
        &dir.join("home"),
        &deps.home_files,
        &|rel| home_dest(&to.here, rel, deps, false),
        run,
    )?;
    merge_profile(
        &dir.join("memory"),
        &deps.memory,
        to.memory,
        to.memory,
        true,
        from,
        run,
    )?;
    let rules = to.cfg.join("rules");
    let copies = rules_copies(to.cfg, from);
    merge_profile(
        &dir.join("rules"),
        &deps.rules,
        &rules,
        &copies,
        false,
        from,
        run,
    )
}

/// The secrets to write here, read from Deploy (held in memory only).
#[derive(Default)]
pub struct SecretPlan {
    files: Vec<(PathBuf, PathBuf, Secret)>,
    env: Vec<(PathBuf, PathBuf, BTreeMap<String, Secret>)>,
    /// Env files to make, empty, so sourcing them works (the session needs none of their keys
    /// that this machine lacks).
    empty_env: Vec<PathBuf>,
    /// Env files whose keys are not restored, and why.
    env_skipped: Vec<(PathBuf, String)>,
}

/// `s` as one shell word (single-quoted when it needs to be).
fn shell_word(s: &str) -> String {
    let plain = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_./:@%+=,-".contains(c));
    if plain {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// What a move says when the Deploy collection lacks what the session needs, and the command
/// that adds it on the source.
fn missing_message(files: &[PathBuf], keys: &[(PathBuf, Vec<String>)], from: &str) -> String {
    let mut what = Vec::new();
    let mut cmd = format!("pooltime secrets add {DEPLOY}");
    for (path, names) in keys {
        what.push(format!("{} (from ~/{})", names.join(", "), path.display()));
        cmd.push_str(&format!(
            " --env {}",
            shell_word(&format!("~/{}:{}", path.display(), names.join(",")))
        ));
    }
    for f in files {
        what.push(format!("file ~/{}", f.display()));
        cmd.push_str(&format!(
            " --file {}",
            shell_word(&format!("~/{}", f.display()))
        ));
    }
    format!(
        "the session needs secrets that are not in Bitwarden's {DEPLOY} collection: {}. \
         Nothing was copied, and the session stays on {from}. On {from}, in your own terminal, run: \
         {cmd} ; it unlocks your Bitwarden itself (Touch ID or your master password). Then move \
         the session again",
        what.join("; ")
    )
}

/// Check that every secret the session needs is here already or in Deploy (read with `read`,
/// only when one is needed), and hold the ones to write. Missing ones fail with
/// [`missing_message`]; an env file that can't be written here (a link out of the home folder)
/// is left, and said in the note.
pub fn plan_secrets(
    deps: &Deps,
    here: &Here<'_>,
    from: &str,
    read: &dyn Fn() -> Result<Entries>,
) -> Result<SecretPlan> {
    let mut need_files = Vec::new();
    for rel in &deps.secret_files {
        let to = home_dest(here, rel, deps, true)?;
        if std::fs::symlink_metadata(&to).is_err() {
            need_files.push((rel.clone(), to));
        }
    }
    let mut need_keys = Vec::new();
    let mut plan = SecretPlan::default();
    for e in &deps.env_files {
        let to = match env_dest(here, e, deps) {
            Ok(to) => to,
            Err(why) => {
                plan.env_skipped.push((e.path.clone(), why));
                continue;
            }
        };
        let have = std::fs::read_to_string(&to)
            .map(|t| envfile::names(&t))
            .unwrap_or_default();
        let lacking: Vec<String> = e
            .keys
            .iter()
            .filter(|k| !have.contains(k))
            .cloned()
            .collect();
        if !lacking.is_empty() {
            need_keys.push((e.path.clone(), to, lacking));
        } else if std::fs::symlink_metadata(&to).is_err() {
            plan.empty_env.push(to);
        }
    }
    if need_files.is_empty() && need_keys.is_empty() {
        return Ok(plan);
    }
    let entries = read().map_err(|e| {
        anyhow!(
            "the session needs secrets from Bitwarden's {DEPLOY} collection, and reading it here \
             failed: {e:#}. Nothing was copied, and the session stays on {from}"
        )
    })?;
    let mut miss_files = Vec::new();
    for (rel, to) in need_files {
        match entries.files.get(&file_item_name(&rel)) {
            Some(v) => plan.files.push((rel, to, v.clone())),
            None => miss_files.push(rel),
        }
    }
    let mut miss_keys = Vec::new();
    for (rel, to, names) in need_keys {
        let (got, lack): (Vec<String>, Vec<String>) = names
            .into_iter()
            .partition(|n| entries.keys.get(n).is_some());
        if !lack.is_empty() {
            miss_keys.push((rel.clone(), lack));
        }
        let values: BTreeMap<String, Secret> = got
            .into_iter()
            .filter_map(|n| entries.keys.get(&n).cloned().map(|v| (n, v)))
            .collect();
        plan.env.push((rel, to, values));
    }
    if !miss_files.is_empty() || !miss_keys.is_empty() {
        bail!("{}", missing_message(&miss_files, &miss_keys, from));
    }
    Ok(plan)
}

/// The env files of a moved checkout to write ([`plan_checkout_env`]).
#[derive(Default)]
pub struct CheckoutEnv {
    /// Relative to the checkout, where it is, the keys to merge in.
    env: Vec<(PathBuf, PathBuf, BTreeMap<String, Secret>)>,
    /// Env files to make, empty (this machine's copy has every key, or none was named).
    empty: Vec<PathBuf>,
}

impl CheckoutEnv {
    pub fn is_empty(&self) -> bool {
        self.env.is_empty() && self.empty.is_empty()
    }
}

/// Plan the env files of the session's checkout `wt` (`envs`, relative to it; never copied
/// with its work tree): the keys each lacks here, read from Deploy (with `read`, only when one
/// is lacking). A key Deploy doesn't have fails the move, naming it and the one command that adds
/// it from the source machine `from`; nothing is written here.
pub fn plan_checkout_env(
    wt: &Path,
    envs: &[EnvNeed],
    from: &str,
    read: &dyn Fn() -> Result<Entries>,
) -> Result<CheckoutEnv> {
    let mut plan = CheckoutEnv::default();
    let mut need = Vec::new();
    for e in envs {
        if let Some(k) = e.keys.iter().find(|k| !valid_name(k)) {
            tracing::warn!(key = %k, "an env file's key is not a variable name; its keys are not restored");
            continue;
        }
        let to = safe_dest(wt, &e.path)
            .context("an env file of the session's checkout has no place here")?;
        let have = std::fs::read_to_string(&to)
            .map(|t| envfile::names(&t))
            .unwrap_or_default();
        let lacking: Vec<String> = e
            .keys
            .iter()
            .filter(|k| !have.contains(k))
            .cloned()
            .collect();
        if !lacking.is_empty() {
            need.push((e.path.clone(), to, lacking));
        } else if std::fs::symlink_metadata(&to).is_err() {
            plan.empty.push(to);
        }
    }
    if need.is_empty() {
        return Ok(plan);
    }
    let entries = read().map_err(|e| {
        anyhow!(
            "the session's checkout has env files whose keys come from Bitwarden's {DEPLOY} \
             collection, and reading it here failed: {e:#}. Nothing was kept, and the session \
             stays on {from}"
        )
    })?;
    let mut missing = Vec::new();
    for (rel, to, names) in need {
        let (got, lack): (Vec<String>, Vec<String>) = names
            .into_iter()
            .partition(|n| entries.keys.get(n).is_some());
        if !lack.is_empty() {
            missing.push((rel.clone(), lack));
        }
        let values: BTreeMap<String, Secret> = got
            .into_iter()
            .filter_map(|n| entries.keys.get(&n).cloned().map(|v| (n, v)))
            .collect();
        plan.env.push((rel, to, values));
    }
    if !missing.is_empty() {
        let mut what = Vec::new();
        let mut cmd = format!("pooltime secrets add {DEPLOY}");
        for (rel, names) in &missing {
            what.push(format!(
                "{} (from {} in its checkout)",
                names.join(", "),
                rel.display()
            ));
            cmd.push_str(&format!(
                " --env {}",
                shell_word(&format!("{}:{}", rel.display(), names.join(",")))
            ));
        }
        bail!(
            "the session's checkout needs keys that are not in Bitwarden's {DEPLOY} collection: \
             {}. Nothing was kept, and the session stays on {from}. On {from}, unlock your \
             Bitwarden (export BW_SESSION=\"$(bw unlock --raw)\") and run, in the session's \
             checkout: {cmd} ; then move the session again",
            what.join("; ")
        );
    }
    Ok(plan)
}

/// Write the planned env files of the checkout (keys merged in, 0600; or made empty), each
/// change journaled first. No value is ever logged.
pub fn write_checkout_env(plan: CheckoutEnv, tag: &str, run: &mut Run<'_>) -> Result<()> {
    for (rel, to, values) in plan.env {
        run.go_on()?;
        let existing = std::fs::read_to_string(&to).ok();
        let (added, text) = envfile::merge(existing.as_deref(), &values, tag);
        let Some(text) = text else { continue };
        match existing {
            Some(_) => {
                let mode = std::fs::metadata(&to)
                    .map(|m| m.permissions().mode() & 0o7777)
                    .unwrap_or(0o600);
                run.journal.log(&Step::EnvMerged {
                    path: to.clone(),
                    mode,
                })?;
                write_file(&to, text.as_bytes(), 0o600)
                    .with_context(|| format!("restoring keys into {}", rel.display()))?;
            }
            None => run
                .create_with(&to, text.as_bytes(), 0o600)
                .with_context(|| format!("restoring keys into {}", rel.display()))?,
        }
        run.written.checkout_env.push((rel, added));
    }
    for to in plan.empty {
        if std::fs::symlink_metadata(&to).is_err() {
            run.create_with(&to, b"", 0o600)
                .context("making an env file")?;
        }
    }
    Ok(())
}

/// Write the planned secrets (files 0600, env keys merged into their file, 0600), each change
/// journaled first. No value is ever logged.
pub fn write_secrets(plan: SecretPlan, tag: &str, run: &mut Run<'_>) -> Result<()> {
    run.written.env_skipped = plan.env_skipped;
    for (rel, to, b64) in plan.files {
        run.go_on()?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64.expose().trim())
            .map_err(|_| anyhow!("Deploy's item for ~/{} is not base64", rel.display()))?;
        if std::fs::symlink_metadata(&to).is_ok() {
            continue;
        }
        run.create_with(&to, &bytes, 0o600)
            .with_context(|| format!("restoring ~/{}", rel.display()))?;
        run.written.secret_files.push(rel);
    }
    for (rel, to, values) in plan.env {
        run.go_on()?;
        let existing = std::fs::read_to_string(&to).ok();
        let (added, text) = envfile::merge(existing.as_deref(), &values, tag);
        let Some(text) = text else { continue };
        match existing {
            Some(_) => {
                let mode = std::fs::metadata(&to)
                    .map(|m| m.permissions().mode() & 0o7777)
                    .unwrap_or(0o600);
                run.journal.log(&Step::EnvMerged {
                    path: to.clone(),
                    mode,
                })?;
                write_file(&to, text.as_bytes(), 0o600)
                    .with_context(|| format!("restoring keys into ~/{}", rel.display()))?;
            }
            None => run
                .create_with(&to, text.as_bytes(), 0o600)
                .with_context(|| format!("restoring keys into ~/{}", rel.display()))?,
        }
        run.written.env_keys.push((rel, added));
    }
    for to in plan.empty_env {
        if std::fs::symlink_metadata(&to).is_err() {
            run.create_with(&to, b"", 0o600)
                .context("making an env file")?;
        }
    }
    Ok(())
}

/// Whether the toolchain `name` ([`super::deps::TOOLCHAINS`]) is installed here, looking for
/// its programs on `PATH` and where Homebrew and SDK managers put them. On macOS `/usr/bin`'s
/// `java` and `python3` are stand-ins that need a JDK or the command line tools.
pub fn toolchain_here(name: &str) -> bool {
    let Some((_, _, programs)) = super::deps::TOOLCHAINS.iter().find(|(n, _, _)| *n == name) else {
        return true;
    };
    let home = crate::config::home_dir().unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    dirs.extend(
        [
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/usr/bin",
            "/bin",
            "/opt/homebrew/opt/openjdk/bin",
            "/usr/local/opt/openjdk/bin",
        ]
        .map(PathBuf::from),
    );
    dirs.push(home.join(".sdkman/candidates/java/current/bin"));
    dirs.push(home.join(".local/bin"));
    let mac = cfg!(target_os = "macos");
    programs.iter().any(|p| {
        if *p == "java" {
            if std::env::var_os("JAVA_HOME")
                .is_some_and(|j| Path::new(&j).join("bin/java").is_file())
            {
                return true;
            }
            if mac
                && Path::new("/Library/Java/JavaVirtualMachines")
                    .read_dir()
                    .is_ok_and(|mut d| d.next().is_some())
            {
                return true;
            }
        }
        dirs.iter().any(|d| {
            let f = d.join(p);
            let stand_in = mac && d == Path::new("/usr/bin") && (*p == "java" || *p == "python3");
            if stand_in && *p == "python3" {
                return f.is_file()
                    && Path::new("/Library/Developer/CommandLineTools/usr/bin/python3").is_file();
            }
            !stand_in && f.is_file()
        })
    })
}

/// What the resume note says about the session's dependencies: what came with it, what was
/// restored from Deploy, and what is missing here.
pub fn note(
    deps: &Deps,
    w: &Written,
    from: &str,
    missing_tools: &[PathBuf],
    missing_toolchains: &[String],
) -> String {
    let mut s = String::new();
    let mut carried: Vec<String> = deps
        .folders
        .iter()
        .map(|f| format!("`~/{}/` ({} files)", f.path.display(), f.files))
        .collect();
    if !deps.memory.is_empty() {
        carried.push("your project memory".into());
    }
    if !deps.rules.is_empty() {
        carried.push("the profile's rules".into());
    }
    if !carried.is_empty() {
        s.push_str(&format!(
            " These came with you from {from}, at the same paths: {}.",
            carried.join(", ")
        ));
        if w.kept_newer > 0 {
            s.push_str(&format!(
                " {} file{} newer on this machine {} kept.",
                w.kept_newer,
                if w.kept_newer == 1 { "" } else { "s" },
                if w.kept_newer == 1 { "was" } else { "were" }
            ));
        }
        if !w.copies.is_empty() {
            let list: Vec<String> = w
                .copies
                .iter()
                .map(|c| format!("`{}`", c.display()))
                .collect();
            s.push_str(&format!(
                " Memory and rules files that differ here were kept; your copies from {from} are \
                 at {} (in the profile folder; rules copies are outside `rules/`, so only this \
                 machine's rules apply).",
                list.join(", ")
            ));
        }
    }
    let mut restored: Vec<String> = w
        .secret_files
        .iter()
        .map(|f| format!("`~/{}`", f.display()))
        .collect();
    restored.extend(
        w.env_keys
            .iter()
            .filter(|(_, k)| !k.is_empty())
            .map(|(f, k)| format!("{} in `~/{}`", k.join(", "), f.display())),
    );
    if !restored.is_empty() {
        s.push_str(&format!(
            " Restored from Bitwarden's {DEPLOY} collection, where you had them: {}.",
            restored.join("; ")
        ));
    }
    let restored_keys: BTreeSet<&str> = w
        .env_keys
        .iter()
        .flat_map(|(_, k)| k.iter().map(String::as_str))
        .collect();
    let differs: Vec<&str> = deps
        .deploy_differs
        .iter()
        .map(String::as_str)
        .filter(|k| restored_keys.contains(k))
        .collect();
    if !differs.is_empty() {
        s.push_str(&format!(
            " {} in {DEPLOY} differ from the ones on {from}; this machine has {DEPLOY}'s (ask \
             the owner to update {DEPLOY} if those are stale).",
            differs.join(", ")
        ));
    }
    if !w.env_skipped.is_empty() {
        let list: Vec<String> = w
            .env_skipped
            .iter()
            .map(|(f, why)| format!("`~/{}` ({why})", f.display()))
            .collect();
        s.push_str(&format!(
            " Keys not restored into these env files: {}.",
            list.join(", ")
        ));
    }
    let (private, other): (Vec<&Skipped>, Vec<&Skipped>) =
        deps.not_carried.iter().partition(|k| k.why == PRIVATE_LEFT);
    if !private.is_empty() {
        let list: Vec<String> = private.iter().map(|k| format!("`{}`", k.path)).collect();
        s.push_str(&format!(
            " Private files left on {from} (not carried, and not needed by the move): {}.",
            list.join(", ")
        ));
    }
    if !other.is_empty() {
        let list: Vec<String> = other
            .iter()
            .map(|k| format!("`{}` ({})", k.path, k.why))
            .collect();
        s.push_str(&format!(
            " Not carried, still on {from}: {}.",
            list.join(", ")
        ));
    }
    if deps.deploy_not_compared {
        s.push_str(&format!(
            " {from} could not compare its env keys with {DEPLOY}'s in time; the ones restored \
             here are {DEPLOY}'s."
        ));
    }
    if !missing_tools.is_empty() {
        let list: Vec<String> = missing_tools
            .iter()
            .map(|t| format!("`{}`", t.display()))
            .collect();
        s.push_str(&format!(
            " Build output you ran is not here yet (rebuild it before you use it): {}.",
            list.join(", ")
        ));
    }
    if !missing_toolchains.is_empty() {
        s.push_str(&format!(
            " Not installed on this machine, and needed by your commands: {} (ask the owner to \
             install it).",
            missing_toolchains.join(", ")
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::agent::moves::deps::{EnvNeed, Folder};

    fn put(p: &Path, body: &[u8]) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    fn chmod(p: &Path, m: u32) {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    }

    fn age(p: &Path, secs: u64) {
        let t = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
        std::fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }

    fn folder(p: &str) -> Folder {
        Folder {
            path: p.into(),
            ..Folder::default()
        }
    }

    fn deps() -> Deps {
        Deps {
            folders: vec![folder(".st")],
            secret_files: vec![".st/signing".into()],
            env_files: vec![EnvNeed {
                path: ".infra.env".into(),
                keys: vec!["A".into(), "B".into()],
            }],
            ..Deps::default()
        }
    }

    /// A restore's run in `tmp` (its journal at `tmp/j`).
    struct Fixture {
        journal: Journal,
        cancel: AtomicBool,
        written: Written,
        backup: PathBuf,
    }

    impl Fixture {
        fn new(tmp: &Path) -> Fixture {
            let jpath = tmp.join("j");
            Fixture {
                journal: Journal::open(&jpath).unwrap(),
                cancel: AtomicBool::new(false),
                written: Written::default(),
                backup: tmp.join("replaced"),
            }
        }

        fn run(&mut self) -> Run<'_> {
            Run {
                journal: &mut self.journal,
                cancel: &self.cancel,
                written: &mut self.written,
                backup: &self.backup,
            }
        }
    }

    fn here(home: &Path) -> Here<'_> {
        Here {
            home,
            profiles: &[],
        }
    }

    #[test]
    fn missing_secrets_stop_the_move_naming_only_names() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        put(&home.join(".infra.env"), b"export A=here\nexport OTHER=x\n");
        let read = || {
            Ok(Entries {
                keys: crate::secrets::Keys::from(BTreeMap::from([(
                    "UNRELATED".to_owned(),
                    Secret::new("VALUE-FAKE"),
                )])),
                files: BTreeMap::new(),
            })
        };
        let err = match plan_secrets(&deps(), &here(home), "laptop", &read) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("planned with secrets missing"),
        };
        assert!(
            err.contains("B (from ~/.infra.env); file ~/.st/signing"),
            "{err}"
        );
        assert!(
            err.contains(
                "pooltime secrets add Deploy --env '~/.infra.env:B' --file '~/.st/signing'"
            ),
            "{err}"
        );
        assert!(err.contains("stays on laptop"), "{err}");
        assert!(
            err.contains("in your own terminal, run: pooltime secrets add")
                && err.contains("it unlocks your Bitwarden itself")
                && !err.contains("BW_SESSION"),
            "{err}"
        );
        assert!(!err.contains("A,") && !err.contains("VALUE-FAKE") && !err.contains("here"));
        assert!(!home.join(".st/signing").exists());
        // All there already: Deploy is not even read.
        let mut d = deps();
        d.env_files[0].keys = vec!["A".into()];
        d.secret_files.clear();
        let never = || -> Result<Entries> { panic!("read") };
        assert!(plan_secrets(&d, &here(home), "laptop", &never).is_ok());
    }

    #[test]
    fn the_suggested_command_quotes_paths_for_the_shell() {
        let m = missing_message(
            &[PathBuf::from(".st/it's key")],
            &[(PathBuf::from(".my env.env"), vec!["A".into()])],
            "laptop",
        );
        assert!(
            m.contains(r"--env '~/.my env.env:A' --file '~/.st/it'\''s key'"),
            "{m}"
        );
    }

    fn fake_bw(
        items: serde_json::Value,
    ) -> (crate::secrets::bw::tests::Stub, crate::secrets::BwSource) {
        use crate::secrets::{bw::tests::Stub, BwSource, Creds};
        let stub = Stub::new();
        stub.put("items.json", &items.to_string());
        let src = BwSource::with_program(
            stub.bw(),
            stub.state(),
            Creds {
                client_id: Secret::new("user.ID-FAKE"),
                client_secret: Secret::new("SECRET-FAKE"),
                password: Secret::new("PW-FAKE"),
            },
        );
        (stub, src)
    }

    #[test]
    fn secrets_are_restored_from_a_fake_bw_and_an_undo_puts_back_exactly_what_was_there() {
        use crate::secrets::SecretSource;
        let key = [9u8, 0, 255, 1];
        let b64 = base64::engine::general_purpose::STANDARD.encode(key);
        let (_stub, src) = fake_bw(serde_json::json!([
            {"name": "B", "type": 1, "collectionIds": ["c-deploy"], "login": {"password": "VALUE-B-FAKE"}},
            {"name": "file:~/.st/signing", "type": 2, "collectionIds": ["c-deploy"], "notes": b64},
        ]));
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        // No line end at its end, and readable by others: both come back as they were.
        let before = "export A=here\nexport OTHER=x";
        put(&home.join(".infra.env"), before.as_bytes());
        chmod(&home.join(".infra.env"), 0o644);
        let read = || src.entries(DEPLOY);
        let plan = plan_secrets(&deps(), &here(&home), "laptop", &read).unwrap();
        let mut fx = Fixture::new(tmp.path());
        write_secrets(plan, "m1", &mut fx.run()).unwrap();
        let f = home.join(".st/signing");
        assert_eq!(std::fs::read(&f).unwrap(), key);
        assert_eq!(mode(&f), 0o600);
        assert_eq!(mode(&home.join(".st")), 0o700);
        let env = std::fs::read_to_string(home.join(".infra.env")).unwrap();
        assert!(env.starts_with("export A=here\nexport OTHER=x\n"), "{env}");
        assert!(env.contains("export B=VALUE-B-FAKE\n"), "{env}");
        assert_eq!(mode(&home.join(".infra.env")), 0o600);
        let w = fx.written.clone();
        assert_eq!(
            w.env_keys,
            [(PathBuf::from(".infra.env"), vec!["B".to_owned()])]
        );
        let mut d = deps();
        d.deploy_differs = vec!["B".into()];
        let n = note(&d, &w, "laptop", &[], &[]);
        assert!(n.contains("`~/.st/signing`; B in `~/.infra.env`"), "{n}");
        assert!(
            n.contains("B in Deploy differ from the ones on laptop"),
            "{n}"
        );
        d.deploy_not_compared = true;
        let n = note(&d, &w, "laptop", &[], &[]);
        assert!(
            n.contains("laptop could not compare its env keys with Deploy's in time"),
            "{n}"
        );
        assert!(!n.contains("VALUE"));
        // The journal alone (the record lost, as after a crash) takes it all back out.
        drop(fx);
        assert!(!std::fs::read_to_string(tmp.path().join("j"))
            .unwrap()
            .contains("VALUE"));
        undo_journal(&tmp.path().join("j"), "m1");
        assert!(!f.exists());
        assert!(!home.join(".st").exists(), "the folder it made goes too");
        assert_eq!(
            std::fs::read_to_string(home.join(".infra.env")).unwrap(),
            before
        );
        assert_eq!(mode(&home.join(".infra.env")), 0o644);
        assert!(!tmp.path().join("j").exists());
    }

    #[test]
    fn an_env_file_linked_elsewhere_in_the_home_folder_gets_the_keys_and_one_outside_is_left() {
        use crate::secrets::SecretSource;
        let (_stub, src) = fake_bw(serde_json::json!([
            {"name": "B", "type": 1, "collectionIds": ["c-deploy"], "login": {"password": "VALUE-B-FAKE"}},
        ]));
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        // As stow makes it: the real file in a dotfiles folder.
        put(&home.join("dotfiles/infra.env"), b"export A=here\n");
        std::os::unix::fs::symlink(home.join("dotfiles/infra.env"), home.join(".infra.env"))
            .unwrap();
        let mut d = deps();
        d.secret_files.clear();
        let read = || src.entries(DEPLOY);
        let plan = plan_secrets(&d, &here(&home), "laptop", &read).unwrap();
        let mut fx = Fixture::new(tmp.path());
        write_secrets(plan, "m1", &mut fx.run()).unwrap();
        assert!(std::fs::symlink_metadata(home.join(".infra.env"))
            .unwrap()
            .is_symlink());
        let real = std::fs::read_to_string(home.join("dotfiles/infra.env")).unwrap();
        assert!(real.contains("export B=VALUE-B-FAKE"), "{real}");
        drop(fx);
        undo_journal(&tmp.path().join("j"), "m1");
        assert_eq!(
            std::fs::read_to_string(home.join("dotfiles/infra.env")).unwrap(),
            "export A=here\n"
        );

        // A link out of the home folder (or into a place a move never writes) is left, and
        // said; the move goes on.
        let outside = tmp.path().join("outside.env");
        put(&outside, b"export A=here\n");
        for target in [outside.clone(), home.join(".ssh/x.env")] {
            put(&target, b"export A=here\n");
            let _ = std::fs::remove_file(home.join(".infra.env"));
            std::os::unix::fs::symlink(&target, home.join(".infra.env")).unwrap();
            let never = || -> Result<Entries> { panic!("read") };
            let plan = plan_secrets(&d, &here(&home), "laptop", &never).unwrap();
            let mut fx = Fixture::new(tmp.path());
            write_secrets(plan, "m1", &mut fx.run()).unwrap();
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "export A=here\n");
            let n = note(&d, &fx.written, "laptop", &[], &[]);
            assert!(
                n.contains("Keys not restored into these env files: `~/.infra.env` (a link to"),
                "{n}"
            );
        }
    }

    #[test]
    fn carried_files_merge_never_clobber_newer_ones_and_an_undo_restores_modes() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, home) = (tmp.path().join("d"), tmp.path().join("home"));
        let cfg = home.join(".claude-x");
        let mem = cfg.join("projects/-new-path/memory");
        put(&dir.join("home/.st/new/deep/x.json"), b"new");
        put(&dir.join("home/.st/old-here.sh"), b"from source");
        put(&dir.join("home/.st/newer-here.json"), b"from source");
        put(&home.join(".st/old-here.sh"), b"stale");
        chmod(&home.join(".st/old-here.sh"), 0o755);
        put(&home.join(".st/newer-here.json"), b"edited here");
        age(&home.join(".st/old-here.sh"), 3600);
        age(&dir.join("home/.st/newer-here.json"), 3600);
        let d = Deps {
            folders: vec![folder(".st")],
            home_files: vec![
                ".st/new/deep/x.json".into(),
                ".st/old-here.sh".into(),
                ".st/newer-here.json".into(),
            ],
            ..Deps::default()
        };
        let mut fx = Fixture::new(tmp.path());
        let to = Dests {
            here: here(&home),
            memory: &mem,
            cfg: &cfg,
        };
        merge_carried(&d, &dir, &to, "laptop", &mut fx.run()).unwrap();
        assert_eq!(
            std::fs::read(home.join(".st/new/deep/x.json")).unwrap(),
            b"new"
        );
        assert_eq!(
            std::fs::read(home.join(".st/old-here.sh")).unwrap(),
            b"from source"
        );
        assert_eq!(
            std::fs::read(home.join(".st/newer-here.json")).unwrap(),
            b"edited here"
        );
        assert_eq!(fx.written.kept_newer, 1);
        assert_eq!(fx.written.replaced, 1);
        drop(fx);
        undo_journal(&tmp.path().join("j"), "m1");
        assert!(!home.join(".st/new").exists(), "the folders it made go");
        assert_eq!(
            std::fs::read(home.join(".st/old-here.sh")).unwrap(),
            b"stale"
        );
        assert_eq!(mode(&home.join(".st/old-here.sh")), 0o755, "still runnable");
    }

    #[test]
    fn an_abort_stops_a_restore_between_files() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, home) = (tmp.path().join("d"), tmp.path().join("home"));
        put(&dir.join("home/.st/a"), b"a");
        let d = Deps {
            folders: vec![folder(".st")],
            home_files: vec![".st/a".into()],
            ..Deps::default()
        };
        let mut fx = Fixture::new(tmp.path());
        fx.cancel.store(true, Ordering::SeqCst);
        let to = Dests {
            here: here(&home),
            memory: &tmp.path().join("m"),
            cfg: &tmp.path().join("c"),
        };
        let err = merge_carried(&d, &dir, &to, "laptop", &mut fx.run()).unwrap_err();
        assert!(err.to_string().contains("aborted"), "{err}");
        assert!(!home.join(".st/a").exists());
    }

    #[test]
    fn memory_and_rules_keep_both_sides() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, home) = (tmp.path().join("d"), tmp.path().join("home"));
        let cfg = home.join(".claude-x");
        let mem = cfg.join("projects/-new-path/memory");
        put(
            &dir.join("memory/0/MEMORY.md"),
            b"- [a](a.md)\n- [b](b.md)\n",
        );
        put(&dir.join("memory/0/a.md"), b"a from the laptop");
        put(&dir.join("memory/1/a.md"), b"a from another copy");
        put(&dir.join("memory/0/b.md"), b"b");
        put(&dir.join("rules/r.md"), b"rule from the laptop");
        let index_here = "- [a](a.md)\n- [here](here.md)";
        put(&mem.join("MEMORY.md"), index_here.as_bytes());
        put(&mem.join("a.md"), b"a here");
        put(&cfg.join("rules/r.md"), b"rule here");
        let d = Deps {
            memory: vec![
                "0/MEMORY.md".into(),
                "0/a.md".into(),
                "0/b.md".into(),
                "1/a.md".into(),
            ],
            rules: vec!["r.md".into()],
            ..Deps::default()
        };
        let mut fx = Fixture::new(tmp.path());
        let to = Dests {
            here: here(&home),
            memory: &mem,
            cfg: &cfg,
        };
        merge_carried(&d, &dir, &to, "lap top", &mut fx.run()).unwrap();
        let read = |p: &Path| std::fs::read_to_string(p).unwrap();
        assert_eq!(read(&mem.join("a.md")), "a here");
        assert_eq!(read(&mem.join("a.from-lap-top.md")), "a from the laptop");
        assert_eq!(
            read(&mem.join("a.from-lap-top-2.md")),
            "a from another copy"
        );
        assert_eq!(read(&mem.join("b.md")), "b");
        assert_eq!(read(&cfg.join("rules/r.md")), "rule here");
        // A rules copy is outside `rules/`: Claude Code applies only this machine's.
        assert_eq!(
            read(&cfg.join("rules.from-lap-top/r.md")),
            "rule from the laptop"
        );
        assert_eq!(std::fs::read_dir(cfg.join("rules")).unwrap().count(), 1);
        let index = read(&mem.join("MEMORY.md"));
        assert!(
            index.starts_with("- [a](a.md)\n- [here](here.md)\n- [b](b.md)\n"),
            "{index}"
        );
        assert!(index.contains("(a.from-lap-top.md)"), "{index}");
        assert!(index.contains("(a.from-lap-top-2.md)"), "{index}");
        assert_eq!(index.matches("- [a](a.md)").count(), 1, "{index}");
        let n = note(
            &Deps {
                memory: vec!["0/a.md".into()],
                ..Deps::default()
            },
            &fx.written,
            "laptop",
            &[],
            &[],
        );
        assert!(n.contains("`memory/a.from-lap-top.md`"), "{n}");
        assert!(n.contains("`rules.from-lap-top/r.md`"), "{n}");
        assert!(n.contains("only this machine's rules apply"), "{n}");
        // A later move from the same machine with a changed copy updates its one copy (no
        // `-3`), and the index is not touched again.
        let before = read(&mem.join("MEMORY.md"));
        put(&dir.join("memory/0/a.md"), b"a from the laptop, later");
        std::fs::create_dir_all(tmp.path().join("again")).unwrap();
        let mut again = Fixture::new(&tmp.path().join("again"));
        merge_carried(&d, &dir, &to, "lap top", &mut again.run()).unwrap();
        assert_eq!(read(&mem.join("MEMORY.md")), before);
        assert_eq!(
            read(&mem.join("a.from-lap-top.md")),
            "a from the laptop, later"
        );
        assert!(!mem.join("a.from-lap-top-3.md").exists());
        drop(again);
        assert!(undo_journal(&tmp.path().join("again/j"), "m2"));
        assert_eq!(read(&mem.join("a.from-lap-top.md")), "a from the laptop");
        // Undone: as it was.
        drop(fx);
        assert!(undo_journal(&tmp.path().join("j"), "m1"));
        assert_eq!(read(&mem.join("MEMORY.md")), index_here);
        assert!(!mem.join("a.from-lap-top.md").exists());
        assert!(!mem.join("b.md").exists());
        assert!(!cfg.join("rules.from-lap-top").exists());
    }

    #[test]
    fn an_undo_cleans_what_a_crash_left_and_keeps_what_it_cannot_put_back() {
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        // A crash mid-write: the journal says the file was to be made, and its temporary file
        // (with the secret's bytes) is there.
        let to = t.join(".st/signing");
        put(&temp_of(&to), b"SECRET-BYTES-FAKE");
        let j = t.join("j");
        let mut journal = Journal::open(&j).unwrap();
        journal.log(&Step::Created { path: to.clone() }).unwrap();
        assert!(undo_journal(&j, "m1"));
        assert!(!temp_of(&to).exists());
        // Appended lines come out, and only them: a line added after them stays.
        let index = t.join("MEMORY.md");
        put(&index, b"- mine\n");
        let mut fx = Fixture::new(t);
        fx.run()
            .append_missing(&index, &["- carried".to_owned()])
            .unwrap();
        drop(fx);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&index)
            .unwrap()
            .write_all(b"- added later\n")
            .unwrap();
        assert!(undo_journal(&j, "m1"));
        assert_eq!(
            std::fs::read_to_string(&index).unwrap(),
            "- mine\n- added later\n"
        );
        // A replaced file that can't go back (its folder is gone): the journal and the old copy
        // stay.
        let keep = t.join("replaced/0");
        put(&keep, b"old");
        let mut journal = Journal::open(&j).unwrap();
        journal
            .log(&Step::Replaced {
                path: t.join("gone/x"),
                keep: keep.clone(),
            })
            .unwrap();
        assert!(!undo_journal(&j, "m1"));
        assert!(j.exists() && keep.exists());
    }

    #[test]
    fn nothing_is_written_outside_carried_places_or_through_links() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let d = Deps {
            folders: vec![folder(".st"), folder(".config/app")],
            ..Deps::default()
        };
        for bad in [
            ".ssh/authorized_keys",
            ".zshrc",
            ".claude/settings.json",
            ".pooltime/x",
            "../x",
            ".st/.git/hooks/x",
            ".other/x",
            ".config/other/x",
            ".st",
        ] {
            assert!(
                home_dest(&here(home), Path::new(bad), &d, false).is_err(),
                "{bad}"
            );
        }
        assert!(home_dest(&here(home), Path::new(".config/app/c.toml"), &d, false).is_ok());
        // A folder left out of the pack still gets its secrets, and only them.
        let left = Deps {
            secret_folders: vec![".big".into()],
            ..Deps::default()
        };
        assert!(home_dest(&here(home), Path::new(".big/api.key"), &left, true).is_ok());
        assert!(home_dest(&here(home), Path::new(".big/data.bin"), &left, false).is_err());
        assert!(
            home_dest(&here(home), Path::new(".st/id_rsa"), &d, false).is_err(),
            "sensitive, not as a file"
        );
        assert!(home_dest(&here(home), Path::new(".st/id_rsa"), &d, true).is_ok());
        // A profile folder here is never written, whatever its name.
        let profiles = [home.join(".st")];
        let h = Here {
            home,
            profiles: &profiles,
        };
        assert!(home_dest(&h, Path::new(".st/a"), &d, false).is_err());
        assert!(env_dest(
            &h,
            &EnvNeed {
                path: ".st/vars".into(),
                keys: vec!["A".into()],
            },
            &d
        )
        .is_err());
        // An env file must be listed in a place a move writes, with variable names.
        let env = |p: &str, k: &str| EnvNeed {
            path: p.into(),
            keys: vec![k.into()],
        };
        assert!(env_dest(&here(home), &env(".zshrc", "A"), &d).is_err());
        assert!(env_dest(&here(home), &env(".x.env", "not-a-name"), &d).is_err());
        assert!(env_dest(&here(home), &env(".x.env", "A"), &d).is_ok());
        assert!(env_dest(&here(home), &env(".st/vars", "A"), &d).is_ok());
        assert!(env_dest(&here(home), &env(".other/vars", "A"), &d).is_err());
        std::fs::create_dir_all(home.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(home.join("elsewhere"), home.join(".st")).unwrap();
        assert!(
            home_dest(&here(home), Path::new(".st/a"), &d, false).is_err(),
            "through a link"
        );
    }
}
