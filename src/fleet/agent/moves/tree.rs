//! The whole work tree a move carries. git carries what it sees (tracked and untracked,
//! not-ignored files: the commits and the WIP commit, checked on the target against the WIP
//! tree); the git-ignored files go as files beside it (in the pack's or inbox's `ignored/`
//! part, checked on the target by the sizes the manifest declares), less
//! - `/.git` (another checkout inside the checkout, a nested repo or a submodule's, refuses the
//!   move, unless it is in an excluded folder; other sessions' worktrees under
//!   `.claude/worktrees/` are left alone),
//! - build output: only folders git ignores whole, by name ([`BUILD_DIRS`], [`BUILD_PREFIXES`],
//!   [`BUILD_SUFFIXES`]), the generic names ([`MARKED`]) only beside their ecosystem's marker
//!   file. Not carried: the target rebuilds it. Notes-like files and secrets in one (`*.md`,
//!   `*.txt` at its top but `CMakeCache.txt`, `.env*`,
//!   names of key material: [`notes_like`]) are listed and stay on the source, with its
//!   worktree ([`Gathered::stays`]), never lost with it; dependency stores ([`DEP_STORES`])
//!   and folders of generated files only (`CMakeFiles`, `*.egg-info`, …) are not looked into,
//!   and the rest goes with the worktree,
//! - the project's own exclude list, the `-pattern` lines of `.pooltime/move` at the checkout's
//!   top ([`Leaves`]): what they name stays on the source, and so does the source's worktree
//!   while it is there ([`Gathered::stays`]). `+pattern` lines of older versions are ignored
//!   (counted in [`Gathered::plus_lines`], so the check can say so),
//! - `.DS_Store` and Claude Code's schedule files (the move writes those itself),
//! - secrets: any file git has no commit of that [`super::secrets::checkout_secret`] calls a
//!   secret or maybe one is never sent. One git does not track is listed, and left out of the
//!   WIP commit too ([`Gathered::unsent`]); so is a staged env file. An env file's keys, once
//!   the source found them in Bitwarden's Deploy collection with the same values
//!   ([`deploy_refusal`]), are restored there on the target; any other secret stays on the
//!   source, with its worktree. Any other staged secret, and an edit that adds one to a file
//!   HEAD has ([`super::secrets::edit_adds_secret`]), refuse the move
//!   ([`Gathered::added_secrets`]): left out, the target would silently get another version.
//!   One that only the index has (staged, then deleted) is listed and keeps the worktree,
//! - a folder that can't be read: listed, and the source's worktree stays,
//! - links git ignores: listed, never sent.
//!
//! There are no size caps: the check measures the whole (after excludes) against the target's
//! disk and the transport's limit.
//!
//! The target ([`place`]) copies the files over the checkout the session's commit was put in:
//! git first, then the files; nothing is deleted. In a checkout that was there already (the one
//! the session left, or the main checkout), a file it overwrites, or makes, is journaled and its
//! old copy kept beside the move's record, so an abort puts it back.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::looked::{stamp, How, Looked, Stamp};
use super::secrets::{self, EnvNeed};
use super::verify;
use crate::fleet::proto::Skipped;

/// Build output, dependency and cache folders a move never copies when git ignores them whole,
/// by name at any depth. One list for every ecosystem:
/// - node and the web: `node_modules`, `.next`, `.nuxt`, `.svelte-kit`, `.turbo`, `.parcel-cache`,
///   `.vite`, `.angular`, `.expo`, `dist`, `out`, `coverage`, `.cache`;
/// - rust: `target`;
/// - gradle, java, kotlin and android: `build`, `.gradle`, `.kotlin`, `.cxx`,
///   `.externalNativeBuild`;
/// - iOS, Xcode and swift: `DerivedData`, `Pods`, `Carthage`, `.build`, `.swiftpm`;
/// - go, php and ruby: `vendor`;
/// - python: `__pycache__`, `.venv`, `venv`, `.pytest_cache`, `.mypy_cache`, `.ruff_cache`,
///   `.tox`, `.nox`, `.eggs`, `.ipynb_checkpoints`, `htmlcov`;
/// - elixir and erlang: `_build`, `deps`; dart and flutter: `.dart_tool`; terraform:
///   `.terraform`; haskell: `.stack-work`, `dist-newstyle`; zig: `zig-cache`, `.zig-cache`,
///   `zig-out`; cmake: `CMakeFiles`.
///
/// The generic names count only beside their marker ([`MARKED`]).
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
/// Generic names that are build output only beside one of their ecosystem's files (in the
/// folder that holds them): `deps` (elixir, erlang), `vendor` (go, php, ruby), `dist`, `out` and
/// `coverage` (node), `build` (gradle, cmake, node).
pub const MARKED: &[(&str, &[&str])] = &[
    ("deps", &["mix.exs", "rebar.config"]),
    ("vendor", &["go.mod", "composer.json", "Gemfile"]),
    ("dist", &["package.json"]),
    ("out", &["package.json"]),
    ("coverage", &["package.json"]),
    (
        "build",
        &[
            "build.gradle",
            "build.gradle.kts",
            "CMakeLists.txt",
            "package.json",
        ],
    ),
];
/// The `-pattern` lines of the checkout's `.pooltime/move`: the project's own exclude list.
///
/// A subset of gitignore's pattern syntax, one pattern per line after its `-`: blank lines and
/// `#` comments are ignored, and so are lines with any other start (a `+pattern` line of older
/// versions included: the whole work tree moves now).
/// - `*` matches any run of characters but `/`, `?` any one character but `/`;
/// - `**` as a whole segment matches any number of folders (`**/x`, `x/**`, `a/**/b`);
/// - a trailing `/` matches folders only (and so everything in them);
/// - a pattern with a `/` at its start or in its middle is anchored at the checkout's top (a
///   leading `/` is dropped); one without matches a file or folder of that name at any depth;
/// - a pattern matching a folder matches everything in it.
///
/// No `!` negation, character classes or escapes.
#[derive(Default)]
pub(super) struct Leaves {
    patterns: Vec<Pattern>,
    /// `+pattern` lines, ignored.
    pub(super) plus_lines: usize,
}

struct Pattern {
    /// Segments; `**` stands for any number of them.
    segs: Vec<String>,
    anchored: bool,
    dir_only: bool,
}

impl Leaves {
    pub(super) fn load(top: &Path) -> Leaves {
        std::fs::read_to_string(top.join(".pooltime").join("move"))
            .map(|s| Leaves::parse(&s))
            .unwrap_or_default()
    }

    fn parse(text: &str) -> Leaves {
        let mut out = Leaves::default();
        for line in text.lines() {
            let line = line.trim();
            let pat = match line.as_bytes().first() {
                Some(b'-') => &line[1..],
                Some(b'+') => {
                    out.plus_lines += 1;
                    continue;
                }
                _ => continue,
            };
            let pat = pat.trim();
            let dir_only = pat.ends_with('/');
            let pat = pat.trim_end_matches('/');
            let anchored = pat.contains('/');
            let segs: Vec<String> = pat
                .trim_start_matches('/')
                .split('/')
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            if segs.is_empty() {
                continue;
            }
            out.patterns.push(Pattern {
                segs,
                anchored,
                dir_only,
            });
        }
        out
    }

    /// Whether a line leaves `rel` (a folder when `is_dir`) or a folder it is in.
    pub(super) fn leaves(&self, rel: &Path, is_dir: bool) -> bool {
        let segs: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        self.patterns.iter().any(|p| {
            (1..=segs.len()).any(|n| {
                let whole = n == segs.len();
                let dir = !whole || is_dir;
                if p.dir_only && !dir {
                    return false;
                }
                let path = &segs[..n];
                if p.anchored {
                    segs_match(&p.segs, path)
                } else {
                    glob(&p.segs[0], &path[n - 1])
                }
            })
        })
    }
}

/// Pattern segments against path segments, `**` matching any number of them.
fn segs_match(pat: &[String], path: &[String]) -> bool {
    match pat.split_first() {
        None => path.is_empty(),
        Some((p, rest)) if p == "**" => (0..=path.len()).any(|i| segs_match(rest, &path[i..])),
        Some((p, rest)) => !path.is_empty() && glob(p, &path[0]) && segs_match(rest, &path[1..]),
    }
}

/// One segment against a glob with `*` and `?`.
fn glob(pat: &str, name: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let (mut pi, mut ni) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ni));
            pi += 1;
        } else if let Some((sp, sn)) = star {
            pi = sp + 1;
            ni = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// Why a file a `-` line of `.pooltime/move` names is left.
const LEFT_BY_RULE: &str = "left by .pooltime/move";
/// Why a notes-like file or a secret in build output is left.
const LEFT_IN_BUILD: &str = "in a build folder: kept on this machine, not moved";
/// Build folders that hold other people's code or caches, never looked into for notes.
pub const DEP_STORES: &[&str] = &[
    "node_modules",
    "Pods",
    "Carthage",
    "vendor",
    "deps",
    ".venv",
    "venv",
    ".tox",
    ".nox",
    ".eggs",
    ".terraform",
    ".dart_tool",
    ".gradle",
    ".stack-work",
    ".build",
    ".swiftpm",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".cache",
    ".parcel-cache",
    ".turbo",
    ".angular",
    ".expo",
    ".vite",
    ".ipynb_checkpoints",
    "zig-cache",
    ".zig-cache",
];

/// Whether the build folder named `name` is never looked into for notes: a dependency store
/// ([`DEP_STORES`]), or one whose files are all generated, text included (CMake's
/// `CMakeFiles`, Python's `*.egg-info`, cargo's `.fingerprint` and `incremental`, Android's
/// `intermediates`: `TargetDirectories.txt`, `SOURCES.txt`, `signing-config-versions.json`).
fn never_scanned(name: &OsStr) -> bool {
    name.to_str().is_some_and(|n| {
        DEP_STORES.contains(&n)
            || ["CMakeFiles", ".fingerprint", "incremental", "intermediates"].contains(&n)
            || (n.ends_with(".egg-info") && n.len() > ".egg-info".len())
    })
}
/// Why a folder that can't be read is left.
const UNREADABLE: &str = "could not be read: not moved";
/// Why an env file is left.
pub(super) const ENV_LEFT: &str =
    "an env file: never copied; its keys come from Bitwarden's Deploy collection";
/// Why a link git ignores is left.
const LINK: &str = "a link: never copied";
/// The most files left behind the manifest names (past it, the last entry counts the rest).
const LEFT_MAX: usize = 50;
/// Why a secret only the index has is left.
const INDEX_ONLY: &str = "a secret that is only staged: never copied";
/// git's id of an empty file (SHA-1, SHA-256): the index has it for one added with `-N`.
const EMPTY_BLOBS: [&str; 2] = [
    "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391",
    "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813",
];
/// The biggest env file whose keys are read.
const ENV_READ_MAX: u64 = 256 << 10;

/// Whether `name` is a build or cache folder's ([`BUILD_DIRS`], [`BUILD_PREFIXES`],
/// [`BUILD_SUFFIXES`]), by its name alone.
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

/// Whether the folder `rel` of `top` (one git ignores whole) is build output: named so
/// ([`is_build_dir`]), and a generic name ([`MARKED`]) beside its marker.
pub fn build_folder(top: &Path, rel: &Path) -> bool {
    let Some(name) = rel.file_name() else {
        return false;
    };
    if !is_build_dir(name) {
        return false;
    }
    match MARKED.iter().find(|(n, _)| name == *n) {
        None => true,
        Some((_, markers)) => {
            let beside = top.join(rel.parent().unwrap_or(Path::new("")));
            markers.iter().any(|m| beside.join(m).is_file())
        }
    }
}

/// Whether the file `rel` of `top`, in the build folder `dir`, stays on the source rather than
/// going with the worktree: notes (`*.md` anywhere in it, `*.txt` at its top), env files
/// (`.env*`) and secrets by name, as the checkout's own files are judged, but for code and what
/// a compiler makes of it (`auth.d`, `Session.class`, a program named `token-server`).
fn notes_like(top: &Path, dir: &Path, rel: &Path) -> bool {
    const COMPILED: &[&str] = &[
        "class",
        "o",
        "obj",
        "d",
        "a",
        "so",
        "dylib",
        "dll",
        "rlib",
        "rmeta",
        "wasm",
        "dex",
        "jar",
        "pyc",
        "map",
        "css",
        "html",
        "timestamp",
        "flat",
        "stamp",
    ];
    let n = rel
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    // A `*.txt` is a note only at the build folder's top: deeper, and `CMakeCache.txt`, it is
    // generated (Gradle's `R.txt`, reports, `CMakeFiles/`).
    let top_txt = n.ends_with(".txt") && rel.parent() == Some(dir) && n != "cmakecache.txt";
    let made = || {
        rel.extension()
            .and_then(OsStr::to_str)
            .is_some_and(|e| COMPILED.contains(&e))
            || secrets::source_code(rel)
            || secrets::compiled(&top.join(rel))
    };
    n.ends_with(".md")
        || top_txt
        || n.starts_with(".env")
        || crate::fleet::agent::files::sensitive(rel)
        || (secrets::key_like(rel) && !made())
}

/// Whether the target checks only that `rel` is there, not its size: a log, which a process
/// may still be writing to.
pub fn any_size(rel: &Path) -> bool {
    rel.extension().is_some_and(|e| e == "log")
}

/// A git-ignored file the move copies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeFile {
    /// Relative to the checkout's top.
    pub path: PathBuf,
    /// Its size when it was gathered (the session was stopped): the target must have it at
    /// this size (a log only there: [`any_size`]).
    pub size: u64,
}

/// What the manifest says of the work tree a move carries whole ([`super::pack::Extra::tree`]):
/// git's part is the bundle and WIP commit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tree {
    /// The git-ignored files copied (in the pack's or inbox's `ignored/` part).
    pub files: Vec<TreeFile>,
    /// Env files of the checkout (never copied), with the keys the source found in Bitwarden's
    /// Deploy collection with its values: the target restores those.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_files: Vec<EnvNeed>,
}

/// What [`gather`] found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Gathered {
    /// The git-ignored files to copy.
    pub files: Vec<TreeFile>,
    /// Left on the source, and why (at most [`LEFT_MAX`]).
    pub left: Vec<Skipped>,
    /// The files and folders (relative) left on the source that the target can't get back:
    /// secrets other than env files (whose keys come from Deploy), and what a `-` line of
    /// `.pooltime/move` leaves. While any is there, the source's cleanup keeps the worktree.
    pub stays: Vec<PathBuf>,
    /// Files git sees but HEAD does not have (untracked, not ignored, or staged) left out of
    /// the WIP commit: secrets, and what a `-` line leaves.
    pub unsent: Vec<PathBuf>,
    /// Staged files that are secrets and tracked ones whose edits add one: the move is refused.
    pub added_secrets: Vec<PathBuf>,
    pub env_files: Vec<EnvNeed>,
    /// Other checkouts inside it (a nested repo, a submodule's): the move is refused.
    pub nested: Vec<PathBuf>,
    /// Paths whose name is not UTF-8 (a manifest can't name them): refused.
    pub odd_names: usize,
    /// The copied files' bytes in all.
    pub bytes: u64,
    /// `+pattern` lines in `.pooltime/move`, which no longer do anything (the whole tree moves).
    pub plus_lines: usize,
    /// Tracked files that are a pipe, a socket or a device now: refused.
    pub special: Vec<PathBuf>,
    /// The files to copy as they were looked at.
    pub looked: Vec<Looked>,
    /// Every path looked at that a WIP commit may hold, as it was right before
    /// ([`Gathered::settled`]).
    seen: BTreeMap<PathBuf, Stamp>,
    /// Blobs of the index looked at themselves, not the files.
    blobs: BTreeMap<PathBuf, String>,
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
        if !self.added_secrets.is_empty() {
            return Some(added_refusal(&self.added_secrets));
        }
        if !self.special.is_empty() {
            return Some(format!(
                "files git tracks are a pipe, a socket or a device now, which a move can't carry: \
                 {}",
                named(&self.special)
            ));
        }
        None
    }

    /// Whether the WIP commit `wip` on `head` holds only what the gather looked at, unchanged
    /// since. A blob that is not the file's bytes as they are on disk (a clean filter's work, or
    /// line ends') is judged itself: one with a secret is an error naming the file.
    pub fn settled(&self, top: &Path, head: &str, wip: &str) -> Result<bool> {
        let raw = verify::git(
            top,
            None,
            &[
                "diff-tree",
                "-r",
                "-z",
                "--raw",
                "--no-renames",
                "--diff-filter=d",
                head,
                wip,
            ],
            None,
        )
        .context("reading the work in progress")?;
        // `:<mode> <mode> <blob> <blob> <status>`, then the path.
        let mut made: Vec<(PathBuf, String, String)> = Vec::new();
        let mut fields = verify::nul_split(&raw);
        while let (Some(info), Some(path)) = (fields.next(), fields.next()) {
            let info = String::from_utf8_lossy(info);
            let [_, mode, old, new] = info.splitn(5, ' ').take(4).collect::<Vec<_>>()[..] else {
                bail!("git's list of the work in progress can't be read");
            };
            let rel = rel_of(path);
            if mode == "160000" || self.blobs.get(&rel).is_some_and(|b| b == new) {
                continue;
            }
            let now = std::fs::symlink_metadata(top.join(&rel)).map(|m| stamp(&m));
            if now.ok().is_none_or(|n| self.seen.get(&rel) != Some(&n)) {
                return Ok(false);
            }
            if mode != "120000" {
                made.push((rel, old.to_owned(), new.to_owned()));
            }
        }
        // One name a line: one git would read otherwise (a line end or `\r` in it, a quote
        // before it)
        // is read from git instead.
        let lines = |p: &Path| {
            let p = p.as_os_str().as_bytes();
            !p.iter().any(|c| b"\n\r".contains(c)) && !p.starts_with(b"\"")
        };
        let mut names = Vec::new();
        for (rel, _, _) in made.iter().filter(|(p, _, _)| lines(p)) {
            names.extend_from_slice(rel.as_os_str().as_bytes());
            names.push(b'\n');
        }
        let hashed = match names.is_empty() {
            true => Vec::new(),
            false => verify::git(
                top,
                None,
                &["hash-object", "--no-filters", "--stdin-paths"],
                Some(&names),
            )
            .context("reading the work in progress")?,
        };
        let hashed = String::from_utf8_lossy(&hashed);
        let mut hashed = hashed.lines();
        let mut bad = Vec::new();
        for (rel, old, new) in &made {
            if lines(rel) && hashed.next() == Some(new) {
                continue;
            }
            let base = (!old.bytes().all(|c| c == b'0')).then_some(old.as_str());
            if blob_adds_secret(top, rel, new, base.map(Base::here)) {
                bad.push(rel.clone());
            }
        }
        match bad.is_empty() {
            true => Ok(true),
            false => bail!("{}", added_refusal(&bad)),
        }
    }
}

/// What the move says of the files `added` that hold a secret the session's commit doesn't.
fn added_refusal(added: &[PathBuf]) -> String {
    format!(
        "staged files or edits to tracked files hold what looks like a secret, which a move \
         never carries: {}. Take the value out, or unstage a new file (it then stays on this \
         machine). Only a made-up or test value may be committed instead: commits move as they \
         are",
        named(added)
    )
}

/// The first of `paths`, and how many more.
fn named(paths: &[PathBuf]) -> String {
    const SHOWN: usize = 10;
    let mut list: Vec<String> = paths
        .iter()
        .take(SHOWN)
        .map(|p| p.display().to_string())
        .collect();
    if paths.len() > SHOWN {
        list.push(format!("and {} more", paths.len() - SHOWN));
    }
    list.join(", ")
}

/// HEAD's version of a file.
#[derive(Clone, Copy)]
struct Base<'a> {
    blob: &'a str,
    /// The path HEAD has it at, when that is another.
    was: Option<&'a Path>,
}

impl<'a> Base<'a> {
    /// At the same path.
    fn here(blob: &'a str) -> Base<'a> {
        Base { blob, was: None }
    }

    /// Whether `now`, the file `rel`, holds a secret that this version does not; one that can't be
    /// read counts.
    fn added(self, top: &Path, now: &secrets::Body<'_>, rel: &Path) -> bool {
        let named = self.was.is_some_and(|w| secrets::newly_named(rel, w));
        // HEAD's version is read only for a file that may add one.
        (named || secrets::edit_adds_secret(now, rel, b""))
            && verify::git(top, None, &["cat-file", "blob", self.blob], None).map_or(true, |b| {
                secrets::edit_adds_secret(now, rel, &b)
                    || (named && secrets::renamed_adds_secret(now, &b))
            })
    }
}

/// Whether the blob `blob`, git's version of the file `rel`, holds a secret that `base` (what HEAD
/// has) does not; one that can't be read counts.
fn blob_adds_secret(top: &Path, rel: &Path, blob: &str, base: Option<Base<'_>>) -> bool {
    let Ok(now) = verify::git(top, None, &["cat-file", "blob", blob], None) else {
        return true;
    };
    let now = secrets::Body::bytes(&now);
    match base {
        None => secrets::new_secret(&now, rel, false).is_some(),
        Some(base) => base.added(top, &now, rel),
    }
}

/// `left`, by path, at most [`LEFT_MAX`]: past it the last entry counts the rest, links and
/// notes in build output first to go.
pub(super) fn capped(mut left: Vec<Skipped>) -> Vec<Skipped> {
    left.sort_by(|a, b| a.path.cmp(&b.path));
    left.dedup_by(|a, b| a.path == b.path);
    if left.len() > LEFT_MAX {
        left.sort_by_key(|s| s.why == LINK || s.why == LEFT_IN_BUILD);
        let rest = left.split_off(LEFT_MAX - 1);
        left.sort_by(|a, b| a.path.cmp(&b.path));
        left.push(Skipped {
            path: format!("…and {} more", rest.len()),
            bytes: rest.iter().map(|s| s.bytes).sum(),
            why: "not listed".to_owned(),
        });
    }
    left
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

/// The gather's state.
struct Walk<'a> {
    top: &'a Path,
    rules: Leaves,
    g: Gathered,
    left: Vec<Skipped>,
    /// Every git-ignored file taken (listed or walked), once.
    seen: BTreeSet<PathBuf>,
}

impl Walk<'_> {
    fn nested(&mut self, rel: PathBuf) {
        if !in_worktrees(&rel) {
            self.g.nested.push(rel);
        }
    }

    /// The build folder `dir`: not carried, but unless it is never looked into
    /// ([`never_scanned`]), its notes and secrets stay on the source ([`notes_like`]). Another
    /// checkout in it, and a folder never looked into, are passed over (the cleanup looks at
    /// checkouts).
    fn build_output(&mut self, dir: &Path) {
        if dir.file_name().is_some_and(never_scanned) {
            return;
        }
        let mut stack = vec![dir.to_path_buf()];
        while let Some(at) = stack.pop() {
            let abs = self.top.join(&at);
            let Ok(m) = std::fs::symlink_metadata(&abs) else {
                continue;
            };
            if m.is_dir() {
                if at != dir
                    && (std::fs::symlink_metadata(abs.join(".git")).is_ok()
                        || at.file_name().is_some_and(never_scanned))
                {
                    continue;
                }
                let Some(names) = self.names_in(&at) else {
                    continue;
                };
                stack.extend(names.into_iter().map(|n| at.join(n)));
                continue;
            }
            if m.is_file() && notes_like(self.top, dir, &at) && self.seen.insert(at.clone()) {
                self.leave(&at, m.len(), LEFT_IN_BUILD, true);
            }
        }
    }

    /// The names in the folder `dir`; one that can't be read (whole) is listed and stays.
    fn names_in(&mut self, dir: &Path) -> Option<Vec<std::ffi::OsString>> {
        let names = std::fs::read_dir(self.top.join(dir))
            .and_then(|rd| rd.map(|e| e.map(|e| e.file_name())).collect());
        match names {
            Ok(n) => Some(n),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => {
                self.leave(dir, 0, UNREADABLE, true);
                None
            }
        }
    }

    /// The folders git passes over without a word because they can't be read: every folder but
    /// `.git`, other checkouts and those in `ignored` (walked already).
    fn unreadable(&mut self, ignored: &BTreeSet<PathBuf>) {
        let mut stack = vec![PathBuf::new()];
        while let Some(dir) = stack.pop() {
            for n in self.names_in(&dir).unwrap_or_default() {
                let rel = dir.join(&n);
                let abs = self.top.join(&rel);
                if n != ".git"
                    && !ignored.contains(&rel)
                    && !in_worktrees(&rel)
                    && std::fs::symlink_metadata(&abs).is_ok_and(|m| m.is_dir())
                    && std::fs::symlink_metadata(abs.join(".git")).is_err()
                {
                    stack.push(rel);
                }
            }
        }
    }

    /// The file `rel` of the index, a version of `base` (HEAD's, by its path or as a
    /// rename; `None`: new), when the work tree has another: one that is or adds a secret
    /// refuses the move, but for a new env file, held back like an untracked one, and a new
    /// file a `-` line leaves.
    fn changed(&mut self, rel: &Path, base: Option<Base<'_>>) {
        let abs = self.top.join(rel);
        let Ok(m) = std::fs::symlink_metadata(&abs) else {
            return;
        };
        self.g.seen.insert(rel.to_path_buf(), stamp(&m));
        if !m.is_file() {
            if !m.is_symlink() && !m.is_dir() {
                self.g.special.push(rel.to_path_buf());
            }
            return;
        }
        if schedule_file(rel) {
            return;
        }
        let secret = match base {
            Some(base) => base.added(self.top, &secrets::Body::file(&abs, &m), rel),
            None if self.rules.leaves(rel, false) || self.env_file(rel, &m).is_some() => {
                self.plain(rel, &m, false);
                false
            }
            None => secrets::checkout_secret(&abs, rel, &m, false).is_some(),
        };
        if secret {
            self.g.added_secrets.push(rel.to_path_buf());
        }
    }

    /// The index's version `blob` of the file `rel`, which the work tree does not show.
    /// `sent`: git carries it all the same (`rel` is marked skip-worktree or assume-unchanged),
    /// so a secret in it refuses the move. Else it is only here, staged: with a secret it is
    /// listed, and the worktree stays, its index the one place that has it.
    fn index_only(&mut self, rel: &Path, blob: &str, base: Option<Base<'_>>, sent: bool) {
        if sent && base.is_none() && self.rules.leaves(rel, false) {
            self.g.unsent.push(rel.to_path_buf());
            self.leave(rel, 0, LEFT_BY_RULE, false);
            self.g.stays.push(PathBuf::from(".git"));
            return;
        }
        if sent {
            self.g.blobs.insert(rel.to_path_buf(), blob.to_owned());
        }
        if EMPTY_BLOBS.contains(&blob) || !blob_adds_secret(self.top, rel, blob, base) {
            return;
        }
        if sent {
            self.g.added_secrets.push(rel.to_path_buf());
        } else {
            self.leave(rel, 0, INDEX_ONLY, false);
            self.g.stays.push(PathBuf::from(".git"));
        }
    }

    /// The keys of the file `rel`, when it is an env file by its name and its lines.
    fn env_file(&self, rel: &Path, m: &std::fs::Metadata) -> Option<Vec<String>> {
        let name = rel.file_name()?.to_str()?;
        if !crate::secrets::envfile::env_name(name) || m.len() > ENV_READ_MAX {
            return None;
        }
        let text = std::fs::read_to_string(self.top.join(rel)).ok()?;
        crate::secrets::envfile::is_env_file(&text).then(|| crate::secrets::envfile::names(&text))
    }

    /// `rel` stays on the source (`why`); `stays`: the target can't get it back.
    fn leave(&mut self, rel: &Path, bytes: u64, why: &str, stays: bool) {
        self.left.push(Skipped {
            path: rel.to_string_lossy().into_owned(),
            bytes,
            why: why.to_owned(),
        });
        if stays {
            self.g.stays.push(rel.to_path_buf());
        }
    }

    /// A file HEAD does not have (`ignored`: git ignores it), not a link: one a `-` line of
    /// `.pooltime/move` leaves, or a secret, is left (an env file's keys noted, unless a `-`
    /// line leaves it); `true` for a plain file.
    fn plain(&mut self, rel: &Path, m: &std::fs::Metadata, ignored: bool) -> bool {
        if self.rules.leaves(rel, false) {
            if !ignored {
                self.g.unsent.push(rel.to_path_buf());
            }
            self.leave(rel, m.len(), LEFT_BY_RULE, true);
            return false;
        }
        let abs = self.top.join(rel);
        let Some(secret) = secrets::checkout_secret(&abs, rel, m, ignored) else {
            return true;
        };
        if !ignored {
            self.g.unsent.push(rel.to_path_buf());
        }
        match self.env_file(rel, m).filter(|_| secret) {
            Some(keys) => {
                self.g.env_files.push(EnvNeed {
                    path: rel.to_path_buf(),
                    keys,
                });
                self.leave(rel, m.len(), ENV_LEFT, false)
            }
            None if secret => self.leave(rel, m.len(), "a secret: never copied", true),
            None => self.leave(rel, m.len(), "may hold a secret: never copied", true),
        }
        false
    }

    /// The git-ignored file `rel`, not in an excluded folder.
    fn ignored_file(&mut self, rel: PathBuf) {
        if !self.seen.insert(rel.clone()) {
            return;
        }
        let Ok(m) = std::fs::symlink_metadata(self.top.join(&rel)) else {
            return;
        };
        let name = rel.file_name().unwrap_or_default();
        if name == ".DS_Store" || schedule_file(&rel) {
            return;
        }
        if rel.to_str().is_none() {
            self.g.odd_names += 1;
            return;
        }
        if self.rules.leaves(&rel, false) {
            return self.leave(&rel, m.len(), LEFT_BY_RULE, true);
        }
        if m.is_symlink() {
            return self.leave(&rel, m.len(), LINK, false);
        }
        if !m.is_file() {
            return;
        }
        if self.plain(&rel, &m, true) {
            let how = How::Ignored(rel.clone());
            let looked = Looked::new(&self.top.join(&rel), &m, how);
            self.g.looked.push(looked);
            self.g.bytes += m.len();
            self.g.files.push(TreeFile {
                path: rel,
                size: m.len(),
            });
        }
    }

    /// The folder `dir` git ignores whole (or one in it), walked.
    fn ignored_dir(&mut self, dir: PathBuf) {
        let mut stack = vec![dir];
        while let Some(dir) = stack.pop() {
            let abs = self.top.join(&dir);
            match std::fs::symlink_metadata(&abs) {
                Ok(m) if m.is_dir() => {}
                Ok(_) => {
                    self.ignored_file(dir);
                    continue;
                }
                Err(_) => continue,
            }
            if std::fs::symlink_metadata(abs.join(".git")).is_ok() {
                // Another checkout (another session's worktree is left alone).
                self.nested(dir);
                continue;
            }
            if dir.to_str().is_none() {
                self.g.odd_names += 1;
                continue;
            }
            if self.rules.leaves(&dir, true) {
                self.leave(&dir, 0, LEFT_BY_RULE, true);
                continue;
            }
            if build_folder(self.top, &dir) {
                self.build_output(&dir);
                continue;
            }
            // A file among them comes round as a folder that isn't one.
            for n in self.names_in(&dir).unwrap_or_default() {
                stack.push(dir.join(n));
            }
        }
    }
}

/// The blobs of HEAD's files, by path (none before the first commit).
fn head_blobs(top: &Path) -> Result<BTreeMap<PathBuf, String>> {
    let mut out = BTreeMap::new();
    let head = ["rev-parse", "--verify", "--quiet", "HEAD^{commit}"];
    if !crate::fleet::git::git(top, &head).is_ok_and(|o| o.status.success()) {
        return Ok(out);
    }
    let listed = verify::git(
        top,
        None,
        &["ls-tree", "-r", "-z", "--full-tree", "HEAD"],
        None,
    )
    .context("listing the session's commit")?;
    for entry in verify::nul_split(&listed) {
        // `<mode> blob <id>\t<path>`.
        let Some(tab) = entry.iter().position(|b| *b == b'\t') else {
            continue;
        };
        let info = String::from_utf8_lossy(&entry[..tab]);
        if let Some(blob) = info.split(' ').nth(2) {
            out.insert(rel_of(&entry[tab + 1..]), blob.to_owned());
        }
    }
    Ok(out)
}

/// The staged files that are one of HEAD's under another name and much alike (git's own rename
/// detection), with the blob HEAD has and its name there.
fn renames(top: &Path, commits: bool) -> Result<BTreeMap<PathBuf, (String, PathBuf)>> {
    let mut out = BTreeMap::new();
    if !commits {
        return Ok(out);
    }
    let raw = verify::git(
        top,
        None,
        &[
            "diff-index",
            "--cached",
            "-z",
            "--raw",
            "-M",
            "--diff-filter=R",
            "HEAD",
        ],
        None,
    )
    .context("listing the checkout's renamed files")?;
    // `:<mode> <mode> <blob> <blob> R<like>`, the old path, the new one.
    let mut f = verify::nul_split(&raw);
    while let (Some(info), Some(was), Some(new)) = (f.next(), f.next(), f.next()) {
        if let Some(old) = String::from_utf8_lossy(info).split(' ').nth(2) {
            out.insert(rel_of(new), (old.to_owned(), rel_of(was)));
        }
    }
    Ok(out)
}

/// Gather the whole work tree of the checkout `top` (a blocking call; reads only).
pub fn gather(top: &Path) -> Result<Gathered> {
    let rules = Leaves::load(top);
    if rules.plus_lines > 0 {
        tracing::info!(
            lines = rules.plus_lines,
            "`+` lines in .pooltime/move are ignored: the whole work tree moves"
        );
    }
    let g = Gathered {
        plus_lines: rules.plus_lines,
        ..Gathered::default()
    };
    let mut w = Walk {
        top,
        rules,
        g,
        left: Vec::new(),
        seen: BTreeSet::new(),
    };
    // Every path git sees that isn't ignored.
    let mut visible: BTreeSet<PathBuf> = BTreeSet::new();

    // Tracked: git carries them; a submodule (a gitlink) with a checkout refuses.
    let cached = verify::git(top, None, &["ls-files", "-z", "-s"], None)
        .context("listing the checkout's files")?;
    let head = head_blobs(top)?;
    let blobs: BTreeMap<&str, &Path> = head
        .iter()
        .map(|(path, blob)| (blob.as_str(), path.as_path()))
        .collect();
    let edited = verify::git(top, None, &["ls-files", "-z", "-m"], None)
        .context("listing the checkout's changed files")?;
    let edited: BTreeSet<PathBuf> = verify::nul_split(&edited).map(rel_of).collect();
    // Marked skip-worktree (`S`) or assume-unchanged (lowercase): git sends the index's version
    // and says nothing of the file's.
    let tagged = verify::git(top, None, &["ls-files", "-z", "-v"], None)
        .context("listing the checkout's files")?;
    let hidden: BTreeSet<PathBuf> = verify::nul_split(&tagged)
        .filter(|e| e[0] == b'S' || e[0].is_ascii_lowercase())
        .filter_map(|e| e.get(2..).map(rel_of))
        .collect();
    let renamed = renames(top, !head.is_empty())?;
    for entry in verify::nul_split(&cached) {
        let Some(tab) = entry.iter().position(|b| *b == b'\t') else {
            continue;
        };
        let rel = rel_of(&entry[tab + 1..]);
        if entry.starts_with(b"160000 ")
            && std::fs::symlink_metadata(top.join(&rel).join(".git")).is_ok()
        {
            w.nested(rel);
        } else if rel.to_str().is_none() {
            w.g.odd_names += 1;
        } else if !entry.starts_with(b"160000 ") {
            // `<mode> <blob> <stage>`. What HEAD has as it is moves with the commits.
            let info = String::from_utf8_lossy(&entry[..tab]);
            let blob = info.split(' ').nth(1).unwrap_or_default();
            let base = head.get(&rel).map(|b| Base::here(b));
            // A new file may be one of HEAD's under another name: git says which, or it has
            // its very content.
            let base = base
                .or_else(|| {
                    renamed.get(&rel).map(|(blob, was)| Base {
                        blob,
                        was: Some(was),
                    })
                })
                .or_else(|| {
                    blobs.get_key_value(blob).map(|(blob, was)| Base {
                        blob,
                        was: Some(was),
                    })
                })
                .filter(|b| !EMPTY_BLOBS.contains(&b.blob) || head.contains_key(&rel));
            let staged = head.get(&rel).map(String::as_str) != Some(blob);
            let edited = edited.contains(&rel);
            if hidden.contains(&rel) {
                if staged {
                    w.index_only(&rel, blob, base, true);
                }
            } else if staged || edited {
                w.changed(&rel, base);
                if staged && edited && !w.g.added_secrets.contains(&rel) {
                    w.index_only(&rel, blob, base, false);
                }
            }
        }
        visible.insert(rel_of(&entry[tab + 1..]));
    }
    // Untracked, not ignored: git carries them in the WIP commit, but for secrets (a nested
    // repo shows as `dir/`).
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
            w.nested(rel);
            continue;
        }
        if rel.to_str().is_none() {
            w.g.odd_names += 1;
            continue;
        }
        if let Ok(m) = std::fs::symlink_metadata(top.join(&rel)) {
            w.g.seen.insert(rel.clone(), stamp(&m));
            if let Some(base) = head.get(&rel) {
                // Taken out of the index only: git carries it as an edit.
                w.changed(&rel, Some(Base::here(base)));
            } else if m.is_file() && !schedule_file(&rel) {
                w.plain(&rel, &m, false);
            }
        }
        visible.insert(rel);
    }

    // Ignored: folders git ignores whole, walked, and files.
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
            "--no-empty-directory",
        ],
        None,
    )
    .context("listing the checkout's ignored files")?;
    let mut dirs = BTreeSet::new();
    let mut files = BTreeSet::new();
    for entry in verify::nul_split(&ignored) {
        let rel = rel_of(entry);
        if entry.ends_with(b"/") {
            dirs.insert(rel);
        } else {
            files.insert(rel);
        }
    }
    // Nothing ignored in a folder that is untracked itself is among those: `git status` has it
    // (each path a pattern matches). Where the patterns match a build folder's files one by one
    // (`.venv/*`), the folder is ignored whole all the same when git sees nothing in it.
    let status = verify::git(
        top,
        None,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--ignored=matching",
            "--untracked-files=all",
        ],
        None,
    )
    .context("listing the checkout's ignored files")?;
    let empty_of_visible = |dir: &Path| {
        !visible
            .range(dir.to_path_buf()..)
            .next()
            .is_some_and(|p| p.starts_with(dir))
    };
    for entry in verify::nul_split(&status) {
        let Some(path) = entry.strip_prefix(b"!! ") else {
            continue;
        };
        let rel = rel_of(path);
        if rel.ancestors().any(|a| dirs.contains(a)) {
            continue;
        }
        let mut above: Vec<&Path> = rel.ancestors().skip(1).collect();
        above.pop();
        let build = above
            .into_iter()
            .rev()
            .find(|a| build_folder(top, a) && empty_of_visible(a));
        match build {
            Some(b) => {
                dirs.insert(b.to_path_buf());
            }
            None if path.ends_with(b"/") => {
                dirs.insert(rel);
            }
            None => {
                files.insert(rel);
            }
        }
    }
    w.unreadable(&dirs);
    for d in dirs {
        w.ignored_dir(d);
    }
    for f in files {
        w.ignored_file(f);
    }

    let Walk { mut g, left, .. } = w;
    g.files.sort_by(|a, b| a.path.cmp(&b.path));
    g.files.dedup_by(|a, b| a.path == b.path);
    g.nested.sort();
    g.nested.dedup();
    g.stays.sort();
    g.stays.dedup();
    g.unsent.sort();
    g.unsent.dedup();
    g.added_secrets.sort();
    g.added_secrets.dedup();
    g.env_files.sort_by(|a, b| a.path.cmp(&b.path));
    g.left = capped(left);
    Ok(g)
}

/// How long [`holds_work`] gives each git command.
const WORK_CHECK: std::time::Duration = std::time::Duration::from_secs(20);

/// How `git -C dir args…` ended within [`WORK_CHECK`]: its exit code and output, `None` when
/// it could not run or outlived it.
fn git_within(dir: &Path, args: &[&str]) -> Option<(i32, String)> {
    use std::io::Read as _;
    let mut cmd = crate::fleet::git::command();
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        out.read_to_string(&mut s).map(|_| s)
    });
    let status = crate::util::wait_with_deadline(
        &mut child,
        WORK_CHECK,
        std::time::Duration::from_millis(20),
    )
    .ok()??;
    let text = reader.join().ok()?.ok()?;
    Some((status.code()?, text))
}

/// [`git_within`]'s output when it succeeded.
fn git_ok(dir: &Path, args: &[&str]) -> Option<String> {
    match git_within(dir, args)? {
        (0, out) => Some(out),
        _ => None,
    }
}

/// Whether the checkout `dir` holds work of its own: changes or untracked files, a commit on
/// no remote-tracking ref under any ref (other branches, tags, the stash), with no remote any
/// commit at all, or linked worktrees of its repo elsewhere. A check that fails or outlives
/// [`WORK_CHECK`] counts as work.
fn holds_work(dir: &Path) -> bool {
    let Some(status) = git_ok(dir, &["status", "--porcelain"]) else {
        return true;
    };
    if !status.trim().is_empty() {
        return true;
    }
    let Some(worktrees) = git_ok(dir, &["worktree", "list", "--porcelain"]) else {
        return true;
    };
    if worktrees
        .lines()
        .filter(|l| l.starts_with("worktree "))
        .count()
        > 1
    {
        return true;
    }
    let Some(remotes) = git_ok(dir, &["remote"]) else {
        return true;
    };
    // Any commit at all: `--all` lists every ref's (an unborn HEAD and no refs: none).
    let Some(any) = git_ok(dir, &["rev-list", "-n1", "--all"]) else {
        return true;
    };
    if any.trim().is_empty() {
        // No commits: is HEAD unborn (exit 1), or did the check fail?
        return !matches!(
            git_within(dir, &["rev-parse", "--verify", "--quiet", "HEAD"]),
            Some((1, _))
        );
    }
    if remotes.trim().is_empty() {
        return true;
    }
    match git_ok(dir, &["rev-list", "-n1", "--all", "--not", "--remotes"]) {
        Some(o) => !o.trim().is_empty(),
        None => true,
    }
}

/// The other checkouts inside the worktree `top` that keep it from being removed with
/// everything in it (a whole-tree move's cleanup): any one outside build output (another
/// session's worktree under `.claude/worktrees/`, a nested clone), and one inside build output
/// ([`build_folder`]) only when it holds work ([`holds_work`]: a clean dependency checkout on
/// its remote goes). Not looked into: `.git` folders and the checkouts found.
pub fn cleanup_blockers(top: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    // A folder (relative to `top`) and whether it is in build output.
    let mut stack: Vec<(PathBuf, bool)> = vec![(PathBuf::new(), false)];
    while let Some((rel, in_build)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(top.join(&rel)) else {
            continue;
        };
        for e in rd.flatten() {
            let name = e.file_name();
            // Only real folders (a link's target is not in the checkout).
            if name == ".git" || !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let child = rel.join(&name);
            let abs = top.join(&child);
            if std::fs::symlink_metadata(abs.join(".git")).is_ok() {
                if !in_build || holds_work(&abs) {
                    found.push(child);
                }
                continue;
            }
            let build = in_build || build_folder(top, &child);
            stack.push((child, build));
        }
    }
    found.sort();
    found
}

/// Why the env files `envs` of the checkout `top` can't have their keys restored from Deploy
/// (`read`) on the target: a key Deploy lacks, or holds with another value than the file here,
/// names the files and keys (never a value). `None`: every key is there as it is here.
pub fn deploy_refusal(
    top: &Path,
    envs: &[EnvNeed],
    read: &dyn Fn() -> Result<crate::secrets::Entries>,
) -> Option<String> {
    if envs.iter().all(|e| e.keys.is_empty()) {
        return None;
    }
    let without = "or add a line `-<file>` to `.pooltime/move` at the checkout's top to move \
                   without that file (it stays on this machine)";
    let entries = match read() {
        Ok(e) => e,
        Err(e) => {
            return Some(format!(
                "the session's checkout has env files whose keys must be in Bitwarden's Deploy \
                 collection, and reading it here failed: {e:#}. Make it readable here, \
                 {without}"
            ))
        }
    };
    let mut bad: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let (mut missing, mut different) = (false, false);
    for e in envs {
        let text = std::fs::read_to_string(top.join(&e.path)).unwrap_or_default();
        let values = crate::secrets::envfile::values(&text);
        for k in &e.keys {
            let here = values.get(k).map(crate::secrets::Secret::expose);
            let there = entries.keys.get(k).map(crate::secrets::Secret::expose);
            let why = match (here, there) {
                (_, None) => {
                    missing = true;
                    "missing"
                }
                (Some(a), Some(b)) if a == b => continue,
                (Some(a), Some(b)) if a.trim() == b.trim() => {
                    different = true;
                    "different, only in the spaces or line endings at its ends"
                }
                _ => {
                    different = true;
                    "different"
                }
            };
            bad.entry(e.path.display().to_string())
                .or_default()
                .push(format!("{k} ({why})"));
        }
    }
    if bad.is_empty() {
        return None;
    }
    let list: Vec<String> = bad
        .iter()
        .map(|(f, ks)| format!("{f}: {}", ks.join(", ")))
        .collect();
    // `add` never changes a value that is there.
    let mut fix = Vec::new();
    if missing {
        fix.push(
            "Save the missing ones there, in the session's checkout (`pooltime secrets add \
             Deploy --env <file>:<keys>`)",
        );
    }
    if different {
        fix.push(
            "Change the different ones in Bitwarden, or in the env file if that is the wrong one",
        );
    }
    Some(format!(
        "the session's checkout has env files whose keys are not in Bitwarden's Deploy \
         collection as they are here ({}). {}, {without}",
        list.join("; "),
        fix.join(". ")
    ))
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
/// each file written is journaled first and an overwritten one kept. Nothing is ever written
/// through a link or into `.git`. The files, with the size the source sent, for the verify (a
/// log's only by its presence: [`any_size`]). A file that did not arrive is left to the verify
/// to name.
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
        sent.push(verify::Sent {
            rel: f.path.clone(),
            size: f.size,
            kept_theirs: any_size(&f.path),
        });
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
        match (journal.as_mut(), keep) {
            (Some(j), Some(k)) => {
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
                "-c",
                "core.excludesFile=/dev/null",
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

    /// A checkout ignoring `ignore` (and nothing from the machine's own excludes), with a
    /// tracked file under `build/` and a node project in `web/`.
    fn repo(ignore: &str) -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().canonicalize().unwrap().join("app");
        std::fs::create_dir_all(&top).unwrap();
        git(&top, &["init", "-q"]);
        git(&top, &["config", "core.excludesFile", "/dev/null"]);
        put(&top, ".gitignore", ignore);
        put(&top, "src/main.rs", "fn main() {}\n");
        put(&top, "build/keep.txt", "tracked under build\n");
        put(&top, "web/package.json", "{}\n");
        git(&top, &["add", "-A", "-f"]);
        git(&top, &["commit", "-qm", "one"]);
        (tmp, top)
    }

    fn paths(g: &Gathered) -> Vec<String> {
        g.files
            .iter()
            .map(|f| f.path.to_string_lossy().into_owned())
            .collect()
    }

    fn left(g: &Gathered) -> Vec<(String, String)> {
        g.left
            .iter()
            .map(|s| (s.path.clone(), s.why.clone()))
            .collect()
    }

    #[test]
    fn only_ignored_files_go_and_build_output_only_where_git_ignores_it_whole() {
        let (_t, top) =
            repo("build/\ntarget/\nnode_modules/\nnotes/\n*.o\n.DS_Store\ndist/\n*.local\n*.log\n");
        put(&top, "build/out.bin", "beside a tracked file");
        put(&top, "target/debug/app", "built");
        put(&top, "target/notes.md", "a note in build output");
        put(&top, "node_modules/x/index.js", "dep");
        put(&top, "node_modules/x/README.md", "a dependency's readme");
        put(&top, "notes/plan.md", "the plan");
        put(&top, "src/gen.o", "object");
        put(
            &top,
            "lib/build/x.o",
            "object in a folder named build, no marker",
        );
        put(&top, "web/dist/app.js", "built beside package.json");
        put(&top, "tools/dist/howto.txt", "no package.json here");
        put(
            &top,
            "conf/x.local",
            "only a pattern-ignored file in its folder",
        );
        put(&top, "logs/run.log", "a log");
        put(&top, ".DS_Store", "noise");
        put(&top, "new.txt", "untracked: git carries it");
        let g = gather(&top).unwrap();
        assert_eq!(
            paths(&g),
            [
                "build/out.bin",
                "conf/x.local",
                "lib/build/x.o",
                "logs/run.log",
                "notes/plan.md",
                "src/gen.o",
                "tools/dist/howto.txt",
            ]
        );
        assert_eq!(g.refusal(), None);
        assert_eq!(g.bytes, g.files.iter().map(|f| f.size).sum::<u64>());
        // A note in build output is listed and stays on the source, keeping its worktree; a
        // dependency store's readme is not looked for.
        assert_eq!(g.stays, [PathBuf::from("target/notes.md")]);
        assert_eq!(
            left(&g),
            [(
                "target/notes.md".to_owned(),
                "in a build folder: kept on this machine, not moved".to_owned()
            )]
        );
        assert!(g.unsent.is_empty());
        assert!(any_size(Path::new("logs/run.log")));
        assert!(!any_size(Path::new("notes/plan.md")));
    }

    #[test]
    fn only_notes_stay_from_build_output_never_what_a_build_generates() {
        // `build/` at the top holds a tracked file ([`repo`]): an Android module's is output.
        let (_t, top) = repo("build/\ntarget/\n*.egg-info/\nCMakeFiles/\n");
        put(&top, "android/build.gradle", "// the marker beside build/");
        git(&top, &["add", "android/build.gradle"]);
        git(&top, &["commit", "-qm", "android"]);
        put(&top, "android/build/intermediates/x/R.txt", "int id 1");
        put(&top, "android/build/CMakeFiles/a.txt", "generated");
        put(
            &top,
            "android/build/CMakeCache.txt",
            "CMAKE_BUILD_TYPE:STRING=Debug",
        );
        put(&top, "android/build/deep/notes.md", "a note");
        put(&top, "target/notes.txt", "a note at the top");
        // Folders whose files are all generated, at the top of their own: never looked into.
        put(&top, "pkg.egg-info/SOURCES.txt", "setup.py");
        put(
            &top,
            "CMakeFiles/TargetDirectories.txt",
            "/r/app/CMakeFiles/x.dir",
        );
        put(
            &top,
            "android/build/CMakeFiles/TargetDirectories.txt",
            "generated",
        );
        put(&top, "target/debug/out.txt", "generated deeper");
        let g = gather(&top).unwrap();
        let mut stays = g.stays.clone();
        stays.sort();
        assert_eq!(
            stays,
            [
                PathBuf::from("android/build/deep/notes.md"),
                PathBuf::from("target/notes.txt")
            ]
        );
    }

    #[test]
    fn the_projects_own_rules_leave_a_plus_line_is_ignored_and_a_build_folder_never_refuses() {
        let (_t, top) = repo("node_modules/\nscratch/\n.build/\n");
        put(
            &top,
            ".pooltime/move",
            "# the project's excludes\n-scratch/big/\n+node_modules/.patches/\n+scratch/big/\n",
        );
        put(&top, "scratch/big/blob.bin", "x");
        put(&top, "scratch/small.txt", "y");
        put(&top, "node_modules/.patches/fix.patch", "p");
        put(&top, "node_modules/x/index.js", "dep");
        // Checkouts inside build folders (swift's, a git dependency's): never a refusal.
        for d in ["node_modules/gitdep", ".build/checkouts/pkg"] {
            std::fs::create_dir_all(top.join(d)).unwrap();
            git(&top.join(d), &["init", "-q"]);
        }
        let g = gather(&top).unwrap();
        assert_eq!(g.refusal(), None, "{:?}", g.nested);
        // A `+` line of older versions carries nothing more and leaves nothing out: counted,
        // never an error.
        assert_eq!(paths(&g), ["scratch/small.txt"]);
        assert_eq!(g.plus_lines, 2);
        // What a `-` line leaves stays on the source, folder and all.
        assert_eq!(g.stays, [PathBuf::from("scratch/big")]);
    }

    #[test]
    fn patterns() {
        let r = Leaves::parse("-*.md\n-/top.txt\n-a/**/z\n-d/\n+keep.md\nnothing\n");
        let c = |p: &str, dir| r.leaves(Path::new(p), dir);
        assert!(c("x/y/readme.md", false));
        assert!(c("keep.md", false), "a `+` line changes nothing");
        assert_eq!(r.plus_lines, 1);
        assert!(c("top.txt", false));
        assert!(!c("x/top.txt", false));
        assert!(c("a/z", false));
        assert!(c("a/b/c/z", false));
        assert!(c("a/b/c/z/in", false));
        assert!(c("x/d/f", false));
        assert!(!c("x/d", false), "a file named d is no folder");
        assert!(glob("a*b?c", "aXXbYc"));
        assert!(!glob("a*b", "acbx"));
        assert!(!glob("*.md", "md"));
    }

    #[test]
    fn secrets_with_ordinary_names_and_links_are_listed_not_copied() {
        let (_t, top) = repo(
            ".env\n*.pem\nlinks/\nkeys/\n.streamlit/\nconfig/\nkeystore.properties\n.secrets\n\
             *.local.sh\nsrc/secrets.ts\n*.local.js\n",
        );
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
        put(&top, ".streamlit/secrets.toml", "db = \"placeholder\"\n");
        put(&top, "config/secrets.yml", "key: placeholder\n");
        put(
            &top,
            "keystore.properties",
            "storeFile=app.jks\nstorePassword=android1\n",
        );
        put(&top, ".secrets", "A=placeholder\nB=placeholder\n");
        put(
            &top,
            "deploy.local.sh",
            "#!/bin/sh\nexport GITHUB_TOKEN=ghp_placeholderplaceholder\n",
        );
        std::fs::create_dir_all(top.join("links")).unwrap();
        std::os::unix::fs::symlink(top.join("src/main.rs"), top.join("links/main")).unwrap();
        // Untracked, not ignored: kept out of the WIP commit too.
        put(
            &top,
            "creds/release.properties",
            "keyPassword=VALUE-K-FAKE-123456\n",
        );
        // Git-ignored code named like a secret: no exception for code there.
        put(&top, "src/secrets.ts", "export const a = 1;\n");
        put(&top, "auth.local.js", "module.exports = {};\n");
        // A short password is still one; lines that only look like it go.
        put(&top, "config/database.yml", "password: s3cret99\n");
        put(&top, "config/model.yml", "max_tokens: 1024\n");
        put(&top, "config/db.yml", "password: ${DB_PASSWORD}\n");
        put(&top, "web/.env.local", "WEB_KEY=placeholder\n");
        // Code and config that only look like it go (untracked code with git).
        put(&top, "config/app.yml", "port: 8080\n");
        put(&top, "src/token_count.rs", "fn count() {}\n");
        put(
            &top,
            "src/auth.ts",
            "const t = \"ghp_placeholderplaceholder\";\n",
        );
        let g = gather(&top).unwrap();
        assert_eq!(
            paths(&g),
            ["config/app.yml", "config/db.yml", "config/model.yml"],
            "{:?}",
            left(&g)
        );
        for (p, why) in [
            (".env", "Deploy"),
            (".secrets", "secret"),
            (".streamlit/secrets.toml", "secret"),
            ("config/secrets.yml", "secret"),
            ("config/database.yml", "secret"),
            ("creds/release.properties", "secret"),
            ("deploy.local.sh", "secret"),
            ("keys/notes.txt", "secret"),
            ("keystore.properties", "secret"),
            ("links/main", "link"),
            ("server.pem", "secret"),
            ("src/auth.ts", "secret"),
            ("src/secrets.ts", "secret"),
            ("auth.local.js", "secret"),
            ("web/.env.local", "Deploy"),
        ] {
            assert!(
                left(&g).iter().any(|(l, w)| l == p && w.contains(why)),
                "{p}: {:?}",
                left(&g)
            );
            // Env files (their keys come from Deploy) and links don't hold the worktree.
            let stays = !matches!(why, "Deploy" | "link");
            assert_eq!(g.stays.contains(&PathBuf::from(p)), stays, "{p}");
        }
        assert_eq!(
            g.unsent,
            [
                PathBuf::from("creds/release.properties"),
                PathBuf::from("src/auth.ts"),
                PathBuf::from("web/.env.local")
            ]
        );
        assert_eq!(
            g.env_files,
            [
                EnvNeed {
                    path: ".env".into(),
                    keys: vec!["API_TOKEN".into(), "DB_URL".into()],
                },
                EnvNeed {
                    path: "web/.env.local".into(),
                    keys: vec!["WEB_KEY".into()],
                }
            ]
        );
    }

    #[test]
    fn a_minus_line_leaves_an_env_file_unchecked_whether_git_ignores_it_or_not() {
        let (_t, top) = repo("secret.env\n");
        put(&top, ".pooltime/move", "-.env\n-secret.env\n");
        // Untracked and not ignored, and ignored: both left as the line says.
        put(&top, ".env", "API_KEY=VALUE-A-FAKE\n");
        put(&top, "secret.env", "B_KEY=VALUE-B-FAKE\n");
        let g = gather(&top).unwrap();
        assert!(g.env_files.is_empty(), "{:?}", g.env_files);
        assert_eq!(g.unsent, [PathBuf::from(".env")]);
        for p in [".env", "secret.env"] {
            assert!(
                left(&g)
                    .iter()
                    .any(|(l, w)| l == p && w == "left by .pooltime/move"),
                "{p}: {:?}",
                left(&g)
            );
            assert!(g.stays.contains(&PathBuf::from(p)));
        }
        // So Deploy is never asked.
        assert_eq!(
            deploy_refusal(&top, &g.env_files, &|| panic!("Deploy read")),
            None
        );
    }

    #[test]
    fn cleanup_keeps_a_worktree_only_for_checkouts_with_work_or_outside_build_output() {
        let (t, top) = repo(".build/\n.claude/worktrees/\n");
        // A dependency's remote, with one commit.
        let origin = t.path().join("dep-origin");
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q"]);
        put(&origin, "Package.swift", "// dep\n");
        git(&origin, &["add", "-A"]);
        git(&origin, &["commit", "-qm", "dep"]);
        let dep = top.join(".build/checkouts/dep");
        std::fs::create_dir_all(dep.parent().unwrap()).unwrap();
        git(
            &top,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                dep.to_str().unwrap(),
            ],
        );
        // Clean and on its remote: a dependency, removed with the worktree.
        assert!(cleanup_blockers(&top).is_empty());
        // A dirty file: kept.
        put(&dep, "Sources/patch.swift", "// local\n");
        assert_eq!(
            cleanup_blockers(&top),
            [PathBuf::from(".build/checkouts/dep")]
        );
        // A local commit (clean again): kept.
        git(&dep, &["add", "-A"]);
        git(&dep, &["commit", "-qm", "local"]);
        assert_eq!(git(&dep, &["status", "--porcelain"]), "");
        assert_eq!(
            cleanup_blockers(&top),
            [PathBuf::from(".build/checkouts/dep")]
        );
        git(&dep, &["reset", "-q", "--hard", "HEAD~1"]);
        assert!(cleanup_blockers(&top).is_empty());
        // Clean and on its remote, but with work elsewhere in the repo: kept. An unpushed side
        // branch:
        git(&dep, &["branch", "side"]);
        git(&dep, &["checkout", "-q", "side"]);
        put(&dep, "side.txt", "side");
        git(&dep, &["add", "-A"]);
        git(&dep, &["commit", "-qm", "side"]);
        git(&dep, &["checkout", "-q", "-"]);
        assert_eq!(
            cleanup_blockers(&top),
            [PathBuf::from(".build/checkouts/dep")]
        );
        git(&dep, &["branch", "-q", "-D", "side"]);
        assert!(cleanup_blockers(&top).is_empty());
        // A stash:
        put(&dep, "Package.swift", "// stashed edit\n");
        git(&dep, &["stash", "-q"]);
        assert_eq!(git(&dep, &["status", "--porcelain"]), "");
        assert_eq!(
            cleanup_blockers(&top),
            [PathBuf::from(".build/checkouts/dep")]
        );
        git(&dep, &["stash", "drop", "-q"]);
        assert!(cleanup_blockers(&top).is_empty());
        // A linked worktree elsewhere:
        let linked = t.path().join("dep-linked");
        git(
            &dep,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                linked.to_str().unwrap(),
            ],
        );
        assert_eq!(
            cleanup_blockers(&top),
            [PathBuf::from(".build/checkouts/dep")]
        );
        git(&dep, &["worktree", "remove", linked.to_str().unwrap()]);
        assert!(cleanup_blockers(&top).is_empty());
        // An empty repo (HEAD unborn, nothing in it): removable.
        let empty = top.join(".build/checkouts/empty");
        std::fs::create_dir_all(&empty).unwrap();
        git(&empty, &["init", "-q"]);
        assert!(cleanup_blockers(&top).is_empty());
        std::fs::remove_dir_all(&empty).unwrap();
        // One git can't read (its repo gone): kept, the check failing closed.
        put(
            &top,
            ".build/checkouts/broken/.git",
            "gitdir: /nonexistent/repo\n",
        );
        assert_eq!(
            cleanup_blockers(&top),
            [PathBuf::from(".build/checkouts/broken")]
        );
        std::fs::remove_dir_all(top.join(".build/checkouts/broken")).unwrap();
        // No remote at all, with a commit: kept.
        let lone = top.join(".build/checkouts/lone");
        std::fs::create_dir_all(&lone).unwrap();
        git(&lone, &["init", "-q"]);
        put(&lone, "a.txt", "a");
        git(&lone, &["add", "-A"]);
        git(&lone, &["commit", "-qm", "a"]);
        assert_eq!(
            cleanup_blockers(&top),
            [PathBuf::from(".build/checkouts/lone")]
        );
        std::fs::remove_dir_all(&lone).unwrap();
        // Another session's worktree, clean or not, always keeps it.
        git(
            &top,
            &["worktree", "add", "-q", "-b", "w", ".claude/worktrees/w"],
        );
        assert_eq!(
            cleanup_blockers(&top),
            [PathBuf::from(".claude/worktrees/w")]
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
        assert!(!paths(&g).iter().any(|p| p.contains("inside")));
        // An untracked nested clone refuses.
        let inner = top.join("lib/inner");
        std::fs::create_dir_all(&inner).unwrap();
        git(&inner, &["init", "-q"]);
        put(inner.parent().unwrap(), "inner/x.txt", "x");
        let g = gather(&top).unwrap();
        assert_eq!(g.nested, [PathBuf::from("lib/inner")]);
        assert!(g.refusal().unwrap().contains("1 other checkout"));
        std::fs::remove_dir_all(&inner).unwrap();
        // So does one in an ignored folder that is not build output.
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
        let (_t, top) = repo(".claude/*.lock\n.claude/settings.local.json\n");
        put(&top, ".claude/scheduled_tasks.lock", "1");
        put(&top, ".claude/settings.local.json", "{}");
        let got = paths(&gather(&top).unwrap());
        assert_eq!(got, [".claude/settings.local.json"]);
    }

    #[test]
    fn build_names_and_markers() {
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
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path();
        put(top, "ex/mix.exs", "");
        put(top, "go/go.mod", "");
        put(top, "android/build.gradle.kts", "");
        for (rel, want) in [
            ("ex/deps", true),
            ("deps", false),
            ("go/vendor", true),
            ("vendor", false),
            ("android/build", true),
            ("docs/build", false),
            ("docs/out", false),
            ("target", true),
            ("x/node_modules", true),
        ] {
            assert_eq!(build_folder(top, Path::new(rel)), want, "{rel}");
        }
    }

    #[test]
    fn deploy_must_hold_every_env_key_as_it_is_here() {
        use crate::secrets::{Entries, Keys, Secret};
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path();
        put(
            top,
            ".env.production",
            "DATABASE_URL=VALUE-P-FAKE\nA=VALUE-A-FAKE\n",
        );
        put(top, ".env.development", "DATABASE_URL=VALUE-D-FAKE\n");
        let envs = vec![
            EnvNeed {
                path: ".env.production".into(),
                keys: vec!["DATABASE_URL".into(), "A".into()],
            },
            EnvNeed {
                path: ".env.development".into(),
                keys: vec!["DATABASE_URL".into()],
            },
        ];
        let deploy = |keys: &[(&str, &str)]| {
            let keys: BTreeMap<String, Secret> = keys
                .iter()
                .map(|(k, v)| ((*k).to_owned(), Secret::new(*v)))
                .collect();
            move || {
                Ok(Entries {
                    keys: Keys::from(keys.clone()),
                    files: BTreeMap::new(),
                })
            }
        };
        // One name, two values here: Deploy can't hold both.
        let why = deploy_refusal(
            top,
            &envs,
            &deploy(&[("DATABASE_URL", "VALUE-P-FAKE"), ("A", "VALUE-A-FAKE")]),
        )
        .unwrap();
        assert!(
            why.contains(".env.development: DATABASE_URL (different)"),
            "{why}"
        );
        assert!(!why.contains(".env.production"), "{why}");
        assert!(
            why.contains("Bitwarden's Deploy") && why.contains("`-<file>`"),
            "{why}"
        );
        assert!(!why.contains("VALUE-"), "{why}");
        // `add` leaves a value that is there as it is: no way out of this one.
        assert!(
            why.contains("in Bitwarden, or in the env file") && !why.contains("secrets add"),
            "{why}"
        );
        let why = deploy_refusal(
            top,
            &envs[..1],
            &deploy(&[("DATABASE_URL", "VALUE-P-FAKE")]),
        )
        .unwrap();
        assert!(why.contains(".env.production: A (missing)"), "{why}");
        assert!(
            why.contains("pooltime secrets add Deploy") && !why.contains("in the env file"),
            "{why}"
        );
        assert_eq!(
            deploy_refusal(
                top,
                &envs[..1],
                &deploy(&[("DATABASE_URL", "VALUE-P-FAKE"), ("A", "VALUE-A-FAKE")])
            ),
            None
        );
        // Spaces at a value's ends are part of it, as a command gets it.
        put(top, "a.env", "A=\" VALUE-A-FAKE\"\n");
        let spaced = [EnvNeed {
            path: "a.env".into(),
            keys: vec!["A".into()],
        }];
        let why = deploy_refusal(top, &spaced, &deploy(&[("A", "VALUE-A-FAKE")])).unwrap();
        assert!(
            why.contains("A (different, only in the spaces or line endings at its ends)"),
            "{why}"
        );
        assert_eq!(
            deploy_refusal(top, &spaced, &deploy(&[("A", " VALUE-A-FAKE")])),
            None
        );
        let why = deploy_refusal(top, &envs, &|| anyhow::bail!("no login here")).unwrap();
        assert!(
            why.contains("reading it here failed: no login here"),
            "{why}"
        );
        // No keys, nothing read.
        assert_eq!(
            deploy_refusal(top, &[], &|| panic!("read with nothing to check")),
            None
        );
    }

    #[test]
    fn placing_over_a_checkout_keeps_what_it_overwrites_and_an_undo_puts_it_back() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let (src, wt) = (tmp.path().join("src"), tmp.path().join("wt"));
        put(&src, "notes/plan.md", "the session's plan");
        put(&src, "notes/new.md", "new");
        put(&src, "run.sh", "#!/bin/sh\n");
        put(&src, "logs/run.log", "a log");
        std::fs::set_permissions(src.join("run.sh"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        put(&wt, "notes/plan.md", "the target's own plan");
        put(&wt, "run.sh", "#!/bin/sh\n");
        let file = |p: &str, size| TreeFile {
            path: p.into(),
            size,
        };
        let tree = Tree {
            files: vec![
                file("logs/run.log", 5),
                file("notes/new.md", 3),
                file("notes/plan.md", 18),
                file("run.sh", 10),
            ],
            ..Tree::default()
        };
        let (journal, backup) = (tmp.path().join("m.tree.journal"), tmp.path().join("m.ow"));
        let keep = Keep {
            journal: &journal,
            backup: &backup,
        };
        let sent = place(&src, &wt, &tree, Some(&keep)).unwrap();
        assert_eq!(sent.len(), 4);
        // A log counts by its presence only.
        assert!(sent
            .iter()
            .all(|s| s.kept_theirs == (s.rel == Path::new("logs/run.log"))));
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

    /// A made-up value no scanner of this repo's commits should see whole.
    fn fake(prefix: &str) -> String {
        format!("{prefix}{}", "A1b2C3d4E5".repeat(4))
    }

    #[test]
    fn staged_secrets_refuse_the_move_naming_only_the_file() {
        let (_t, top) = repo(".env\n");
        let pem = format!("-----BEGIN {} KEY-----\n{}\n", "PRIVATE", fake("MII"));
        put(&top, "server.pem", &pem);
        git(&top, &["add", "server.pem"]);
        put(&top, "conf/app.yml", &format!("api_token: {}\n", fake("t")));
        git(&top, &["add", "-N", "conf/app.yml"]);
        put(&top, "src/plain.rs", "fn plain() {}\n");
        git(&top, &["add", "src/plain.rs"]);
        let g = gather(&top).unwrap();
        let why = g.refusal().expect("staged secrets refuse");
        for f in ["server.pem", "conf/app.yml"] {
            assert!(why.contains(f), "{f}: {why}");
        }
        assert!(!why.contains("plain.rs") && !why.contains("A1b2"), "{why}");
    }

    #[test]
    fn a_staged_env_file_is_held_back_and_compared_with_deploy_like_an_unstaged_one() {
        let (_t, top) = repo(".env\n");
        put(&top, ".env", "API_TOKEN=VALUE-A-FAKE\n");
        git(&top, &["add", "-f", ".env"]);
        let g = gather(&top).unwrap();
        assert_eq!(g.refusal(), None);
        assert_eq!(g.unsent, [PathBuf::from(".env")]);
        assert_eq!(g.env_files.len(), 1);
        assert_eq!(g.env_files[0].keys, ["API_TOKEN"]);
        assert!(g.stays.is_empty(), "its keys come back from Deploy");
        // A `-` line leaves a staged file git has no commit of, too.
        put(&top, ".pooltime/move", "-.env\n");
        let g = gather(&top).unwrap();
        assert!(g.env_files.is_empty());
        assert_eq!(g.unsent, [PathBuf::from(".env")]);
        assert_eq!(g.stays, [PathBuf::from(".env")]);
    }

    #[test]
    fn a_tracked_files_edit_refuses_only_when_it_adds_a_secret() {
        let (_t, top) = repo("");
        let old = fake("old");
        // Enough of the same for git to see a rename.
        let more = "a_setting: that stays as it is\n".repeat(9);
        put(
            &top,
            "conf/app.yml",
            &format!("api_token: {old}\nport: 1\n{more}"),
        );
        put(&top, "conf/plain.yml", "port: 1\n");
        put(&top, ".env.test", "A_KEY=VALUE-A-FAKE\n");
        git(&top, &["add", "-A", "-f"]);
        git(&top, &["commit", "-qm", "with a made-up key"]);
        assert_eq!(gather(&top).unwrap().refusal(), None, "unchanged");
        // Edits around what HEAD has already, a rename with it, comments in an env file.
        put(
            &top,
            "conf/app.yml",
            &format!("# moved\nport: 2\n  api_token:   {old}\n{more}"),
        );
        put(&top, ".env.test", "# a note\nA_KEY=VALUE-A-FAKE\n");
        assert_eq!(gather(&top).unwrap().refusal(), None);
        git(&top, &["mv", "conf/app.yml", "conf/renamed.yml"]);
        git(&top, &["add", "-A"]);
        assert_eq!(gather(&top).unwrap().refusal(), None, "staged, renamed");
        // An edit that adds one, unstaged and then staged.
        put(
            &top,
            "conf/plain.yml",
            &format!("port: 1\napi_token: {}\n", fake("new")),
        );
        for staged in [false, true] {
            if staged {
                git(&top, &["add", "-A"]);
            }
            let g = gather(&top).unwrap();
            let why = g.refusal().expect("the edit adds a secret");
            assert!(why.contains("conf/plain.yml"), "{why}");
            assert!(!why.contains("renamed") && !why.contains("A1b2"), "{why}");
            assert!(!g.unsent.contains(&PathBuf::from("conf/plain.yml")));
        }
        git(&top, &["checkout", "-q", "HEAD", "--", "conf/plain.yml"]);
        // A key changed in a tracked env file.
        put(&top, ".env.test", "A_KEY=VALUE-B-FAKE\n");
        assert!(gather(&top)
            .unwrap()
            .refusal()
            .unwrap()
            .contains(".env.test"));
    }

    #[test]
    fn ignored_paths_in_an_untracked_folder_are_gathered_like_any_other() {
        // Issue #287: git lists nothing ignored in a folder that is untracked itself.
        let (_t, top) = repo("build/\n*.key\nnotes/\n.venv/*\n");
        put(&top, "android/build.gradle", "// marker\n");
        put(&top, "android/build/notes.md", "a note in build output\n");
        put(&top, "android/build/out.bin", "built\n");
        put(&top, "android/app/release.key", "x\n");
        put(&top, "android/app/notes/plan.md", "the plan\n");
        put(&top, "android/app/src/Main.kt", "class Main\n");
        put(&top, "android/.venv/lib/x.py", "dep\n");
        let g = gather(&top).unwrap();
        assert_eq!(paths(&g), ["android/app/notes/plan.md"], "{:?}", left(&g));
        assert_eq!(
            g.stays,
            [
                PathBuf::from("android/app/release.key"),
                PathBuf::from("android/build/notes.md")
            ]
        );
    }

    #[test]
    fn secrets_by_name_in_a_build_folder_stay_and_compiled_code_does_not_count() {
        let (_t, top) = repo("target/\n");
        for f in [
            "target/release.jks",
            "target/api_token",
            "target/x/creds.json",
        ] {
            put(&top, f, "x");
        }
        for f in [
            "target/debug/auth.d",
            "target/debug/libtoken-1a2b.rlib",
            "target/classes/Session.class",
            "target/debug/.fingerprint/auth-1a2b/lib-auth",
        ] {
            put(&top, f, "x");
        }
        put(&top, "target/debug/token-server", "\u{7f}ELF\u{2}\u{1}");
        let g = gather(&top).unwrap();
        assert_eq!(
            g.stays,
            [
                PathBuf::from("target/api_token"),
                PathBuf::from("target/release.jks"),
                PathBuf::from("target/x/creds.json")
            ]
        );
    }

    #[test]
    fn a_folder_that_cannot_be_read_is_listed_and_keeps_the_worktree() {
        use std::os::unix::fs::PermissionsExt;
        let (_t, top) = repo("notes/\ntarget/\n");
        let dirs = ["notes/locked", "target/locked", "plain/locked"];
        for d in dirs {
            put(&top, &format!("{d}/x.md"), "x");
            std::fs::set_permissions(top.join(d), std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        let readable = std::fs::read_dir(top.join(dirs[0])).is_ok();
        let g = gather(&top);
        for d in dirs {
            std::fs::set_permissions(top.join(d), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        if readable {
            return; // root reads everything
        }
        let g = g.unwrap();
        for d in dirs {
            assert!(g.stays.contains(&PathBuf::from(d)), "{d}: {:?}", g.stays);
            assert!(
                left(&g)
                    .iter()
                    .any(|(p, w)| p == d && w.contains("could not be read")),
                "{d}: {:?}",
                left(&g)
            );
        }
    }

    #[test]
    fn a_doc_about_sessions_or_bearer_tokens_goes() {
        let (_t, top) = repo("plans/\n");
        let doc = "Send `Authorization: Bearer <token>` or `Bearer $TOKEN`.\n";
        for f in [
            "2026-session-move.md",
            "plans/2026-session-move.md",
            "plans/api.md",
        ] {
            put(&top, f, doc);
        }
        put(&top, "plans/secrets.md", "x");
        put(&top, "plans/session.json", "{}");
        put(
            &top,
            "plans/real.md",
            &format!("Authorization: Bearer {}\n", fake("")),
        );
        let g = gather(&top).unwrap();
        assert!(g.unsent.is_empty(), "{:?}", g.unsent);
        assert_eq!(paths(&g), ["plans/2026-session-move.md", "plans/api.md"]);
        assert_eq!(g.stays.len(), 3);
    }

    #[test]
    fn a_file_written_after_the_look_is_noticed_in_the_commit() {
        let (_t, top) = repo("");
        put(&top, "a.txt", "one\n");
        put(&top, "src/main.rs", "fn main() { a() }\n");
        let commit = || {
            git(&top, &["add", "-A"]);
            let tree = git(&top, &["write-tree"]);
            let c = git(&top, &["commit-tree", &tree, "-p", "HEAD", "-m", "w"]);
            git(&top, &["reset", "-q"]);
            c
        };
        let g = gather(&top).unwrap();
        assert!(g.settled(&top, "HEAD", &commit()).unwrap());
        // Changed, made, or a tracked file edited since.
        for (f, body) in [
            ("a.txt", "two!\n"),
            ("b.txt", "new\n"),
            ("web/package.json", "[]\n"),
        ] {
            let g = gather(&top).unwrap();
            put(&top, f, body);
            assert!(!g.settled(&top, "HEAD", &commit()).unwrap(), "{f}");
        }
    }

    #[test]
    fn a_secret_head_has_goes_when_only_the_index_lost_it() {
        let (_t, top) = repo("");
        put(
            &top,
            "conf/app.yml",
            &format!("api_token: {}\n", fake("old")),
        );
        git(&top, &["add", "-A"]);
        git(&top, &["commit", "-qm", "with a made-up key"]);
        git(&top, &["rm", "-q", "--cached", "conf/app.yml"]);
        let g = gather(&top).unwrap();
        assert_eq!((g.refusal(), g.unsent.len()), (None, 0));
    }

    #[test]
    fn what_is_left_is_capped_with_the_secrets_named() {
        let left = (0..60)
            .map(|i| Skipped {
                path: format!("a{i:02}"),
                bytes: 1,
                why: LINK.into(),
            })
            .chain([Skipped {
                path: "z.pem".into(),
                bytes: 1,
                why: "a secret: never copied".into(),
            }])
            .collect();
        let left = capped(left);
        assert_eq!(left.len(), LEFT_MAX);
        assert!(left.iter().any(|s| s.path == "z.pem"));
        assert_eq!(left.last().unwrap().path, "…and 12 more");
    }

    #[test]
    fn a_new_secret_known_only_by_its_name_refuses_whatever_else_changed() {
        let (_t, top) = repo("");
        put(&top, "gone.txt", "some unrelated text\nof two lines\n");
        put(&top, "empty.txt", "");
        put(&top, "db_token.txt", "correct horse\n");
        put(&top, "auth.rs", "fn auth() {}\n");
        git(&top, &["add", "-A"]);
        git(&top, &["commit", "-qm", "two"]);
        let refused = |f: &str| {
            let why = gather(&top).unwrap().refusal();
            why.is_some_and(|w| w.contains(f))
        };
        // Beside the deletion of an unrelated file.
        put(&top, "db_password.txt", "battery staple\n");
        git(&top, &["rm", "-q", "gone.txt"]);
        git(&top, &["add", "db_password.txt"]);
        assert!(refused("db_password.txt"), "not a rename of gone.txt");
        // Only announced (`add -N`): the index has the empty blob, as HEAD's empty file.
        git(&top, &["reset", "-q", "--hard"]);
        put(&top, "db_password.txt", "battery staple\n");
        git(&top, &["add", "-N", "db_password.txt"]);
        assert!(refused("db_password.txt"), "added with -N");
        git(&top, &["rm", "-q", "--cached", "db_password.txt"]);
        std::fs::remove_file(top.join("db_password.txt")).unwrap();
        put(&top, ".env", "A_KEY=VALUE-A-FAKE\n");
        git(&top, &["add", "-N", ".env"]);
        let g = gather(&top).unwrap();
        assert_eq!((g.refusal(), g.unsent), (None, vec![PathBuf::from(".env")]));
        git(&top, &["reset", "-q", "--hard"]);
        // An edit to one HEAD has; not to code named like one, nor a rename as it is.
        put(&top, "auth.rs", "fn auth() { more() }\n");
        git(&top, &["mv", "db_token.txt", "old_db_token.txt"]);
        assert_eq!(gather(&top).unwrap().refusal(), None);
        put(&top, "old_db_token.txt", "other horse\n");
        assert!(refused("old_db_token.txt"), "edited");
    }

    #[test]
    fn a_rename_to_a_secrets_name_is_judged_as_a_new_file_is() {
        let (_t, top) = repo("");
        let notes = "one line of notes\nand another line\nand a third line of them\n";
        put(&top, "notes.md", notes);
        put(&top, "token-guide.md", notes);
        put(
            &top,
            "session.rs",
            &format!("// {notes}").replace("\nand", "\n// and"),
        );
        git(&top, &["add", "-A"]);
        git(&top, &["commit", "-qm", "two"]);
        let refusal = || {
            git(&top, &["add", "-A"]);
            gather(&top).unwrap().refusal()
        };
        // As it is, it holds nothing HEAD does not.
        git(&top, &["mv", "notes.md", "passwords.md"]);
        assert_eq!(refusal(), None);
        put(&top, "passwords.md", &format!("{notes}battery staple\n"));
        let renames = git(&top, &["diff", "-M", "--name-status", "HEAD"]);
        assert!(renames.contains("R"), "{renames}");
        assert!(refusal().is_some_and(|w| w.contains("passwords.md")));
        // Staged as it was, then edited.
        put(&top, "passwords.md", notes);
        assert_eq!(refusal(), None);
        put(&top, "passwords.md", &format!("{notes}battery staple\n"));
        let why = gather(&top).unwrap().refusal();
        assert!(why.is_some_and(|w| w.contains("passwords.md")));
        git(&top, &["reset", "-q", "--hard"]);
        // A document named so already, and code: edits like any other.
        std::fs::create_dir_all(top.join("docs")).unwrap();
        git(&top, &["mv", "token-guide.md", "docs/token-guide.md"]);
        put(
            &top,
            "docs/token-guide.md",
            &format!("{notes}more on them\n"),
        );
        git(&top, &["mv", "session.rs", "token.rs"]);
        let code = std::fs::read_to_string(top.join("token.rs")).unwrap();
        put(&top, "token.rs", &format!("{code}fn more() {{}}\n"));
        assert_eq!(refusal(), None);
        // Nor files whose values are read by their kind, but for a value in one.
        let many = |line: &str| {
            (0..9)
                .map(|n| line.replace('N', &n.to_string()))
                .collect::<String>()
        };
        let moved = [
            ("login.yml", "auth.yml", many("aN: b\n"), "c: d\n"),
            (
                "theme.css",
                "tokens.css",
                many(".aN { color: red }\n"),
                ".c { top: 0 }\n",
            ),
            (
                "run.sh",
                "refresh-token.sh",
                many("echo N\n"),
                "echo more\n",
            ),
        ];
        for (was, _, body, _) in &moved {
            put(&top, was, body);
        }
        git(&top, &["add", "-A"]);
        git(&top, &["commit", "-qm", "three"]);
        for (was, now, body, more) in &moved {
            git(&top, &["mv", was, now]);
            put(&top, now, &format!("{body}{more}"));
        }
        assert_eq!(refusal(), None);
        put(
            &top,
            "auth.yml",
            &format!("{}password: hunter2\n", moved[0].2),
        );
        assert!(refusal().is_some_and(|w| w.contains("auth.yml")));
    }

    #[test]
    fn a_blob_the_disk_does_not_show_is_judged_itself() {
        for flag in ["--skip-worktree", "--assume-unchanged"] {
            let (_t, top) = repo("");
            put(&top, "conf.yml", "port: 1\n");
            git(&top, &["add", "-A"]);
            git(&top, &["commit", "-qm", "two"]);
            put(&top, "conf.yml", &format!("api_token: {}\n", fake("t")));
            git(&top, &["add", "conf.yml"]);
            git(&top, &["update-index", flag, "conf.yml"]);
            put(&top, "conf.yml", "port: 1\n");
            let why = gather(&top).unwrap().refusal().expect(flag);
            assert!(why.contains("conf.yml"), "{why}");
        }
    }

    #[test]
    fn a_blob_a_filter_made_is_judged_before_it_goes() {
        let (_t, top) = repo("");
        let secret = fake("t");
        put(&top, ".gitattributes", "*.yml filter=fill\n");
        git(&top, &["add", "-A"]);
        git(&top, &["commit", "-qm", "two"]);
        git(
            &top,
            &[
                "config",
                "filter.fill.clean",
                &format!("sed s/HERE/{secret}/"),
            ],
        );
        put(&top, "conf.yml", "api_token: HERE\n");
        let g = gather(&top).unwrap();
        assert_eq!(g.refusal(), None);
        git(&top, &["add", "-A"]);
        let tree = git(&top, &["write-tree"]);
        let wip = git(&top, &["commit-tree", &tree, "-p", "HEAD", "-m", "w"]);
        let e = g.settled(&top, "HEAD", &wip).unwrap_err().to_string();
        assert!(e.contains("conf.yml") && !e.contains(&secret), "{e}");
    }

    #[test]
    fn a_secret_only_the_index_has_is_listed_and_keeps_the_worktree() {
        let (_t, top) = repo("");
        for f in ["conf/app.yml", "two.yml"] {
            put(&top, f, &format!("api_token: {}\n", fake("t")));
        }
        git(&top, &["add", "-A"]);
        std::fs::remove_file(top.join("conf/app.yml")).unwrap();
        put(&top, "two.yml", "port: 1\n");
        let g = gather(&top).unwrap();
        assert_eq!(g.refusal(), None, "it is not sent");
        for f in ["conf/app.yml", "two.yml"] {
            assert!(
                left(&g).iter().any(|(p, w)| p == f && w.contains("staged")),
                "{:?}",
                left(&g)
            );
        }
        // The cleanup counts what is there: the index is.
        assert!(
            g.stays.iter().any(|p| top.join(p).exists()),
            "{:?}",
            g.stays
        );
    }

    #[test]
    fn a_tracked_file_that_became_a_pipe_refuses() {
        let (_t, top) = repo("");
        std::fs::remove_file(top.join("src/main.rs")).unwrap();
        let p = std::ffi::CString::new(top.join("src/main.rs").as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(p.as_ptr(), 0o600) }, 0);
        let why = gather(&top).unwrap().refusal().unwrap();
        assert!(why.contains("src/main.rs"), "{why}");
    }

    #[test]
    fn a_name_that_ends_in_a_carriage_return_is_settled() {
        let (_t, top) = repo("");
        put(&top, "Icon\r", "");
        put(&top, "a.txt", "a\n");
        let g = gather(&top).unwrap();
        let name = "refs/pooltime/test/cr";
        let (_, wip) = crate::fleet::claude::rewind::snapshot_ref(&top, &top, name, "t", &[])
            .unwrap()
            .unwrap();
        assert!(g.settled(&top, "HEAD", &wip).unwrap());
    }
}
