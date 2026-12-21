//! The whole work tree a move carries when both ends move it whole
//! ([`crate::fleet::proto::capability::MOVE_TREE`]): every file of the checkout (tracked,
//! untracked and git-ignored) less
//! - `/.git` (another checkout inside it, a nested repo or a submodule's, refuses the move;
//!   other sessions' worktrees under `.claude/worktrees/` are left alone),
//! - excludes, which apply **only to git-ignored paths** (a tracked or untracked file under
//!   `build/` always goes): the known build and cache folders ([`BUILD_DIRS`],
//!   [`BUILD_PREFIXES`], [`BUILD_SUFFIXES`]) at any depth, the project's own `.pooltime/move`
//!   `-pattern` lines (a `+pattern` line carries a file in a build folder after all; the syntax
//!   is [`super::ignored`]'s), `.DS_Store` and Claude Code's schedule files (the move writes
//!   those itself),
//! - secrets: git-ignored files [`super::deps::checkout_secret`] calls a secret or maybe one
//!   (`.env*`, keys, credential markers) are listed, never copied; an env file's key names go
//!   in the manifest and the target restores its keys from Bitwarden's Deploy collection,
//! - links: listed, never copied (an inbox refuses them; git carries the tracked ones).
//!
//! The files go in the pack's `ignored/` part (or the inbox's, with rsync) under their path in
//! the checkout, whatever git calls them. There are no size caps: the check measures the whole
//! (after excludes) against the target's disk and the transport's limit.
//!
//! The target ([`place`]) copies them over the checkout the session's commit was put in: git
//! first, then the files; nothing is deleted. In a checkout that was there already (the one the
//! session left, or the main checkout), an ignored file it overwrites, or makes, is journaled
//! and its old copy kept beside the move's record, so an abort puts it back. Then the verify
//! ([`super::verify::check_listed`]) hashes exactly the source's list of the paths git sees
//! ([`Tree::paths`]) against its tree hash, and finds every ignored file at its size.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::deps::EnvNeed;
use super::ignored::{Rule, Rules};
use super::verify;
use crate::fleet::proto::Skipped;

/// Build output, dependency and cache folders a move never copies when git ignores them, by
/// name at any depth. One list for every ecosystem:
/// - node and the web: `node_modules`, `.next`, `.nuxt`, `.svelte-kit`, `.turbo`, `.parcel-cache`,
///   `.vite`, `.angular`, `.expo`, `dist`, `out`, `coverage`, `.cache`;
/// - rust: `target`;
/// - gradle, java, kotlin and android: `build`, `.gradle`, `.kotlin`, `.cxx`,
///   `.externalNativeBuild`;
/// - iOS, Xcode and swift: `DerivedData`, `Pods`, `Carthage`, `.build`, `.swiftpm`;
/// - go and php: `vendor`;
/// - python: `__pycache__`, `.venv`, `venv`, `.pytest_cache`, `.mypy_cache`, `.ruff_cache`,
///   `.tox`, `.nox`, `.eggs`, `.ipynb_checkpoints`, `htmlcov`;
/// - elixir: `_build`, `deps`; dart and flutter: `.dart_tool`; terraform: `.terraform`;
///   haskell: `.stack-work`, `dist-newstyle`; zig: `zig-cache`, `.zig-cache`, `zig-out`;
///   cmake: `CMakeFiles`.
pub const BUILD_DIRS: &[&str] = &[
    "node_modules",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".turbo",
    ".parcel-cache",
    ".vite",
    ".angular",
    ".expo",
    "dist",
    "out",
    "coverage",
    ".cache",
    "target",
    "build",
    ".gradle",
    ".kotlin",
    ".cxx",
    ".externalNativeBuild",
    "DerivedData",
    "Pods",
    "Carthage",
    ".build",
    ".swiftpm",
    "vendor",
    "__pycache__",
    ".venv",
    "venv",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".tox",
    ".nox",
    ".eggs",
    ".ipynb_checkpoints",
    "htmlcov",
    "_build",
    "deps",
    ".dart_tool",
    ".terraform",
    ".stack-work",
    "dist-newstyle",
    "zig-cache",
    ".zig-cache",
    "zig-out",
    "CMakeFiles",
];
/// Ignored build folders by the start of their name: bazel's output links and CLion's build
/// folders.
pub const BUILD_PREFIXES: &[&str] = &["bazel-", "cmake-build-"];
/// Ignored build folders by the end of their name: python's package metadata.
pub const BUILD_SUFFIXES: &[&str] = &[".egg-info"];
/// The most files left behind the manifest names (past it, the last entry counts the rest).
const LEFT_MAX: usize = 50;
/// The biggest env file whose key names are read.
const ENV_READ_MAX: u64 = 256 << 10;

/// Whether `name` is a build or cache folder's ([`BUILD_DIRS`], [`BUILD_PREFIXES`],
/// [`BUILD_SUFFIXES`]).
pub fn is_build_dir(name: &OsStr) -> bool {
    let Some(n) = name.to_str() else {
        return false;
    };
    BUILD_DIRS.contains(&n)
        || BUILD_PREFIXES.iter().any(|p| n.starts_with(p))
        || BUILD_SUFFIXES
            .iter()
            .any(|s| n.ends_with(s) && n.len() > s.len())
}

/// A file the move copies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeFile {
    /// Relative to the checkout's top.
    pub path: PathBuf,
    /// Its size when it was gathered (the session was stopped).
    pub size: u64,
    /// git ignores it: the target must have it at this size (git's own are checked by hash).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ignored: bool,
}

/// What the manifest says of the work tree a move carries whole ([`super::pack::Extra::tree`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tree {
    /// Every file copied (in the pack's or inbox's `ignored/` part).
    pub files: Vec<TreeFile>,
    /// The paths git sees on the source (tracked and untracked, not ignored; submodules
    /// aside), relative to the checkout: the target hashes exactly these.
    pub paths: Vec<PathBuf>,
    /// Their tree on the source (the WIP commit's, else HEAD's).
    pub hash: String,
    /// Env files the session's checkout has (git-ignored, never copied), with their key names:
    /// the target restores the keys from Bitwarden's Deploy collection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_files: Vec<EnvNeed>,
}

/// What [`gather`] found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Gathered {
    pub files: Vec<TreeFile>,
    /// Left on the source, and why: secrets, links, odd names (at most [`LEFT_MAX`]).
    pub left: Vec<Skipped>,
    pub env_files: Vec<EnvNeed>,
    /// Other checkouts inside it (a nested repo, a submodule's): the move is refused.
    pub nested: Vec<PathBuf>,
    /// Paths git sees whose name is not UTF-8 (a manifest can't name them): refused.
    pub odd_names: usize,
    /// The files' bytes in all.
    pub bytes: u64,
}

impl Gathered {
    /// Why the tree can't move as it is, for people (no path of the machine).
    pub fn refusal(&self) -> Option<String> {
        if !self.nested.is_empty() {
            let n = self.nested.len();
            return Some(format!(
                "the session's checkout holds {n} other checkout{} (a nested repo or a \
                 submodule), which a move does not carry; move or remove {} first",
                if n == 1 { "" } else { "s" },
                if n == 1 { "it" } else { "them" }
            ));
        }
        if self.odd_names > 0 {
            return Some(format!(
                "the session's checkout has {} file{} whose name is not UTF-8, which a move \
                 can't carry",
                self.odd_names,
                if self.odd_names == 1 { "" } else { "s" }
            ));
        }
        None
    }
}

/// Whether `rel` is inside another session's worktree folder of a main checkout
/// (`.claude/worktrees/…`): never gathered, never refused.
fn in_worktrees(rel: &Path) -> bool {
    let mut c = rel.components().map(|c| c.as_os_str());
    c.next() == Some(OsStr::new(".claude")) && c.next() == Some(OsStr::new("worktrees"))
}

/// Claude Code's schedule files in a `.claude` folder: the move takes the session's schedules
/// out of them and writes them on the target itself; never copied.
fn schedule_file(rel: &Path) -> bool {
    let in_claude = rel
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|n| n == ".claude");
    let name = rel.file_name().unwrap_or_default().to_string_lossy();
    in_claude && (name == "scheduled_tasks.json" || name.ends_with(".lock"))
}

fn rel_of(bytes: &[u8]) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(bytes.strip_suffix(b"/").unwrap_or(bytes)))
}

/// Gather the whole work tree of the checkout `top` (a blocking call; reads only).
pub fn gather(top: &Path) -> Result<Gathered> {
    let rules = Rules::load(top);
    let mut g = Gathered::default();
    let mut left: Vec<Skipped> = Vec::new();
    let nested = |g: &mut Gathered, rel: PathBuf| {
        if !in_worktrees(&rel) {
            g.nested.push(rel);
        }
    };

    // What git sees: tracked (a submodule as a gitlink), then untracked and not ignored (a
    // nested repo as `dir/`).
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let cached = verify::git(top, None, &["ls-files", "-z", "-s"], None)
        .context("listing the checkout's files")?;
    for entry in verify::nul_split(&cached) {
        let Some(tab) = entry.iter().position(|b| *b == b'\t') else {
            continue;
        };
        let rel = rel_of(&entry[tab + 1..]);
        if entry.starts_with(b"160000 ") {
            if std::fs::symlink_metadata(top.join(&rel).join(".git")).is_ok() {
                nested(&mut g, rel);
            }
            continue;
        }
        seen.insert(rel);
    }
    let others = verify::git(
        top,
        None,
        &["ls-files", "-z", "--others", "--exclude-standard"],
        None,
    )
    .context("listing the checkout's files")?;
    for entry in verify::nul_split(&others) {
        let rel = rel_of(entry);
        if entry.ends_with(b"/") {
            nested(&mut g, rel);
        } else {
            seen.insert(rel);
        }
    }
    for rel in seen {
        let Ok(m) = std::fs::symlink_metadata(top.join(&rel)) else {
            continue;
        };
        // git carries a link it sees; a submodule's folder or the like is not a file.
        if !m.is_file() || schedule_file(&rel) {
            continue;
        }
        if rel.to_str().is_none() {
            g.odd_names += 1;
            continue;
        }
        g.bytes += m.len();
        g.files.push(TreeFile {
            path: rel,
            size: m.len(),
            ignored: false,
        });
    }

    // What git ignores: whole folders, walked here, and files.
    let ignored = verify::git(
        top,
        None,
        &[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ],
        None,
    )
    .context("listing the checkout's ignored files")?;
    let excluded_dir = |rel: &Path| {
        rules.check(rel, true) == Some(Rule::Leave)
            || (!rules.has_carry() && rel.file_name().is_some_and(is_build_dir))
    };
    let mut stack: Vec<PathBuf> = Vec::new();
    let mut files: Vec<PathBuf> = Vec::new();
    for entry in verify::nul_split(&ignored) {
        let rel = rel_of(entry);
        if entry.ends_with(b"/") {
            stack.push(rel);
        } else {
            files.push(rel);
        }
    }
    while let Some(dir) = stack.pop() {
        let abs = top.join(&dir);
        match std::fs::symlink_metadata(&abs) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => {
                files.push(dir);
                continue;
            }
            Err(_) => continue,
        }
        // Another checkout (another session's worktree is left alone).
        if std::fs::symlink_metadata(abs.join(".git")).is_ok() {
            nested(&mut g, dir);
            continue;
        }
        if excluded_dir(&dir) {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&abs) else {
            continue;
        };
        for e in rd.flatten() {
            let rel = dir.join(e.file_name());
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(rel),
                Ok(_) => files.push(rel),
                Err(_) => {}
            }
        }
    }
    for rel in files {
        ignored_file(top, &rel, &rules, &mut g, &mut left);
    }

    g.files.sort_by(|a, b| a.path.cmp(&b.path));
    g.nested.sort();
    left.sort_by(|a, b| a.path.cmp(&b.path));
    if left.len() > LEFT_MAX {
        let rest = left.split_off(LEFT_MAX - 1);
        left.push(Skipped {
            path: format!("…and {} more", rest.len()),
            bytes: rest.iter().map(|s| s.bytes).sum(),
            why: "not listed".to_owned(),
        });
    }
    g.left = left;
    Ok(g)
}

/// Take the git-ignored file `rel` of `top` into `g`: copied, listed in `left`, or neither (an
/// excluded one).
fn ignored_file(top: &Path, rel: &Path, rules: &Rules, g: &mut Gathered, left: &mut Vec<Skipped>) {
    let abs = top.join(rel);
    let Ok(m) = std::fs::symlink_metadata(&abs) else {
        return;
    };
    let name = rel.file_name().unwrap_or_default();
    if name == ".DS_Store" || schedule_file(rel) {
        return;
    }
    let rule = rules.check(rel, false);
    if rule == Some(Rule::Leave) {
        return;
    }
    let in_build = rel
        .parent()
        .is_some_and(|p| p.components().any(|c| is_build_dir(c.as_os_str())));
    if in_build && rule != Some(Rule::Carry) {
        return;
    }
    let shown = rel.to_string_lossy().into_owned();
    let mut leave = |why: &str| {
        left.push(Skipped {
            path: shown.clone(),
            bytes: m.len(),
            why: why.to_owned(),
        })
    };
    if m.is_symlink() {
        return leave("a link: never copied");
    }
    if !m.is_file() {
        return;
    }
    if rel.to_str().is_none() {
        return leave("its name is not UTF-8");
    }
    match super::deps::checkout_secret(&abs, rel, &m) {
        Some(true) => {
            let env = name.to_str().is_some_and(crate::secrets::envfile::env_name);
            let text = (env && m.len() <= ENV_READ_MAX)
                .then(|| std::fs::read_to_string(&abs).ok())
                .flatten()
                .filter(|t| crate::secrets::envfile::is_env_file(t));
            match text {
                Some(t) => {
                    g.env_files.push(EnvNeed {
                        path: rel.to_path_buf(),
                        keys: crate::secrets::envfile::names(&t),
                    });
                    leave("an env file: never copied; its keys come from Bitwarden's Deploy collection")
                }
                None => leave("a secret: never copied"),
            }
        }
        Some(false) => leave("may hold a secret: never copied"),
        None => {
            g.bytes += m.len();
            g.files.push(TreeFile {
                path: rel.to_path_buf(),
                size: m.len(),
                ignored: true,
            });
        }
    }
}

/// The paths of the tree `tree` (a commit or tree) of the repo at `top`, submodules aside: what
/// the target hashes.
pub fn paths_of(top: &Path, tree: &str) -> Result<Vec<PathBuf>> {
    let listed = verify::git(
        top,
        None,
        &["ls-tree", "-r", "-z", "--full-tree", tree],
        None,
    )
    .context("listing the session's captured tree")?;
    let mut out = Vec::new();
    for entry in verify::nul_split(&listed) {
        let Some(tab) = entry.iter().position(|b| *b == b'\t') else {
            continue;
        };
        if !entry.starts_with(b"160000 ") {
            out.push(rel_of(&entry[tab + 1..]));
        }
    }
    Ok(out)
}

/// Where [`place`] journals what it does to a checkout that was there already.
pub struct Keep<'a> {
    /// The journal (undone by [`super::restore::undo_journal`]).
    pub journal: &'a Path,
    /// Where the files it overwrites are kept.
    pub backup: &'a Path,
}

/// Whether the files `a` and `b` hold the same bytes.
fn same_bytes(a: &Path, b: &Path) -> bool {
    let (Ok(mut x), Ok(mut y)) = (std::fs::File::open(a), std::fs::File::open(b)) else {
        return false;
    };
    let (mut bx, mut by) = (vec![0u8; 64 << 10], vec![0u8; 64 << 10]);
    loop {
        let n = match x.read(&mut bx) {
            Ok(n) => n,
            Err(_) => return false,
        };
        if n == 0 {
            return y.read(&mut by[..1]).is_ok_and(|m| m == 0);
        }
        if y.read_exact(&mut by[..n]).is_err() || bx[..n] != by[..n] {
            return false;
        }
    }
}

/// Copy `from` to `to` with `mode` and `from`'s modified time, through a temporary file beside
/// `to` renamed over it (not synced one by one: the verify reads them all next).
fn copy_into(from: &Path, to: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let name = to.file_name().context("a file without a name")?;
    let tmp = to.with_file_name(format!(".{}.pooltime-move", name.to_string_lossy()));
    let _ = std::fs::remove_file(&tmp);
    let res = (|| -> std::io::Result<()> {
        std::fs::copy(from, &tmp)?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
        if let Ok(t) = std::fs::metadata(from).and_then(|m| m.modified()) {
            std::fs::File::options()
                .write(true)
                .open(&tmp)?
                .set_modified(t)?;
        }
        std::fs::rename(&tmp, to)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res.context("writing a file of the session's")
}

/// Put the files of `tree` (unpacked under `src`, at their paths) in the checkout `wt`, git's
/// part of it put there already: a file the same there is left (its mode set), any other
/// written with the mode it came with. With `keep` (a checkout that was there before the move),
/// each ignored file written is journaled first and an overwritten one kept. Nothing is ever
/// written through a link or into `.git`. The ignored files, with the size the source sent, for
/// the verify. A file that did not arrive is left to the verify to name.
pub fn place(
    src: &Path,
    wt: &Path,
    tree: &Tree,
    keep: Option<&Keep<'_>>,
) -> Result<Vec<verify::Sent>> {
    use std::os::unix::fs::PermissionsExt;
    let mut journal = match keep {
        Some(k) => Some(super::restore::Journal::open(k.journal)?),
        None => None,
    };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut written = super::restore::Written::default();
    let mut sent = Vec::new();
    for f in &tree.files {
        if !super::clean_rel(&f.path) || f.path.components().any(|c| c.as_os_str() == ".git") {
            bail!("a file of the session's has a bad path");
        }
        if f.ignored {
            sent.push(verify::Sent {
                rel: f.path.clone(),
                size: f.size,
                kept_theirs: false,
            });
        }
        let from = src.join(&f.path);
        let Ok(fm) = std::fs::symlink_metadata(&from) else {
            continue;
        };
        if !fm.is_file() {
            bail!("a file of the session's came as something else");
        }
        let mode = super::pack::carried_mode(fm.permissions().mode());
        let to = super::restore::safe_dest(wt, &f.path).map_err(|e| {
            tracing::warn!(path = %f.path.display(), "a moved file has no place here: {e:#}");
            anyhow::anyhow!("a file of the session's would go through a link or a file here")
        })?;
        let there = std::fs::symlink_metadata(&to).ok();
        if there.as_ref().is_some_and(std::fs::Metadata::is_dir) {
            tracing::warn!(path = %f.path.display(), "a moved file is a folder here");
            bail!("a file of the session's is a folder in the checkout here");
        }
        if let Some(m) = &there {
            if same_bytes(&from, &to) {
                if m.permissions().mode() & 0o7777 != mode {
                    std::fs::set_permissions(&to, std::fs::Permissions::from_mode(mode))
                        .context("setting a file's mode")?;
                }
                continue;
            }
        }
        match (journal.as_mut(), keep, f.ignored) {
            (Some(j), Some(k), true) => {
                let mut run = super::restore::Run {
                    journal: j,
                    cancel: &cancel,
                    written: &mut written,
                    backup: k.backup,
                };
                match &there {
                    Some(m) => run.replace(&from, &to, m, mode)?,
                    None => run.create_copy(&from, &to, mode)?,
                }
            }
            _ => {
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent).context("making a folder of the session's")?;
                }
                copy_into(&from, &to, mode)?;
            }
        }
    }
    Ok(sent)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = crate::fleet::git::command()
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args([
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn put(dir: &Path, rel: &str, body: &str) {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    /// A checkout ignoring `ignore`, with a tracked file under `build/`.
    fn repo(ignore: &str) -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().canonicalize().unwrap().join("app");
        std::fs::create_dir_all(&top).unwrap();
        git(&top, &["init", "-q"]);
        put(&top, ".gitignore", ignore);
        put(&top, "src/main.rs", "fn main() {}\n");
        put(&top, "build/keep.txt", "tracked under build\n");
        git(&top, &["add", "-A", "-f"]);
        git(&top, &["commit", "-qm", "one"]);
        (tmp, top)
    }

    fn paths(g: &Gathered) -> Vec<(String, bool)> {
        g.files
            .iter()
            .map(|f| (f.path.to_string_lossy().into_owned(), f.ignored))
            .collect()
    }

    #[test]
    fn excludes_apply_only_to_ignored_paths() {
        let (_t, top) = repo("build/\ntarget/\nnode_modules/\nnotes/\n*.o\n.DS_Store\n");
        put(&top, "build/out.bin", "built");
        put(&top, "target/debug/app", "built");
        put(&top, "node_modules/x/index.js", "dep");
        put(&top, "notes/plan.md", "the plan");
        put(&top, "src/gen.o", "object");
        put(&top, "lib/build/x.o", "object in a build folder");
        put(&top, ".DS_Store", "noise");
        put(&top, "new.txt", "untracked");
        // An untracked (not ignored) folder named like build output still goes.
        put(&top, "web/dist/app.js", "not ignored");
        let g = gather(&top).unwrap();
        assert_eq!(
            paths(&g),
            [
                (".gitignore".into(), false),
                ("build/keep.txt".into(), false),
                ("new.txt".into(), false),
                ("notes/plan.md".into(), true),
                ("src/gen.o".into(), true),
                ("src/main.rs".into(), false),
                ("web/dist/app.js".into(), false),
            ]
        );
        assert_eq!(g.refusal(), None);
        assert_eq!(g.bytes, g.files.iter().map(|f| f.size).sum::<u64>());
    }

    #[test]
    fn the_projects_own_rules_leave_and_carry() {
        let (_t, top) = repo("node_modules/\nscratch/\n");
        put(
            &top,
            ".pooltime/move",
            "-scratch/big/\n+node_modules/.patches/\n",
        );
        put(&top, "scratch/big/blob.bin", "x");
        put(&top, "scratch/small.txt", "y");
        put(&top, "node_modules/.patches/fix.patch", "p");
        put(&top, "node_modules/x/index.js", "dep");
        let got: Vec<String> = paths(&gather(&top).unwrap())
            .into_iter()
            .filter(|(_, i)| *i)
            .map(|(p, _)| p)
            .collect();
        assert_eq!(
            got,
            ["node_modules/.patches/fix.patch", "scratch/small.txt"]
        );
    }

    #[test]
    fn secrets_and_links_are_listed_not_copied() {
        let (_t, top) = repo(".env\n*.pem\nlinks/\nkeys/\n");
        put(
            &top,
            ".env",
            "# local\nAPI_TOKEN=placeholder\nexport DB_URL=x\n",
        );
        put(&top, "server.pem", "-----BEGIN PRIVATE KEY-----\nx\n");
        put(
            &top,
            "keys/notes.txt",
            "-----BEGIN OPENSSH PRIVATE KEY-----\n",
        );
        std::fs::create_dir_all(top.join("links")).unwrap();
        std::os::unix::fs::symlink(top.join("src/main.rs"), top.join("links/main")).unwrap();
        let g = gather(&top).unwrap();
        assert!(paths(&g).iter().all(|(_, i)| !i), "{:?}", paths(&g));
        let left: Vec<(&str, &str)> = g
            .left
            .iter()
            .map(|s| (s.path.as_str(), s.why.as_str()))
            .collect();
        assert_eq!(left.len(), 4, "{left:?}");
        assert!(
            left[0].0 == ".env" && left[0].1.contains("Deploy"),
            "{left:?}"
        );
        assert!(left
            .iter()
            .any(|(p, w)| *p == "links/main" && w.contains("link")));
        assert!(left
            .iter()
            .any(|(p, w)| *p == "server.pem" && w.contains("secret")));
        assert!(left
            .iter()
            .any(|(p, w)| *p == "keys/notes.txt" && w.contains("secret")));
        assert_eq!(
            g.env_files,
            [EnvNeed {
                path: ".env".into(),
                keys: vec!["API_TOKEN".into(), "DB_URL".into()],
            }]
        );
    }

    #[test]
    fn a_nested_repo_refuses_and_other_sessions_worktrees_are_left_alone() {
        let (_t, top) = repo(".claude/worktrees/\nvendor-ignored/\n");
        // A main checkout's other worktrees: left alone, never refused.
        git(
            &top,
            &["worktree", "add", "-q", "-b", "w", ".claude/worktrees/w"],
        );
        put(&top, ".claude/worktrees/w/inside.txt", "another session's");
        let g = gather(&top).unwrap();
        assert_eq!(g.refusal(), None);
        assert!(!paths(&g).iter().any(|(p, _)| p.contains("inside")));
        // An untracked nested clone refuses.
        let inner = top.join("lib/inner");
        std::fs::create_dir_all(&inner).unwrap();
        git(&inner, &["init", "-q"]);
        put(inner.parent().unwrap(), "inner/x.txt", "x");
        let g = gather(&top).unwrap();
        assert_eq!(g.nested, [PathBuf::from("lib/inner")]);
        assert!(g.refusal().unwrap().contains("1 other checkout"));
        std::fs::remove_dir_all(&inner).unwrap();
        // So does one in an ignored folder.
        let inner = top.join("vendor-ignored/dep");
        std::fs::create_dir_all(&inner).unwrap();
        git(&inner, &["init", "-q"]);
        assert_eq!(
            gather(&top).unwrap().nested,
            [inner.strip_prefix(&top).unwrap()]
        );
    }

    #[test]
    fn schedule_files_never_go() {
        let (_t, top) = repo(".claude/*.lock\n");
        put(&top, ".claude/scheduled_tasks.json", "{}");
        put(&top, ".claude/scheduled_tasks.lock", "1");
        put(&top, ".claude/settings.local.json", "{}");
        let got: Vec<String> = paths(&gather(&top).unwrap())
            .into_iter()
            .map(|(p, _)| p)
            .collect();
        assert!(
            got.contains(&".claude/settings.local.json".to_owned()),
            "{got:?}"
        );
        assert!(
            !got.iter().any(|p| p.contains("scheduled_tasks")),
            "{got:?}"
        );
    }

    #[test]
    fn build_names() {
        for n in [
            "node_modules",
            "target",
            "bazel-out",
            "cmake-build-debug",
            "app.egg-info",
        ] {
            assert!(is_build_dir(OsStr::new(n)), "{n}");
        }
        for n in ["src", "notes", ".egg-info", "builds"] {
            assert!(!is_build_dir(OsStr::new(n)), "{n}");
        }
    }

    #[test]
    fn placing_over_a_checkout_keeps_what_it_overwrites_and_an_undo_puts_it_back() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let (src, wt) = (tmp.path().join("src"), tmp.path().join("wt"));
        put(&src, "notes/plan.md", "the session's plan");
        put(&src, "notes/new.md", "new");
        put(&src, "run.sh", "#!/bin/sh\n");
        std::fs::set_permissions(src.join("run.sh"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        put(&wt, "notes/plan.md", "the target's own plan");
        put(&wt, "run.sh", "#!/bin/sh\n");
        let tree = Tree {
            files: vec![
                TreeFile {
                    path: "notes/new.md".into(),
                    size: 3,
                    ignored: true,
                },
                TreeFile {
                    path: "notes/plan.md".into(),
                    size: 18,
                    ignored: true,
                },
                TreeFile {
                    path: "run.sh".into(),
                    size: 10,
                    ignored: false,
                },
            ],
            ..Tree::default()
        };
        let (journal, backup) = (tmp.path().join("m.tree.journal"), tmp.path().join("m.ow"));
        let keep = Keep {
            journal: &journal,
            backup: &backup,
        };
        let sent = place(&src, &wt, &tree, Some(&keep)).unwrap();
        assert_eq!(sent.len(), 2);
        let read = |r: &str| std::fs::read_to_string(wt.join(r)).unwrap();
        assert_eq!(read("notes/plan.md"), "the session's plan");
        assert_eq!(read("notes/new.md"), "new");
        // The same file: only its mode follows.
        let mode = std::fs::metadata(wt.join("run.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        assert!(super::super::restore::undo_journal(&journal, "m"));
        assert_eq!(read("notes/plan.md"), "the target's own plan");
        assert!(!wt.join("notes/new.md").exists());
        // Never through a link.
        std::fs::remove_dir_all(wt.join("notes")).unwrap();
        std::os::unix::fs::symlink(tmp.path(), wt.join("notes")).unwrap();
        assert!(place(&src, &wt, &tree, None).is_err());
        assert!(!tmp.path().join("plan.md").exists());
    }
}
