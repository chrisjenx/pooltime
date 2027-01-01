//! Title and state of the PRs sessions link, asked of GitHub with `gh api graphql`: one query
//! per repository for up to [`PER_QUERY`] numbers, a few queries per round, in the background.
//! Claude Code's own PR status cache only holds the PRs Claude Code itself looked up (it can go
//! days without writing one), so on its own it leaves most linked PRs with only a number.
//!
//! Answers are remembered per url and asked again when they may have changed (an open PR soon,
//! a merged one rarely). An open one is read on its own, which is free while it stays as it is
//! ([`super::gh_rest`]). When `gh` fails, rounds pause for a while and the reason
//! ([`PrStatus::failure`]) is shown in place of the unknown titles.
//!
//! `gh` runs with this machine's own sign-in; where that is missing or refused, with the one the
//! sessions of the profile are given ([`profile_signin`]), if any.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::secrets::Secret;

/// PR numbers asked per `gh api graphql` call.
pub const PER_QUERY: usize = 50;
/// Calls per background round; the rest wait for the next round.
const QUERIES_PER_ROUND: usize = 4;
const GH_TIMEOUT: Duration = Duration::from_secs(20);
/// Why a call failed that another sign-in may answer.
pub(crate) const NOT_SIGNED_IN: &str = "gh not signed in";
pub(crate) const NO_GH: &str = "gh not installed";
/// The sign-in works, but not for this project.
pub(crate) const NOT_SEEN: &str = "the project can't be seen on GitHub";
pub(super) const FAILED: &str = "PR lookup failed";

const RECHECK_OPEN: Duration = Duration::from_secs(120);
const RECHECK_CLOSED: Duration = Duration::from_secs(600);
/// Only its title can still change.
const RECHECK_MERGED: Duration = Duration::from_secs(24 * 3600);
const RECHECK_MISSING: Duration = Duration::from_secs(1800);

/// Shown for a PR GitHub says does not exist (or this account cannot see).
pub const NOT_FOUND: &str = "not found";

/// What GitHub said of one PR.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Known {
    pub title: String,
    /// `open`, `merged`, `closed` or `draft`; empty when GitHub has no such PR.
    pub state: String,
    checked: Option<Instant>,
}

impl Known {
    fn open(&self) -> bool {
        matches!(self.state.as_str(), "open" | "draft")
    }

    fn due(&self, now: Instant) -> bool {
        let every = match self.state.as_str() {
            "open" | "draft" => RECHECK_OPEN,
            "closed" => RECHECK_CLOSED,
            "merged" => RECHECK_MERGED,
            _ => RECHECK_MISSING,
        };
        self.checked
            .is_none_or(|at| now.saturating_duration_since(at) >= every)
    }
}

/// The GitHub sign-in the sessions of the profile in `config_dir` are given: `GH_TOKEN` in its
/// settings' `env`, where the fleet delivers it. Read anew each time, so a changed or removed one
/// counts at once.
pub fn profile_signin(config_dir: &Path) -> Option<Secret> {
    let env = crate::claude_code::read_top_key(&config_dir.join("settings.json"), "env")?;
    let token = env.get("GH_TOKEN")?.as_str()?.trim();
    (!token.is_empty()).then(|| Secret::new(token))
}

/// Run `gh args` with this machine's own sign-in, and again with `signin` when it has none that
/// works, or one that can't see the project. `read` makes the answer of what it printed (stdout, stderr), or says why it failed. The
/// sign-in goes into the child's environment only.
pub(crate) fn ask_gh<T>(
    gh: &Path,
    args: &[&str],
    signin: Option<&Secret>,
    read: impl Fn(&str, &str) -> Result<T, String>,
) -> Result<T, String> {
    let ask = |with: Option<&Secret>| run_gh(gh, args, with).and_then(|(o, e)| read(&o, &e));
    match (ask(None), signin) {
        (Err(why), Some(s)) if why == NOT_SIGNED_IN || why == NOT_SEEN => ask(Some(s)),
        (own, _) => own,
    }
}

/// Why a round failed, and when the next may start.
#[derive(Clone, Debug, PartialEq)]
struct Failure {
    reason: String,
    retry_at: Instant,
}

#[derive(Default)]
struct Shared {
    known: HashMap<String, Known>,
    busy: bool,
    failure: Option<Failure>,
    /// The profile's sign-in as the last round had it.
    signin: Option<Secret>,
}

/// The PR status lookups of one agent.
pub struct PrStatus {
    gh: PathBuf,
    shared: Arc<Mutex<Shared>>,
}

impl Default for PrStatus {
    /// `gh` on `PATH`; in tests a program that does not exist, so no test reaches GitHub.
    fn default() -> Self {
        Self::with_gh(if cfg!(test) { "/nonexistent/gh" } else { "gh" })
    }
}

impl PrStatus {
    /// Lookups made with the `gh` program at `gh` (a fake one in tests).
    pub fn with_gh(gh: impl Into<PathBuf>) -> PrStatus {
        PrStatus {
            gh: gh.into(),
            shared: Arc::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What GitHub last said of `url`, if it was asked.
    pub fn get(&self, url: &str) -> Option<Known> {
        self.lock().known.get(url).cloned()
    }

    /// Why lookups fail now (`gh not signed in`, `rate limited`, …); empty while they work.
    pub fn failure(&self) -> String {
        self.lock()
            .failure
            .as_ref()
            .map(|f| f.reason.clone())
            .unwrap_or_default()
    }

    /// Whether a round is running.
    pub fn busy(&self) -> bool {
        self.lock().busy
    }

    /// Ask GitHub, in the background, about the urls of `wanted` (most wanted first) it was
    /// never asked about or whose answer may be out of date. Urls not in `wanted` are
    /// forgotten. One round at a time; none while a failure's pause lasts. `signin` is the
    /// profile's ([`profile_signin`]): another one than before ends the pause, and what was not
    /// found without it is asked again.
    pub fn want(&self, wanted: &[String], signin: Option<Secret>) {
        let now = Instant::now();
        let mut held = self.lock();
        held.known.retain(|url, _| wanted.contains(url));
        // A round under way ends with the sign-in it began with: seen after it.
        if !held.busy && held.signin != signin {
            held.signin.clone_from(&signin);
            held.failure = None;
            for k in held.known.values_mut().filter(|k| k.state.is_empty()) {
                k.checked = None;
            }
        }
        if held.busy || held.failure.as_ref().is_some_and(|f| now < f.retry_at) {
            return;
        }
        let mut due: Vec<String> = Vec::new();
        for url in wanted {
            if due.contains(url) || held.known.get(url).is_some_and(|k| !k.due(now)) {
                continue;
            }
            due.push(url.clone());
        }
        let (open, due): (Vec<String>, Vec<String>) = due
            .into_iter()
            .partition(|url| held.known.get(url).is_some_and(Known::open));
        let batches = batches(&due);
        if batches.is_empty() && open.is_empty() {
            return;
        }
        held.busy = true;
        drop(held);
        let (gh, shared) = (self.gh.clone(), self.shared.clone());
        std::thread::spawn(move || {
            let mut answers = Vec::new();
            let mut read = Vec::new();
            let mut failure = None;
            for url in open {
                match again(&gh, &url, signin.as_ref()) {
                    Ok(k) => read.push((url, Some(k))),
                    // Only this one: the others are still asked about, and what was known of it stays.
                    Err(why) if why == super::gh_rest::REFUSED => read.push((url, None)),
                    Err(reason) => {
                        failure = Some(reason);
                        break;
                    }
                }
            }
            for (repo, numbers) in batches {
                if failure.is_some() {
                    break;
                }
                match query(&gh, &repo, &numbers, signin.as_ref()) {
                    Ok(found) => answers.push((repo, numbers, found)),
                    Err(reason) => {
                        failure = Some(reason);
                        break;
                    }
                }
            }
            let now = Instant::now();
            let mut held = shared.lock().unwrap_or_else(|e| e.into_inner());
            for (repo, numbers, mut found) in answers {
                for n in numbers {
                    let url = format!("https://github.com/{repo}/pull/{n}");
                    let mut k = found.remove(&n).unwrap_or_default();
                    k.checked = Some(now);
                    held.known.insert(url, k);
                }
            }
            for (url, k) in read {
                let known = held.known.entry(url).or_default();
                if let Some(k) = k {
                    *known = k;
                }
                known.checked = Some(now);
            }
            held.failure = failure.map(|reason| Failure {
                retry_at: now + pause_after(&reason),
                reason,
            });
            held.busy = false;
        });
    }
}

/// How long rounds pause after a failure.
fn pause_after(reason: &str) -> Duration {
    match reason {
        "rate limited" => Duration::from_secs(600),
        NOT_SIGNED_IN | NO_GH => Duration::from_secs(300),
        _ => Duration::from_secs(60),
    }
}

/// `due` urls grouped into `(owner/repo, numbers)` calls, in the order first wanted, at most
/// [`QUERIES_PER_ROUND`] of them.
fn batches(due: &[String]) -> Vec<(String, Vec<u64>)> {
    let mut out: Vec<(String, Vec<u64>)> = Vec::new();
    for url in due {
        let Some((repo, n)) = parse_url(url) else {
            continue;
        };
        match out
            .iter()
            .position(|(r, ns)| *r == repo && ns.len() < PER_QUERY)
        {
            Some(i) => out[i].1.push(n),
            None if out.len() < QUERIES_PER_ROUND => out.push((repo, vec![n])),
            None => {}
        }
    }
    out
}

/// `https://github.com/owner/repo/pull/12` → (`owner/repo`, 12), only for names that are safe
/// to put in a query.
pub(crate) fn parse_url(url: &str) -> Option<(String, u64)> {
    let rest = url.strip_prefix("https://github.com/")?;
    let mut parts = rest.split('/');
    let (owner, repo) = (parts.next()?, parts.next()?);
    if parts.next()? != "pull" {
        return None;
    }
    let n = parts.next()?.parse().ok()?;
    let ok = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    };
    (ok(owner) && ok(repo) && parts.next().is_none()).then(|| (format!("{owner}/{repo}"), n))
}

/// The GraphQL query for `numbers` of `repo`.
fn graphql(repo: &str, numbers: &[u64]) -> String {
    let (owner, name) = repo.split_once('/').unwrap_or((repo, ""));
    let fields: String = numbers
        .iter()
        .map(|n| format!(" p{n}:pullRequest(number:{n}){{number title state isDraft}}"))
        .collect();
    format!("query{{repository(owner:\"{owner}\",name:\"{name}\"){{{fields} }}}}")
}

/// One `gh api graphql` call: what GitHub said of each number it knows (one it does not is
/// left out), or why the call failed.
pub(crate) fn query(
    gh: &Path,
    repo: &str,
    numbers: &[u64],
    signin: Option<&Secret>,
) -> Result<HashMap<u64, Known>, String> {
    let q = format!("query={}", graphql(repo, numbers));
    ask_gh(gh, &["api", "graphql", "-f", &q], signin, parse_answer)
}

/// The pull request at `url`, by a read that is free while it stays as it is.
fn again(gh: &Path, url: &str, signin: Option<&Secret>) -> Result<Known, String> {
    let (repo, n) = parse_url(url).ok_or(FAILED)?;
    let path = format!("repos/{repo}/pulls/{n}");
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    match super::gh_rest::get(gh, &path, signin, super::gh_rest::pull) {
        Ok(v) => Ok(Known {
            title: text(&v["title"]),
            state: text(&v["state"]),
            checked: None,
        }),
        Err(why) if why == NOT_SEEN => Ok(Known::default()),
        Err(why) => Err(why),
    }
}

/// What `gh args` printed (stdout, stderr), signed in as `signin` when given, or why it did not
/// run to its end.
fn run_gh(gh: &Path, args: &[&str], signin: Option<&Secret>) -> Result<(String, String), String> {
    run_gh_to_end(gh, args, signin).map(|(_, out, err)| (out, err))
}

/// [`run_gh`] with the exit code first.
pub(crate) fn run_gh_to_end(
    gh: &Path,
    args: &[&str],
    signin: Option<&Secret>,
) -> Result<(Option<i32>, String, String), String> {
    let mut cmd = Command::new(gh);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(s) = signin {
        cmd.env("GH_TOKEN", s.expose());
    }
    let mut child = match crate::util::spawn_retrying(&mut cmd) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(NO_GH.into()),
        Err(_) => return Err("PR lookup failed".into()),
    };
    // Read both pipes while waiting, so a long answer never blocks the child.
    let reader = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut out = String::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_string(&mut out);
            }
            out
        })
    };
    let out = reader(child.stdout.take().map(|p| Box::new(p) as _));
    let err = reader(child.stderr.take().map(|p| Box::new(p) as _));
    let waited = crate::util::wait_with_deadline(&mut child, GH_TIMEOUT, Duration::from_millis(50));
    let (out, err) = (
        out.join().unwrap_or_default(),
        err.join().unwrap_or_default(),
    );
    match waited {
        Ok(Some(status)) => Ok((status.code(), out, err)),
        Ok(None) => Err("gh timed out".into()),
        Err(_) => Err("PR lookup failed".into()),
    }
}

/// `gh api graphql`'s output: `data` even when some numbers are unknown (gh then exits 1, with
/// `NOT_FOUND` errors beside the data); otherwise why it failed.
pub fn parse_answer(stdout: &str, stderr: &str) -> Result<HashMap<u64, Known>, String> {
    let v: Value = serde_json::from_str(stdout).unwrap_or(Value::Null);
    let errors = v["errors"].as_array().cloned().unwrap_or_default();
    let limited = |s: &str| s.to_ascii_lowercase().contains("rate limit");
    if errors
        .iter()
        .any(|e| e["type"] == "RATE_LIMITED" || e["message"].as_str().is_some_and(limited))
    {
        return Err("rate limited".into());
    }
    let Some(data) = v.get("data").filter(|d| d.is_object()) else {
        return Err(failure_reason(&format!("{stdout}\n{stderr}")));
    };
    let mut out = HashMap::new();
    let Some(prs) = data["repository"].as_object() else {
        // No such repository (or no access to it): every number is unknown.
        return Ok(out);
    };
    for pr in prs.values() {
        let Some(n) = pr["number"].as_u64() else {
            continue;
        };
        let state = match (pr["state"].as_str(), pr["isDraft"].as_bool()) {
            (Some("OPEN"), Some(true)) => "draft".to_owned(),
            (Some(s), _) => super::prs::map_state(s),
            (None, _) => String::new(),
        };
        out.insert(
            n,
            Known {
                title: pr["title"].as_str().unwrap_or_default().to_owned(),
                state,
                checked: None,
            },
        );
    }
    Ok(out)
}

/// A short reason for a failed call from what `gh` printed.
pub(crate) fn failure_reason(text: &str) -> String {
    let t = text.to_ascii_lowercase();
    if t.contains("rate limit") {
        "rate limited"
    } else if t.contains("gh auth login")
        || t.contains("not logged in")
        || t.contains("authentication")
        || t.contains("bad credentials")
        || t.contains("http 401")
    {
        NOT_SIGNED_IN
    } else {
        FAILED
    }
    .into()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const A: &str = "https://github.com/acme/app/pull/34";
    const B: &str = "https://github.com/acme/app/pull/55";

    /// A fake `gh` in `dir` that logs its arguments to `dir/calls` and runs `body`.
    pub(crate) fn fake_gh(dir: &std::path::Path, body: &str) -> PathBuf {
        let p = dir.join("gh");
        let log = dir.join("calls");
        std::fs::write(
            &p,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n{body}\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    pub(crate) fn calls(dir: &std::path::Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    pub(crate) fn settle(s: &PrStatus) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while s.busy() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    const ANSWER: &str = r#"{"data":{"repository":{"p34":{"number":34,"title":"Fix the view","state":"MERGED","isDraft":false},"p55":{"number":55,"title":"Draft one","state":"OPEN","isDraft":true},"p99":null}},"errors":[{"type":"NOT_FOUND","path":["repository","p99"],"message":"Could not resolve to a PullRequest with the number of 99."}]}"#;

    #[test]
    fn one_query_answers_many_numbers_and_unknown_ones_are_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let gh = fake_gh(dir.path(), &format!("echo '{ANSWER}'\nexit 1"));
        let s = PrStatus::with_gh(gh);
        let missing = "https://github.com/acme/app/pull/99".to_owned();
        let wanted = vec![B.to_owned(), A.to_owned(), missing.clone()];
        s.want(&wanted, None);
        settle(&s);
        let got = |u: &str| s.get(u).map(|k| (k.title, k.state));
        assert_eq!(got(A), Some(("Fix the view".into(), "merged".into())));
        assert_eq!(got(B), Some(("Draft one".into(), "draft".into())));
        assert_eq!(got(&missing), Some((String::new(), String::new())));
        assert_eq!(s.failure(), "");
        let c = calls(dir.path());
        assert_eq!(c.len(), 1, "{c:?}");
        assert!(c[0].starts_with("api graphql -f query="), "{}", c[0]);
        assert!(c[0].contains(r#"repository(owner:"acme",name:"app")"#));
        assert!(c[0].contains("p55:pullRequest(number:55)") && c[0].contains("p99:"));
        // Answered and not yet due: no second call.
        s.want(&wanted, None);
        settle(&s);
        assert_eq!(calls(dir.path()).len(), 1);
        // Urls no longer wanted are forgotten.
        s.want(&[A.to_owned()], None);
        assert!(s.get(B).is_none());
    }

    #[test]
    fn an_open_one_is_read_on_its_own_and_for_free() {
        let dir = tempfile::tempdir().unwrap();
        let pr = r#"{"number":55,"html_url":"u","title":"New name","state":"open","draft":false,"merged_at":null}"#;
        let gh = super::super::gh_rest::tests::gh_with_tags(dir.path(), pr);
        let s = PrStatus::with_gh(gh);
        let ask_again = || {
            s.lock().known.insert(
                B.to_owned(),
                Known {
                    title: "Old name".into(),
                    state: "draft".into(),
                    checked: None,
                },
            );
            s.want(&[B.to_owned()], None);
            settle(&s);
            let k = s.get(B).unwrap();
            (k.title, k.state)
        };
        assert_eq!(ask_again(), ("New name".into(), "open".into()));
        assert_eq!(ask_again(), ("New name".into(), "open".into()));
        let c = calls(dir.path());
        assert_eq!(c[0], "api -i repos/acme/app/pulls/55");
        assert!(c[1].contains("If-None-Match"), "{}", c[1]);
    }

    #[test]
    fn one_that_github_refuses_holds_up_no_other() {
        let dir = tempfile::tempdir().unwrap();
        let gh = fake_gh(
            dir.path(),
            &format!("case \"$*\" in *pulls/55*) printf 'HTTP/2.0 403 Forbidden\\n\\n{{}}'; exit 1;; esac\necho '{ANSWER}'"),
        );
        let s = PrStatus::with_gh(gh);
        let open = Known {
            title: "Draft one".into(),
            state: "draft".into(),
            checked: None,
        };
        s.lock().known.insert(B.to_owned(), open);
        s.want(&[B.to_owned(), A.to_owned()], None);
        settle(&s);
        assert_eq!(s.get(A).unwrap().state, "merged");
        assert_eq!(s.get(B).unwrap().title, "Draft one", "as it was");
        assert_eq!(s.failure(), "");
    }

    #[test]
    fn many_numbers_split_into_capped_queries_over_rounds() {
        let due: Vec<String> = (1..=300)
            .map(|n| format!("https://github.com/acme/app/pull/{n}"))
            .chain(["https://github.com/other/lib/pull/7".to_owned()])
            .collect();
        let b = batches(&due);
        assert_eq!(b.len(), QUERIES_PER_ROUND);
        assert!(b
            .iter()
            .all(|(r, ns)| r == "acme/app" && ns.len() == PER_QUERY));
        assert_eq!(b[0].1[0], 1);
        // A round asks the first wanted; what is left waits for the next round.
        let rest = &due[QUERIES_PER_ROUND * PER_QUERY..];
        let b = batches(rest);
        assert_eq!(b.last().unwrap(), &("other/lib".to_owned(), vec![7]));
        assert!(batches(&["https://example.com/a/b/pull/1".to_owned()]).is_empty());
        assert!(batches(&[r#"https://github.com/a"b/c/pull/1"#.to_owned()]).is_empty());
    }

    #[test]
    fn failures_have_short_reasons_and_pause_the_rounds() {
        for (out, err, want) in [
            (
                "",
                "To get started with GitHub CLI, please run:  gh auth login",
                "gh not signed in",
            ),
            (
                "",
                "HTTP 401: Bad credentials (https://api.github.com/graphql)",
                "gh not signed in",
            ),
            (
                r#"{"errors":[{"type":"RATE_LIMITED","message":"API rate limit exceeded"}]}"#,
                "",
                "rate limited",
            ),
            ("", "gh: API rate limit exceeded for user", "rate limited"),
            ("", "error connecting to api.github.com", "PR lookup failed"),
            ("not json", "", "PR lookup failed"),
        ] {
            assert_eq!(parse_answer(out, err).unwrap_err(), want, "{err}{out}");
        }
        // A repository GitHub does not know: every number unknown, not a failure.
        let gone = r#"{"data":{"repository":null},"errors":[{"type":"NOT_FOUND"}]}"#;
        assert!(parse_answer(gone, "").unwrap().is_empty());

        let dir = tempfile::tempdir().unwrap();
        let gh = fake_gh(
            dir.path(),
            "echo 'To get started with GitHub CLI, please run:  gh auth login' >&2\nexit 4",
        );
        let s = PrStatus::with_gh(gh);
        s.want(&[A.to_owned()], None);
        settle(&s);
        assert_eq!(s.failure(), "gh not signed in");
        assert!(s.get(A).is_none());
        // Paused: no new call until the pause ends.
        s.want(&[A.to_owned()], None);
        settle(&s);
        assert_eq!(calls(dir.path()).len(), 1);

        let s = PrStatus::with_gh(dir.path().join("no-such-gh"));
        s.want(&[A.to_owned()], None);
        settle(&s);
        assert_eq!(s.failure(), "gh not installed");
    }

    /// A `gh` without a sign-in of its own that takes the token in `dir/good`, and logs how it
    /// was signed in (never the token) to `dir/as`. A token of the machine the tests run on is none.
    pub(crate) fn gh_without_signin(dir: &Path, answer: &str) -> PathBuf {
        let d = dir.display();
        let body = format!(
            "case \"$GH_TOKEN\" in made-up*) ;; *) echo none >> '{d}/as'; \
             echo 'please run:  gh auth login' >&2; exit 4;; esac\n\
             if [ \"$GH_TOKEN\" != \"$(cat '{d}/good')\" ]; then echo refused >> '{d}/as'; \
             echo 'HTTP 401: Bad credentials' >&2; exit 1; fi\n\
             echo given >> '{d}/as'\necho '{answer}'"
        );
        fake_gh(dir, &body)
    }

    pub(crate) fn signed_in_as(dir: &Path) -> Vec<String> {
        let log = std::fs::read_to_string(dir.join("as")).unwrap_or_default();
        let _ = std::fs::remove_file(dir.join("as"));
        log.lines().map(str::to_owned).collect()
    }

    #[test]
    fn the_profiles_signin_is_used_where_the_machine_has_none() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("good"), "made-up-1").unwrap();
        let s = PrStatus::with_gh(gh_without_signin(dir.path(), ANSWER));
        let missing = "https://github.com/acme/app/pull/99".to_owned();
        let wanted = [A.to_owned(), missing.clone()];
        let ask = |token: Option<&str>| {
            s.want(&wanted, token.map(Secret::new));
            settle(&s);
            signed_in_as(dir.path())
        };
        // None yet: the lookups pause.
        assert_eq!(ask(None), ["none"]);
        assert_eq!(s.failure(), "gh not signed in");
        assert!(ask(None).is_empty());
        // One arrives, and is used at once; a wrong one pauses again.
        assert_eq!(ask(Some("made-up-0")), ["none", "refused"]);
        assert_eq!(s.failure(), "gh not signed in");
        assert!(ask(Some("made-up-0")).is_empty());
        assert_eq!(ask(Some("made-up-1")), ["none", "given"]);
        assert_eq!(s.failure(), "");
        assert_eq!(s.get(A).unwrap().state, "merged");
        assert!(ask(Some("made-up-1")).is_empty(), "nothing is due");
        // Another may see what this one could not; one taken away is not used any more.
        std::fs::write(dir.path().join("good"), "made-up-2").unwrap();
        assert_eq!(ask(Some("made-up-2")), ["none", "given"]);
        assert_eq!(ask(None), ["none"]);
        // Only in the environment.
        let args = calls(dir.path()).join("\n");
        assert!(!args.contains("made-up"), "{args}");
        assert!(!format!("{:?}", s.lock().signin).contains("made-up"));
    }

    #[test]
    fn the_machines_own_signin_goes_first() {
        let dir = tempfile::tempdir().unwrap();
        let body = format!(
            "case \"$GH_TOKEN\" in made-up*) echo given;; *) echo own;; esac >> '{}/as'\necho '{ANSWER}'",
            dir.path().display()
        );
        let s = PrStatus::with_gh(fake_gh(dir.path(), &body));
        s.want(&[A.to_owned()], Some(Secret::new("made-up-1")));
        settle(&s);
        assert_eq!(signed_in_as(dir.path()), ["own"]);
        assert_eq!(s.get(A).unwrap().state, "merged");
        // A failure that is not about the sign-in is not tried with another.
        let dir = tempfile::tempdir().unwrap();
        let s = PrStatus::with_gh(fake_gh(
            dir.path(),
            "echo 'API rate limit exceeded' >&2; exit 1",
        ));
        s.want(&[A.to_owned()], Some(Secret::new("made-up-1")));
        settle(&s);
        assert_eq!(calls(dir.path()).len(), 1);
        assert_eq!(s.failure(), "rate limited");
    }

    #[test]
    fn a_profiles_signin_is_read_from_its_own_settings() {
        let dir = tempfile::tempdir().unwrap();
        let of = |text: &str| {
            std::fs::write(dir.path().join("settings.json"), text).unwrap();
            profile_signin(dir.path()).map(Secret::into_inner)
        };
        assert_eq!(profile_signin(dir.path()), None);
        assert_eq!(
            of(r#"{"env": {"GH_TOKEN": "made-up-1"}}"#).as_deref(),
            Some("made-up-1")
        );
        for none in [
            r#"{"env": {}}"#,
            r#"{"env": {"GH_TOKEN": " "}}"#,
            r#"{}"#,
            "{",
        ] {
            assert_eq!(of(none), None, "{none}");
        }
    }

    #[test]
    fn answers_are_asked_again_when_they_may_have_changed() {
        let at = Instant::now();
        let known = |state: &str, ago: u64| Known {
            title: String::new(),
            state: state.into(),
            checked: at.checked_sub(Duration::from_secs(ago)),
        };
        assert!(!known("open", 60).due(at));
        assert!(known("open", 130).due(at));
        assert!(!known("merged", 20 * 3600).due(at));
        assert!(!known("", 600).due(at));
        assert!(Known::default().due(at));
    }

    #[test]
    fn the_query_names_each_number_once_per_alias() {
        assert_eq!(
            graphql("acme/app", &[3, 12]),
            "query{repository(owner:\"acme\",name:\"app\"){ \
             p3:pullRequest(number:3){number title state isDraft} \
             p12:pullRequest(number:12){number title state isDraft} }}"
        );
        assert_eq!(parse_url(A), Some(("acme/app".into(), 34)));
        assert_eq!(parse_url("https://github.com/acme/app/pull/x"), None);
        assert_eq!(parse_url("https://github.com/acme/app/issues/3"), None);
    }
}
