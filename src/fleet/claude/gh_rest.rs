//! Reads of GitHub's REST API with `gh`, free while nothing changed: each asks "unless it is still
//! what I have" (`If-None-Match`), and GitHub doesn't count an answer of "not modified" against the
//! account's hourly limit. `gh pr list` and `gh pr view` go through GraphQL, where every look counts.
//!
//! An answer with the whole repository in it (`pulls/N`, and a list of pull requests that isn't empty)
//! changes with every push to any branch there, and so counts nearly each time. What is asked again and
//! again is read where GitHub leaves that out: [`state`] and [`head`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::pr_status::{ask_gh, failure_reason, FAILED, NOT_SEEN};
use crate::secrets::Secret;

/// Answers remembered at most; past it all are forgotten, which costs one counted read each.
const MOST: usize = 2000;

/// GitHub answered, but not with what was asked for: about this path only.
pub(crate) const REFUSED: &str = "GitHub refused it";
/// There is no such commit, branch or tag.
pub(crate) const NO_COMMIT: &str = "GitHub knows no such commit, branch or tag";

/// How long a project's owner is taken to stay the same.
const OWNER_FOR: Duration = Duration::from_secs(6 * 3600);

struct Seen {
    etag: String,
    answer: Value,
}

/// What was read last, by the `gh` asked and the path.
static SEEN: LazyLock<Mutex<HashMap<(PathBuf, String), Seen>>> = LazyLock::new(Mutex::default);

fn seen() -> std::sync::MutexGuard<'static, HashMap<(PathBuf, String), Seen>> {
    SEEN.lock().unwrap_or_else(|e| e.into_inner())
}

/// What `gh api -i` printed: the status, the `ETag` and the body.
fn parts(out: &str) -> Option<(u16, Option<&str>, &str)> {
    let (head, body) = out
        .split_once("\r\n\r\n")
        .or_else(|| out.split_once("\n\n"))
        .unwrap_or((out, ""));
    let mut lines = head.lines();
    let first = lines.next()?;
    let status = first
        .starts_with("HTTP/")
        .then(|| first.split_whitespace().nth(1)?.parse().ok())??;
    let etag = lines.find_map(|l| {
        let (name, value) = l.split_once(':')?;
        name.eq_ignore_ascii_case("etag").then(|| value.trim())
    });
    Some((status, etag, body))
}

/// `path` of the API (`repos/acme/app/pulls/7`), as `keep` cut it down to what is needed: that is
/// what is remembered, so every read of a path needs the same `keep`. Or why it can't be told. Blocking; `signin` as for [`ask_gh`].
pub(crate) fn get(
    gh: &Path,
    path: &str,
    signin: Option<&Secret>,
    keep: impl Fn(&Value) -> Value,
) -> Result<Value, String> {
    let key = (gh.to_owned(), path.to_owned());
    let had = seen().get(&key).map(|s| (s.etag.clone(), s.answer.clone()));
    let unless = had.as_ref().map(|(tag, _)| format!("If-None-Match: {tag}"));
    let mut args = vec!["api", "-i", path];
    if let Some(u) = &unless {
        args.extend(["-H", u]);
    }
    ask_gh(gh, &args, signin, |out, err| match parts(out) {
        Some((304, _, _)) => had.as_ref().map(|(_, a)| a.clone()).ok_or(FAILED.into()),
        Some((200, etag, body)) => {
            let v: Value = serde_json::from_str(body).map_err(|_| FAILED.to_owned())?;
            let answer = keep(&v);
            let mut all = seen();
            if all.len() >= MOST {
                all.clear();
            }
            match etag {
                Some(tag) => {
                    let (etag, answer) = (tag.to_owned(), answer.clone());
                    all.insert(key.clone(), Seen { etag, answer })
                }
                None => all.remove(&key),
            };
            Ok(answer)
        }
        Some((404, _, _)) => Err(NOT_SEEN.into()),
        Some((422, _, _)) => Err(NO_COMMIT.into()),
        // Without the headers: a token that expires has one that reads like a failed sign-in.
        Some((_, _, body)) => Err(match failure_reason(&format!("{body}\n{err}")) {
            why if why == FAILED => REFUSED.into(),
            why => why,
        }),
        None => Err(failure_reason(&format!("{out}\n{err}"))),
    })
}

/// Owners by the `gh` asked and the project, with when they were read.
type Owners = HashMap<(PathBuf, String), (String, Instant)>;

static OWNERS: LazyLock<Mutex<Owners>> = LazyLock::new(Mutex::default);

/// Who `project` (`owner/repo`) belongs to now: a checkout's address may be from before it moved, which
/// GitHub forwards, but not in a filter.
fn owner(gh: &Path, project: &str, signin: Option<&Secret>) -> Result<String, String> {
    let owners = || OWNERS.lock().unwrap_or_else(|e| e.into_inner());
    let key = (gh.to_owned(), project.to_owned());
    if let Some((who, at)) = owners().get(&key) {
        if at.elapsed() < OWNER_FOR {
            return Ok(who.clone());
        }
    }
    let of = |v: &Value| v["owner"]["login"].clone();
    let who = get(gh, &format!("repos/{project}"), signin, of)?;
    let who = who.as_str().ok_or(FAILED)?.to_owned();
    owners().insert(key, (who.clone(), Instant::now()));
    Ok(who)
}

/// The newest `most` pull requests of `project` from its own `branch`, as [`pull`] gives them; `state`:
/// `all` or `closed`. One from a fork's branch is not among them.
pub(crate) fn of_branch(
    gh: &Path,
    project: &str,
    branch: &str,
    state: &str,
    most: usize,
    signin: Option<&Secret>,
) -> Result<Value, String> {
    let owner = owner(gh, project, signin)?;
    // `gh api` puts the checkout's own names in place of `:owner`, `:repo` and `:branch`: no colon.
    let path = format!(
        "repos/{project}/pulls?head={owner}%3A{}&state={state}&per_page={most}",
        query_value(branch)
    );
    get(gh, &path, signin, |v| {
        v.as_array().into_iter().flatten().map(pull).collect()
    })
}

/// `text` as a value in an address.
fn query_value(text: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(b as char)
            }
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

/// Title and state of pull request `n` of `project`, as [`pull`] gives them. Read as the issue that it also
/// is.
pub(crate) fn state(
    gh: &Path,
    project: &str,
    n: u64,
    signin: Option<&Secret>,
) -> Result<Value, String> {
    let keep = |v: &Value| {
        let merged = &v["pull_request"]["merged_at"];
        pull(
            &json!({"number": v["number"], "html_url": v["html_url"], "title": v["title"],
            "state": v["state"], "draft": v["draft"], "merged_at": merged}),
        )
    };
    match get(gh, &format!("repos/{project}/issues/{n}"), signin, keep) {
        // The sign-in may see pull requests only.
        Err(why) if why == REFUSED => get(gh, &format!("repos/{project}/pulls/{n}"), signin, pull),
        said => said,
    }
}

/// The newest commit of pull request `n` of `project`.
pub(crate) fn head(
    gh: &Path,
    project: &str,
    n: u64,
    signin: Option<&Secret>,
) -> Result<String, String> {
    let path = format!("repos/{project}/git/ref/pull/{n}/head");
    let commit = match get(gh, &path, signin, |v| v["object"]["sha"].clone()) {
        // The sign-in may see pull requests, but not the code.
        Err(why) if why == REFUSED || why == NOT_SEEN => {
            let path = format!("repos/{project}/pulls/{n}");
            get(gh, &path, signin, pull).map(|p| p["head"].clone())
        }
        said => said,
    }?;
    Ok(commit.as_str().ok_or(FAILED)?.to_owned())
}

/// What is kept of a pull request as the API gives it. `state`: `open`, `draft`, `merged` or `closed`.
pub(crate) fn pull(v: &Value) -> Value {
    let state = match v["state"].as_str() {
        Some("open") if v["draft"] == true => "draft",
        Some("closed") if v["merged_at"].is_string() => "merged",
        Some(s) => s,
        None => "",
    };
    json!({
        "number": v["number"],
        "url": v["html_url"],
        "title": v["title"],
        "state": state,
        "head": v["head"]["sha"],
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::pr_status::tests::{calls, fake_gh};
    use super::*;

    /// A `gh` whose API answers every path with `body` and the tag `"t1"`, and "not modified" to who
    /// has that one.
    pub(crate) fn gh_with_tags(dir: &Path, body: &str) -> PathBuf {
        std::fs::write(dir.join("body"), body).unwrap();
        fake_gh(
            dir,
            &format!(
                "case \"$*\" in 'api -i repos/acme/app' | 'api -i repos/a/b') printf 'HTTP/2.0 200 OK\\n\\n\
                 {{\"owner\":{{\"login\":\"Now\"}}}}'; exit;; *'If-None-Match: \"t1\"'*) printf 'HTTP/2.0 304 Not Modified\\r\\nEtag: \"t1\"\\r\\n\\r\\n'; \
                 echo 'gh: HTTP 304' >&2; exit 1;; esac\n\
                 printf 'HTTP/2.0 200 OK\\r\\nEtag: \"t1\"\\r\\nX-Other: 1\\r\\n\\r\\n'; cat '{}/body'",
                dir.display()
            ),
        )
    }

    #[test]
    fn a_second_read_asks_only_for_what_changed() {
        let dir = tempfile::tempdir().unwrap();
        let gh = gh_with_tags(dir.path(), r#"{"number":7,"body":"long"}"#);
        let read = || get(&gh, "repos/acme/app/pulls/7", None, |v| v["number"].clone());
        assert_eq!(read(), Ok(Value::from(7)));
        assert_eq!(read(), Ok(Value::from(7)), "from what it had");
        let c = calls(dir.path());
        assert_eq!(c[0], "api -i repos/acme/app/pulls/7");
        assert_eq!(
            c[1],
            "api -i repos/acme/app/pulls/7 -H If-None-Match: \"t1\""
        );
        // Another path has nothing to compare with.
        get(&gh, "repos/acme/app/pulls/8", None, Value::clone).unwrap();
        assert_eq!(calls(dir.path())[2], "api -i repos/acme/app/pulls/8");
    }

    #[test]
    fn what_can_not_be_read_says_why() {
        for (body, want) in [
            (
                r"printf 'HTTP/2.0 404 Not Found\r\n\r\n{}'; exit 1",
                NOT_SEEN,
            ),
            (
                r"printf 'HTTP/2.0 403 Forbidden\r\n\r\n{}'; echo 'gh: API rate limit exceeded' >&2; exit 1",
                "rate limited",
            ),
            (
                "echo 'please run:  gh auth login' >&2; exit 4",
                "gh not signed in",
            ),
            (r"printf 'HTTP/2.0 200 OK\r\n\r\nnot json'", FAILED),
            ("echo 'error connecting' >&2; exit 1", FAILED),
            (
                r"printf 'HTTP/2.0 502 Bad Gateway\r\ngithub-authentication-token-expiration: 2027-02-01\r\n\r\n{}'; exit 1",
                REFUSED,
            ),
            (
                r"printf 'HTTP/2.0 422 Unprocessable Entity\r\n\r\n{}'; exit 1",
                NO_COMMIT,
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let gh = fake_gh(dir.path(), body);
            assert_eq!(
                get(&gh, "x", None, Value::clone),
                Err(want.into()),
                "{body}"
            );
        }
    }

    #[test]
    fn a_pull_request_is_read_as_an_issue_if_the_signin_may() {
        let issue = |state: &str, draft: bool, merged: &str| {
            format!(
                r#"{{"number":7,"html_url":"u","title":"T","state":"{state}","draft":{draft},"pull_request":{{"merged_at":{merged}}}}}"#
            )
        };
        for (body, want) in [
            (issue("open", false, "null"), "open"),
            (issue("open", true, "null"), "draft"),
            (issue("closed", false, "null"), "closed"),
            (issue("closed", true, r#""2027-01-01T00:00:00Z""#), "merged"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let gh = gh_with_tags(dir.path(), &body);
            let said = state(&gh, "acme/app", 7, None).unwrap();
            assert_eq!(
                (&said["state"], &said["title"]),
                (&json!(want), &json!("T"))
            );
            assert_eq!(calls(dir.path()), ["api -i repos/acme/app/issues/7"]);
        }
        // Refused as an issue and as a ref. What is remembered of the third way serves both.
        let pulls_only = r#"case "$*" in */pulls/7) ;; */pulls/7*t1*) printf 'HTTP/2.0 304 Not Modified\n\n'; exit 1;;
            *) printf 'HTTP/2.0 403 Forbidden\n\n{}'; exit 1;; esac
            printf 'HTTP/2.0 200 OK\nEtag: "t1"\n\n{"number":7,"state":"open","title":"T","head":{"sha":"c0"}}'"#;
        for state_first in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let gh = fake_gh(dir.path(), pulls_only);
            for i in 0..4 {
                if (i % 2 == 0) == state_first {
                    assert_eq!(state(&gh, "acme/app", 7, None).unwrap()["state"], "open");
                } else {
                    assert_eq!(head(&gh, "acme/app", 7, None).unwrap(), "c0");
                }
            }
            let last = calls(dir.path()).pop().unwrap();
            assert!(last.contains("If-None-Match"), "{last}");
        }
    }

    #[test]
    fn a_branch_is_asked_for_by_who_owns_the_project_now() {
        let dir = tempfile::tempdir().unwrap();
        let gh = gh_with_tags(dir.path(), "[]");
        for branch in ["repo-x", "feat/x#1&y"] {
            of_branch(&gh, "acme/app", branch, "all", 5, None).unwrap();
        }
        let c = calls(dir.path());
        assert_eq!(c[0], "api -i repos/acme/app");
        assert_eq!(
            c[1],
            "api -i repos/acme/app/pulls?head=Now%3Arepo-x&state=all&per_page=5"
        );
        assert!(c[2].contains("head=Now%3Afeat/x%231%26y&"), "{}", c[2]);
        assert_eq!(c.len(), 3, "the owner is asked for once");
    }
}
