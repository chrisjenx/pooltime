//! Merged pull requests of a branch, from `gh`: a squash merge leaves no ancestry for git to
//! find, so a worktree counts as merged when a merged pull request's head commit is exactly its
//! HEAD (the SHA, not the branch name: a name may be reused for new work). `gh` failing (signed
//! out, offline, rate limited) only means "no extra merged signal": git ancestry still decides,
//! which keeps more.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::fleet::claude::gh_rest;

/// One merged pull request of a branch.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct MergedPr {
    pub number: u64,
    #[serde(rename = "headRefOid")]
    pub head_oid: String,
}

/// Looks up the merged pull requests whose head branch is `branch`, in the repo at `repo`.
/// `None` when it can't tell.
pub trait PrLookup: Send + Sync {
    /// An answer from before may be given again, but not for good where it has none of `head`.
    fn merged(&self, repo: &Path, branch: &str, head: &str) -> Option<Vec<MergedPr>>;

    /// When it last asked about `branch`; `None`: never.
    fn last_asked(&self, _repo: &Path, _branch: &str) -> Option<Instant> {
        None
    }
}

/// No lookups: only git ancestry decides.
pub struct NoPrs;

impl PrLookup for NoPrs {
    fn merged(&self, _: &Path, _: &str, _: &str) -> Option<Vec<MergedPr>> {
        None
    }
}

/// The merged pull request (highest number) whose head is exactly `head`.
pub fn merged_at_head(prs: &[MergedPr], head: &str) -> Option<u64> {
    prs.iter()
        .filter(|p| !head.is_empty() && p.head_oid == head)
        .map(|p| p.number)
        .max()
}

/// How long `gh` may take.
const GH_TIMEOUT: Duration = Duration::from_secs(30);
/// How long an answer without a merge of the commit asked about is reused (one with it is final).
const CACHE_FOR: Duration = Duration::from_secs(10 * 60);
/// New `gh` calls one pass makes at most; the rest wait for a later pass.
pub const MAX_CALLS_PER_PASS: usize = 20;

/// Answers by (repo, branch).
type Cache = HashMap<(PathBuf, String), Asked>;

struct Asked {
    at: Instant,
    answer: Option<Vec<MergedPr>>,
    /// From before what an event said since.
    old: bool,
}

/// The project on GitHub of a checkout with no remote but `origin`, unless `gh repo set-default` named
/// another.
fn only_remote(repo: &Path) -> Option<String> {
    let chosen = ["config", "--get-regexp", r"^remote\..*\.gh-resolved$"];
    if crate::fleet::git::git_out(repo, &chosen).is_some_and(|o| !o.trim().is_empty()) {
        return None;
    }
    let remotes = crate::fleet::git::git_out(repo, &["remote"])?;
    (remotes.trim() == "origin").then(|| crate::fleet::claude::prs::origin_repo(repo.to_str()?))?
}

/// The merged pull requests of a branch, asked with `gh`, answers cached.
pub struct Gh {
    program: PathBuf,
    cache: Mutex<Cache>,
    calls: Mutex<usize>,
}

impl Gh {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Gh {
            program: program.into(),
            cache: Mutex::default(),
            calls: Mutex::new(0),
        }
    }

    /// [`Gh::new_pass`] for what sessions' events say, a merge among them: an answer from before it
    /// without that merge doesn't count any more.
    pub fn new_events(&self) {
        self.new_pass();
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.values_mut().for_each(|a| a.old = true);
    }

    /// Allow [`MAX_CALLS_PER_PASS`] new calls again.
    pub fn new_pass(&self) {
        *self.calls.lock().unwrap_or_else(|e| e.into_inner()) = 0;
    }

    fn run(&self, repo: &Path, branch: &str) -> Option<Vec<MergedPr>> {
        match only_remote(repo) {
            Some(project) => self.read(&project, branch),
            None => self.list(repo, branch),
        }
    }

    /// By a read that is free while nothing changed.
    fn read(&self, project: &str, branch: &str) -> Option<Vec<MergedPr>> {
        let closed = gh_rest::of_branch(&self.program, project, branch, "closed", 30, None).ok()?;
        let one = |p: &serde_json::Value| {
            Some(MergedPr {
                number: p["number"].as_u64()?,
                head_oid: p["head"].as_str()?.to_owned(),
            })
        };
        let merged = closed.as_array()?.iter().filter(|p| p["state"] == "merged");
        Some(merged.filter_map(one).collect())
    }

    /// By `gh pr list`, which finds out whose project a fork's pull requests go to.
    fn list(&self, repo: &Path, branch: &str) -> Option<Vec<MergedPr>> {
        let mut child = std::process::Command::new(&self.program)
            .current_dir(repo)
            .args([
                "pr",
                "list",
                "--head",
                branch,
                "--state",
                "merged",
                "--json",
                "number,headRefOid",
                "--limit",
                "30",
            ])
            .env("GH_PROMPT_DISABLED", "1")
            .env("NO_COLOR", "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        let mut stdout = child.stdout.take()?;
        let reader = std::thread::spawn(move || {
            let mut out = String::new();
            std::io::Read::read_to_string(&mut stdout, &mut out).map(|_| out)
        });
        let deadline = Instant::now() + GH_TIMEOUT;
        let ok = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.success(),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break false;
                }
            }
        };
        let out = reader.join().ok()?.ok()?;
        if !ok {
            return None;
        }
        serde_json::from_str(&out).ok()
    }
}

impl PrLookup for Gh {
    fn merged(&self, repo: &Path, branch: &str, head: &str) -> Option<Vec<MergedPr>> {
        let key = (repo.to_path_buf(), branch.to_owned());
        {
            let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(a) = cache.get(&key) {
                let found = a.answer.as_ref().and_then(|v| merged_at_head(v, head));
                if found.is_some() || (!a.old && a.at.elapsed() < CACHE_FOR) {
                    return a.answer.clone();
                }
            }
        }
        {
            let mut calls = self.calls.lock().unwrap_or_else(|e| e.into_inner());
            if *calls >= MAX_CALLS_PER_PASS {
                return None;
            }
            *calls += 1;
        }
        let v = self.run(repo, branch);
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).insert(
            key,
            Asked {
                at: Instant::now(),
                answer: v.clone(),
                old: false,
            },
        );
        v
    }

    fn last_asked(&self, repo: &Path, branch: &str) -> Option<Instant> {
        let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .get(&(repo.to_path_buf(), branch.to_owned()))
            .map(|a| a.at)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn only_an_exact_head_counts() {
        let prs = vec![
            MergedPr {
                number: 7,
                head_oid: "aaa".into(),
            },
            MergedPr {
                number: 12,
                head_oid: "bbb".into(),
            },
        ];
        assert_eq!(merged_at_head(&prs, "bbb"), Some(12));
        assert_eq!(merged_at_head(&prs, "ccc"), None, "a reused branch name");
        assert_eq!(merged_at_head(&prs, ""), None);
    }

    /// A fake `gh` script in `dir` that prints `answer` and exits 0 (or 1), logging its
    /// arguments to `dir/calls`.
    pub(crate) fn fake_gh(dir: &Path, answer: &str, ok: bool) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join("gh");
        let calls = dir.join("calls");
        std::fs::write(
            &p,
            format!(
                "#!/bin/sh\necho \"$@\" >> '{}'\nprintf '%s' '{answer}'\nexit {}\n",
                calls.display(),
                if ok { 0 } else { 1 }
            ),
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[test]
    fn gh_answers_are_parsed_cached_and_failures_are_unknown() {
        let tmp = tempfile::tempdir().unwrap();
        let gh = Gh::new(fake_gh(
            tmp.path(),
            r#"[{"number":12,"headRefOid":"bbb","mergedAt":"2026-12-01T00:00:00Z"}]"#,
            true,
        ));
        let got = gh.merged(tmp.path(), "feat/x", "bbb").unwrap();
        assert_eq!(got[0].number, 12);
        gh.merged(tmp.path(), "feat/x", "bbb").unwrap();
        let calls = std::fs::read_to_string(tmp.path().join("calls")).unwrap();
        assert_eq!(calls.lines().count(), 1, "a merge is cached");
        assert!(calls.contains("pr list --head feat/x --state merged --json number,headRefOid"));

        let bad = tempfile::tempdir().unwrap();
        let gh = Gh::new(fake_gh(bad.path(), "signed out", false));
        assert_eq!(gh.merged(bad.path(), "feat/x", "bbb"), None);
        let gh = Gh::new(bad.path().join("no-such-gh"));
        assert_eq!(gh.merged(bad.path(), "feat/x", "bbb"), None);
    }

    /// A branch whose first pull request was merged has another one: that one's merge is seen too.
    #[test]
    fn a_merge_of_another_head_is_not_final() {
        let tmp = tempfile::tempdir().unwrap();
        let pr = |n: u64, head: &str| format!(r#"{{"number":{n},"headRefOid":"{head}"}}"#);
        let gh = Gh::new(fake_gh(tmp.path(), &format!("[{}]", pr(1, "aaa")), true));
        let merged = |head: &str| merged_at_head(&gh.merged(tmp.path(), "b", head).unwrap(), head);
        assert_eq!((merged("aaa"), merged("bbb")), (Some(1), None));
        fake_gh(
            tmp.path(),
            &format!("[{},{}]", pr(1, "aaa"), pr(2, "bbb")),
            true,
        );
        assert_eq!(merged("bbb"), None, "asked a moment ago");
        // The event that says so comes once.
        gh.new_events();
        assert_eq!((merged("aaa"), merged("bbb")), (Some(1), Some(2)));
        let calls = std::fs::read_to_string(tmp.path().join("calls")).unwrap();
        assert_eq!(calls.lines().count(), 2, "{calls}");
    }

    #[test]
    fn a_checkout_with_only_an_origin_is_read_for_free() {
        use crate::fleet::claude::gh_rest::tests::gh_with_tags;
        let tmp = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| crate::fleet::git::git_out(tmp.path(), args).unwrap();
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "git@github.com:Acme/App.git"]);
        let row = |n: u64, at: &str| {
            format!(r#"{{"number":{n},"state":"closed","merged_at":{at},"head":{{"sha":"c{n}"}}}}"#)
        };
        let list = format!(
            "[{},{}]",
            row(8, "null"),
            row(7, r#""2026-12-01T00:00:00Z""#)
        );
        let gh = Gh::new(gh_with_tags(tmp.path(), &list));
        let merged = MergedPr {
            number: 7,
            head_oid: "c7".into(),
        };
        assert_eq!(gh.run(tmp.path(), "feat/x"), Some(vec![merged.clone()]));
        assert_eq!(gh.run(tmp.path(), "feat/x"), Some(vec![merged]));
        let calls = std::fs::read_to_string(tmp.path().join("calls")).unwrap();
        let calls: Vec<_> = calls.lines().collect();
        assert_eq!(
            calls[1],
            "api -i repos/acme/app/pulls?head=Now%3Afeat/x&state=closed&per_page=30"
        );
        assert!(calls[2].contains("If-None-Match"), "{}", calls[2]);
        git(&["config", "remote.origin.gh-resolved", "other/app"]);
        assert_eq!(only_remote(tmp.path()), None, "another was chosen");
        git(&["config", "--unset", "remote.origin.gh-resolved"]);
        assert_eq!(only_remote(tmp.path()).as_deref(), Some("acme/app"));
        // A fork's pull requests are in the other project.
        git(&["remote", "add", "upstream", "git@github.com:other/app.git"]);
        assert_eq!(only_remote(tmp.path()), None);
    }

    #[test]
    fn a_pass_makes_a_bounded_number_of_calls() {
        let tmp = tempfile::tempdir().unwrap();
        let gh = Gh::new(fake_gh(tmp.path(), "[]", true));
        for i in 0..MAX_CALLS_PER_PASS + 3 {
            gh.merged(tmp.path(), &format!("b{i}"), "a");
        }
        // Those left out go first the next time.
        assert!(gh.last_asked(tmp.path(), "b0").is_some());
        let left_out = format!("b{MAX_CALLS_PER_PASS}");
        assert_eq!(gh.last_asked(tmp.path(), &left_out), None);
        let count = || {
            std::fs::read_to_string(tmp.path().join("calls"))
                .unwrap()
                .lines()
                .count()
        };
        assert_eq!(count(), MAX_CALLS_PER_PASS);
        gh.new_pass();
        gh.merged(tmp.path(), "another", "a");
        assert_eq!(count(), MAX_CALLS_PER_PASS + 1);
    }
}
