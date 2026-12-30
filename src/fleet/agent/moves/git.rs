//! A session's code on the move: what the source's checkout holds (branch, HEAD, a
//! work-in-progress commit of its work tree), a `git bundle` of the commits the target can't
//! fetch, and putting it all back in a new worktree on the target, the changes unstaged.
//!
//! Neither machine's existing checkouts are changed: the source's work tree and index are only
//! read (the WIP commit is built in a temporary index), and the target gets a new linked
//! worktree, on a new branch when the session's branch is checked out there already. Ignored
//! files are not carried here.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::record::valid_id;
use crate::fleet::claude::jobfiles::valid_job_id;
use crate::fleet::claude::prs::parse_remote;
use crate::fleet::claude::rewind::{snapshot_ref_leaving, utc_stamp};
use crate::fleet::proto::valid_github_project;

/// What the source's checkout holds for a moved session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeState {
    /// The checkout's top folder (on the source). Not serialized: it means nothing on the target
    /// (and names the source's home folder), so it reads back empty.
    #[serde(skip)]
    pub top: PathBuf,
    /// The session's folder, relative to `top`.
    pub rel_cwd: PathBuf,
    /// The checked-out branch; `None` when HEAD is detached.
    pub branch: Option<String>,
    /// HEAD's commit.
    pub head: String,
    /// The branch's upstream, as `origin/feat`.
    pub upstream: Option<String>,
    /// The URL of the upstream's remote (else `origin`), without credentials.
    pub remote_url: Option<String>,
    /// `owner/repo` when the remote is on GitHub.
    pub github: Option<String>,
    /// The work-in-progress commit (parent HEAD); `None` when the work tree is clean.
    pub wip: Option<String>,
    /// The source's ref holding `wip`: `refs/pooltime/moving/<session>/<move>`.
    pub wip_ref: Option<String>,
    /// Other local branches with commits on no remote: not carried.
    pub other_unpushed: Vec<String>,
}

/// `git -C dir args…`'s trimmed stdout, or an error naming the command and git's first line.
fn run(dir: &Path, args: &[&str]) -> Result<String> {
    let out = crate::fleet::git::command()
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("LC_ALL", "C")
        .env("GIT_AUTHOR_NAME", "pooltime")
        .env("GIT_AUTHOR_EMAIL", "pooltime@localhost")
        .env("GIT_COMMITTER_NAME", "pooltime")
        .env("GIT_COMMITTER_EMAIL", "pooltime@localhost")
        .output()
        .with_context(|| format!("running git {} (is git installed?)", args.join(" ")))?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.first().copied().unwrap_or(""),
            git_message(&out.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The stdout of a successful `git -C dir args…`, as it is (for `-z` output).
fn raw(dir: &Path, args: &[&str]) -> Result<String> {
    let out = crate::fleet::git::command()
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .with_context(|| format!("running git {} (is git installed?)", args.join(" ")))?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.first().copied().unwrap_or(""),
            git_message(&out.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The trimmed stdout of a successful `git -C dir args…`, when not empty.
fn out(dir: &Path, args: &[&str]) -> Option<String> {
    crate::fleet::git::git_out(dir, args)
        .map(|o| o.trim().to_owned())
        .filter(|o| !o.is_empty())
}

/// git's complaint on one line: its non-empty lines, `error: ` / `fatal: ` dropped, at most 4.
fn git_message(stderr: &[u8]) -> String {
    let s = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = s
        .lines()
        .map(|l| {
            let l = l.trim();
            l.strip_prefix("error: ")
                .or_else(|| l.strip_prefix("fatal: "))
                .unwrap_or(l)
        })
        .filter(|l| !l.is_empty())
        .take(4)
        .collect();
    lines.join("; ")
}

/// `https://user:token@host/x` → `https://host/x`; other forms as they are.
fn without_credentials(url: &str) -> String {
    let url = url.trim();
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let end = rest.find('/').unwrap_or(rest.len());
    match rest[..end].rfind('@') {
        Some(at) => format!("{scheme}://{}", &rest[at + 1..]),
        None => url.to_owned(),
    }
}

/// The remote a branch's upstream is on, else `origin`.
pub(super) fn remote_of(top: &Path, branch: Option<&str>) -> String {
    branch
        .and_then(|b| out(top, &["config", &format!("branch.{b}.remote")]))
        .filter(|r| r != ".")
        .unwrap_or_else(|| "origin".to_owned())
}

/// Paths changed in the work tree or index, untracked included.
fn changed_paths(top: &Path) -> Result<Vec<String>> {
    // Untrimmed: an entry starts with its two status columns, a space among them.
    let status = raw(
        top,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    let mut paths = Vec::new();
    let mut entries = status.split('\0').filter(|e| !e.is_empty());
    while let Some(e) = entries.next() {
        if e.len() < 4 {
            continue;
        }
        paths.push(e[3..].to_owned());
        // A rename or copy is followed by the path it came from.
        if matches!(e.as_bytes()[0], b'R' | b'C') {
            if let Some(from) = entries.next() {
                paths.push(from.to_owned());
            }
        }
    }
    Ok(paths)
}

/// Why the checkout at `top` can't be moved, when it can't: mid rebase, merge, cherry-pick or
/// revert; a submodule with commits on none of its remotes; or changes (or unpushed commits) to
/// files Git LFS tracks.
pub fn refuse_reason(top: &Path) -> Option<String> {
    match refuse(top) {
        Ok(r) => r,
        Err(e) => Some(format!("pooltime could not check the checkout: {e:#}")),
    }
}

/// [`refuse_reason`], with an error when the checkout could not be checked (its text may name
/// paths: for the agent's log).
pub fn refuse(top: &Path) -> Result<Option<String>> {
    let has = |name: &str| -> Result<bool> {
        let p = run(
            top,
            &["rev-parse", "--path-format=absolute", "--git-path", name],
        )?;
        Ok(std::fs::symlink_metadata(p).is_ok())
    };
    for (files, what) in [
        (&["rebase-merge", "rebase-apply"][..], "a rebase"),
        (&["MERGE_HEAD"][..], "a merge"),
        (&["CHERRY_PICK_HEAD"][..], "a cherry-pick"),
        (&["REVERT_HEAD"][..], "a revert"),
    ] {
        for f in files {
            if has(f)? {
                return Ok(Some(format!(
                    "the checkout is in the middle of {what}: finish or abort it first"
                )));
            }
        }
    }
    let subs = run(
        top,
        &[
            "submodule",
            "foreach",
            "--quiet",
            "--recursive",
            r#"printf '%s\t%s\n' "$displaypath" "$toplevel/$sm_path""#,
        ],
    )?;
    for line in subs.lines() {
        let Some((shown, path)) = line.split_once('\t') else {
            continue;
        };
        let local = run(
            Path::new(path),
            &["rev-list", "-n1", "HEAD", "--not", "--remotes"],
        )?;
        if !local.is_empty() {
            return Ok(Some(format!(
                "the submodule {shown} has commits that are on none of its remotes: push them first"
            )));
        }
    }
    let mut paths = changed_paths(top)?;
    let log = raw(
        top,
        &[
            "log",
            "--name-only",
            "-z",
            "--format=",
            "HEAD",
            "--not",
            "--remotes",
        ],
    )?;
    paths.extend(
        log.split(['\0', '\n'])
            .filter(|p| !p.is_empty())
            .map(str::to_owned),
    );
    paths.sort();
    paths.dedup();
    for chunk in paths.chunks(100) {
        let mut args = vec!["check-attr", "-z", "filter", "--"];
        args.extend(chunk.iter().map(String::as_str));
        let attrs = raw(top, &args)?;
        // path NUL attribute NUL value NUL, for each path.
        let fields: Vec<&str> = attrs.split('\0').collect();
        if fields.chunks(3).any(|f| f.get(2) == Some(&"lfs")) {
            return Ok(Some(
                "files tracked with Git LFS have changes or unpushed commits: Git LFS isn't \
                 carried, push them first"
                    .to_owned(),
            ));
        }
    }
    Ok(None)
}

/// Where the checkout at `top` comes from, read without changing anything: its branch (`None`
/// when HEAD is detached), its remote's URL without credentials, and `owner/repo` when that is
/// on GitHub.
pub fn identity(top: &Path) -> (Option<String>, Option<String>, Option<String>) {
    let branch = out(top, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    let remote = remote_of(top, branch.as_deref());
    let remote_url = out(top, &["remote", "get-url", &remote]).map(|u| without_credentials(&u));
    let github = remote_url
        .as_deref()
        .and_then(parse_remote)
        .filter(|g| valid_github_project(g));
    (branch, remote_url, github)
}

/// The bytes of the files changed in the checkout's work tree or index, untracked ones
/// included (what its WIP commit would hold, about).
pub fn changed_bytes(top: &Path) -> u64 {
    changed_paths(top)
        .unwrap_or_default()
        .iter()
        .filter_map(|p| std::fs::symlink_metadata(top.join(p)).ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

/// About how much the repo's git objects take (`git count-objects -v`): what a clone would.
pub fn objects_bytes(top: &Path) -> u64 {
    let Some(o) = out(top, &["count-objects", "-v"]) else {
        return 0;
    };
    o.lines()
        .filter_map(|l| l.split_once(": "))
        .filter(|(k, _)| matches!(*k, "size" | "size-pack"))
        .filter_map(|(_, v)| v.trim().parse::<u64>().ok())
        .sum::<u64>()
        * 1024
}

/// The moving ref of a session's move.
pub(super) fn moving_ref(session_id: &str, move_id: &str) -> String {
    format!("refs/pooltime/moving/{session_id}/{move_id}")
}

/// Read the checkout at `top` (the session's folder `cwd` inside it) for a move, keeping its
/// work tree (tracked and untracked, not-ignored files) in a WIP commit at
/// `refs/pooltime/moving/<session>/<move>`. The checkout's index and files are not touched.
/// A WIP ref left by an earlier try of the same move is replaced.
pub fn capture(top: &Path, cwd: &Path, move_id: &str, session_id: &str) -> Result<CodeState> {
    capture_leaving(top, cwd, move_id, session_id, &[])
}

/// [`capture`] leaving the untracked files `leave` (relative to `top`) out of the WIP commit: a
/// whole-tree move's secrets ([`super::tree::Gathered::unsent`]).
pub fn capture_leaving(
    top: &Path,
    cwd: &Path,
    move_id: &str,
    session_id: &str,
    leave: &[PathBuf],
) -> Result<CodeState> {
    if !valid_id(move_id) {
        bail!("not a move id");
    }
    if !valid_job_id(session_id) {
        bail!("not a session id");
    }
    let canon_top = top.canonicalize().context("the checkout's folder")?;
    let canon_cwd = cwd.canonicalize().context("the session's folder")?;
    let rel_cwd = canon_cwd
        .strip_prefix(&canon_top)
        .context("the session's folder is not in the checkout")?
        .to_path_buf();
    let head = out(top, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .context("the checkout has no commits yet")?;
    let branch = out(top, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    let upstream = branch.as_ref().and_then(|_| {
        out(
            top,
            &[
                "rev-parse",
                "--abbrev-ref",
                "--symbolic-full-name",
                "@{upstream}",
            ],
        )
    });
    let remote = remote_of(top, branch.as_deref());
    let remote_url = out(top, &["remote", "get-url", &remote]).map(|u| without_credentials(&u));
    let github = remote_url
        .as_deref()
        .and_then(parse_remote)
        .filter(|g| valid_github_project(g));

    let name = moving_ref(session_id, move_id);
    if let Some(old) = out(top, &["rev-parse", "--verify", "--quiet", &name]) {
        run(top, &["update-ref", "-d", &name, &old])?;
    }
    let msg = format!("pooltime: work tree of session {session_id} moving to another machine");
    let leave: Vec<String> = leave
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let (wip_ref, wip) = snapshot_ref_leaving(top, cwd, &name, &msg, &[], &leave)?.unzip();

    let mut other_unpushed = Vec::new();
    let heads = run(
        top,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads/"],
    )?;
    for b in heads.lines().filter(|b| Some(*b) != branch.as_deref()) {
        let full = format!("refs/heads/{b}");
        if out(top, &["rev-list", "-n1", &full, "--not", "--remotes"]).is_some() {
            other_unpushed.push(b.to_owned());
        }
    }
    Ok(CodeState {
        top: top.to_path_buf(),
        rel_cwd,
        branch,
        head,
        upstream,
        remote_url,
        github,
        wip,
        wip_ref,
        other_unpushed,
    })
}

/// The single ref under `prefix` pointing at `commit`, when there is one.
fn ref_at(top: &Path, prefix: &str, commit: &str) -> Option<String> {
    out(
        top,
        &[
            "for-each-ref",
            "--count=1",
            "--format=%(refname)",
            "--points-at",
            commit,
            prefix,
        ],
    )
}

/// Write to `out` a `git bundle` of the session's branch (or detached HEAD) and its WIP ref,
/// without the commits the target can fetch: those at the merge-base of HEAD with the remote's
/// default branch when that is known, else those on the branch's upstream, else none (the full
/// history). The file is private (0600).
pub fn bundle(state: &CodeState, out_file: &Path) -> Result<()> {
    let top = state.top.as_path();
    let mut tips = Vec::new();
    match &state.branch {
        Some(b) => {
            let full = format!("refs/heads/{b}");
            if out(top, &["rev-parse", "--verify", "--quiet", &full]).as_deref()
                != Some(state.head.as_str())
            {
                bail!("the branch {b} moved since its state was read");
            }
            tips.push(full);
        }
        None => {
            if out(top, &["rev-parse", "--verify", "--quiet", "HEAD"]).as_deref()
                != Some(state.head.as_str())
            {
                bail!("HEAD moved since its state was read");
            }
            tips.push("HEAD".to_owned());
        }
    }
    if let Some(wip) = &state.wip {
        let r = state
            .wip_ref
            .as_deref()
            .filter(|r| r.starts_with("refs/pooltime/moving/"))
            .context("no work-in-progress ref")?;
        if out(top, &["rev-parse", "--verify", "--quiet", r]).as_deref() != Some(wip.as_str()) {
            bail!("the work-in-progress ref is gone");
        }
        tips.push(r.to_owned());
    }
    let remote = remote_of(top, state.branch.as_deref());
    let default = format!("refs/remotes/{remote}/HEAD");
    let commit_of = |r: &str| {
        out(
            top,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{r}^{{commit}}"),
            ],
        )
    };
    // The default branch, not the upstream, when known: a feature branch's upstream may be
    // force-pushed or deleted before the target fetches, the default branch's history stays.
    let cut = if commit_of(&default).is_some() {
        out(top, &["merge-base", &state.head, &default])
    } else {
        state.upstream.as_deref().and_then(commit_of)
    };
    let mut not: Vec<String> = cut.map(|c| format!("^{c}")).into_iter().collect();
    // Counted for the session's own tip (its branch or HEAD), not with the WIP ref: a ref the
    // cut holds is left out of the bundle, and a detached HEAD the target asks for by name
    // must be in it ("couldn't find remote ref HEAD"), as must its branch.
    let mut count_args = vec!["rev-list", "--count", tips[0].as_str()];
    count_args.extend(not.iter().map(String::as_str));
    if run(top, &count_args)? == "0" {
        // Nothing new on it: git leaves out a ref with no new commit (and won't write an
        // empty bundle), so carry HEAD's commit itself: all its parents are cut (a merge's
        // second parent too, which the target has), none for a root commit.
        not = out(top, &["rev-parse", &format!("{}^@", state.head)])
            .map(|ps| ps.lines().map(|p| format!("^{}", p.trim())).collect())
            .unwrap_or_default();
    }
    let out_file = std::path::absolute(out_file).context("the bundle's path")?;
    let out_str = out_file
        .to_str()
        .context("a bundle path that isn't UTF-8")?;
    let mut args = vec!["bundle", "create", "-q", out_str];
    args.extend(tips.iter().map(String::as_str));
    args.extend(not.iter().map(String::as_str));
    run(top, &args)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&out_file, std::fs::Permissions::from_mode(0o600))
            .context("making the bundle private")?;
    }
    Ok(())
}

/// Pin the session's commit for a move whose commits go with git
/// ([`crate::fleet::proto::capability::MOVE_GIT_SSH`]): `state`'s moving ref
/// (`refs/pooltime/moving/<session>/<move>`) is kept even when the work tree is clean, at HEAD
/// then, so the target can fetch it by name. The cleanup and an abort remove it as they remove
/// a WIP ref.
pub fn pin(state: &mut CodeState, move_id: &str, session_id: &str) -> Result<()> {
    if !valid_id(move_id) {
        bail!("not a move id");
    }
    if !valid_job_id(session_id) {
        bail!("not a session id");
    }
    let name = moving_ref(session_id, move_id);
    let at = state.wip.clone().unwrap_or_else(|| state.head.clone());
    let top = state.top.clone();
    match out(&top, &["rev-parse", "--verify", "--quiet", &name]) {
        Some(c) if c == at => {}
        Some(old) => _ = run(&top, &["update-ref", &name, &at, &old])?,
        None => _ = run(&top, &["update-ref", &name, &at, ""])?,
    }
    state.wip_ref = Some(name);
    Ok(())
}

/// Write to `out_file` a `git bundle` of only the session's work-in-progress commit (its
/// pinned ref, without HEAD's history): what the pack carries when the commits go with git.
/// `false` (nothing written) when the work tree is clean.
pub fn bundle_wip(state: &CodeState, out_file: &Path) -> Result<bool> {
    let Some(wip) = &state.wip else {
        return Ok(false);
    };
    let top = state.top.as_path();
    let r = state
        .wip_ref
        .as_deref()
        .filter(|r| r.starts_with("refs/pooltime/moving/"))
        .context("no work-in-progress ref")?;
    if out(top, &["rev-parse", "--verify", "--quiet", r]).as_deref() != Some(wip.as_str()) {
        bail!("the work-in-progress ref is gone");
    }
    let out_file = std::path::absolute(out_file).context("the bundle's path")?;
    let out_str = out_file
        .to_str()
        .context("a bundle path that isn't UTF-8")?;
    let not = format!("^{}", state.head);
    run(top, &["bundle", "create", "-q", out_str, r, &not])?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&out_file, std::fs::Permissions::from_mode(0o600))
            .context("making the bundle private")?;
    }
    Ok(true)
}

/// Whether `branch` is checked out in any worktree of `repo`.
fn checked_out(repo: &Path, branch: &str) -> Result<bool> {
    let list = run(repo, &["worktree", "list", "--porcelain"])?;
    let want = format!("branch refs/heads/{branch}");
    Ok(list.lines().any(|l| l == want))
}

/// The branch the new worktree goes on: the session's own when the target lacks it, or has it
/// checked out nowhere at HEAD or behind it (then fast-forwarded to HEAD, which loses nothing:
/// a session moved there and back keeps its branch, its push and its PR); else the first free
/// `<branch>-moved-<n>`. A branch checked out anywhere, or with commits HEAD lacks, is never
/// moved. Also returns the tip a fast-forwarded branch had.
fn pick_branch(repo: &Path, b: &str, head: &str) -> Result<(String, Option<String>)> {
    let full = format!("refs/heads/{b}");
    match out(repo, &["rev-parse", "--verify", "--quiet", &full]) {
        None => return Ok((b.to_owned(), None)),
        Some(tip) if tip == head && !checked_out(repo, b)? => return Ok((b.to_owned(), None)),
        Some(tip) if ancestor(repo, &tip, head) && !checked_out(repo, b)? => {
            // The old value given: never moved past anything that changed it meanwhile.
            run(repo, &["update-ref", &full, head, &tip])?;
            return Ok((b.to_owned(), Some(tip)));
        }
        Some(_) => {}
    }
    for n in 1..=1000 {
        let cand = format!("{b}-moved-{n}");
        if branch_free(repo, &cand) {
            return Ok((cand, None));
        }
    }
    bail!("too many moved copies of the branch {b}")
}

fn branch_free(repo: &Path, b: &str) -> bool {
    out(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{b}"),
        ],
    )
    .is_none()
}

/// Whether nothing is at the folder named after the branch `b` in `worktree_root`.
fn folder_free(worktree_root: &Path, b: &str) -> bool {
    folder_name(b).is_none_or(|f| std::fs::symlink_metadata(worktree_root.join(f)).is_err())
}

/// The worktree folder name for the branch `b`: its name with any character but a letter, a
/// digit, `-` or `_` as `-` (`None`: no plain name comes of it).
fn folder_name(b: &str) -> Option<String> {
    let f: String = b
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    (valid_id(&f) && !f.starts_with('-')).then_some(f)
}

/// The folder in `worktree_root` for a session on branch `b` that the repo's main checkout
/// (on its line) can't take, and the branch the move must then make for it (`None`: as
/// [`pick_branch`] picks it). The branch's own name (`.claude/worktrees/main`) when that folder
/// is free; else the first `<b>-moved-<n>` free as both a branch and a folder, for both, so the
/// two never disagree. `None`: the branch has no plain folder name. Only a guess until the
/// folder is claimed: a concurrent move may take it first.
pub fn aside_folder(
    repo: &Path,
    worktree_root: &Path,
    b: &str,
) -> Option<(String, Option<String>)> {
    let own = folder_name(b)?;
    if std::fs::symlink_metadata(worktree_root.join(&own)).is_err() {
        return Some((own, None));
    }
    (1..=1000)
        .map(|n| format!("{b}-moved-{n}"))
        .find(|c| branch_free(repo, c) && folder_free(worktree_root, c))
        .and_then(|c| Some((folder_name(&c)?, Some(c))))
}

/// The repo's main checkout `repo`: its branch, HEAD and upstream (`None`: detached, or no
/// commit yet).
pub fn main_line(repo: &Path) -> Option<(String, String, Option<String>)> {
    let branch = out(repo, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    let head = out(repo, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])?;
    Some((branch, head, upstream_of(repo)))
}

/// Whether a session on `branch` (with `upstream`) is on the line of a checkout on `on` (with
/// `on_upstream`): the same branch, or one with the same upstream.
pub fn same_line(
    branch: Option<&str>,
    upstream: Option<&str>,
    on: Option<&str>,
    on_upstream: Option<&str>,
) -> bool {
    (branch.is_some() && branch == on)
        || (on.is_some() && upstream.is_some() && upstream == on_upstream)
}

/// The upstream of the branch checked out in `dir`, if it has one.
pub fn upstream_of(dir: &Path) -> Option<String> {
    out(
        dir,
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
    )
}

/// Why the repo's main checkout, on the session's branch, didn't take the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MainAside {
    /// It is on a newer commit than the session's.
    Ahead,
    /// It and the session's commit went different ways.
    Apart,
    /// It has work of its own: uncommitted or staged changes, something in progress, or a
    /// file in the way of the session's.
    Busy,
}

/// Why the main checkout `repo` (at `main_head`) didn't take the session in `state`, from where
/// the commits stand.
pub fn main_aside(repo: &Path, main_head: &str, state: &CodeState) -> MainAside {
    let known = out(repo, &["cat-file", "-t", &state.head]).as_deref() == Some("commit");
    if !known || main_head == state.head || ancestor(repo, main_head, &state.head) {
        MainAside::Busy
    } else if ancestor(repo, &state.head, main_head) {
        MainAside::Ahead
    } else {
        MainAside::Apart
    }
}

/// Whether commit `a` is an ancestor of `b`.
fn ancestor(repo: &Path, a: &str, b: &str) -> bool {
    crate::fleet::git::command()
        .arg("-C")
        .arg(repo)
        .args(["merge-base", "--is-ancestor", a, b])
        .env("LC_ALL", "C")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Verify the bundle at `bundle` against `repo` and fetch it, its refs kept under
/// `refs/pooltime/incoming/<name>/`; the session's HEAD and WIP commits must then be there.
///
/// No bundle at `bundle` (the commits came with git, [`super::gitssh`], and the work tree was
/// clean): the commits must be in `repo` already.
fn fetch_bundle(repo: &Path, bundle: &Path, state: &CodeState, name: &str) -> Result<()> {
    if std::fs::symlink_metadata(bundle).is_err() {
        for c in std::iter::once(&state.head).chain(&state.wip) {
            run(repo, &["cat-file", "-e", &format!("{c}^{{commit}}")])
                .context("the session's commits are not in the repo")?;
        }
        return Ok(());
    }
    let bundle = std::path::absolute(bundle).context("the bundle's path")?;
    let bundle = bundle.to_str().context("a bundle path that isn't UTF-8")?;
    let verify = crate::fleet::git::command()
        .arg("-C")
        .arg(repo)
        .args(["bundle", "verify", "-q", bundle])
        .env("LC_ALL", "C")
        .output()
        .context("running git bundle verify (is git installed?)")?;
    if !verify.status.success() {
        bail!(
            "the target can't use this bundle: {}",
            git_message(&verify.stderr)
        );
    }
    let mut refspecs = vec![format!("+refs/*:refs/pooltime/incoming/{name}/*")];
    // A detached HEAD is in the bundle by name, but for the work-in-progress commit's alone
    // ([`bundle_wip`]: HEAD's commits came with git).
    let heads = run(repo, &["bundle", "list-heads", bundle])?;
    let has_head = heads.lines().any(|l| l.ends_with(" HEAD"));
    if state.branch.is_none() && has_head {
        refspecs.push(format!("+HEAD:refs/pooltime/incoming/{name}/HEAD"));
    }
    let mut args = vec!["fetch", "-q", "--no-tags", "--no-write-fetch-head", bundle];
    args.extend(refspecs.iter().map(String::as_str));
    run(repo, &args)?;
    for c in std::iter::once(&state.head).chain(&state.wip) {
        run(repo, &["cat-file", "-e", &format!("{c}^{{commit}}")])
            .context("the bundle lacks the session's commits")?;
    }
    Ok(())
}

/// Put the moved code in a new worktree `<worktree_root>/<name>` of the target's `repo` (which
/// already holds the bundle's prerequisites): verify and fetch the bundle (its refs kept under
/// `refs/pooltime/incoming/<name>/`), add the worktree at HEAD on the session's branch
/// (fast-forwarded when it is behind and checked out nowhere; `<branch>-moved-<n>` when it is
/// checked out elsewhere or has other commits), and put the
/// WIP tree in it as unstaged changes. Nothing else in `repo` changes; a failure after the
/// worktree is made removes it again.
#[cfg(test)]
pub fn apply(
    repo: &Path,
    bundle: &Path,
    state: &CodeState,
    worktree_root: &Path,
    name: &str,
) -> Result<PathBuf> {
    apply_with(repo, bundle, state, worktree_root, name, name, None)
}

/// [`apply`] with the bundle's refs under `refs/pooltime/incoming/<incoming>/` (the move's id,
/// so two moves never share them), into the folder `<worktree_root>/<name>` when that is absent
/// or an empty folder (the move claimed it), on the new branch `new_branch` when given (it must
/// not exist yet).
pub fn apply_with(
    repo: &Path,
    bundle: &Path,
    state: &CodeState,
    worktree_root: &Path,
    name: &str,
    incoming: &str,
    new_branch: Option<&str>,
) -> Result<PathBuf> {
    if !valid_id(name) {
        bail!("not a worktree name");
    }
    let wt = worktree_root.join(name);
    let claimed = std::fs::symlink_metadata(&wt).is_ok_and(|m| m.is_dir())
        && std::fs::read_dir(&wt).is_ok_and(|mut d| d.next().is_none());
    if !claimed && std::fs::symlink_metadata(&wt).is_ok() {
        bail!("the folder for the new worktree exists already");
    }
    fetch_bundle(repo, bundle, state, incoming)?;

    let wt_str = wt.to_str().context("a worktree path that isn't UTF-8")?;
    // Whether the worktree's branch is made here (so a failure deletes it again).
    // A branch fast-forwarded for it goes back if what follows fails.
    let mut moved_from: Option<String> = None;
    let (branch, created) = match (&state.branch, new_branch) {
        (Some(_), Some(nb)) => {
            if !branch_free(repo, nb) {
                bail!("the branch {nb} exists already");
            }
            run(
                repo,
                &["worktree", "add", "-q", "-b", nb, wt_str, &state.head],
            )?;
            (Some(nb.to_owned()), true)
        }
        (Some(b), None) => {
            let (nb, from) = pick_branch(repo, b, &state.head)?;
            moved_from = from;
            let exists = out(
                repo,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{nb}"),
                ],
            )
            .is_some();
            if exists {
                if let Err(e) = run(repo, &["worktree", "add", "-q", wt_str, &nb]) {
                    if let Some(from) = &moved_from {
                        let full = format!("refs/heads/{nb}");
                        let _ = run(repo, &["update-ref", &full, from, &state.head]);
                    }
                    return Err(e);
                }
            } else {
                run(
                    repo,
                    &["worktree", "add", "-q", "-b", &nb, wt_str, &state.head],
                )?;
            }
            (Some(nb), !exists)
        }
        (None, _) => {
            run(
                repo,
                &["worktree", "add", "-q", "--detach", wt_str, &state.head],
            )?;
            (None, false)
        }
    };
    let rest = || -> Result<()> {
        // Only a branch made here gets an upstream: the owner's branches keep their settings.
        if let (Some(b), Some(up), true) = (&branch, &state.upstream, created) {
            let tracking = format!("refs/remotes/{up}");
            if out(repo, &["rev-parse", "--verify", "--quiet", &tracking]).is_some() {
                run(
                    repo,
                    &["branch", "-q", &format!("--set-upstream-to={up}"), b],
                )?;
            }
        }
        if let Some(wip) = &state.wip {
            // Two-tree read: the work tree goes from HEAD to the WIP tree (deletions included);
            // then the index goes back to HEAD, so every change is unstaged.
            run(&wt, &["read-tree", "-m", "-u", "HEAD", wip])?;
            run(&wt, &["reset", "-q"])?;
        }
        Ok(())
    };
    if let Err(e) = rest() {
        let _ = run(repo, &["worktree", "remove", "--force", wt_str]);
        if let (Some(b), true) = (&branch, created) {
            let _ = run(repo, &["update-ref", "-d", &format!("refs/heads/{b}")]);
        }
        if let (Some(b), Some(from)) = (&branch, &moved_from) {
            let _ = run(
                repo,
                &["update-ref", &format!("refs/heads/{b}"), from, &state.head],
            );
        }
        return Err(e);
    }
    Ok(wt)
}

/// A checkout a session moved away from, as it was left (the source's cleanup keeps this when
/// the checkout stays: a main checkout, or a worktree Claude Code did not make), so that a move
/// back can return the session there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Home {
    pub top: PathBuf,
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub head: String,
    /// The checkout's work tree as left, in a commit (at `refs/pooltime/home/<session>`), else
    /// `head` when it was clean.
    pub kept: String,
    /// The tree its index held as left (staged changes included); `None`: HEAD's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_tree: Option<String>,
    /// Untracked files left out of `kept` (a whole-tree move's secrets, which never go in a
    /// commit): not looked at, never touched by a return home.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leave: Vec<String>,
}

/// The tree of the checkout `top`'s work tree now (tracked and untracked, not-ignored files,
/// less the untracked ones in `leave`), built in a commit at a temporary ref under
/// `refs/pooltime/home-check/<tag>/`, dropped again.
fn tree_now(top: &Path, tag: &str, leave: &[String]) -> Result<String> {
    let name = format!("refs/pooltime/home-check/{tag}/{}", utc_stamp());
    match snapshot_ref_leaving(top, top, &name, "pooltime: home check", &[], leave)? {
        Some((r, c)) => {
            let t = tree_of(top, &c);
            let _ = run(top, &["update-ref", "-d", &r, &c]);
            t
        }
        None => tree_of(top, "HEAD"),
    }
}

/// One return home or its undo at a time: an abort waits for an apply still running.
static HOME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn home_lock() -> std::sync::MutexGuard<'static, ()> {
    HOME_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The tree the index of `top` holds, written from a copy (the index itself untouched).
fn index_tree(top: &Path) -> Result<String> {
    let tmp = tempfile::tempdir().context("a temporary index")?;
    let copy = tmp.path().join("index");
    if let Some(real) = out(
        top,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    ) {
        let _ = std::fs::copy(real, &copy);
    }
    let o = crate::fleet::git::command()
        .arg("-C")
        .arg(top)
        .arg("write-tree")
        .env("GIT_INDEX_FILE", &copy)
        .env("LC_ALL", "C")
        .output()
        .context("running git write-tree")?;
    if !o.status.success() {
        bail!("the index can't be read: {}", git_message(&o.stderr));
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_owned())
}

/// Keep the checkout `top` as a session leaves it, for a move back: its work tree in a commit
/// at `refs/pooltime/home/<session>` (replacing an older one; HEAD itself when clean) and its
/// index's tree, less the untracked files `leave` (relative to `top`: a whole-tree move's
/// secrets, which never go in a commit). Its files and index are not touched.
pub fn home_snapshot(top: &Path, session_id: &str, leave: &[String]) -> Result<(String, String)> {
    if !valid_job_id(session_id) {
        bail!("not a session id");
    }
    let name = format!("refs/pooltime/home/{session_id}");
    if let Some(old) = out(top, &["rev-parse", "--verify", "--quiet", &name]) {
        run(top, &["update-ref", "-d", &name, &old])?;
    }
    let msg = format!("pooltime: the checkout session {session_id} left");
    let kept = match snapshot_ref_leaving(top, top, &name, &msg, &[], leave)? {
        Some((_, c)) => c,
        None => run(top, &["rev-parse", "--verify", "HEAD^{commit}"])?,
    };
    Ok((kept, index_tree(top)?))
}

/// The paths the tree of `to` has and that of `from` lacks (or has as another kind).
fn added_paths(top: &Path, from: &str, to: &str) -> Result<Vec<String>> {
    let list = run(
        top,
        &[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--diff-filter=AT",
            from,
            to,
        ],
    )?;
    Ok(list
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Whether anything is on disk at `rel` (or at a folder above it that isn't a folder) in `top`.
fn in_the_way(top: &Path, rel: &str) -> bool {
    let path = Path::new(rel);
    if std::fs::symlink_metadata(top.join(path)).is_ok() {
        return true;
    }
    path.ancestors()
        .skip(1)
        .filter(|a| !a.as_os_str().is_empty())
        .any(|a| std::fs::symlink_metadata(top.join(a)).is_ok_and(|m| !m.is_dir()))
}

/// Put the checkout `top` back to the kept tree after an apply that failed part way: its files
/// as kept (they were exactly that a moment ago), the ones the session added gone, every
/// change unstaged.
fn back_to_kept(top: &Path, kept: &str, added: &[String]) {
    let _ = run(top, &["read-tree", kept]);
    let _ = run(top, &["checkout-index", "-a", "-f", "-u"]);
    for p in added {
        let at = top.join(p);
        if std::fs::symlink_metadata(&at).is_ok_and(|m| !m.is_dir()) {
            let _ = std::fs::remove_file(&at);
        }
    }
    let _ = run(top, &["reset", "-q"]);
}

/// What a return home changed in the checkout, to undo it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeApplied {
    /// The commit whose tree the work tree had (the kept one) and the one it has now.
    pub from: String,
    pub to: String,
    /// The branch (or the detached HEAD) went from `old_head` to `new_head`.
    pub old_head: String,
    pub new_head: String,
    /// The home's untracked files left out of its kept tree ([`Home::leave`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leave: Vec<String>,
}

fn tree_of(dir: &Path, commit: &str) -> Result<String> {
    run(
        dir,
        &["rev-parse", "--verify", &format!("{commit}^{{tree}}")],
    )
}

fn common_dir(dir: &Path) -> Option<PathBuf> {
    out(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .and_then(|p| Path::new(&p).canonicalize().ok())
}

/// Why a worktree a move left behind is locked. Names no number: a lock naming a process id that
/// is gone counts as stale ([`crate::fleet::agent::cleanup::live::lock_stale`]).
pub(crate) const LEFT_LOCK: &str =
    "pooltime: the session moved to another machine, files here stayed";

/// The reason the linked worktree `top` is locked with (`""`: none given), `None` when it isn't.
fn lock_reason(top: &Path) -> Result<Option<String>> {
    let file = run(
        top,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "locked",
        ],
    )?;
    match std::fs::read_to_string(file) {
        Ok(why) => Ok(Some(why.trim().to_owned())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).context("reading the worktree's lock"),
    }
}

/// Lock the linked worktree `top`, which a move leaves here with files in it, so that no cleanup
/// removes it. One locked already stays so, unless for a process: that lock ends with it.
pub fn lock_left(top: &Path) -> Result<()> {
    use crate::fleet::agent::cleanup::live;
    let t = top.to_str().context("a worktree path that isn't UTF-8")?;
    if let Some(why) = lock_reason(top)? {
        if why == LEFT_LOCK || live::lock_pids(&why).is_empty() {
            return Ok(());
        }
        run(top, &["worktree", "unlock", t])?;
    }
    run(top, &["worktree", "lock", "--reason", LEFT_LOCK, t]).map(drop)
}

/// Undo [`lock_left`]: the session is back in `top`. Another's lock stays.
pub fn unlock_left(top: &Path) -> Result<()> {
    if lock_reason(top)?.as_deref() != Some(LEFT_LOCK) {
        return Ok(());
    }
    let t = top.to_str().context("a worktree path that isn't UTF-8")?;
    run(top, &["worktree", "unlock", t]).map(drop)
}

/// Let go of the lock on the worktree `top` of a session that moved away, so that git can remove
/// it: pooltime's own, or one for processes that are gone (Claude Code locks a session's worktree
/// in its process's name and leaves the lock when the session is stopped). A process that still
/// runs, or a lock somebody set by hand, keeps the worktree: an error that says so.
pub fn unlock_to_remove(top: &Path) -> Result<()> {
    use crate::fleet::agent::cleanup::live;
    let Some(why) = lock_reason(top)? else {
        return Ok(());
    };
    if why != LEFT_LOCK && !live::lock_stale(Some(&why), &live::pid_alive) {
        if live::lock_pids(&why).is_empty() {
            let why = match why.as_str() {
                "" => String::new(),
                w => format!(" ({w})"),
            };
            bail!("its worktree is locked by hand{why}, unlock it first (git worktree unlock)");
        }
        bail!("a running process uses its worktree ({why})");
    }
    let t = top.to_str().context("a worktree path that isn't UTF-8")?;
    run(top, &["worktree", "unlock", t]).map(drop)
}

/// Why the session can't return to its `home` checkout with the incoming `state` (`None`: it
/// can). It can when the checkout is still a checkout of `repo` on the same HEAD and branch, its
/// work tree (tracked and untracked, not-ignored files) is exactly what was kept when it left,
/// nothing is in progress there, and the incoming code is on that branch (or one with its
/// upstream, a `-moved-<n>` copy) at its HEAD or ahead of it (never behind it: a checkout
/// ahead of the session is left alone). Nothing in the checkout changes.
pub fn home_misfit(
    repo: &Path,
    home: &Home,
    state: &CodeState,
    session_id: &str,
) -> Result<Option<String>> {
    let top = &home.top;
    if !top.join(".git").exists() {
        return Ok(Some("its old folder is gone".into()));
    }
    if common_dir(top).is_none() || common_dir(top) != common_dir(repo) {
        return Ok(Some("its old folder is another repo now".into()));
    }
    if let Some(why) = refuse_reason(top) {
        return Ok(Some(why));
    }
    if out(top, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]).as_deref()
        != Some(home.head.as_str())
    {
        return Ok(Some("its old checkout has moved to another commit".into()));
    }
    let branch = out(top, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    if branch != home.branch {
        return Ok(Some("its old checkout is on another branch".into()));
    }
    let same_line = state.branch == home.branch
        || (home.branch.is_some() && state.upstream.is_some() && state.upstream == home.upstream);
    if !same_line {
        return Ok(Some("the session is on another branch now".into()));
    }
    // Before the bundle is fetched its new commits are not here yet: [`apply_home`] checks
    // again after fetching.
    let known = out(repo, &["cat-file", "-t", &state.head]).as_deref() == Some("commit");
    if known && state.head != home.head && !ancestor(repo, &home.head, &state.head) {
        return Ok(Some("the session's branch went another way".into()));
    }
    if tree_now(top, session_id, &home.leave)? != tree_of(top, &home.kept)? {
        return Ok(Some("its old checkout has changed since it left".into()));
    }
    let staged = match &home.index_tree {
        Some(t) => t.clone(),
        None => tree_of(top, "HEAD")?,
    };
    if index_tree(top)? != staged {
        return Ok(Some(
            "what is staged in its old checkout changed since it left".into(),
        ));
    }
    if staged_only(top)? {
        return Ok(Some(
            "its old checkout has a staged version of a file that is nowhere else".into(),
        ));
    }
    Ok(None)
}

/// Whether the index of `top` has a version of a file that neither HEAD nor the disk has (the file
/// is gone, or changed since it was staged): a return there would lose it.
fn staged_only(top: &Path) -> Result<bool> {
    let list = |args: &[&str]| super::verify::git(top, None, args, None);
    // A file only announced (`add -N`) is no version of one.
    let staged = list(&[
        "diff-index",
        "--cached",
        "--ita-invisible-in-index",
        "--name-only",
        "-z",
        "HEAD",
    ])?;
    // `diff`, not `diff-files`: a file only touched since is read, and is no change.
    let other = list(&[
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--name-only",
        "-z",
    ])?;
    let other: std::collections::BTreeSet<&[u8]> = super::verify::nul_split(&other).collect();
    let found = super::verify::nul_split(&staged).any(|p| other.contains(p));
    Ok(found)
}

/// Return the session to its `home` checkout (checked by [`home_misfit`]): [`plan_home`], then
/// [`apply_plan`]. `Ok(None)`: it can't go there after all; nothing in the checkout changed.
pub fn apply_home(
    repo: &Path,
    bundle: &Path,
    state: &CodeState,
    home: &Home,
    name: &str,
    go_on: &dyn Fn() -> bool,
) -> Result<Option<HomeApplied>> {
    let Some(plan) = plan_home(repo, bundle, state, home, name)? else {
        return Ok(None);
    };
    Ok(apply_plan(home, &plan, go_on)?.then_some(plan))
}

/// Fetch the bundle (refs under `refs/pooltime/incoming/<name>/`) and work out what taking the
/// session into `home` changes, before anything there does (kept so a cut-off apply can be
/// undone): the incoming branch is at the checkout's HEAD or ahead of it, so the work tree goes
/// to the session's and the branch fast-forwards ([`planned_home`]). `Ok(None)`: the checkout
/// is ahead of the session's commit or went another way; it is never merged into.
pub fn plan_home(
    repo: &Path,
    bundle: &Path,
    state: &CodeState,
    home: &Home,
    name: &str,
) -> Result<Option<HomeApplied>> {
    if !valid_id(name) {
        bail!("not a move name");
    }
    fetch_bundle(repo, bundle, state, name)?;
    if state.head == home.head || ancestor(repo, &home.head, &state.head) {
        return Ok(Some(planned_home(state, home)));
    }
    Ok(None)
}

/// Take the checkout `home` from its kept tree to `plan.to`, move its branch (or detached HEAD)
/// from `plan.old_head` to `plan.new_head`, and leave every change unstaged. The work tree step
/// refuses before writing anything when a file is in the way; any failure puts the checkout back
/// as it was. `Ok(false)`: a file the session adds is there already, or `go_on` (asked once no
/// undo can run) said stop; nothing in the checkout changed.
pub fn apply_plan(home: &Home, plan: &HomeApplied, go_on: &dyn Fn() -> bool) -> Result<bool> {
    let top = &home.top;
    let to = plan.to.clone();
    let _one = home_lock();
    // An abort that came meanwhile wins: nothing here changes.
    if !go_on() {
        return Ok(false);
    }
    // The checkout is still at the commit the plan was made on (nobody pulled meanwhile): the
    // HEAD update below checks that too, but not when the plan keeps HEAD where it is.
    if out(top, &["rev-parse", "--verify", "-q", "HEAD"]) != Some(plan.old_head.clone()) {
        return Ok(false);
    }
    // A file the session adds that is there already (ignored here, say) is someone's: git's
    // two-tree read would overwrite it without asking. Then the session gets a new worktree.
    let added = added_paths(top, &home.kept, &to)?;
    if added.iter().any(|p| in_the_way(top, p)) {
        return Ok(false);
    }
    // The index first holds the kept tree, which is the work tree now: the two-tree read then
    // takes the work tree to the incoming tree (deletions included).
    run(top, &["read-tree", &home.kept])?;
    // A tree read keeps no stat data: refreshed, unchanged files count as up to date.
    let _ = run(top, &["update-index", "-q", "--refresh"]);
    if let Err(e) = run(top, &["read-tree", "-m", "-u", &home.kept, &to]) {
        back_to_kept(top, &home.kept, &added);
        return Err(e.context("putting the session's code in the checkout"));
    }
    // Still on the branch it was checked on (nobody switched it meanwhile).
    let branch = out(top, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    let moved = if branch == home.branch {
        move_head(top, home.branch.as_deref(), &plan.new_head, &plan.old_head)
    } else {
        Err(anyhow::anyhow!("the checkout switched branches meanwhile"))
    };
    if let Err(e) = moved {
        back_to_kept(top, &home.kept, &added);
        return Err(e);
    }
    run(top, &["reset", "-q"])?;
    Ok(true)
}

/// What [`apply_home`] will change, kept before it runs so a cut-off apply can be undone.
pub fn planned_home(state: &CodeState, home: &Home) -> HomeApplied {
    HomeApplied {
        from: home.kept.clone(),
        to: state.wip.clone().unwrap_or_else(|| state.head.clone()),
        old_head: home.head.clone(),
        new_head: state.head.clone(),
        leave: home.leave.clone(),
    }
}

/// Move `branch` (else the detached HEAD) of the checkout `top` from `old` to `new`.
fn move_head(top: &Path, branch: Option<&str>, new: &str, old: &str) -> Result<()> {
    if new == old {
        return Ok(());
    }
    match branch {
        Some(b) => run(top, &["update-ref", &format!("refs/heads/{b}"), new, old]),
        None => run(top, &["update-ref", "--no-deref", "HEAD", new, old]),
    }
    .map(|_| ())
}

/// Undo [`apply_home`] in the checkout `top` (best effort), also one cut off part way: HEAD
/// back, the work tree back to the kept tree, every change unstaged. Only while the work tree is
/// still the incoming one (the session never started there): otherwise it is left alone, and
/// the reason returned.
pub fn undo_home(top: &Path, branch: Option<&str>, a: &HomeApplied) -> Option<String> {
    let _one = home_lock();
    let at = out(top, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]);
    if at.as_deref() != Some(a.new_head.as_str()) && at.as_deref() != Some(a.old_head.as_str()) {
        return Some("the checkout moved on since; left as it is".into());
    }
    // Cut off before its files changed: nothing to put back.
    if at.as_deref() == Some(a.old_head.as_str())
        && tree_now(top, "undo", &a.leave)
            .ok()
            .is_some_and(|t| tree_of(top, &a.from).ok() == Some(t))
    {
        return None;
    }
    if run(top, &["read-tree", &a.to]).is_err() {
        let _ = run(top, &["reset", "-q"]);
        return Some("the checkout's index could not be read; left as it is".into());
    }
    let _ = run(top, &["update-index", "-q", "--refresh"]);
    // Before the session starts only the move writes there: its schedules file. That goes back
    // to the incoming copy; a change anywhere else is someone's, and stays.
    let dirty = out(top, &["diff", "--name-only", "-z"]).unwrap_or_default();
    let dirty: Vec<&str> = dirty.split('\0').filter(|p| !p.is_empty()).collect();
    if dirty.iter().any(|p| *p != SCHEDULES) {
        let _ = run(top, &["reset", "-q"]);
        return Some("the checkout's files changed since; left as they are".into());
    }
    if !dirty.is_empty() {
        let mut args = vec!["checkout-index", "-f", "-u", "--"];
        args.extend(dirty.iter().copied());
        let _ = run(top, &args);
    }
    if run(top, &["read-tree", "-m", "-u", &a.to, &a.from]).is_err() {
        let _ = run(top, &["reset", "-q"]);
        return Some("the checkout's files changed since; left as they are".into());
    }
    let res = if at.as_deref() == Some(a.new_head.as_str()) {
        move_head(top, branch, &a.old_head, &a.new_head)
    } else {
        Ok(())
    };
    let _ = run(top, &["reset", "-q"]);
    res.err().map(|e| format!("{e:#}"))
}

/// Where Claude Code keeps a folder's durable schedules, relative to it.
const SCHEDULES: &str = ".claude/scheduled_tasks.json";

/// Keep the source's moved work in `refs/pooltime/moved/<session>/<UTC time>` (the WIP commit,
/// else HEAD), dropping the move's `refs/pooltime/moving/` ref. Returns the kept ref; a second
/// call returns the same one.
pub fn keep_source(top: &Path, state: &CodeState, session_id: &str) -> Result<String> {
    if !valid_job_id(session_id) {
        bail!("not a session id");
    }
    let commit = state.wip.as_deref().unwrap_or(&state.head);
    let kept = match ref_at(top, &format!("refs/pooltime/moved/{session_id}/"), commit) {
        Some(r) => r,
        None => {
            let name = format!("refs/pooltime/moved/{session_id}/{}", utc_stamp());
            // The empty old value: create it, never move one that exists.
            run(top, &["update-ref", &name, commit, ""])?;
            name
        }
    };
    if let Some(r) = &state.wip_ref {
        if !r.starts_with(&format!("refs/pooltime/moving/{session_id}/")) {
            bail!("not this session's work-in-progress ref");
        }
        if out(top, &["rev-parse", "--verify", "--quiet", r]).as_deref() == Some(commit) {
            run(top, &["update-ref", "-d", r, commit])?;
        }
    }
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const SID: &str = "0b5e6c2a-1111-4222-8333-444455556666";

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = crate::fleet::git::command()
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args([
                "-c",
                "init.defaultBranch=main",
                "-c",
                "protocol.file.allow=always",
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

    fn write(dir: &Path, rel: &str, body: &str) {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    /// A bare "origin" with `main` (two files), and the source's clone of it.
    struct World {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        origin: PathBuf,
        src: PathBuf,
    }

    impl World {
        fn new() -> World {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let origin = root.join("origin.git");
            std::fs::create_dir_all(&origin).unwrap();
            git(&origin, &["init", "-q", "--bare"]);
            let src = root.join("src");
            std::fs::create_dir_all(&src).unwrap();
            git(&src, &["init", "-q"]);
            write(&src, ".gitignore", "secret.env\n");
            write(&src, "a.txt", "a\n");
            write(&src, "gone.txt", "gone\n");
            git(&src, &["add", "-A"]);
            git(&src, &["commit", "-qm", "base"]);
            git(&src, &["remote", "add", "origin", origin.to_str().unwrap()]);
            git(&src, &["push", "-q", "-u", "origin", "main"]);
            git(&src, &["remote", "set-head", "origin", "main"]);
            World {
                _tmp: tmp,
                root,
                origin,
                src,
            }
        }

        /// A fresh clone of origin, as the target has it.
        fn target(&self, name: &str) -> PathBuf {
            let dst = self.root.join(name);
            git(
                &self.root,
                &[
                    "clone",
                    "-q",
                    self.origin.to_str().unwrap(),
                    dst.to_str().unwrap(),
                ],
            );
            dst
        }

        fn commit(&self, rel: &str, body: &str, msg: &str) -> String {
            write(&self.src, rel, body);
            git(&self.src, &["add", "-A"]);
            git(&self.src, &["commit", "-qm", msg]);
            git(&self.src, &["rev-parse", "HEAD"])
        }
    }

    #[test]
    fn capture_records_wip_without_touching_index() {
        let w = World::new();
        git(&w.src, &["checkout", "-q", "-b", "feat"]);
        write(&w.src, "a.txt", "staged\n");
        git(&w.src, &["add", "a.txt"]);
        write(&w.src, "a.txt", "unstaged\n");
        write(&w.src, "sub/new.txt", "untracked\n");
        write(&w.src, "secret.env", "ignored\n");
        std::fs::remove_file(w.src.join("gone.txt")).unwrap();
        let index = w.src.join(".git/index");
        let before = std::fs::read(&index).unwrap();
        let status = git(&w.src, &["status", "--porcelain"]);

        let st = capture(&w.src, &w.src.join("sub"), "mv-1", SID).unwrap();
        assert_eq!(std::fs::read(&index).unwrap(), before, "index untouched");
        assert_eq!(git(&w.src, &["status", "--porcelain"]), status);
        assert_eq!(st.top, w.src);
        assert_eq!(st.rel_cwd, PathBuf::from("sub"));
        assert_eq!(st.branch.as_deref(), Some("feat"));
        assert_eq!(st.head, git(&w.src, &["rev-parse", "HEAD"]));
        assert_eq!(st.upstream, None);
        assert_eq!(st.remote_url.as_deref(), w.origin.to_str());
        assert_eq!(st.github, None);
        let wip = st.wip.clone().unwrap();
        let r = format!("refs/pooltime/moving/{SID}/mv-1");
        assert_eq!(git(&w.src, &["rev-parse", &r]), wip);
        let show = |p: &str| git(&w.src, &["show", &format!("{wip}:{p}")]);
        assert_eq!(show("a.txt"), "unstaged");
        assert_eq!(show("sub/new.txt"), "untracked");
        let files = git(&w.src, &["ls-tree", "-r", "--name-only", &wip]);
        assert!(!files.contains("secret.env"), "no ignored file: {files}");
        assert!(!files.contains("gone.txt"), "deleted stays deleted");
        assert_eq!(git(&w.src, &["rev-parse", &format!("{wip}^")]), st.head);
    }

    #[test]
    fn capture_of_a_clean_checkout_has_no_wip_and_lists_other_unpushed_branches() {
        let w = World::new();
        git(&w.src, &["checkout", "-q", "-b", "stacked"]);
        w.commit("s.txt", "s", "stacked");
        git(&w.src, &["checkout", "-q", "main"]);
        git(
            &w.src,
            &[
                "remote",
                "set-url",
                "origin",
                "https://x:tok@github.com/Acme/App.git",
            ],
        );
        let st = capture(&w.src, &w.src, "mv-1", SID).unwrap();
        assert_eq!(st.wip, None);
        assert_eq!(st.upstream.as_deref(), Some("origin/main"));
        assert_eq!(st.github.as_deref(), Some("acme/app"));
        assert_eq!(
            st.remote_url.as_deref(),
            Some("https://github.com/Acme/App.git"),
            "no credentials"
        );
        assert_eq!(st.other_unpushed, ["stacked"]);
        assert!(capture(&w.src, &w.src, "../x", SID).is_err());
        assert!(capture(&w.src, &w.src, "mv-1", "--bad").is_err());
    }

    /// The prerequisites (`-<sha>` lines) of a bundle file.
    fn prerequisites(bundle: &Path) -> Vec<String> {
        let raw = std::fs::read(bundle).unwrap();
        let text = String::from_utf8_lossy(&raw);
        let header = text.split("\n\n").next().unwrap();
        header
            .lines()
            .filter_map(|l| l.strip_prefix('-'))
            .map(|l| l.split(' ').next().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn bundle_contains_only_unpushed_commits() {
        let w = World::new();
        let base = git(&w.src, &["rev-parse", "HEAD"]);
        git(&w.src, &["checkout", "-q", "-b", "feat"]);
        let pushed = w.commit("f1.txt", "1", "pushed");
        git(&w.src, &["push", "-q", "-u", "origin", "feat"]);
        let new = w.commit("f2.txt", "2", "not pushed");
        write(&w.src, "a.txt", "wip\n");
        let st = capture(&w.src, &w.src, "mv-1", SID).unwrap();
        let out = w.root.join("pack.bundle");
        bundle(&st, &out).unwrap();

        // Cut at the merge-base with the default branch, not at the upstream.
        assert_eq!(prerequisites(&out), std::slice::from_ref(&base));
        let heads = git(&w.src, &["bundle", "list-heads", out.to_str().unwrap()]);
        assert!(heads.contains("refs/heads/feat"), "{heads}");
        assert!(
            heads.contains(&format!("refs/pooltime/moving/{SID}/mv-1")),
            "{heads}"
        );
        let wip = st.wip.clone().unwrap();
        let commits = git(&w.src, &["rev-list", &wip, &format!("^{base}")]);
        assert_eq!(commits.lines().count(), 3, "{commits}");
        assert!(commits.contains(&pushed) && commits.contains(&new));

        // The feature branch is deleted on origin before the target fetches: still usable.
        git(&w.src, &["push", "-q", "origin", "--delete", "feat"]);
        let target = w.target("dst");
        git(&target, &["bundle", "verify", "-q", out.to_str().unwrap()]);
        let wt = apply(&target, &out, &st, &target.join(".claude/worktrees"), "x").unwrap();
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), st.head);
        assert_eq!(std::fs::read_to_string(wt.join("a.txt")).unwrap(), "wip\n");
    }

    #[test]
    fn a_detached_head_on_the_default_branch_with_wip_carries_head() {
        // HEAD sits on a pushed commit of the default branch, with uncommitted work: the cut
        // holds HEAD, and git would leave it out of the bundle (the target then can't find
        // "HEAD" in it).
        let w = World::new();
        git(&w.src, &["checkout", "-q", "--detach", "HEAD"]);
        write(&w.src, "a.txt", "wip\n");
        let st = capture(&w.src, &w.src, "mv-1", SID).unwrap();
        assert!(st.branch.is_none() && st.wip.is_some());
        let out = w.root.join("pack.bundle");
        bundle(&st, &out).unwrap();
        let heads = git(&w.src, &["bundle", "list-heads", out.to_str().unwrap()]);
        assert!(heads.lines().any(|l| l.ends_with(" HEAD")), "{heads}");
        let target = w.target("dst");
        let wt = apply(&target, &out, &st, &target.join(".claude/worktrees"), "x").unwrap();
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), st.head);
        assert_eq!(std::fs::read_to_string(wt.join("a.txt")).unwrap(), "wip\n");
    }

    #[test]
    fn a_branch_at_the_default_branch_with_wip_carries_the_branch() {
        let w = World::new();
        git(&w.src, &["checkout", "-q", "-b", "feat"]);
        write(&w.src, "a.txt", "wip\n");
        let st = capture(&w.src, &w.src, "mv-1", SID).unwrap();
        let out = w.root.join("pack.bundle");
        bundle(&st, &out).unwrap();
        let heads = git(&w.src, &["bundle", "list-heads", out.to_str().unwrap()]);
        assert!(heads.contains("refs/heads/feat"), "{heads}");
    }

    #[test]
    fn bundle_without_a_known_default_branch_is_cut_at_the_upstream() {
        let w = World::new();
        git(&w.src, &["remote", "set-head", "origin", "-d"]);
        git(&w.src, &["checkout", "-q", "-b", "feat"]);
        let pushed = w.commit("f1.txt", "1", "pushed");
        git(&w.src, &["push", "-q", "-u", "origin", "feat"]);
        w.commit("f2.txt", "2", "not pushed");
        let st = capture(&w.src, &w.src, "mv-1", SID).unwrap();
        let out = w.root.join("pack.bundle");
        bundle(&st, &out).unwrap();
        assert_eq!(prerequisites(&out), [pushed]);
        let target = w.target("dst");
        git(&target, &["bundle", "verify", "-q", out.to_str().unwrap()]);

        // No upstream either: the full history, no prerequisite.
        git(&w.src, &["branch", "-q", "--unset-upstream"]);
        let st = capture(&w.src, &w.src, "mv-2", SID).unwrap();
        bundle(&st, &out).unwrap();
        assert!(prerequisites(&out).is_empty());
    }

    #[test]
    fn apply_restores_tree_as_unstaged() {
        let w = World::new();
        git(&w.src, &["checkout", "-q", "-b", "feat"]);
        w.commit("f1.txt", "1", "unpushed");
        write(&w.src, "a.txt", "staged\n");
        git(&w.src, &["add", "a.txt"]);
        write(&w.src, "a.txt", "unstaged\n");
        write(&w.src, "sub/new.txt", "untracked\n");
        write(&w.src, "secret.env", "ignored\n");
        std::fs::remove_file(w.src.join("gone.txt")).unwrap();
        let st = capture(&w.src, &w.src, "mv-1", SID).unwrap();
        let out = w.root.join("pack.bundle");
        bundle(&st, &out).unwrap();

        let target = w.target("dst");
        let root = target.join(".claude/worktrees");
        let wt = apply(&target, &out, &st, &root, "moved-feat").unwrap();
        assert_eq!(wt, root.join("moved-feat"));
        let read = |rel: &str| std::fs::read_to_string(wt.join(rel)).ok();
        assert_eq!(read("a.txt").as_deref(), Some("unstaged\n"));
        assert_eq!(read("f1.txt").as_deref(), Some("1"));
        assert_eq!(read("sub/new.txt").as_deref(), Some("untracked\n"));
        assert_eq!(read("gone.txt"), None);
        assert_eq!(
            read("secret.env"),
            None,
            "ignored files are not carried here"
        );
        assert_eq!(git(&wt, &["diff", "--cached", "--name-only"]), "");
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), st.head);
        assert_eq!(git(&wt, &["symbolic-ref", "--short", "HEAD"]), "feat");
        // Unstaged: the first column is blank (trimmed away on the first line).
        let status = git(&wt, &["status", "--porcelain"]);
        let mut lines: Vec<&str> = status.lines().map(str::trim).collect();
        lines.sort();
        assert_eq!(lines, ["?? sub/", "D gone.txt", "M a.txt"], "{status}");
        // The target's main checkout is untouched.
        // (The new worktree's folder shows as untracked `.claude/` unless the repo ignores it.)
        assert_eq!(
            git(&target, &["status", "--porcelain", "--", ":!.claude"]),
            ""
        );
        assert_eq!(git(&target, &["symbolic-ref", "--short", "HEAD"]), "main");
    }

    #[test]
    fn unpack_uses_new_branch_when_checked_out() {
        let w = World::new();
        let base = git(&w.src, &["rev-parse", "HEAD"]);
        let head = w.commit("f1.txt", "1", "unpushed on main");
        let st = capture(&w.src, &w.src, "mv-1", SID).unwrap();
        assert_eq!(st.wip, None);
        let out = w.root.join("pack.bundle");
        bundle(&st, &out).unwrap();

        let target = w.target("dst");
        write(&target, "local.txt", "owner's own change\n");
        let root = target.join(".claude/worktrees");
        let wt = apply(&target, &out, &st, &root, "one").unwrap();
        assert_eq!(
            git(&wt, &["symbolic-ref", "--short", "HEAD"]),
            "main-moved-1"
        );
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), head);
        assert_eq!(
            git(&wt, &["rev-parse", "--abbrev-ref", "main-moved-1@{u}"]),
            "origin/main"
        );
        assert_eq!(git(&target, &["rev-parse", "HEAD"]), base, "main unchanged");
        assert_eq!(
            git(&target, &["status", "--porcelain", "--", ":!.claude"]),
            "?? local.txt"
        );
        // A second move of the same branch takes the next number.
        let wt2 = apply(&target, &out, &st, &root, "two").unwrap();
        assert_eq!(
            git(&wt2, &["symbolic-ref", "--short", "HEAD"]),
            "main-moved-2"
        );
        assert!(
            apply(&target, &out, &st, &root, "two").is_err(),
            "folder taken"
        );
    }

    /// `feat` pushed on the source, the target's own `feat` at the pushed commit, then one more
    /// commit on the source: captured and bundled. (target, bundle, state, old tip, head)
    fn feat_behind_on_target(w: &World) -> (PathBuf, PathBuf, CodeState, String, String) {
        git(&w.src, &["checkout", "-q", "-b", "feat"]);
        w.commit("f1.txt", "1", "pushed");
        git(&w.src, &["push", "-q", "-u", "origin", "feat"]);
        let target = w.target("dst");
        git(&target, &["branch", "-q", "feat", "origin/feat"]);
        let old = git(&target, &["rev-parse", "feat"]);
        let head = w.commit("f2.txt", "2", "not pushed");
        let st = capture(&w.src, &w.src, "mv-1", SID).unwrap();
        let out = w.root.join("pack.bundle");
        bundle(&st, &out).unwrap();
        (target, out, st, old, head)
    }

    #[test]
    fn round_trip_keeps_the_branch_name() {
        let w = World::new();
        let (target, out, st, _old, head) = feat_behind_on_target(&w);
        let root = target.join(".claude/worktrees");
        // The target's own `feat` (left there by an earlier move away), behind and checked
        // out nowhere: fast-forwarded and used, keeping its upstream.
        let wt = apply(&target, &out, &st, &root, "one").unwrap();
        assert_eq!(git(&wt, &["symbolic-ref", "--short", "HEAD"]), "feat");
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), head);
        assert_eq!(git(&target, &["rev-parse", "feat"]), head);
        assert_eq!(
            git(
                &target,
                &[
                    "for-each-ref",
                    "--format=%(refname:short)",
                    "refs/heads/feat-moved-*"
                ]
            ),
            ""
        );
    }

    #[test]
    fn a_diverged_branch_still_gets_a_new_name() {
        let w = World::new();
        let (target, out, st, old, head) = feat_behind_on_target(&w);
        // The target's `feat` has a commit of its own: never moved.
        git(&target, &["checkout", "-q", "feat"]);
        write(&target, "mine.txt", "mine\n");
        git(&target, &["add", "-A"]);
        git(&target, &["commit", "-qm", "the target's own"]);
        let own = git(&target, &["rev-parse", "feat"]);
        assert_ne!(own, old);
        git(&target, &["checkout", "-q", "main"]);
        let root = target.join(".claude/worktrees");
        let wt = apply(&target, &out, &st, &root, "one").unwrap();
        assert_eq!(
            git(&wt, &["symbolic-ref", "--short", "HEAD"]),
            "feat-moved-1"
        );
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), head);
        assert_eq!(git(&target, &["rev-parse", "feat"]), own);
    }

    #[test]
    fn a_checked_out_branch_is_never_moved() {
        let w = World::new();
        let (target, out, st, old, head) = feat_behind_on_target(&w);
        // Behind, but checked out in a worktree of the target's: left where it is.
        git(&target, &["worktree", "add", "-q", "../dst-feat", "feat"]);
        let root = target.join(".claude/worktrees");
        let wt = apply(&target, &out, &st, &root, "one").unwrap();
        assert_eq!(
            git(&wt, &["symbolic-ref", "--short", "HEAD"]),
            "feat-moved-1"
        );
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), head);
        assert_eq!(git(&target, &["rev-parse", "feat"]), old);
    }

    #[test]
    fn unpack_uses_a_branch_at_head_and_keeps_a_detached_head_detached() {
        let w = World::new();
        let (target, out, st, _old, head) = feat_behind_on_target(&w);
        let root = target.join(".claude/worktrees");
        apply(&target, &out, &st, &root, "one").unwrap();
        // One already at HEAD and checked out nowhere is used as it is.
        git(&target, &["branch", "-q", "at-head", &head]);
        let mut at_head = st.clone();
        at_head.branch = Some("at-head".into());
        let wt = apply(&target, &out, &at_head, &root, "same").unwrap();
        assert_eq!(git(&wt, &["symbolic-ref", "--short", "HEAD"]), "at-head");

        git(&w.src, &["checkout", "-q", "--detach", "HEAD~1"]);
        write(&w.src, "a.txt", "detached wip\n");
        let st = capture(&w.src, &w.src, "mv-2", SID).unwrap();
        assert_eq!(st.branch, None);
        bundle(&st, &out).unwrap();
        let wt = apply(&target, &out, &st, &root, "two").unwrap();
        let detached = crate::fleet::git::git(&wt, &["symbolic-ref", "-q", "HEAD"]).unwrap();
        assert!(!detached.status.success(), "detached");
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), st.head);
        assert_eq!(
            std::fs::read_to_string(wt.join("a.txt")).unwrap(),
            "detached wip\n"
        );
    }

    #[test]
    fn refuses_mid_rebase() {
        // An identity, or git (on a machine whose name has no domain) won't start either.
        const ID: [&str; 4] = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        let w = World::new();
        assert_eq!(refuse_reason(&w.src), None);
        git(&w.src, &["checkout", "-q", "-b", "feat"]);
        w.commit("a.txt", "feat\n", "feat");
        git(&w.src, &["checkout", "-q", "main"]);
        w.commit("a.txt", "main\n", "main");
        git(&w.src, &["checkout", "-q", "feat"]);
        let out = crate::fleet::git::git(&w.src, &[ID[0], ID[1], ID[2], ID[3], "rebase", "main"])
            .unwrap();
        assert!(!out.status.success(), "conflict");
        let why = refuse_reason(&w.src).unwrap();
        assert!(why.contains("rebase"), "{why}");
        git(&w.src, &["rebase", "--abort"]);
        assert_eq!(refuse_reason(&w.src), None);
        let out =
            crate::fleet::git::git(&w.src, &[ID[0], ID[1], ID[2], ID[3], "merge", "main"]).unwrap();
        assert!(!out.status.success(), "conflict");
        assert!(refuse_reason(&w.src).unwrap().contains("merge"));
    }

    #[test]
    fn refuses_lfs_tracked_changes() {
        let w = World::new();
        write(
            &w.src,
            ".gitattributes",
            "*.bin filter=lfs diff=lfs merge=lfs -text\n",
        );
        w.commit(
            ".gitattributes",
            "*.bin filter=lfs diff=lfs merge=lfs -text\n",
            "lfs",
        );
        assert_eq!(refuse_reason(&w.src), None);
        write(&w.src, "big.bin", "data");
        let why = refuse_reason(&w.src).unwrap();
        assert!(why.contains("LFS"), "{why}");
    }

    #[test]
    fn refuses_an_unstaged_change_to_an_lfs_path_matched_by_a_folder_pattern() {
        let w = World::new();
        write(&w.src, ".gitattributes", "/assets/** filter=lfs\n");
        write(&w.src, "assets/x.bin", "one");
        git(&w.src, &["add", "-A"]);
        git(
            &w.src,
            &[
                "-c",
                "filter.lfs.clean=cat",
                "-c",
                "filter.lfs.smudge=cat",
                "commit",
                "-qm",
                "lfs",
            ],
        );
        git(&w.src, &["push", "-q", "origin", "main"]);
        assert_eq!(refuse_reason(&w.src), None);
        // The only change: its status entry is the first, ` M assets/x.bin`.
        write(&w.src, "assets/x.bin", "two");
        let why = refuse_reason(&w.src).unwrap();
        assert!(why.contains("LFS"), "{why}");
    }

    #[test]
    fn refuses_submodules_with_unpushed_commits() {
        let w = World::new();
        let lib = w.root.join("lib.git");
        std::fs::create_dir_all(&lib).unwrap();
        git(&lib, &["init", "-q", "--bare"]);
        let seed = w.root.join("seed");
        git(
            &w.root,
            &["clone", "-q", lib.to_str().unwrap(), seed.to_str().unwrap()],
        );
        write(&seed, "l.txt", "l");
        git(&seed, &["add", "-A"]);
        git(&seed, &["commit", "-qm", "lib"]);
        git(&seed, &["push", "-q", "origin", "HEAD:main"]);
        git(
            &w.src,
            &[
                "submodule",
                "add",
                "-q",
                "-b",
                "main",
                lib.to_str().unwrap(),
                "lib",
            ],
        );
        git(&w.src, &["commit", "-qm", "sub"]);
        assert_eq!(refuse_reason(&w.src), None);
        let sub = w.src.join("lib");
        write(&sub, "l.txt", "local");
        git(&sub, &["commit", "-qam", "local only"]);
        let why = refuse_reason(&w.src).unwrap();
        assert!(why.contains("submodule"), "{why}");
    }

    #[test]
    fn bundle_verify_failure_is_reported() {
        let w = World::new();
        git(&w.src, &["checkout", "-q", "-b", "feat"]);
        w.commit("f1.txt", "1", "pushed");
        git(&w.src, &["push", "-q", "-u", "origin", "feat"]);
        w.commit("f2.txt", "2", "not pushed");
        let st = capture(&w.src, &w.src, "mv-1", SID).unwrap();
        let out = w.root.join("pack.bundle");
        bundle(&st, &out).unwrap();
        // A repo without the prerequisite (`feat` as pushed).
        let lone = w.root.join("lone");
        std::fs::create_dir_all(&lone).unwrap();
        git(&lone, &["init", "-q"]);
        let err = apply(&lone, &out, &st, &lone.join(".claude/worktrees"), "x")
            .unwrap_err()
            .to_string();
        assert!(
            err.starts_with("the target can't use this bundle: "),
            "{err}"
        );
        assert!(!lone.join(".claude/worktrees/x").exists());
    }

    /// The session leaves `w.src` (its main checkout, on `main`, with a changed file and an
    /// untracked one) for a target where `main` is checked out, so it works on `main-moved-1`
    /// there: one commit and new uncommitted work. Returns (home, state coming back, bundle).
    fn left_and_coming_back(w: &World) -> (Home, CodeState, PathBuf) {
        write(&w.src, "a.txt", "left\n");
        write(&w.src, "notes/new.txt", "untracked\n");
        let st1 = capture(&w.src, &w.src, "mv-1", SID).unwrap();
        let b1 = w.root.join("one.bundle");
        bundle(&st1, &b1).unwrap();
        keep_source(&w.src, &st1, SID).unwrap();
        let (kept, index_tree) = home_snapshot(&w.src, SID, &[]).unwrap();
        let home = Home {
            top: w.src.clone(),
            branch: st1.branch.clone(),
            upstream: st1.upstream.clone(),
            head: st1.head.clone(),
            kept,
            index_tree: Some(index_tree),
            leave: Vec::new(),
        };
        let target = w.target("dst");
        let wt = apply(&target, &b1, &st1, &target.join(".claude/worktrees"), "m1").unwrap();
        assert_eq!(
            git(&wt, &["symbolic-ref", "--short", "HEAD"]),
            "main-moved-1"
        );
        // Work on the target: a commit, then uncommitted changes.
        write(&wt, "c.txt", "committed there\n");
        git(&wt, &["add", "c.txt"]);
        git(&wt, &["commit", "-qm", "there"]);
        write(&wt, "a.txt", "changed there\n");
        std::fs::remove_file(wt.join("notes/new.txt")).unwrap();
        write(&wt, "d.txt", "new there\n");
        let st2 = capture(&wt, &wt, "mv-2", SID).unwrap();
        let b2 = w.root.join("two.bundle");
        bundle(&st2, &b2).unwrap();
        (home, st2, b2)
    }

    #[test]
    fn an_untracked_secret_left_out_stays_home_and_in_no_commit() {
        let w = World::new();
        write(&w.src, "a.txt", "left\n");
        write(&w.src, "config/secrets.yml", "key: VALUE-S-FAKE\n");
        let leave = vec!["config/secrets.yml".to_owned()];
        let left = [PathBuf::from("config/secrets.yml")];
        let st1 = capture_leaving(&w.src, &w.src, "mv-1", SID, &left).unwrap();
        let b1 = w.root.join("one.bundle");
        bundle(&st1, &b1).unwrap();
        keep_source(&w.src, &st1, SID).unwrap();
        let (kept, index_tree) = home_snapshot(&w.src, SID, &leave).unwrap();
        let home = Home {
            top: w.src.clone(),
            branch: st1.branch.clone(),
            upstream: st1.upstream.clone(),
            head: st1.head.clone(),
            kept: kept.clone(),
            index_tree: Some(index_tree),
            leave,
        };
        let in_tree = |c: &str| git(&w.src, &["ls-tree", "-r", "--name-only", c]);
        assert!(!in_tree(&kept).contains("secrets.yml"));
        assert!(!in_tree(st1.wip.as_deref().unwrap()).contains("secrets.yml"));
        // Away and back: the session's work comes back without it.
        let target = w.target("dst");
        let wt = apply(&target, &b1, &st1, &target.join(".claude/worktrees"), "m1").unwrap();
        assert!(!wt.join("config/secrets.yml").exists());
        write(&wt, "a.txt", "changed there\n");
        let st2 = capture(&wt, &wt, "mv-2", SID).unwrap();
        let b2 = w.root.join("two.bundle");
        bundle(&st2, &b2).unwrap();
        // The secret left at home is not a change there, and the return leaves it.
        assert_eq!(home_misfit(&w.src, &home, &st2, SID).unwrap(), None);
        let a = apply_home(&w.src, &b2, &st2, &home, "back-1", &|| true)
            .unwrap()
            .unwrap();
        let read = |rel: &str| std::fs::read_to_string(w.src.join(rel)).ok();
        assert_eq!(read("a.txt").as_deref(), Some("changed there\n"));
        assert_eq!(
            read("config/secrets.yml").as_deref(),
            Some("key: VALUE-S-FAKE\n")
        );
        // An undo leaves it too.
        assert_eq!(undo_home(&w.src, Some("main"), &a), None);
        assert_eq!(
            read("config/secrets.yml").as_deref(),
            Some("key: VALUE-S-FAKE\n")
        );
        // In no commit anywhere in the repo.
        let all = git(&w.src, &["log", "--all", "--name-only", "--format="]);
        assert!(!all.contains("secrets.yml"), "{all}");
    }

    #[test]
    fn a_session_returns_to_its_unchanged_home_checkout() {
        let w = World::new();
        let (home, st2, b2) = left_and_coming_back(&w);
        assert_eq!(home_misfit(&w.src, &home, &st2, SID).unwrap(), None);
        // The check leaves no ref behind.
        assert_eq!(
            git(&w.src, &["for-each-ref", "refs/pooltime/home-check/"]),
            ""
        );
        let a = apply_home(&w.src, &b2, &st2, &home, "back-1", &|| true)
            .unwrap()
            .unwrap();
        let read = |rel: &str| std::fs::read_to_string(w.src.join(rel)).ok();
        assert_eq!(git(&w.src, &["symbolic-ref", "--short", "HEAD"]), "main");
        assert_eq!(
            git(&w.src, &["rev-parse", "HEAD"]),
            st2.head,
            "main fast-forwarded"
        );
        assert_eq!(read("c.txt").as_deref(), Some("committed there\n"));
        assert_eq!(read("a.txt").as_deref(), Some("changed there\n"));
        assert_eq!(read("d.txt").as_deref(), Some("new there\n"));
        assert_eq!(read("notes/new.txt"), None, "deleted there, deleted here");
        assert_eq!(
            git(&w.src, &["diff", "--cached", "--name-only"]),
            "",
            "all unstaged"
        );
        // Undone (an abort before the session starts): as it was left.
        assert_eq!(undo_home(&w.src, Some("main"), &a), None);
        assert_eq!(git(&w.src, &["rev-parse", "HEAD"]), home.head);
        assert_eq!(read("a.txt").as_deref(), Some("left\n"));
        assert_eq!(read("notes/new.txt").as_deref(), Some("untracked\n"));
        assert_eq!(read("d.txt"), None);
        assert_eq!(read("c.txt"), None);
        assert_eq!(git(&w.src, &["diff", "--cached", "--name-only"]), "");
    }

    #[test]
    fn a_changed_home_checkout_is_not_returned_to() {
        let w = World::new();
        let (home, st2, _b2) = left_and_coming_back(&w);
        // The owner edits a file after the session left.
        write(&w.src, "a.txt", "the owner's edit\n");
        assert!(home_misfit(&w.src, &home, &st2, SID).unwrap().is_some());
        write(&w.src, "a.txt", "left\n");
        assert_eq!(home_misfit(&w.src, &home, &st2, SID).unwrap(), None);
        // ... or adds an untracked file.
        write(&w.src, "owner.txt", "mine\n");
        assert!(home_misfit(&w.src, &home, &st2, SID).unwrap().is_some());
        std::fs::remove_file(w.src.join("owner.txt")).unwrap();
        // ... or commits.
        git(&w.src, &["commit", "-qam", "owner"]);
        assert!(home_misfit(&w.src, &home, &st2, SID).unwrap().is_some());
    }

    #[test]
    fn a_file_the_session_adds_that_is_ignored_at_home_is_never_overwritten() {
        let w = World::new();
        let (home, st2, b2) = left_and_coming_back(&w);
        // `d.txt` is new in the session's work; at home the owner has one, ignored there.
        write(&w.src, ".git/info/exclude", "d.txt\n");
        write(&w.src, "d.txt", "the owner's own\n");
        assert_eq!(
            home_misfit(&w.src, &home, &st2, SID).unwrap(),
            None,
            "ignored: unseen"
        );
        let got = apply_home(&w.src, &b2, &st2, &home, "back-2", &|| true).unwrap();
        assert_eq!(got, None);
        assert_eq!(
            std::fs::read_to_string(w.src.join("d.txt")).unwrap(),
            "the owner's own\n"
        );
        assert_eq!(
            git(&w.src, &["rev-parse", "HEAD"]),
            home.head,
            "nothing changed"
        );
        assert_eq!(
            std::fs::read_to_string(w.src.join("a.txt")).unwrap(),
            "left\n"
        );
    }

    #[test]
    fn a_staged_change_at_home_or_an_abort_keeps_the_session_away() {
        let w = World::new();
        let (home, st2, b2) = left_and_coming_back(&w);
        // The owner stages a version of a.txt, then puts the file back as it was left.
        write(&w.src, "a.txt", "staged by the owner\n");
        git(&w.src, &["add", "a.txt"]);
        write(&w.src, "a.txt", "left\n");
        assert!(home_misfit(&w.src, &home, &st2, SID).unwrap().is_some());
        git(&w.src, &["reset", "-q", "a.txt"]);
        assert_eq!(home_misfit(&w.src, &home, &st2, SID).unwrap(), None);
        // An abort that came first: nothing changes.
        assert_eq!(
            apply_home(&w.src, &b2, &st2, &home, "back-3", &|| false).unwrap(),
            None
        );
        assert_eq!(git(&w.src, &["rev-parse", "HEAD"]), home.head);
        assert_eq!(
            std::fs::read_to_string(w.src.join("a.txt")).unwrap(),
            "left\n"
        );
        // Undoing an apply that never ran changes nothing either.
        let planned = planned_home(&st2, &home);
        assert_eq!(undo_home(&w.src, Some("main"), &planned), None);
        assert_eq!(
            std::fs::read_to_string(w.src.join("a.txt")).unwrap(),
            "left\n"
        );
        assert_eq!(
            std::fs::read_to_string(w.src.join("notes/new.txt")).unwrap(),
            "untracked\n"
        );
    }

    #[test]
    fn a_staged_version_that_is_nowhere_else_keeps_the_session_away() {
        let w = World::new();
        let (mut home, st2, _b2) = left_and_coming_back(&w);
        // It was staged when the session left, and the file changed since.
        write(&w.src, "a.txt", "only staged\n");
        git(&w.src, &["add", "a.txt"]);
        write(&w.src, "a.txt", "left\n");
        home.index_tree = Some(git(&w.src, &["write-tree"]));
        let why = home_misfit(&w.src, &home, &st2, SID).unwrap();
        assert!(why.is_some_and(|w| w.contains("nowhere else")));
        // Staged as the file is, or not at all: nothing to lose. Touched since, too.
        git(&w.src, &["add", "a.txt"]);
        home.index_tree = Some(git(&w.src, &["write-tree"]));
        write(&w.src, "a.txt", "left\n");
        assert_eq!(home_misfit(&w.src, &home, &st2, SID).unwrap(), None);
    }

    #[test]
    fn a_file_only_announced_to_the_index_is_no_staged_version() {
        let w = World::new();
        write(&w.src, "new.txt", "all of it is on disk\n");
        assert!(!staged_only(&w.src).unwrap());
        git(&w.src, &["add", "-N", "new.txt"]);
        assert!(!staged_only(&w.src).unwrap());
        git(&w.src, &["add", "new.txt"]);
        write(&w.src, "new.txt", "changed\n");
        assert!(staged_only(&w.src).unwrap());
    }

    #[test]
    fn a_session_on_another_line_does_not_return_home() {
        let w = World::new();
        let (home, mut st2, _b2) = left_and_coming_back(&w);
        st2.branch = Some("other".into());
        st2.upstream = Some("origin/other".into());
        assert!(home_misfit(&w.src, &home, &st2, SID).unwrap().is_some());
        let mut gone = home.clone();
        gone.top = w.root.join("nowhere");
        let st3 = capture(&w.src, &w.src, "mv-9", SID).unwrap();
        assert!(home_misfit(&w.src, &gone, &st3, SID).unwrap().is_some());
    }

    #[test]
    fn a_main_checkout_ahead_of_the_session_is_never_merged_into() {
        let w = World::new();
        write(&w.src, "a.txt", "wip\n");
        let st = capture(&w.src, &w.src, "mv-1", SID).unwrap();
        let b = w.root.join("one.bundle");
        bundle(&st, &b).unwrap();
        // The target's main checkout has the session's commit and one more.
        let target = w.target("dst");
        write(&target, "later.txt", "newer\n");
        git(&target, &["add", "later.txt"]);
        git(&target, &["commit", "-qm", "newer"]);
        let head = git(&target, &["rev-parse", "HEAD"]);
        let as_is = Home {
            top: target.clone(),
            branch: Some("main".into()),
            upstream: Some("origin/main".into()),
            head: head.clone(),
            kept: head.clone(),
            index_tree: None,
            leave: Vec::new(),
        };
        assert_eq!(
            home_misfit(&target, &as_is, &st, SID).unwrap().as_deref(),
            Some("the session's branch went another way")
        );
        assert_eq!(
            apply_home(&target, &b, &st, &as_is, "in-1", &|| true).unwrap(),
            None
        );
        assert_eq!(git(&target, &["rev-parse", "HEAD"]), head);
        assert_eq!(git(&target, &["status", "--porcelain"]), "");
        assert_eq!(main_aside(&target, &head, &st), MainAside::Ahead);
        // At the session's commit with changes of its own: busy, not ahead.
        assert_eq!(main_aside(&target, &st.head, &st), MainAside::Busy);
    }

    #[test]
    fn a_worktree_beside_the_main_checkout_is_named_after_the_branch() {
        let w = World::new();
        let root = w.root.join("wts");
        let named = |b: &str| aside_folder(&w.src, &root, b);
        assert_eq!(folder_name("main").as_deref(), Some("main"));
        assert_eq!(folder_name("feat/x.y").as_deref(), Some("feat-x-y"));
        assert_eq!(folder_name("/x"), None);
        // Its own folder free: that, the branch as the move picks it.
        assert_eq!(named("main"), Some(("main".into(), None)));
        std::fs::create_dir_all(root.join("main")).unwrap();
        // Taken: folder and branch alike `<b>-moved-<n>`, the branch made new.
        assert_eq!(
            named("main"),
            Some(("main-moved-1".into(), Some("main-moved-1".into())))
        );
        // A taken branch or folder moves both names on together.
        git(&w.src, &["branch", "main-moved-1"]);
        std::fs::create_dir_all(root.join("main-moved-2")).unwrap();
        assert_eq!(
            named("main"),
            Some(("main-moved-3".into(), Some("main-moved-3".into())))
        );
        std::fs::create_dir_all(root.join("feat-x")).unwrap();
        assert_eq!(
            named("feat/x"),
            Some(("feat-x-moved-1".into(), Some("feat/x-moved-1".into())))
        );
    }

    #[test]
    fn a_claimed_empty_folder_takes_the_worktree_on_the_branch_it_was_given() {
        let w = World::new();
        write(&w.src, "a.txt", "wip\n");
        let st = capture(&w.src, &w.src, "mv-1", SID).unwrap();
        let b = w.root.join("one.bundle");
        bundle(&st, &b).unwrap();
        let target = w.target("dst");
        let root = target.join(".claude/worktrees");
        std::fs::create_dir_all(root.join("main-moved-1")).unwrap();
        let wt = apply_with(
            &target,
            &b,
            &st,
            &root,
            "main-moved-1",
            "move-1",
            Some("main-moved-1"),
        )
        .unwrap();
        assert_eq!(
            git(&wt, &["symbolic-ref", "--short", "HEAD"]),
            "main-moved-1"
        );
        assert_eq!(upstream_of(&wt).as_deref(), Some("origin/main"));
        assert_eq!(std::fs::read_to_string(wt.join("a.txt")).unwrap(), "wip\n");
        // The bundle's refs under the move's id, not the folder's name.
        assert_ne!(
            git(&target, &["for-each-ref", "refs/pooltime/incoming/move-1/"]),
            ""
        );
        assert_eq!(
            git(
                &target,
                &["for-each-ref", "refs/pooltime/incoming/main-moved-1/"]
            ),
            ""
        );
        // A folder with something in it, or a branch that exists, is never taken.
        std::fs::create_dir_all(root.join("full")).unwrap();
        write(&root, "full/x", "x\n");
        assert!(apply_with(&target, &b, &st, &root, "full", "move-2", None).is_err());
        std::fs::create_dir_all(root.join("other")).unwrap();
        assert!(apply_with(
            &target,
            &b,
            &st,
            &root,
            "other",
            "move-3",
            Some("main-moved-1")
        )
        .is_err());
        assert_eq!(
            git(&wt, &["symbolic-ref", "--short", "HEAD"]),
            "main-moved-1",
            "the first is untouched"
        );
    }

    #[test]
    fn keep_source_renames_the_moving_ref() {
        let w = World::new();
        write(&w.src, "a.txt", "wip\n");
        let st = capture(&w.src, &w.src, "mv-1", SID).unwrap();
        let kept = keep_source(&w.src, &st, SID).unwrap();
        assert!(
            kept.starts_with(&format!("refs/pooltime/moved/{SID}/")),
            "{kept}"
        );
        assert_eq!(git(&w.src, &["rev-parse", &kept]), st.wip.clone().unwrap());
        let left = git(&w.src, &["for-each-ref", "refs/pooltime/moving/"]);
        assert_eq!(left, "");
        // With no WIP commit the moved ref keeps HEAD.
        std::fs::write(w.src.join("a.txt"), "a\n").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let st = capture(&w.src, &w.src, "mv-2", SID).unwrap();
        let kept = keep_source(&w.src, &st, SID).unwrap();
        assert_eq!(git(&w.src, &["rev-parse", &kept]), st.head);
    }
}
