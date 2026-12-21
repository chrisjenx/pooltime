//! The target's check, before the switch, that the checkout it got ready holds exactly the
//! session's work: its work tree (tracked and untracked files, as git sees them) is the tree the
//! source captured (the WIP commit, else HEAD), and every ignored file the source sent is there
//! at its size. A mismatch fails the move before the session starts here, so it carries on where
//! it was.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{bail, Context, Result};

/// What the checkout lacks or has different from what the source sent, by path (for the log;
/// the move's note says only how many).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Mismatch {
    /// Tracked or untracked files that differ, are missing, or are there and shouldn't be.
    pub files: Vec<String>,
    /// Ignored files the source sent that are not here.
    pub ignored_missing: Vec<String>,
    /// Ignored files the source sent that are here at another size.
    pub ignored_size: Vec<String>,
}

impl Mismatch {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.ignored_missing.is_empty() && self.ignored_size.is_empty()
    }

    /// What differs, naming no path: `2 files differ from the session's, 1 ignored file is
    /// missing`.
    pub fn summary(&self) -> String {
        let n =
            |k: usize, one: &str, many: &str| format!("{k} {}", if k == 1 { one } else { many });
        let mut parts = Vec::new();
        if !self.files.is_empty() {
            parts.push(format!(
                "{} from the session's",
                n(self.files.len(), "file differs", "files differ")
            ));
        }
        if !self.ignored_missing.is_empty() {
            parts.push(n(
                self.ignored_missing.len(),
                "ignored file is missing",
                "ignored files are missing",
            ));
        }
        if !self.ignored_size.is_empty() {
            parts.push(n(
                self.ignored_size.len(),
                "ignored file has another size",
                "ignored files have another size",
            ));
        }
        parts.join(", ")
    }

    /// Every path named, for the agent's log (at most 20).
    pub fn detail(&self) -> String {
        let all: Vec<String> = self
            .files
            .iter()
            .map(|p| format!("{p} (differs)"))
            .chain(
                self.ignored_missing
                    .iter()
                    .map(|p| format!("{p} (missing)")),
            )
            .chain(self.ignored_size.iter().map(|p| format!("{p} (size)")))
            .collect();
        let more = all.len().saturating_sub(20);
        let mut s = all.into_iter().take(20).collect::<Vec<_>>().join(", ");
        if more > 0 {
            s.push_str(&format!(" and {more} more"));
        }
        s
    }
}

/// The verify's failure: the move's note says [`Mismatch::summary`], the log every path.
#[derive(Debug)]
pub struct Mismatched(pub Mismatch);

impl std::fmt::Display for Mismatched {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the checkout here does not match the session's ({}); the session stays where it was",
            self.0.summary()
        )
    }
}

impl std::error::Error for Mismatched {}

/// An ignored file the target put in the checkout: its path in it, and the size the source sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sent {
    pub rel: PathBuf,
    pub size: u64,
    /// A file of the target's own was there already and left as it is: only its presence counts.
    pub kept_theirs: bool,
}

/// Check the checkout `top` against `expected` (a commit or tree: what the source captured) and
/// the ignored files `sent`. The set of paths compared is the source's (`expected`'s), plus what
/// git here sees in the checkout (its index and untracked, not-ignored files) less the ignored
/// files the source sent: a local exclude here can't hide a file the source has, nor can a file
/// the source ignores count as extra. Submodules are not compared (their folders aren't moved),
/// nor are the files in `own` (paths in the checkout the move itself writes after this check:
/// the session's schedules, which an earlier try cut off by a restart may have written).
pub fn check(top: &Path, expected: &str, sent: &[Sent], own: &[PathBuf]) -> Result<Mismatch> {
    let mut files = tree_misfit(top, expected, sent)?;
    files.retain(|f| !own.iter().any(|o| Path::new(f) == o));
    let mut m = Mismatch {
        files,
        ..Mismatch::default()
    };
    ignored_misfit(top, sent, &mut m);
    Ok(m)
}

/// [`check`] for a move of the whole work tree ([`super::tree`]): the paths compared are exactly
/// the source's list `listed` (what git saw there), hashed here against `expected` (its tree),
/// so nothing about git here (local excludes, autocrlf, LFS) changes the set; a file the
/// checkout has besides is not compared. Every ignored file `sent` must be here at the size the
/// source declared.
pub fn check_listed(
    top: &Path,
    expected: &str,
    listed: &[PathBuf],
    sent: &[Sent],
    own: &[PathBuf],
) -> Result<Mismatch> {
    use std::os::unix::ffi::OsStrExt;
    let want = tree_id(top, expected).context("reading the session's captured tree")?;
    let paths: BTreeSet<Vec<u8>> = listed
        .iter()
        .map(|p| p.as_os_str().as_bytes().to_vec())
        .collect();
    let mut files = misfit_of(top, &want, paths, true)?;
    files.retain(|f| !own.iter().any(|o| Path::new(f) == o));
    let mut m = Mismatch {
        files,
        ..Mismatch::default()
    };
    ignored_misfit(top, sent, &mut m);
    Ok(m)
}

/// The tree of `x` (a commit or tree) in the repo at `top`.
fn tree_id(top: &Path, x: &str) -> Result<String> {
    let out = git(
        top,
        None,
        &["rev-parse", "--verify", &format!("{x}^{{tree}}")],
        None,
    )?;
    Ok(String::from_utf8_lossy(&out).trim().to_owned())
}

/// The ignored files `sent` that are missing from `top`, or there at another size, into `m`.
fn ignored_misfit(top: &Path, sent: &[Sent], m: &mut Mismatch) {
    for s in sent {
        let at = top.join(&s.rel);
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if meta.is_file() => {
                if !s.kept_theirs && meta.len() != s.size {
                    m.ignored_size.push(s.rel.display().to_string());
                }
            }
            _ => m.ignored_missing.push(s.rel.display().to_string()),
        }
    }
}

/// `git -C top args…` with `GIT_INDEX_FILE=index` (when given), `input` on its stdin: its
/// stdout, or an error with what it said.
pub(super) fn git(
    top: &Path,
    index: Option<&Path>,
    args: &[&str],
    input: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let mut cmd = crate::fleet::git::command();
    cmd.arg("-C")
        .arg(top)
        .args(args)
        .env("LC_ALL", "C")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(i) = index {
        cmd.env("GIT_INDEX_FILE", i);
    }
    let mut child = cmd.spawn().context("running git (is git installed?)")?;
    if let (Some(bytes), Some(mut stdin)) = (input, child.stdin.take()) {
        // Written from another thread: git may answer before it has read it all.
        let bytes = bytes.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
        });
    }
    let out = child.wait_with_output().context("running git")?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.first().copied().unwrap_or(""),
            super::said(
                &String::from_utf8_lossy(&out.stderr),
                &String::from_utf8_lossy(&out.stdout)
            )
        );
    }
    Ok(out.stdout)
}

pub(super) fn nul_split(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes.split(|b| *b == 0).filter(|p| !p.is_empty())
}

/// The paths whose content in the work tree of `top` is not `expected`'s (see [`check`]).
fn tree_misfit(top: &Path, expected: &str, sent: &[Sent]) -> Result<Vec<String>> {
    use std::os::unix::ffi::OsStrExt;
    let want = tree_id(top, expected).context("reading the session's captured tree")?;
    // The source's paths, submodules aside.
    let listed = git(
        top,
        None,
        &["ls-tree", "-r", "-z", "--full-tree", &want],
        None,
    )?;
    let mut paths: BTreeSet<Vec<u8>> = BTreeSet::new();
    for entry in nul_split(&listed) {
        let Some(tab) = entry.iter().position(|b| *b == b'\t') else {
            continue;
        };
        if !entry.starts_with(b"160000 ") {
            paths.insert(entry[tab + 1..].to_vec());
        }
    }
    // What git here sees: the index (HEAD after the apply) and untracked, not-ignored files,
    // less the ignored files the source sent.
    let sent_paths: BTreeSet<Vec<u8>> = sent
        .iter()
        .map(|s| s.rel.as_os_str().as_bytes().to_vec())
        .collect();
    let here = git(
        top,
        None,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
        None,
    )?;
    for p in nul_split(&here) {
        if !sent_paths.contains(p) {
            paths.insert(p.to_vec());
        }
    }
    misfit_of(top, &want, paths, false)
}

/// The paths of `paths` whose content in the work tree of `top` is not the tree `want`'s
/// (submodules aside). `only`: the index entries not in `paths` are left out of the hash (the
/// set is exactly `paths`).
fn misfit_of(
    top: &Path,
    want: &str,
    mut paths: BTreeSet<Vec<u8>>,
    only: bool,
) -> Result<Vec<String>> {
    use std::os::unix::ffi::OsStrExt;
    // A folder is a submodule (or one left by it), or a file the session replaced by a folder
    // (its files are listed themselves): not compared as such.
    paths.retain(|p| {
        !std::fs::symlink_metadata(top.join(std::ffi::OsStr::from_bytes(p)))
            .is_ok_and(|m| m.is_dir())
    });

    // The checkout's own index copied (its stat data spares hashing the files the apply left
    // unchanged), then every path updated from the work tree: one gone is removed, one there is
    // added, whatever the ignore rules say.
    let tmp = tempfile::tempdir().context("a temporary index")?;
    let index = tmp.path().join("index");
    let real = git(
        top,
        None,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        None,
    )?;
    let real = PathBuf::from(String::from_utf8_lossy(&real).trim());
    if std::fs::copy(&real, &index).is_ok() {
        // Its modified time kept: git trusts a cached entry only when the index is newer than
        // the file.
        if let Ok(mtime) = std::fs::metadata(&real).and_then(|m| m.modified()) {
            let _ = std::fs::File::options()
                .write(true)
                .open(&index)
                .and_then(|f| f.set_modified(mtime));
        }
    }
    if only {
        // What the index has that the list doesn't (a file the session deleted, say) is taken
        // out, whatever the work tree has there.
        let indexed = git(top, Some(&index), &["ls-files", "-z", "--cached"], None)?;
        let mut drop = Vec::new();
        for p in nul_split(&indexed) {
            if !paths.contains(p) {
                drop.extend_from_slice(p);
                drop.push(0);
            }
        }
        if !drop.is_empty() {
            git(
                top,
                Some(&index),
                &["update-index", "-q", "--force-remove", "-z", "--stdin"],
                Some(&drop),
            )
            .context("hashing the checkout's files")?;
        }
    }
    let mut input = Vec::new();
    for p in &paths {
        input.extend_from_slice(p);
        input.push(0);
    }
    git(
        top,
        Some(&index),
        // `--replace`: a file the session made where a folder was (or the other way round)
        // takes the place of what the index had there. Skip-worktree entries (a sparse
        // checkout) stay as they are: their files are absent on purpose.
        &[
            "update-index",
            "-q",
            "--add",
            "--remove",
            "--replace",
            "--ignore-skip-worktree-entries",
            "-z",
            "--stdin",
        ],
        Some(&input),
    )
    .context("hashing the checkout's files")?;
    let got = String::from_utf8_lossy(&git(top, Some(&index), &["write-tree"], None)?)
        .trim()
        .to_owned();
    if got == want {
        return Ok(Vec::new());
    }
    // What differs, submodules aside.
    let diff = git(
        top,
        None,
        &["diff-tree", "-r", "-z", "--no-renames", want, &got],
        None,
    )?;
    let mut out = Vec::new();
    let mut fields = nul_split(&diff);
    while let Some(head) = fields.next() {
        let Some(path) = fields.next() else { break };
        let gitlink = head.starts_with(b":160000 ") || head.windows(8).any(|w| w == b" 160000 ");
        if !gitlink {
            out.push(String::from_utf8_lossy(path).into_owned());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git_t(dir: &Path, args: &[&str]) -> String {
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

    fn put(p: &Path, body: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    /// A checkout with a commit, then the session's work on top captured as a WIP commit
    /// (tracked change, deletion, untracked file) and left in the work tree, plus an ignored
    /// file sent.
    fn checkout() -> (tempfile::TempDir, PathBuf, String, Vec<Sent>) {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().join("app");
        std::fs::create_dir_all(&top).unwrap();
        git_t(&top, &["init", "-q"]);
        put(&top.join("README.md"), "hello\n");
        put(&top.join("gone.txt"), "deleted by the session\n");
        put(&top.join(".gitignore"), "notes/\n");
        git_t(&top, &["add", "-A"]);
        git_t(&top, &["commit", "-qm", "one"]);
        put(&top.join("README.md"), "hello, moved\n");
        std::fs::remove_file(top.join("gone.txt")).unwrap();
        put(&top.join("new.txt"), "untracked\n");
        // The WIP commit as the source makes it: the work tree in a temporary index.
        let index = tmp.path().join("wip-index");
        let with_index = |args: &[&str]| {
            let out = crate::fleet::git::command()
                .arg("-C")
                .arg(&top)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .env("GIT_INDEX_FILE", &index)
                .output()
                .unwrap();
            assert!(out.status.success());
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        with_index(&["read-tree", "HEAD"]);
        with_index(&["add", "-A"]);
        let tree = with_index(&["write-tree"]);
        let wip = git_t(&top, &["commit-tree", &tree, "-p", "HEAD", "-m", "wip"]);
        put(&top.join("notes/plan.md"), "the plan\n");
        let sent = vec![Sent {
            rel: "notes/plan.md".into(),
            size: 9,
            kept_theirs: false,
        }];
        (tmp, top, wip, sent)
    }

    #[test]
    fn a_checkout_as_sent_matches() {
        let (_t, top, wip, sent) = checkout();
        assert_eq!(check(&top, &wip, &sent, &[]).unwrap(), Mismatch::default());
        // A clean checkout against its HEAD, as when the source carried no WIP.
        git_t(&top, &["checkout", "-q", "--", "."]);
        git_t(&top, &["clean", "-fdq"]);
        assert!(check(&top, "HEAD", &[], &[]).unwrap().is_empty());
    }

    #[test]
    fn a_changed_missing_or_extra_file_is_named() {
        let (_t, top, wip, sent) = checkout();
        put(&top.join("README.md"), "hello, changed\n");
        std::fs::remove_file(top.join("new.txt")).unwrap();
        put(&top.join("stray.txt"), "not the session's\n");
        put(&top.join("gone.txt"), "back again\n");
        let m = check(&top, &wip, &sent, &[]).unwrap();
        assert_eq!(
            m.files,
            ["README.md", "gone.txt", "new.txt", "stray.txt"],
            "{m:?}"
        );
        // A file the move writes itself after the check is not compared.
        let own = [PathBuf::from("stray.txt")];
        assert_eq!(check(&top, &wip, &sent, &own).unwrap().files.len(), 3);
        assert_eq!(
            Mismatched(m).to_string(),
            "the checkout here does not match the session's (4 files differ from the \
             session's); the session stays where it was"
        );
    }

    #[test]
    fn a_local_exclude_hides_nothing_and_a_sent_ignored_file_is_not_extra() {
        let (_t, top, wip, mut sent) = checkout();
        // Excluded here but the session's: still compared (and here as sent).
        let exclude = top.join(".git/info/exclude");
        put(&exclude, "new.txt\n");
        assert!(check(&top, &wip, &sent, &[]).unwrap().is_empty());
        std::fs::remove_file(top.join("new.txt")).unwrap();
        assert_eq!(check(&top, &wip, &sent, &[]).unwrap().files, ["new.txt"]);
        put(&top.join("new.txt"), "untracked\n");
        // An ignored file the source sent that git here doesn't ignore isn't extra.
        put(&top.join("cache.db"), "abc\n");
        sent.push(Sent {
            rel: "cache.db".into(),
            size: 4,
            kept_theirs: false,
        });
        assert!(check(&top, &wip, &sent, &[]).unwrap().is_empty());
    }

    /// The work tree of `top` as the source captures it: the checkout's own index copied (its
    /// skip-worktree bits kept), every change added.
    fn capture(top: &Path) -> String {
        let tmp = tempfile::tempdir().unwrap();
        let index = tmp.path().join("index");
        std::fs::copy(top.join(".git/index"), &index).unwrap();
        let run = |args: &[&str]| {
            let out = crate::fleet::git::command()
                .arg("-C")
                .arg(top)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .env("GIT_INDEX_FILE", &index)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        run(&["add", "-A"]);
        let tree = run(&["write-tree"]);
        git_t(top, &["commit-tree", &tree, "-p", "HEAD", "-m", "wip"])
    }

    #[test]
    fn a_file_that_became_a_folder_or_a_folder_that_became_a_file_matches() {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().join("app");
        std::fs::create_dir_all(&top).unwrap();
        git_t(&top, &["init", "-q"]);
        put(&top.join("a"), "a file\n");
        put(&top.join("d/x"), "in a folder\n");
        git_t(&top, &["add", "-A"]);
        git_t(&top, &["commit", "-qm", "one"]);
        std::fs::remove_file(top.join("a")).unwrap();
        put(&top.join("a/b"), "now a folder\n");
        std::fs::remove_dir_all(top.join("d")).unwrap();
        put(&top.join("d"), "now a file\n");
        let wip = capture(&top);
        assert_eq!(check(&top, &wip, &[], &[]).unwrap(), Mismatch::default());
        // And a real difference under the swap is still seen.
        put(&top.join("a/b"), "changed\n");
        assert_eq!(check(&top, &wip, &[], &[]).unwrap().files, ["a/b"]);
    }

    #[test]
    fn a_sparse_checkout_compares_only_what_it_has() {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().join("app");
        std::fs::create_dir_all(&top).unwrap();
        git_t(&top, &["init", "-q"]);
        put(&top.join("in/x"), "x\n");
        put(&top.join("out/y"), "y\n");
        put(&top.join("out/z"), "z\n");
        git_t(&top, &["add", "-A"]);
        git_t(&top, &["commit", "-qm", "one"]);
        git_t(&top, &["sparse-checkout", "set", "in"]);
        assert!(!top.join("out/y").exists());
        put(&top.join("in/x"), "x, changed\n");
        let wip = capture(&top);
        assert_eq!(check(&top, &wip, &[], &[]).unwrap(), Mismatch::default());
        put(&top.join("in/x"), "x, changed again\n");
        assert_eq!(check(&top, &wip, &[], &[]).unwrap().files, ["in/x"]);
    }

    /// The source's list of what git saw (the WIP tree's paths).
    fn listed(top: &Path, wip: &str) -> Vec<PathBuf> {
        super::super::tree::paths_of(top, wip).unwrap()
    }

    #[test]
    fn a_whole_tree_matches_on_the_sources_list_alone() {
        let (_t, top, wip, sent) = checkout();
        let list = listed(&top, &wip);
        assert_eq!(
            check_listed(&top, &wip, &list, &sent, &[]).unwrap(),
            Mismatch::default()
        );
        // A file only this checkout has is not compared (nothing is deleted on the target),
        // nor is a local exclude here able to hide one of the session's.
        put(&top.join("extra-here.txt"), "the target's own\n");
        put(&top.join(".git/info/exclude"), "new.txt\n");
        assert!(check_listed(&top, &wip, &list, &sent, &[])
            .unwrap()
            .is_empty());
        // A file the session deleted that is back here (still in the index) is not counted
        // either: the set is exactly the source's.
        put(&top.join("gone.txt"), "back\n");
        assert!(check_listed(&top, &wip, &list, &sent, &[])
            .unwrap()
            .is_empty());
    }

    #[test]
    fn a_whole_tree_names_a_missing_changed_or_resized_file() {
        let (_t, top, wip, mut sent) = checkout();
        let list = listed(&top, &wip);
        std::fs::remove_file(top.join("new.txt")).unwrap();
        put(&top.join("README.md"), "hello, changed\n");
        sent.push(Sent {
            rel: "notes/missing.md".into(),
            size: 3,
            kept_theirs: false,
        });
        sent[0].size = 99;
        let m = check_listed(&top, &wip, &list, &sent, &[]).unwrap();
        assert_eq!(m.files, ["README.md", "new.txt"], "{m:?}");
        assert_eq!(m.ignored_missing, ["notes/missing.md"]);
        assert_eq!(m.ignored_size, ["notes/plan.md"]);
        assert_eq!(
            m.summary(),
            "2 files differ from the session's, 1 ignored file is missing, 1 ignored file has \
             another size"
        );
    }

    #[test]
    fn a_missing_or_resized_ignored_file_is_named() {
        let (_t, top, wip, mut sent) = checkout();
        sent.push(Sent {
            rel: "notes/other.md".into(),
            size: 3,
            kept_theirs: false,
        });
        put(&top.join("notes/plan.md"), "the plan, longer\n");
        let m = check(&top, &wip, &sent, &[]).unwrap();
        assert_eq!(m.files, Vec::<String>::new());
        assert_eq!(m.ignored_missing, ["notes/other.md"]);
        assert_eq!(m.ignored_size, ["notes/plan.md"]);
        assert_eq!(
            m.summary(),
            "1 ignored file is missing, 1 ignored file has another size"
        );
        // The target's own file, left as it was: only its presence counts.
        sent[0].kept_theirs = true;
        assert!(check(&top, &wip, &sent[..1], &[]).unwrap().is_empty());
    }
}
