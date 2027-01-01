//! Reads of GitHub's REST API with `gh`, free while nothing changed: each asks "unless it is still
//! what I have" (`If-None-Match`), and GitHub doesn't count an answer of "not modified" against the
//! account's hourly limit. `gh pr list` and `gh pr view` go through GraphQL, where every look counts.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use serde_json::{json, Value};

use super::pr_status::{ask_gh, failure_reason, FAILED, NOT_SEEN};
use crate::secrets::Secret;

/// Answers remembered at most; past it all are forgotten, which costs one counted read each.
const MOST: usize = 2000;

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
/// what is remembered. Or why it can't be told. Blocking; `signin` as for [`ask_gh`].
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
        _ => Err(failure_reason(&format!("{out}\n{err}"))),
    })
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
                "case \"$*\" in *'If-None-Match: \"t1\"'*) printf 'HTTP/2.0 304 Not Modified\\r\\nEtag: \"t1\"\\r\\n\\r\\n'; \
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
}
