//! Which of a checkout's git-ignored files go with a moved session (the code itself goes as
//! git objects, see [`super::git`]).
//!
//! Every ignored file is considered, then, in order:
//! 1. the checkout's `.pooltime/move` file: a file matching a `+pattern` line is always carried,
//!    one matching a `-pattern` line never (the last matching line wins);
//! 2. files in a build or dependency folder ([`SKIP_DIRS`], [`BUILD_DIR_NAMES`]) at any depth,
//!    `.DS_Store`, `*.log` and Claude Code's own locks (`.claude/*.lock`) are left (not listed as
//!    skipped: they are rebuilt or noise);
//! 3. files the session wrote are always carried, whatever their size;
//! 4. `.env*` and `*.local*` files are always carried;
//! 5. the rest: each at most [`FILE_MAX`], smallest first until [`TOTAL_MAX`] in all (the
//!    always-carried ones count towards it); the others are listed as skipped.
//!
//! The always-carried ones stop at the pack's cap ([`PACK_MAX`]). No file name is ever logged.
//! A move whose files go with rsync over fleet SSH has no 5 MiB, 50 MiB or pack cap: every one
//! of them goes, smallest first, up to its overall limit ([`Limits::RSYNC`]).
//!
//! `.pooltime/move` uses a subset of gitignore's pattern syntax, one pattern per line after its
//! `+` or `-`: blank lines and `#` comments are ignored, and so are lines with neither prefix.
//! - `*` matches any run of characters but `/`, `?` any one character but `/`;
//! - `**` as a whole segment matches any number of folders (`**/x`, `x/**`, `a/**/b`);
//! - a trailing `/` matches folders only (and so everything in them);
//! - a pattern with a `/` at its start or in its middle is anchored at the checkout's top (a
//!   leading `/` is dropped); one without matches a file or folder of that name at any depth;
//! - a pattern matching a folder matches everything in it.
//!
//! No `!` negation, character classes or escapes. As in gitignore, a folder a rule leaves
//! (`-dir/`) is not looked into, so a later `+dir/file` can't bring a file in it back.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::pack::PACK_MAX;
use crate::fleet::agent::cleanup::BUILD_DIR_NAMES;
use crate::fleet::proto::Skipped;

/// Build output and dependency folders: never carried.
pub const SKIP_DIRS: &[&str] = &[
    "target",
    "node_modules",
    "build",
    "dist",
    "out",
    ".gradle",
    ".kotlin",
    "DerivedData",
    "Pods",
    ".next",
    ".nuxt",
    ".turbo",
    ".cache",
    ".venv",
    "venv",
    "__pycache__",
    ".build",
    ".swiftpm",
    ".idea",
];

/// The largest ignored file carried (unless always carried).
pub const FILE_MAX: u64 = 5 << 20;
/// The most ignored bytes carried in all.
pub const TOTAL_MAX: u64 = 50 << 20;
/// At most this many skipped files are listed (the biggest).
const SKIPPED_MAX: usize = 50;

/// How much of the checkout's ignored files a move carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The always-carried files, in all.
    pub always: u64,
    /// Each of the others.
    pub file: u64,
    /// All of them.
    pub total: u64,
}

impl Limits {
    /// In a pack through the server.
    pub const PACK: Limits = Limits {
        always: PACK_MAX,
        file: FILE_MAX,
        total: TOTAL_MAX,
    };
    /// With rsync over fleet SSH: everything up to the move's overall limit.
    pub const RSYNC: Limits = Limits {
        always: super::ship::RSYNC_MAX,
        file: super::ship::RSYNC_MAX,
        total: super::ship::RSYNC_MAX,
    };
}

fn mib_word(bytes: u64) -> String {
    if bytes >= 1 << 30 && bytes.is_multiple_of(1 << 30) {
        format!("{} GiB", bytes >> 30)
    } else {
        format!("{} MiB", bytes >> 20)
    }
}

/// The ignored files to carry, relative to the checkout, and those left out.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Selection {
    pub files: Vec<PathBuf>,
    /// Biggest first, at most 50: past that, the last entry is `…and N more` (their bytes,
    /// `not listed`).
    pub skipped: Vec<Skipped>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rule {
    Carry,
    Leave,
}

struct Pattern {
    rule: Rule,
    /// Segments; `**` stands for any number of them.
    segs: Vec<String>,
    anchored: bool,
    dir_only: bool,
}

/// The `.pooltime/move` rules.
#[derive(Default)]
pub(super) struct Rules(Vec<Pattern>);

impl Rules {
    pub(super) fn load(top: &Path) -> Rules {
        std::fs::read_to_string(top.join(".pooltime").join("move"))
            .map(|s| Rules::parse(&s))
            .unwrap_or_default()
    }

    fn parse(text: &str) -> Rules {
        let mut out = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            let (rule, pat) = match line.as_bytes().first() {
                Some(b'+') => (Rule::Carry, &line[1..]),
                Some(b'-') => (Rule::Leave, &line[1..]),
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
            out.push(Pattern {
                rule,
                segs,
                anchored,
                dir_only,
            });
        }
        Rules(out)
    }

    fn has_carry(&self) -> bool {
        self.0.iter().any(|p| p.rule == Rule::Carry)
    }

    /// The paths `+pattern` lines name from the checkout's top: an anchored pattern's leading
    /// segments up to its first wildcard (`+node_modules/.patches/` names
    /// `node_modules/.patches`, `+web/dist/*.map` names `web/dist`). A pattern without a `/`, or
    /// starting with a wildcard, names none.
    pub(super) fn carry_roots(&self) -> Vec<PathBuf> {
        let wild = |s: &str| s == "**" || s.contains(['*', '?']);
        self.0
            .iter()
            .filter(|p| p.rule == Rule::Carry && p.anchored)
            .map(|p| p.segs.iter().take_while(|s| !wild(s)).collect::<PathBuf>())
            .filter(|r| !r.as_os_str().is_empty())
            .collect()
    }

    /// The last rule matching `rel` (a folder when `is_dir`) or a folder it is in.
    pub(super) fn check(&self, rel: &Path, is_dir: bool) -> Option<Rule> {
        let segs: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        self.0
            .iter()
            .rev()
            .find(|p| {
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
            .map(|p| p.rule)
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

fn is_skip_dir(name: &OsStr) -> bool {
    SKIP_DIRS
        .iter()
        .chain(BUILD_DIR_NAMES.iter())
        .any(|d| name == *d)
}

/// A git checkout of its own inside the walked folder (a nested repo or worktree).
fn is_checkout(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir.join(".git")).is_ok()
}

/// What git calls ignored in `top` that isn't a folder (regular files and symlinks), relative,
/// with its metadata. Ignored folders are walked here, skipping other checkouts and the
/// folders `prune` says.
fn walk(top: &Path, prune: impl Fn(&Path) -> bool) -> Vec<(PathBuf, std::fs::Metadata)> {
    let Some(listed) = crate::fleet::git::git_out(
        top,
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "--no-empty-directory",
            "-z",
        ],
    ) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut stack = Vec::new();
    for entry in listed
        .as_bytes()
        .split(|b| *b == 0)
        .filter(|e| !e.is_empty())
    {
        let rel = PathBuf::from(OsStr::from_bytes(entry));
        if entry.ends_with(b"/") {
            if !prune(&rel) {
                stack.push(rel);
            }
            continue;
        }
        if let Ok(m) = std::fs::symlink_metadata(top.join(&rel)) {
            if m.is_file() || m.is_symlink() {
                out.push((rel, m));
            }
        }
    }
    while let Some(dir) = stack.pop() {
        let abs = top.join(&dir);
        if is_checkout(&abs) {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&abs) else {
            continue;
        };
        for e in rd.flatten() {
            let rel = dir.join(e.file_name());
            let Ok(m) = std::fs::symlink_metadata(top.join(&rel)) else {
                continue;
            };
            if m.is_dir() {
                if !prune(&rel) {
                    stack.push(rel);
                }
            } else if m.is_file() || m.is_symlink() {
                out.push((rel, m));
            }
        }
    }
    out
}

/// The ignored files (and symlinks) in `top` a move considers, skipping `.git`, folders a
/// `-pattern` leaves and (unless a `+pattern` could want something in them) [`is_skip_dir`]
/// folders.
fn ignored_files(top: &Path, rules: &Rules) -> Vec<(PathBuf, std::fs::Metadata)> {
    walk(top, |rel| {
        rel.file_name().is_some_and(|n| n == ".git")
            || rules.check(rel, true) == Some(Rule::Leave)
            || (!rules.has_carry() && rel.file_name().is_some_and(is_skip_dir))
    })
}

/// An ignored file of a checkout that isn't build output ([`not_build`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// Relative to the checkout.
    pub path: PathBuf,
    pub modified: Option<std::time::SystemTime>,
    /// Where it points, when it is a symlink.
    pub link: Option<PathBuf>,
}

/// Every ignored file and symlink of the checkout `top` but build output: those in
/// [`is_skip_dir`] folders, `.DS_Store`, `.git` and other checkouts. The `.pooltime/move`
/// rules don't apply: this is what the source keeps when it removes the checkout.
pub fn not_build(top: &Path) -> Vec<Found> {
    walk(top, |rel| {
        rel.file_name()
            .is_some_and(|n| n == ".git" || is_skip_dir(n))
    })
    .into_iter()
    .filter(|(rel, _)| {
        rel.file_name().is_some_and(|n| n != ".DS_Store")
            && !rel
                .parent()
                .is_some_and(|p| p.components().any(|c| is_skip_dir(c.as_os_str())))
    })
    .map(|(rel, m)| Found {
        link: m
            .is_symlink()
            .then(|| std::fs::read_link(top.join(&rel)).ok())
            .flatten(),
        modified: m.modified().ok(),
        path: rel,
    })
    .collect()
}

/// How many other checkouts (a folder with a `.git` file or folder: a nested clone or
/// worktree) are inside the checkout `top`, below its top, outside build folders. Removing `top`
/// would remove them, and nothing of them is carried or kept.
pub fn nested_checkouts(top: &Path) -> usize {
    nested_checkouts_in(top, true)
}

/// [`nested_checkouts`], looking into build folders too when not `skip_build` (a whole-tree
/// move removes the worktree with everything in it).
pub fn nested_checkouts_in(top: &Path, skip_build: bool) -> usize {
    let mut n = 0;
    let mut stack = vec![top.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let name = e.file_name();
            // Only real folders (a symlink's target is not in the checkout).
            if name == ".git"
                || (skip_build && is_skip_dir(&name))
                || !e.file_type().is_ok_and(|t| t.is_dir())
            {
                continue;
            }
            let path = e.path();
            if is_checkout(&path) {
                n += 1;
            } else {
                stack.push(path);
            }
        }
    }
    n
}

/// Which ignored files of the checkout `top` to carry; `written` are the files the session
/// wrote, relative to `top` (see [`super::conversation::written_paths`]).
pub fn select(top: &Path, written: &[PathBuf]) -> Selection {
    select_with(top, written, Limits::PACK)
}

/// [`select`] within `limits`.
pub fn select_with(top: &Path, written: &[PathBuf], limits: Limits) -> Selection {
    let rules = Rules::load(top);
    let written: BTreeSet<&Path> = written.iter().map(PathBuf::as_path).collect();
    let mut always = Vec::new();
    let mut rest = Vec::new();
    let mut links = Vec::new();
    for (rel, meta) in ignored_files(top, &rules) {
        let bytes = meta.len();
        let rule = rules.check(&rel, false);
        if rule == Some(Rule::Leave) {
            continue;
        }
        let name = rel.file_name().unwrap_or_default().to_string_lossy();
        let in_skip_dir = rel
            .parent()
            .is_some_and(|p| p.components().any(|c| is_skip_dir(c.as_os_str())));
        // Claude Code's locks (`.claude/scheduled_tasks.lock`) name a process here.
        let claude_lock = name.ends_with(".lock")
            && rel
                .parent()
                .is_some_and(|p| p.file_name() == Some(OsStr::new(".claude")));
        let noise = in_skip_dir || claude_lock || name == ".DS_Store" || name.ends_with(".log");
        if meta.is_symlink() {
            // Never carried (its target may be anywhere), but listed, unless it is noise.
            if rule == Some(Rule::Carry) || !noise {
                links.push((rel, bytes));
            }
            continue;
        }
        if rule == Some(Rule::Carry) {
            always.push((rel, bytes));
            continue;
        }
        if noise {
            continue;
        }
        if written.contains(rel.as_path()) || name.starts_with(".env") || name.contains(".local") {
            always.push((rel, bytes));
        } else {
            rest.push((rel, bytes));
        }
    }

    let mut sel = Selection::default();
    let skip = |sel: &mut Selection, rel: &Path, bytes: u64, why: &str| {
        sel.skipped.push(Skipped {
            path: rel.to_string_lossy().into_owned(),
            bytes,
            why: why.to_owned(),
        })
    };
    for (rel, bytes) in links {
        skip(&mut sel, &rel, bytes, "symlink");
    }
    let mut total = 0u64;
    always.sort_by_key(|(_, b)| *b);
    let over_always = if limits.always == PACK_MAX {
        format!("over the {} pack limit", mib_word(PACK_MAX))
    } else {
        format!("over the {} a move carries", mib_word(limits.always))
    };
    let over_file = format!("over {}", mib_word(limits.file));
    let over_total = format!("over {} total", mib_word(limits.total));
    for (rel, bytes) in always {
        if total + bytes > limits.always {
            skip(&mut sel, &rel, bytes, &over_always);
        } else {
            total += bytes;
            sel.files.push(rel);
        }
    }
    rest.sort_by_key(|(_, b)| *b);
    for (rel, bytes) in rest {
        if bytes > limits.file {
            skip(&mut sel, &rel, bytes, &over_file);
        } else if total + bytes > limits.total {
            skip(&mut sel, &rel, bytes, &over_total);
        } else {
            total += bytes;
            sel.files.push(rel);
        }
    }
    sel.files.sort();
    sel.skipped
        .sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    if sel.skipped.len() > SKIPPED_MAX {
        let rest = sel.skipped.split_off(SKIPPED_MAX - 1);
        sel.skipped.push(Skipped {
            path: format!("…and {} more", rest.len()),
            bytes: rest.iter().map(|s| s.bytes).sum(),
            why: "not listed".to_owned(),
        });
    }
    sel
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
    }

    fn put(dir: &Path, rel: &str, bytes: usize) {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, vec![b'x'; bytes]).unwrap();
    }

    /// A checkout ignoring `ignore` (lines of `.gitignore`).
    fn repo(ignore: &str) -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().canonicalize().unwrap();
        git(&top, &["init", "-q"]);
        std::fs::write(top.join(".gitignore"), ignore).unwrap();
        std::fs::write(top.join("a.txt"), "a").unwrap();
        (tmp, top)
    }

    fn files(sel: &Selection) -> Vec<String> {
        sel.files
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn large_unknown_ignored_dir_is_skipped_and_listed() {
        let (_t, top) = repo("weird-out/\n*.bin\n");
        put(&top, "weird-out/big.bin", 6 << 20);
        put(&top, "weird-out/small.txt", 10);
        put(&top, "mid.bin", 1 << 20);
        let sel = select(&top, &[]);
        assert_eq!(files(&sel), ["mid.bin", "weird-out/small.txt"]);
        assert_eq!(
            sel.skipped[0],
            Skipped {
                path: "weird-out/big.bin".into(),
                bytes: 6 << 20,
                why: "over 5 MiB".into()
            }
        );
    }

    #[test]
    fn with_rsync_every_ignored_file_goes_up_to_the_overall_limit() {
        let (_t, top) = repo("weird-out/\n*.bin\nfill/\nnode_modules/\n");
        put(&top, "weird-out/big.bin", 6 << 20);
        for i in 0..12 {
            put(&top, &format!("fill/{i:02}.dat"), (4 << 20) + i);
        }
        put(&top, "node_modules/x.js", 10);
        let sel = select_with(&top, &[], Limits::RSYNC);
        assert_eq!(sel.files.len(), 13, "{:?}", sel.skipped);
        assert!(sel.skipped.is_empty());
        // Build output still stays; and past a limit the reason names it.
        assert!(!files(&sel).iter().any(|f| f.starts_with("node_modules")));
        let small = Limits {
            always: 1 << 20,
            file: 5 << 20,
            total: 20 << 20,
        };
        let sel = select_with(&top, &[], small);
        assert!(sel.skipped.iter().any(|s| s.why == "over 20 MiB total"));
        assert!(sel.skipped.iter().any(|s| s.why == "over 5 MiB"));
    }

    #[test]
    fn skip_dirs_never_carried() {
        let (_t, top) = repo("node_modules/\nsub/\n*.log\n.DS_Store\n.claude/*.lock\n");
        put(&top, "node_modules/x.js", 10);
        put(&top, ".claude/scheduled_tasks.lock", 10);
        put(&top, "sub/target/debug/x", 10);
        put(&top, "sub/keep.txt", 10);
        put(&top, "run.log", 10);
        put(&top, ".DS_Store", 10);
        let sel = select(&top, &[]);
        assert_eq!(files(&sel), ["sub/keep.txt"]);
        assert!(sel.skipped.is_empty());
    }

    #[test]
    fn ignored_docs_carried() {
        let (_t, top) = repo("docs/plans/\n");
        put(&top, "docs/plans/p.md", 100);
        assert_eq!(files(&select(&top, &[])), ["docs/plans/p.md"]);
    }

    #[test]
    fn session_written_file_carried_past_file_limit() {
        let (_t, top) = repo("gen/\n");
        put(&top, "gen/model.bin", 6 << 20);
        put(&top, "gen/other.bin", 6 << 20);
        let sel = select(&top, &[PathBuf::from("gen/model.bin")]);
        assert_eq!(files(&sel), ["gen/model.bin"]);
        assert_eq!(sel.skipped.len(), 1);
        assert_eq!(sel.skipped[0].path, "gen/other.bin");
    }

    #[test]
    fn pooltime_move_file_plus_and_minus() {
        let (_t, top) = repo("node_modules/\nnotes/\nbig/\n");
        std::fs::create_dir_all(top.join(".pooltime")).unwrap();
        std::fs::write(
            top.join(".pooltime/move"),
            "# what to carry\n+node_modules/.patches/\n-notes/private*\n+/big/**/*.bin\nplain\n",
        )
        .unwrap();
        put(&top, "node_modules/.patches/fix.patch", 10);
        put(&top, "node_modules/x.js", 10);
        put(&top, "notes/private-1.md", 10);
        put(&top, "notes/public.md", 10);
        put(&top, "big/a/b/huge.bin", 6 << 20);
        put(&top, "big/huge.txt", 6 << 20);
        let sel = select(&top, &[]);
        assert_eq!(
            files(&sel),
            [
                "big/a/b/huge.bin",
                "node_modules/.patches/fix.patch",
                "notes/public.md"
            ]
        );
        assert_eq!(sel.skipped.len(), 1);
        assert_eq!(sel.skipped[0].path, "big/huge.txt");
    }

    #[test]
    fn env_local_always_carried() {
        let (_t, top) = repo(".env*\n*.local*\nfill/\n");
        put(&top, ".env", 10);
        put(&top, "app/.env.production", 10);
        put(&top, "config.local.json", 6 << 20);
        // Fillers past the total: the smallest go first, the rest are listed.
        for i in 0..12 {
            put(&top, &format!("fill/{i:02}.dat"), (4 << 20) + i);
        }
        let sel = select(&top, &[]);
        let got = files(&sel);
        assert!(got.contains(&".env".to_owned()));
        assert!(got.contains(&"app/.env.production".to_owned()));
        assert!(got.contains(&"config.local.json".to_owned()));
        // 6 MiB always carried + 10 × 4 MiB fit; an 11th would pass 50 MiB.
        let fill = got.iter().filter(|f| f.starts_with("fill/")).count();
        assert_eq!(fill, 10);
        assert_eq!(sel.skipped.len(), 2);
        assert_eq!(sel.skipped[0].path, "fill/11.dat", "biggest first");
        assert!(sel.skipped.iter().all(|s| s.why == "over 50 MiB total"));
    }

    #[test]
    fn nested_checkouts_and_symlinks_not_walked() {
        let (_t, top) = repo(".claude/\nlinks/\n");
        let wt = top.join(".claude/worktrees/w");
        std::fs::create_dir_all(&wt).unwrap();
        git(&wt, &["init", "-q"]);
        put(&wt, "inner.txt", 10);
        put(&top, ".claude/settings.local.json", 10);
        std::fs::create_dir_all(top.join("links")).unwrap();
        std::os::unix::fs::symlink(top.join("a.txt"), top.join("links/a")).unwrap();
        let sel = select(&top, &[]);
        assert_eq!(files(&sel), [".claude/settings.local.json"]);
        // A symlink is not carried, but listed.
        assert_eq!(sel.skipped.len(), 1);
        assert_eq!(
            (sel.skipped[0].path.as_str(), sel.skipped[0].why.as_str()),
            ("links/a", "symlink")
        );
    }

    #[test]
    fn not_build_lists_every_ignored_file_but_build_output() {
        let (_t, top) = repo(
            "notes/
target/
.DS_Store
*.log
links/
",
        );
        std::fs::create_dir_all(top.join(".pooltime")).unwrap();
        std::fs::write(top.join(".pooltime/move"), "-notes/private/\n").unwrap();
        put(&top, "notes/private/a.md", 10);
        put(&top, "notes/big.bin", 6 << 20);
        put(&top, "target/debug/x", 10);
        put(&top, ".DS_Store", 10);
        put(&top, "run.log", 10);
        std::fs::create_dir_all(top.join("links")).unwrap();
        std::os::unix::fs::symlink("../a.txt", top.join("links/a")).unwrap();
        let mut got = not_build(&top);
        got.sort_by(|a, b| a.path.cmp(&b.path));
        let paths: Vec<String> = got
            .iter()
            .map(|f| f.path.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            paths,
            ["links/a", "notes/big.bin", "notes/private/a.md", "run.log"]
        );
        assert_eq!(got[0].link.as_deref(), Some(Path::new("../a.txt")));
        assert!(got[1].link.is_none() && got[1].modified.is_some());
    }

    #[test]
    fn long_skipped_list_ends_with_a_count() {
        let (_t, top) = repo("big/\n");
        for i in 0..53u64 {
            let p = top.join(format!("big/{i:02}.bin"));
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::File::create(&p)
                .unwrap()
                .set_len((5 << 20) + 1 + i)
                .unwrap();
        }
        let sel = select(&top, &[]);
        assert_eq!(sel.skipped.len(), 50);
        assert_eq!(sel.skipped[0].path, "big/52.bin");
        let last = &sel.skipped[49];
        assert_eq!(last.path, "…and 4 more");
        assert_eq!(last.why, "not listed");
        assert_eq!(last.bytes, (0..4).map(|i| (5 << 20) + 1 + i).sum::<u64>());
    }

    #[test]
    fn nested_checkouts_are_counted() {
        let (_t, top) = repo("clones/\n.claude/\n");
        assert_eq!(nested_checkouts(&top), 0);
        let inner = top.join("clones/lib");
        std::fs::create_dir_all(&inner).unwrap();
        git(&inner, &["init", "-q"]);
        // A worktree's `.git` is a file.
        put(&top, ".claude/worktrees/x/.git", 10);
        // Not in build folders.
        put(&top, "node_modules/dep/.git", 10);
        assert_eq!(nested_checkouts(&top), 2);
    }

    #[test]
    fn patterns() {
        let r = Rules::parse("+*.md\n+/top.txt\n+a/**/z\n+d/\n-d/no\n");
        let c = |p: &str, dir| r.check(Path::new(p), dir);
        assert_eq!(c("x/y/readme.md", false), Some(Rule::Carry));
        assert_eq!(c("top.txt", false), Some(Rule::Carry));
        assert_eq!(c("x/top.txt", false), None);
        assert_eq!(c("a/z", false), Some(Rule::Carry));
        assert_eq!(c("a/b/c/z", false), Some(Rule::Carry));
        assert_eq!(c("a/b/c/z/in", false), Some(Rule::Carry));
        assert_eq!(c("x/d/f", false), Some(Rule::Carry));
        assert_eq!(c("x/d", false), None, "a file named d is no folder");
        assert_eq!(c("d/no", false), Some(Rule::Leave));
        assert_eq!(c("d/no/more", false), Some(Rule::Leave));
        assert!(glob("a*b?c", "aXXbYc"));
        assert!(!glob("a*b", "acbx"));
        assert!(!glob("*.md", "md"));
    }
}
