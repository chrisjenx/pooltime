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
//!   [`crate::fleet::agent::files::sensitive`]) are listed and stay on the source, with its
//!   worktree ([`Gathered::stays`]), never lost with it; dependency stores ([`DEP_STORES`]),
//!   `CMakeFiles` and `*.egg-info` are not looked into, and the rest goes with the worktree,
//! - the project's own exclude list, the `-pattern` lines of `.pooltime/move` at the checkout's
//!   top ([`Leaves`]): what they name stays on the source, and so does the source's worktree
//!   while it is there ([`Gathered::stays`]). `+pattern` lines of older versions are ignored
//!   (counted in [`Gathered::plus_lines`], so the check can say so),
//! - `.DS_Store` and Claude Code's schedule files (the move writes those itself),
//! - secrets: any file git does not track that [`super::secrets::checkout_secret`] calls a secret
//!   or maybe one is listed and never sent, and an untracked one is left out of the WIP commit
//!   too ([`Gathered::unsent`]). An env file's keys, once the source found them in Bitwarden's
//!   Deploy collection with the same values ([`deploy_refusal`]), are restored there on the
//!   target; any other secret stays on the source, with its worktree,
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

use super::secrets::EnvNeed;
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
/// `CMakeFiles`, Python's `*.egg-info`: `TargetDirectories.txt`, `SOURCES.txt`).
fn never_scanned(name: &OsStr) -> bool {
    name.to_str().is_some_and(|n| {
        DEP_STORES.contains(&n)
            || n == "CMakeFiles"
            || (n.ends_with(".egg-info") && n.len() > ".egg-info".len())
    })
}
/// The most files left behind the manifest names (past it, the last entry counts the rest).
const LEFT_MAX: usize = 50;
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

/// Whether the file `rel` in the build folder `dir` stays on the source rather than going with
/// the worktree: notes (`*.md` anywhere in it, `*.txt` at its top), env files (`.env*`) and
/// secrets by name.
fn notes_like(dir: &Path, rel: &Path) -> bool {
    let n = rel
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    // A `*.txt` is a note only at the build folder's top: deeper, and `CMakeCache.txt`, it is
    // generated (Gradle's `R.txt`, reports, `CMakeFiles/`).
    let top_txt = n.ends_with(".txt") && rel.parent() == Some(dir) && n != "cmakecache.txt";
    n.ends_with(".md")
        || top_txt
        || n.starts_with(".env")
        || crate::fleet::agent::files::sensitive(rel)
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
    /// Untracked, not-ignored files left out of the WIP commit (secrets).
    pub unsent: Vec<PathBuf>,
    pub env_files: Vec<EnvNeed>,
    /// Other checkouts inside it (a nested repo, a submodule's): the move is refused.
    pub nested: Vec<PathBuf>,
    /// Paths whose name is not UTF-8 (a manifest can't name them): refused.
    pub odd_names: usize,
    /// The copied files' bytes in all.
    pub bytes: u64,
    /// `+pattern` lines in `.pooltime/move`, which no longer do anything (the whole tree moves).
    pub plus_lines: usize,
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
                let Ok(rd) = std::fs::read_dir(&abs) else {
                    continue;
                };
                for e in rd.flatten() {
                    stack.push(at.join(e.file_name()));
                }
                continue;
            }
            if m.is_file() && notes_like(dir, &at) && self.seen.insert(at.clone()) {
                self.leave(&at, m.len(), LEFT_IN_BUILD, true);
            }
        }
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

    /// A file git does not track (`ignored`: git ignores it), not a link: one a `-` line of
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
        let Some(secret) = super::secrets::checkout_secret(&abs, rel, m, ignored) else {
            return true;
        };
        if !ignored {
            self.g.unsent.push(rel.to_path_buf());
        }
        let name = rel.file_name().unwrap_or_default();
        let env = secret
            && name.to_str().is_some_and(crate::secrets::envfile::env_name)
            && m.len() <= ENV_READ_MAX;
        let text = env
            .then(|| std::fs::read_to_string(&abs).ok())
            .flatten()
            .filter(|t| crate::secrets::envfile::is_env_file(t));
        match text {
            Some(t) => {
                self.g.env_files.push(EnvNeed {
                    path: rel.to_path_buf(),
                    keys: crate::secrets::envfile::names(&t),
                });
                self.leave(
                    rel,
                    m.len(),
                    "an env file: never copied; its keys come from Bitwarden's Deploy collection",
                    false,
                )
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
            return self.leave(&rel, m.len(), "a link: never copied", false);
        }
        if !m.is_file() {
            return;
        }
        if self.plain(&rel, &m, true) {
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
            let Ok(rd) = std::fs::read_dir(&abs) else {
                continue;
            };
            for e in rd.flatten() {
                let rel = dir.join(e.file_name());
                match e.file_type() {
                    Ok(t) if t.is_dir() => stack.push(rel),
                    Ok(_) => self.ignored_file(rel),
                    Err(_) => {}
                }
            }
        }
    }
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

    // Tracked: git carries them; a submodule (a gitlink) with a checkout refuses.
    let cached = verify::git(top, None, &["ls-files", "-z", "-s"], None)
        .context("listing the checkout's files")?;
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
        }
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
        match std::fs::symlink_metadata(top.join(&rel)) {
            Ok(m) if m.is_file() && !schedule_file(&rel) => {
                w.plain(&rel, &m, false);
            }
            _ => {}
        }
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
    for d in dirs {
        w.ignored_dir(d);
    }
    for f in files {
        w.ignored_file(f);
    }

    let Walk {
        mut g, mut left, ..
    } = w;
    g.files.sort_by(|a, b| a.path.cmp(&b.path));
    g.files.dedup_by(|a, b| a.path == b.path);
    g.nested.sort();
    g.nested.dedup();
    g.stays.sort();
    g.stays.dedup();
    g.unsent.sort();
    g.unsent.dedup();
    g.env_files.sort_by(|a, b| a.path.cmp(&b.path));
    left.sort_by(|a, b| a.path.cmp(&b.path));
    left.dedup_by(|a, b| a.path == b.path);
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
    for e in envs {
        let text = std::fs::read_to_string(top.join(&e.path)).unwrap_or_default();
        let values = crate::secrets::envfile::values(&text);
        for k in &e.keys {
            let here = values.get(k).map(crate::secrets::Secret::expose);
            let there = entries.keys.get(k).map(crate::secrets::Secret::expose);
            let why = match (here, there) {
                (_, None) => "missing",
                (Some(a), Some(b)) if a.trim() == b.trim() => continue,
                _ => "different",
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
    Some(format!(
        "the session's checkout has env files whose keys are not in Bitwarden's Deploy \
         collection as they are here ({}). Save them there as they are here, in the session's \
         checkout (`pooltime secrets add Deploy --env <file>:<keys>`), {without}",
        list.join("; ")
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
        let why = deploy_refusal(
            top,
            &envs[..1],
            &deploy(&[("DATABASE_URL", "VALUE-P-FAKE")]),
        )
        .unwrap();
        assert!(why.contains(".env.production: A (missing)"), "{why}");
        assert_eq!(
            deploy_refusal(
                top,
                &envs[..1],
                &deploy(&[("DATABASE_URL", "VALUE-P-FAKE"), ("A", "VALUE-A-FAKE")])
            ),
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
}
