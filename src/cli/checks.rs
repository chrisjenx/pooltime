//! `pooltime checks`: wait for the checks of a pull request, or of a branch or commit, without using up
//! GitHub's hourly limits. It looks with reads that are free while nothing changed
//! ([`crate::fleet::claude::gh_rest`]) and needs no event subscription, of which an account has 100.
//! What a pull request's checks came to is `gh pr checks`'s answer, asked for once something failed or
//! all are done.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use clap::Args;
use serde_json::{json, Value};

use crate::fleet::claude::gh_rest;
use crate::fleet::claude::pr_status::{run_gh_to_end, NOT_SEEN, NOT_SIGNED_IN, NO_GH};
use crate::fleet::proto::valid_github_project;

/// Between two looks.
const EVERY: Duration = Duration::from_secs(30);
/// After a look that GitHub didn't answer.
const AFTER_A_FAILURE: Duration = Duration::from_secs(120);
/// So many such looks in a row end the wait.
const MOST_FAILURES: u32 = 10;
/// The same where GitHub says there is no such thing: what was just pushed may take a moment.
const MOST_UNKNOWN: u32 = 4;
/// Before `gh pr checks` is asked again about the same checks.
const ASK_AGAIN: Duration = Duration::from_secs(10 * 60);
/// How long checks may take to show up.
const TO_START: Duration = Duration::from_secs(10 * 60);
/// Pages of 100 checks read at most.
const MOST_PAGES: u64 = 5;

/// None failed.
const PASSED: i32 = 0;
const FAILED: i32 = 1;
/// As `gh pr checks` says it.
const PENDING: i32 = 8;

/// `pooltime checks`.
#[derive(Debug, Args)]
pub struct ChecksArgs {
    /// A pull request's address, or OWNER/REPO@REF for a branch, tag or commit (main after a merge).
    #[arg(value_name = "PR_URL|OWNER/REPO@REF")]
    pub what: String,
    /// Stop waiting after so many minutes (exit code 8).
    #[arg(long, value_name = "MINUTES", default_value_t = 300)]
    pub timeout: u64,
}

/// Whose checks.
#[derive(Clone, Debug, PartialEq)]
enum What {
    Pull { repo: String, number: u64 },
    Ref { repo: String, name: String },
}

impl What {
    fn parse(text: &str) -> Option<What> {
        if let Some((repo, number)) = crate::fleet::claude::pulls::item(text) {
            let pull = text.contains("/pull/");
            return pull.then_some(What::Pull { repo, number });
        }
        let (repo, name) = text.split_once('@')?;
        let plain = |c: char| c.is_ascii_alphanumeric() || "._+/-".contains(c);
        let fine = !name.is_empty() && !name.contains("..") && name.chars().all(plain);
        (fine && valid_github_project(repo)).then(|| What::Ref {
            repo: repo.into(),
            name: name.into(),
        })
    }
}

/// One check of a commit.
#[derive(Clone, Debug, PartialEq)]
struct Check {
    name: String,
    /// `pass`, `fail`, `skipping`, `cancel` or `pending`, as `gh pr checks` has them.
    bucket: &'static str,
    link: String,
}

/// What one look found.
#[derive(Clone, Debug, PartialEq)]
enum Look {
    /// The pull request was merged or closed.
    Over(String),
    /// Of this commit, or what the branch has now.
    Checks(String, Vec<Check>),
}

fn bucket(status: &str, conclusion: &str) -> &'static str {
    match (status, conclusion) {
        ("completed", "success") => "pass",
        ("completed", "skipped" | "neutral") => "skipping",
        ("completed", "cancelled" | "stale") => "cancel",
        ("completed", _) => "fail",
        _ => "pending",
    }
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

/// The checks of `commit` in `repo`: of GitHub Actions and other apps, and the older commit statuses.
fn checks(gh: &Path, repo: &str, commit: &str) -> Result<Vec<Check>, String> {
    let mut all = Vec::new();
    for page in 1..=MOST_PAGES {
        let path = format!("repos/{repo}/commits/{commit}/check-runs?per_page=100&page={page}");
        let got = gh_rest::get(gh, &path, None, |v| {
            let runs = v["check_runs"].as_array().into_iter().flatten();
            let one = |r: &Value| json!([r["name"], r["status"], r["conclusion"], r["html_url"]]);
            json!({"total": v["total_count"], "runs": runs.map(one).collect::<Vec<_>>()})
        })?;
        for r in got["runs"].as_array().into_iter().flatten() {
            all.push(Check {
                name: text(&r[0]),
                bucket: bucket(&text(&r[1]), &text(&r[2])),
                link: text(&r[3]),
            });
        }
        if got["total"].as_u64().unwrap_or_default() <= page * 100 {
            break;
        }
    }
    let path = format!("repos/{repo}/commits/{commit}/status?per_page=100");
    let got = gh_rest::get(gh, &path, None, |v| {
        let of = v["statuses"].as_array().into_iter().flatten();
        let one = |s: &Value| json!([s["context"], s["state"], s["target_url"]]);
        of.map(one).collect()
    })?;
    for s in got.as_array().into_iter().flatten() {
        let bucket = match s[1].as_str() {
            Some("success") => "pass",
            Some("pending") => "pending",
            _ => "fail",
        };
        all.push(Check {
            name: text(&s[0]),
            bucket,
            link: text(&s[2]),
        });
    }
    Ok(all)
}

fn look(gh: &Path, what: &What) -> Result<Look, String> {
    let (repo, commit) = match what {
        What::Ref { repo, name } => (repo, name.clone()),
        What::Pull { repo, number } => {
            let pr = gh_rest::state(gh, repo, *number, None)?;
            match pr["state"].as_str() {
                Some("open" | "draft") => (repo, gh_rest::head(gh, repo, *number, None)?),
                state => return Ok(Look::Over(state.unwrap_or("gone").into())),
            }
        }
    };
    checks(gh, repo, &commit).map(|all| Look::Checks(commit, all))
}

fn table(checks: &[Check]) -> String {
    let mut rows: Vec<String> = (checks.iter())
        .map(|c| format!("{}\t{}\t{}", c.name, c.bucket, c.link))
        .collect();
    rows.sort();
    rows.join("\n")
}

/// What `gh pr checks` says of it, with its exit code: it knows which runs a later one took the place
/// of. `None`: GitHub didn't answer it.
fn said_by_gh(gh: &Path, what: &What) -> Option<(String, i32)> {
    let What::Pull { repo, number } = what else {
        return None;
    };
    let url = format!("https://github.com/{repo}/pull/{number}");
    let (code, out, _) = run_gh_to_end(gh, &["pr", "checks", &url], None).ok()?;
    let said = out.trim_end().to_owned();
    // Without a table it is an error, which has the same exit code as a check that failed.
    (!said.is_empty()).then_some((said, code?))
}

/// The wait's end: what to print, and the exit code.
type End = (String, i32);

struct Waiter {
    gh: PathBuf,
    what: What,
    timeout: Duration,
    /// Sleeps; in tests it only counts.
    sleep: fn(Duration),
}

impl Waiter {
    fn run(&self) -> End {
        // The time slept, not the clock: a laptop that was asleep hasn't waited.
        let mut waited = Duration::ZERO;
        let pull = matches!(self.what, What::Pull { .. });
        let mut failures = 0;
        let mut before: Option<Vec<Check>> = None;
        // What `gh pr checks` didn't take for the end, and when it said so.
        let mut not_yet: Option<(Vec<Check>, Duration)> = None;
        // The commit without checks, and since when.
        let mut none_yet: Option<(String, Duration)> = None;
        loop {
            let began = Instant::now();
            let mut pause = EVERY;
            // Why this look failed, if it did.
            let trouble;
            match look(&self.gh, &self.what) {
                Err(why) => {
                    failures += 1;
                    let most = match why.as_str() {
                        NOT_SIGNED_IN | NO_GH => 1,
                        NOT_SEEN | gh_rest::NO_COMMIT => MOST_UNKNOWN,
                        _ => {
                            pause = AFTER_A_FAILURE;
                            MOST_FAILURES
                        }
                    };
                    if failures >= most {
                        return (format!("The checks can't be read: {why}"), FAILED);
                    }
                    trouble = Some(why);
                }
                Ok(Look::Over(state)) => {
                    let code = if state == "merged" { PASSED } else { FAILED };
                    return (format!("The pull request is {state}."), code);
                }
                Ok(Look::Checks(commit, now)) => {
                    failures = 0;
                    trouble = None;
                    let any = |b: &str| now.iter().any(|c| c.bucket == b);
                    // Done on two looks in a row: one workflow may start another.
                    let done = !now.is_empty() && !any("pending") && before.as_ref() == Some(&now);
                    let told = (not_yet.as_ref())
                        .is_some_and(|(of, at)| *of == now && waited < *at + ASK_AGAIN);
                    if (any("fail") || done) && !told {
                        match said_by_gh(&self.gh, &self.what) {
                            Some((_, PENDING)) => not_yet = Some((now.clone(), waited)),
                            Some(end) => return end,
                            // It may know of a later run in place of the failed one.
                            None if pull && any("pending") => not_yet = Some((now.clone(), waited)),
                            None => {
                                let code = if any("fail") { FAILED } else { PASSED };
                                return (table(&now), code);
                            }
                        }
                    }
                    none_yet = match none_yet {
                        _ if !now.is_empty() => None,
                        Some((of, since)) if of == commit => {
                            if waited >= since + TO_START {
                                let why = "No checks have started. A merge conflict?";
                                return (why.into(), FAILED);
                            }
                            Some((of, since))
                        }
                        _ => Some((commit, waited)),
                    };
                    before = Some(now);
                }
            }
            if waited >= self.timeout {
                let mut so_far = before.map(|b| table(&b)).unwrap_or_default();
                if let Some(why) = trouble {
                    so_far.push_str(&format!("\nThe last look failed: {why}"));
                }
                return (so_far, PENDING);
            }
            waited += pause + began.elapsed();
            (self.sleep)(pause);
        }
    }
}

pub fn run(args: ChecksArgs) -> anyhow::Result<i32> {
    let Some(what) = What::parse(&args.what) else {
        anyhow::bail!(
            "`{}` is neither a pull request's address nor OWNER/REPO@REF",
            args.what
        );
    };
    let waiter = Waiter {
        gh: "gh".into(),
        what,
        timeout: Duration::from_secs(args.timeout.saturating_mul(60)),
        sleep: std::thread::sleep,
    };
    let (said, code) = waiter.run();
    println!("{said}");
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::claude::pr_status::tests::{calls, fake_gh};

    thread_local! {
        static SLEPT: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
    }

    fn slept() -> u64 {
        SLEPT.with(|s| s.get().as_secs())
    }

    const PR: &str = "https://github.com/acme/app/pull/7";

    fn pull(state: &str) -> String {
        format!(
            r#"{{"number":7,"html_url":"{PR}","title":"T","state":"{state}","draft":false,"pull_request":{{"merged_at":null}}}}"#
        )
    }

    fn runs(of: &[(&str, &str, &str)]) -> String {
        let one = |(name, status, end): &(&str, &str, &str)| {
            format!(
                r#"{{"name":"{name}","status":"{status}","conclusion":"{end}","html_url":"https://x/{name}"}}"#
            )
        };
        let all: Vec<_> = of.iter().map(one).collect();
        format!(
            r#"{{"total_count":{},"check_runs":[{}]}}"#,
            all.len(),
            all.join(",")
        )
    }

    /// Waits for `what` with a `gh` that gives the nth of `looks` at the nth look at the checks (then
    /// the last of them), and prints `said` with exit code `code` for `gh pr checks`.
    fn wait(
        what: &str,
        state: &str,
        looks: &[String],
        said: &str,
        code: i32,
    ) -> (End, Vec<String>) {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::write(d.join("pull"), pull(state)).unwrap();
        for (i, l) in looks.iter().enumerate() {
            std::fs::write(d.join(format!("runs{i}")), l).unwrap();
        }
        let body = format!(
            r#"cd '{}'
ok() {{ printf 'HTTP/2.0 200 OK\r\n\r\n'; cat "$1"; }}
case "$*" in
  'pr checks '*) printf '{said}'; exit {code};;
  *check-runs*) n=$(cat n 2>/dev/null || echo 0); echo $((n+1)) > n
    [ $n -lt {most} ] || n={most}; ok runs$n;;
  *status*) printf 'HTTP/2.0 200 OK\r\n\r\n{{"statuses":[]}}';;
  */git/ref/pull/7/head) printf 'HTTP/2.0 200 OK\r\n\r\n{{"object":{{"sha":"c0"}}}}';;
  *issues/7) ok pull;;
esac"#,
            d.display(),
            most = looks.len().saturating_sub(1),
        );
        let waiter = Waiter {
            gh: fake_gh(d, &body),
            what: What::parse(what).unwrap(),
            timeout: Duration::from_secs(3600),
            sleep: |d| SLEPT.with(|s| s.set(s.get() + d)),
        };
        SLEPT.with(|s| s.set(Duration::ZERO));
        (waiter.run(), calls(d))
    }

    fn asked_gh(calls: &[String]) -> usize {
        calls.iter().filter(|c| c.starts_with("pr checks")).count()
    }

    #[test]
    fn it_waits_until_all_are_done_and_asks_the_dear_question_once() {
        let looks = [
            runs(&[]),
            runs(&[("a", "queued", ""), ("b", "in_progress", "")]),
            runs(&[("a", "completed", "success"), ("b", "in_progress", "")]),
            runs(&[("a", "completed", "success"), ("b", "completed", "skipped")]),
        ];
        let ((said, code), calls) = wait(PR, "open", &looks, "a\\tpass", 0);
        assert_eq!((said.as_str(), code), ("a\tpass", PASSED));
        assert_eq!(asked_gh(&calls), 1, "{calls:?}");
        let looked = calls.iter().filter(|c| c.contains("check-runs")).count();
        assert_eq!(looked, 5, "done on two looks in a row");
    }

    #[test]
    fn a_failure_ends_it_at_once() {
        let looks = [runs(&[("a", "completed", "failure"), ("b", "queued", "")])];
        let ((said, code), _) = wait(PR, "open", &looks, "a\\tfail", 1);
        assert_eq!((said.as_str(), code), ("a\tfail", FAILED));
        // `gh pr checks` refused (its limit is used up): by what was read, once all are done.
        let looks = [
            looks[0].clone(),
            runs(&[("a", "completed", "failure"), ("b", "completed", "success")]),
        ];
        let ((said, code), _) = wait(PR, "open", &looks, "", 1);
        assert_eq!(code, FAILED);
        assert_eq!(said, "a\tfail\thttps://x/a\nb\tpass\thttps://x/b");
    }

    #[test]
    fn what_was_run_again_is_no_failure() {
        let looks = [
            runs(&[("a", "completed", "failure"), ("a", "queued", "")]),
            runs(&[("a", "completed", "failure"), ("a", "in_progress", "")]),
        ];
        let ((_, code), calls) = wait(PR, "open", &looks, "a\\tpending", PENDING);
        assert_eq!(code, PENDING, "the time is up");
        assert!((3300..=3600).contains(&slept()), "{} s", slept());
        // Not at each of the 120 looks of an hour.
        assert!((2..=8).contains(&asked_gh(&calls)), "{}", asked_gh(&calls));
    }

    #[test]
    fn a_commit_or_branch_has_no_pull_request_to_ask_about() {
        let looks = [runs(&[("a", "completed", "success")])];
        let ((said, code), calls) = wait("acme/app@main", "", &looks, "", 1);
        assert_eq!((said.as_str(), code), ("a\tpass\thttps://x/a", PASSED));
        assert_eq!(asked_gh(&calls), 0);
        assert!(calls[0].contains("repos/acme/app/commits/main/check-runs"));
        // One that failed ends it, whatever still waits.
        let looks = [runs(&[("a", "completed", "failure"), ("b", "queued", "")])];
        let ((_, code), _) = wait("acme/app@main", "", &looks, "", 1);
        assert_eq!((code, slept()), (FAILED, 0));
    }

    #[test]
    fn it_ends_when_there_is_nothing_to_wait_for() {
        let ((said, code), _) = wait(PR, "closed", &[runs(&[])], "", 1);
        assert_eq!(
            (said.as_str(), code),
            ("The pull request is closed.", FAILED)
        );
        let ((said, code), _) = wait(PR, "open", &[runs(&[])], "", 1);
        assert_eq!(code, FAILED);
        assert!(said.starts_with("No checks have started"));
        assert!((500..=600).contains(&slept()), "{} s", slept());
        let waiter = Waiter {
            gh: "/nonexistent/gh".into(),
            what: What::parse(PR).unwrap(),
            timeout: Duration::from_secs(60),
            sleep: |_| {},
        };
        assert_eq!(waiter.run().1, FAILED);
    }

    #[test]
    fn a_new_commit_has_its_own_time_to_start() {
        // Half an hour of checks, then a push whose checks take a moment to show up.
        let mut looks = vec![runs(&[("a", "queued", "")]); 60];
        looks.extend(vec![runs(&[]); 3]);
        looks.push(runs(&[("a", "completed", "success")]));
        let ((_, code), _) = wait("acme/app@main", "", &looks, "", 1);
        assert_eq!(code, PASSED);
    }

    #[test]
    fn what_github_does_not_know_is_said_soon() {
        let dir = tempfile::tempdir().unwrap();
        let gone = r"printf 'HTTP/2.0 422 Unprocessable Entity\r\n\r\n{}'; exit 1";
        let waiter = Waiter {
            gh: fake_gh(dir.path(), gone),
            what: What::parse("acme/app@no-such").unwrap(),
            timeout: Duration::from_secs(3600),
            sleep: |_| {},
        };
        let (said, code) = waiter.run();
        assert_eq!(code, FAILED);
        assert!(said.ends_with(gh_rest::NO_COMMIT), "{said}");
        assert_eq!(calls(dir.path()).len(), MOST_UNKNOWN as usize);
    }

    #[test]
    fn what_to_wait_for_is_read_strictly() {
        let pull = |repo: &str, number| {
            Some(What::Pull {
                repo: repo.into(),
                number,
            })
        };
        assert_eq!(What::parse(PR), pull("acme/app", 7));
        assert_eq!(What::parse(&format!("{PR}/checks")), pull("acme/app", 7));
        for (repo, name) in [("acme/app", "main"), ("acme/app", "feat/x")] {
            let of = What::Ref {
                repo: repo.into(),
                name: name.into(),
            };
            assert_eq!(What::parse(&format!("{repo}@{name}")), Some(of));
        }
        for bad in [
            "https://github.com/acme/app/issues/7",
            "https://example.com/acme/app/pull/7",
            "acme/app",
            "acme/app@",
            "acme/app@a?b",
            "acme/app@../../user",
            "7",
        ] {
            assert_eq!(What::parse(bad), None, "{bad}");
        }
    }
}
