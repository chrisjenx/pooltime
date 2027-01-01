//! What GitHub has of a project that tells how work gets done there, for the assistant that is set up for
//! it ([`Scan`]): one call, which only reads. That session has no `gh` of its own.

use std::path::Path;

use serde_json::Value;

use super::peek::redact;
use super::pr_status::{ask_gh, failure_reason, NOT_SEEN, NOT_SIGNED_IN, NO_GH};
use super::pulls::{checks, repository};
use super::state::parse_iso_ms;
use crate::fleet::proto::{hides, valid_github_project, Github, Scan, ScanItem, ScanRelease};
use crate::secrets::Secret;

/// Characters of a title, and of the start of an open one's text.
const TITLE: usize = 120;
const TEXT: usize = 300;

fn query(project: &str) -> String {
    let newest = "orderBy:{field:UPDATED_AT,direction:DESC}";
    let labels = "labels(first:6){nodes{name}}";
    let rollup = "statusCheckRollup{state}";
    format!(
        "query{{{}{{squashMergeAllowed mergeCommitAllowed rebaseMergeAllowed \
         defaultBranchRef{{name branchProtectionRule{{requiredApprovingReviewCount \
         requiredStatusCheckContexts}}}} \
         merged:pullRequests(states:MERGED,first:20,{newest}){{nodes{{number title createdAt mergedAt \
         {labels} reviews{{totalCount}} commits(last:20){{nodes{{commit{{committedDate {rollup}}}}}}}}}}} \
         pulls:pullRequests(states:OPEN,first:20,{newest}){{totalCount nodes{{number title bodyText \
         isDraft createdAt updatedAt {labels} reviews{{totalCount}} \
         commits(last:20){{nodes{{commit{{committedDate {rollup}}}}}}}}}}} \
         issues(states:OPEN,first:40,{newest}){{totalCount nodes{{number title bodyText createdAt \
         updatedAt {labels}}}}} \
         releases(first:10,orderBy:{{field:CREATED_AT,direction:DESC}}){{nodes{{tagName publishedAt \
         isPrerelease}}}}}}}}",
        repository(project)
    )
}

/// `v` on one line of at most `max` characters, with credentials masked and nothing in it that doesn't show.
fn line(v: &Value, max: usize) -> String {
    let text = redact(v.as_str().unwrap_or_default());
    let shows = |c: &char| !hides(*c) && (!c.is_control() || c.is_whitespace());
    let text: String = text.chars().filter(shows).collect();
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match one.chars().count() > max {
        true => one.chars().take(max).chain(['…']).collect(),
        false => one,
    }
}

fn nodes<'a>(v: &'a Value, key: &str) -> impl DoubleEndedIterator<Item = &'a Value> {
    v[key]["nodes"].as_array().into_iter().flatten()
}

fn at(v: &Value) -> u64 {
    v.as_str().and_then(parse_iso_ms).unwrap_or_default()
}

fn item(v: &Value, pull: bool) -> Option<ScanItem> {
    let opened_at = at(&v["createdAt"]);
    let commits: Vec<&Value> = nodes(v, "commits").map(|c| &c["commit"]).collect();
    let later = |c: &&&Value| at(&c["committedDate"]) > opened_at;
    let last = commits.last().map(|c| &c["statusCheckRollup"]["state"]);
    Some(ScanItem {
        number: v["number"].as_u64()?,
        title: line(&v["title"], TITLE),
        text: line(&v["bodyText"], TEXT),
        labels: nodes(v, "labels").map(|l| line(&l["name"], 40)).collect(),
        opened_at,
        at: at(match v["mergedAt"].is_null() {
            true => &v["updatedAt"],
            false => &v["mergedAt"],
        }),
        checks: match pull {
            true => checks(last.and_then(Value::as_str)).into(),
            false => String::new(),
        },
        reviews: v["reviews"]["totalCount"].as_u64().unwrap_or_default(),
        draft: v["isDraft"] == true,
        later_commits: commits.iter().filter(later).count() as u64,
    })
}

fn read(out: &str, err: &str) -> Result<Scan, String> {
    let v: Value = serde_json::from_str(out).unwrap_or(Value::Null);
    let repo = &v["data"]["repository"];
    if !repo.is_object() {
        return Err(match v["data"].is_object() {
            true => NOT_SEEN.into(),
            false => failure_reason(&format!("{out}\n{err}")),
        });
    }
    let main = &repo["defaultBranchRef"];
    let rules = &main["branchProtectionRule"];
    let items = |key: &str, pull| -> Vec<ScanItem> {
        nodes(repo, key).filter_map(|v| item(v, pull)).collect()
    };
    let mut merged = items("merged", true);
    merged.sort_by_key(|m| std::cmp::Reverse(m.at));
    let ways = [
        ("squashMergeAllowed", "squash"),
        ("mergeCommitAllowed", "merge"),
        ("rebaseMergeAllowed", "rebase"),
    ];
    let count = |key: &str| repo[key]["totalCount"].as_u64().unwrap_or_default();
    let named = rules["requiredStatusCheckContexts"].as_array();
    Ok(Scan {
        branch: line(&main["name"], 80),
        reviews: rules["requiredApprovingReviewCount"].as_u64(),
        checks: (named.into_iter().flatten()).map(|c| line(c, 80)).collect(),
        merges: (ways.iter().filter(|(k, _)| repo[*k] == true))
            .map(|(_, name)| (*name).to_owned())
            .collect(),
        merged,
        pulls: items("pulls", true),
        pulls_all: count("pulls"),
        issues: items("issues", false),
        issues_all: count("issues"),
        releases: nodes(repo, "releases")
            .map(|r| ScanRelease {
                name: line(&r["tagName"], 60),
                at: at(&r["publishedAt"]),
                prerelease: r["isPrerelease"] == true,
            })
            .collect(),
    })
}

/// Ask with `gh`. Blocking.
pub fn ask(gh: &Path, project: &str, signin: Option<&Secret>) -> Result<Scan, String> {
    if !valid_github_project(project) {
        return Err("no project on GitHub".into());
    }
    let q = format!("query={}", query(project));
    ask_gh(gh, &["api", "graphql", "-f", &q], signin, read)
}

/// Whether `gh` here can see `project`, for what is said before an assistant is started. Blocking.
pub fn sees(gh: &Path, project: &str, signin: Option<&Secret>) -> Github {
    if !valid_github_project(project) {
        return Github::NotSeen;
    }
    let q = format!("query=query{{{}{{id}}}}", repository(project));
    let read = |out: &str, err: &str| {
        let v: Value = serde_json::from_str(out).unwrap_or(Value::Null);
        match &v["data"] {
            d if d["repository"].is_object() => Ok(()),
            d if d.is_object() => Err(NOT_SEEN.into()),
            _ => Err(failure_reason(&format!("{out}\n{err}"))),
        }
    };
    match ask_gh(gh, &["api", "graphql", "-f", &q], signin, read) {
        Ok(()) => Github::Seen,
        Err(why) if why == NOT_SIGNED_IN || why == NO_GH => Github::SignedOut,
        Err(why) if why == NOT_SEEN => Github::NotSeen,
        Err(_) => Github::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::pr_status::tests::{calls, fake_gh};
    use super::*;

    #[test]
    fn one_call_that_only_reads_tells_how_work_gets_done() {
        let commit = |d: u8, state: &str| {
            json!({"commit": {"committedDate": format!("2026-12-{d:02}T10:00:00Z"),
                "statusCheckRollup": {"state": state}}})
        };
        let answer = json!({"data": {"repository": {
            "squashMergeAllowed": true, "mergeCommitAllowed": false, "rebaseMergeAllowed": false,
            "defaultBranchRef": {"name": "main", "branchProtectionRule": null},
            "merged": {"nodes": [
                {"number": 3, "title": "fix: a", "createdAt": "2026-12-02T10:00:00Z",
                 "mergedAt": "2026-12-04T10:00:00Z", "labels": {"nodes": [{"name": "bug"}]},
                 "reviews": {"totalCount": 1},
                 "commits": {"nodes": [commit(1, "FAILURE"), commit(3, "SUCCESS")]}},
                {"number": 5, "title": "b", "createdAt": "2026-12-05T10:00:00Z",
                 "mergedAt": "2026-12-06T10:00:00Z"}]},
            "pulls": {"totalCount": 0, "nodes": []},
            "issues": {"totalCount": 41, "nodes": [
                {"number": 9, "title": "Coupon\u{202e} twice\nor more", "bodyText": "x".repeat(900),
                 "createdAt": "2026-12-01T10:00:00Z", "updatedAt": "2026-12-07T10:00:00Z"}]},
            "releases": {"nodes": [{"tagName": "v1.2", "publishedAt": "2026-12-06T12:00:00Z",
                "isPrerelease": false}]},
        }}, "errors": [{"type": "FORBIDDEN"}]});
        let dir = tempfile::tempdir().unwrap();
        // Rules that this sign-in may not see are an error beside the rest.
        let gh = fake_gh(dir.path(), &format!("cat <<'X'\n{answer}\nX\nexit 1"));
        let s = ask(&gh, "acme/shop", None).unwrap();
        assert_eq!((s.branch.as_str(), s.reviews), ("main", None));
        assert_eq!(s.merges, ["squash"]);
        let merged: Vec<_> = s.merged.iter().map(|m| m.number).collect();
        assert_eq!(merged, [5, 3], "the newest first");
        let first = &s.merged[1];
        assert_eq!((first.later_commits, first.reviews), (1, 1));
        assert_eq!(
            (first.checks.as_str(), s.merged[0].checks.as_str()),
            ("green", "none")
        );
        assert_eq!(s.issues_all, 41);
        assert_eq!(
            s.issues[0].title, "Coupon twice or more",
            "nothing hidden, one line"
        );
        assert_eq!(s.issues[0].text.chars().count(), TEXT + 1);
        assert_eq!(s.releases[0].name, "v1.2");
        let calls = calls(dir.path());
        assert_eq!(calls.len(), 1);
        assert!(!format!("{calls:?}").contains("mutation"));
        assert!(
            ask(&gh, "a\"b/c", None).is_err(),
            "nothing else gets into the query"
        );
    }
}
