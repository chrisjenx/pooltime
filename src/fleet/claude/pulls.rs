//! What GitHub says of a project's open pull requests, for the assistant that follows them up: one call
//! for all of it. Only numbers, times and branches: what others wrote there stays there.

use std::fmt::Write as _;
use std::path::Path;

use serde_json::Value;

use super::pr_status::{ask_gh, failure_reason, FAILED, NOT_SEEN};
use super::state::parse_iso_ms;
use crate::fleet::proto::{valid_github_project, OpenPull, Pulls};
use crate::secrets::Secret;

/// How many links are asked about at most.
pub const MOST_LINKS: usize = 50;

/// How many pull requests are asked for, and how many when GitHub gives up on that: it does where many of
/// them are long.
const PAGES: [usize; 2] = [100, 25];

const WHO: &str = "{__typename login}";

/// `owner/repo` and the number of the pull request or issue at `link`.
pub fn item(link: &str) -> Option<(String, u64)> {
    let rest = link.strip_prefix("https://github.com/")?;
    let mut parts = rest.split(['/', '?', '#']);
    let project = format!("{}/{}", parts.next()?, parts.next()?);
    let sort = parts.next()?;
    let number = parts.next()?.parse().ok()?;
    let ok = valid_github_project(&project) && matches!(sort, "pull" | "issues");
    ok.then_some((project, number))
}

fn repository(project: &str) -> String {
    let (owner, name) = project.split_once('/').unwrap_or((project, ""));
    format!("repository(owner:\"{owner}\",name:\"{name}\")")
}

fn query(project: &str, links: &[(String, u64)], page: usize) -> String {
    let events: String = [
        "ReadyForReviewEvent",
        "ConvertToDraftEvent",
        "ReopenedEvent",
        "RenamedTitleEvent",
    ]
    .map(|e| format!(" ...on {e}{{createdAt actor{WHO}}}"))
    .concat();
    let mut q = format!(
        "query{{{}{{latestRelease{{publishedAt}} pullRequests(states:OPEN,first:{page},\
         orderBy:{{field:UPDATED_AT,direction:ASC}}){{pageInfo{{hasNextPage}} nodes{{\
         number isDraft isCrossRepository createdAt lastEditedAt editor{WHO} headRefName \
         commits(last:30){{nodes{{commit{{committedDate parents(first:2){{totalCount}} \
         author{{name user{{login}}}}}}}}}} \
         comments(last:20){{nodes{{createdAt author{WHO}}}}} \
         reviews(last:20){{nodes{{createdAt author{WHO}}}}} \
         timelineItems(last:20,itemTypes:[READY_FOR_REVIEW_EVENT,CONVERT_TO_DRAFT_EVENT,\
         REOPENED_EVENT,RENAMED_TITLE_EVENT]){{nodes{{{events}}}}}}}}}}}",
        repository(project)
    );
    for (i, (project, n)) in links.iter().enumerate() {
        let _ = write!(
            q,
            " l{i}:{}{{issueOrPullRequest(number:{n}){{...on Issue{{state}} ...on PullRequest{{state}}}}}}",
            repository(project)
        );
    }
    q.push('}');
    q
}

fn bot(who: &Value) -> bool {
    let login = who["login"].as_str().unwrap_or_default();
    who["__typename"] == "Bot" || login.ends_with("[bot]")
}

/// When somebody last moved it: a commit, a comment, a review, another title or text, ready or draft.
/// Not what a bot does, nor a merge of the main branch.
fn moved_at(p: &Value) -> u64 {
    let at = |v: &Value| v.as_str().and_then(parse_iso_ms);
    let nodes = |key: &str| p[key]["nodes"].as_array().into_iter().flatten();
    let commits = nodes("commits").map(|c| &c["commit"]).filter(|c| {
        let by = &c["author"];
        let named = by["name"].as_str().unwrap_or_default();
        c["parents"]["totalCount"].as_u64() < Some(2)
            && !bot(&by["user"])
            && !named.ends_with("[bot]")
    });
    let said = nodes("comments").chain(nodes("reviews"));
    let said = said.filter(|c| !bot(&c["author"]));
    let events = nodes("timelineItems").filter(|e| !bot(&e["actor"]));
    let edited = (!bot(&p["editor"])).then_some(&p["lastEditedAt"]);
    (commits.map(|c| &c["committedDate"]))
        .chain(said.chain(events).map(|x| &x["createdAt"]))
        .chain(edited)
        .chain([&p["createdAt"]])
        .filter_map(at)
        .max()
        .unwrap_or_default()
}

/// What `gh api graphql` printed: a link that isn't there is an error beside the rest.
fn read(links: &[String], out: &str, err: &str) -> Result<Pulls, String> {
    let v: Value = serde_json::from_str(out).unwrap_or(Value::Null);
    let data = &v["data"];
    let Some(open) = data["repository"]["pullRequests"]["nodes"].as_array() else {
        return Err(match data["repository"].is_null() && data.is_object() {
            true => NOT_SEEN.into(),
            false => failure_reason(&format!("{out}\n{err}")),
        });
    };
    let one = |p: &Value| {
        let own = p["isCrossRepository"] == false;
        Some(OpenPull {
            number: p["number"].as_u64()?,
            moved_at: moved_at(p),
            draft: p["isDraft"] == true,
            branch: (p["headRefName"].as_str().filter(|_| own)).map(str::to_owned),
        })
    };
    let is_over = |i: usize| {
        let state = data[format!("l{i}")]["issueOrPullRequest"]["state"].as_str();
        matches!(state, Some("CLOSED" | "MERGED"))
    };
    let released = data["repository"]["latestRelease"]["publishedAt"].as_str();
    Ok(Pulls {
        open: open.iter().filter_map(one).collect(),
        all: data["repository"]["pullRequests"]["pageInfo"]["hasNextPage"] == false,
        over: (links.iter().enumerate())
            .filter(|(i, _)| is_over(*i))
            .map(|(_, l)| l.clone())
            .collect(),
        released_at: released.and_then(parse_iso_ms),
    })
}

/// Ask with `gh`. Blocking.
pub fn ask(
    gh: &Path,
    project: &str,
    links: &[String],
    signin: Option<&Secret>,
) -> Result<Pulls, String> {
    if !valid_github_project(project) {
        return Err("no project on GitHub".into());
    }
    let known = links.iter().filter_map(|l| Some((l.clone(), item(l)?)));
    let (links, items): (Vec<_>, Vec<_>) = known.take(MOST_LINKS).unzip();
    let ask = |page| {
        let q = format!("query={}", query(project, &items, page));
        ask_gh(gh, &["api", "graphql", "-f", &q], signin, |out, err| {
            read(&links, out, err)
        })
    };
    match ask(PAGES[0]) {
        Err(why) if why == FAILED => ask(PAGES[1]),
        said => said,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::pr_status::tests::{calls, fake_gh};
    use super::*;

    fn day(d: u8) -> String {
        format!("2026-12-{d:02}T10:00:00Z")
    }

    #[test]
    fn one_call_tells_what_stands_still_and_what_is_over() {
        let person = json!({"__typename": "User", "login": "acct-a"});
        let robot = json!({"__typename": "Bot", "login": "robot"});
        let commit = |d: u8, parents: u64, by: &str| {
            json!({"commit": {"committedDate": day(d), "parents": {"totalCount": parents},
                "author": {"name": by, "user": {"login": by}}}})
        };
        let pull = |n: u64| {
            json!({"number": n, "isDraft": n == 8, "isCrossRepository": n == 9, "createdAt": day(1),
                "lastEditedAt": null, "editor": null, "headRefName": format!("b{n}"),
                "commits": {"nodes": [commit(3, 1, "acct-a"), commit(20, 2, "acct-a"), commit(21, 1, "robot[bot]")]},
                "comments": {"nodes": [{"createdAt": day(22), "author": robot}]},
                "reviews": {"nodes": []},
                "timelineItems": {"nodes": [{"createdAt": day(4), "actor": person}]}})
        };
        let mut said = pull(9);
        said["comments"]["nodes"][0]["author"] = person.clone();
        let answer = json!({
            "data": {
                "repository": {"latestRelease": {"publishedAt": day(5)}, "pullRequests": {
                    "pageInfo": {"hasNextPage": false}, "nodes": [pull(7), pull(8), said]}},
                "l0": {"issueOrPullRequest": {"state": "MERGED"}},
                "l1": {"issueOrPullRequest": {"state": "OPEN"}},
                "l2": {"issueOrPullRequest": null},
            },
            "errors": [{"type": "NOT_FOUND"}],
        });
        let dir = tempfile::tempdir().unwrap();
        let gh = fake_gh(dir.path(), &format!("echo '{answer}'\nexit 1"));
        let links = [
            "https://github.com/acme/shop/pull/3",
            "https://github.com/acme/other/issues/4#issuecomment-1",
            "https://github.com/acme/shop/issues/99",
            "https://github.com/a\"b/c/pull/1",
        ]
        .map(str::to_owned);
        let got = ask(&gh, "acme/shop", &links, None).unwrap();
        let ms = |d: u8| parse_iso_ms(&day(d)).unwrap();
        let open: Vec<_> = (got.open.iter())
            .map(|p| (p.number, p.moved_at, p.draft, p.branch.as_deref()))
            .collect();
        let want = [
            (7, ms(4), false, Some("b7")),
            (8, ms(4), true, Some("b8")),
            (9, ms(22), false, None),
        ];
        assert_eq!(open, want);
        assert!(got.all);
        assert_eq!(got.over, links[..1]);
        assert_eq!(got.released_at, Some(ms(5)));
        let c = calls(dir.path());
        assert_eq!(c.len(), 1, "{c:?}");
        assert!(c[0]
            .contains(r#"l1:repository(owner:"acme",name:"other"){issueOrPullRequest(number:4)"#));
        assert!(!c[0].contains("l3"), "no such name goes into a query");
        let braces = |b: char| c[0].matches(b).count();
        assert_eq!(braces('{'), braces('}'));
        assert!(!c[0].contains("title") && !c[0].contains("body"));
    }

    #[test]
    fn a_call_that_fails_says_why() {
        let dir = tempfile::tempdir().unwrap();
        for (body, why) in [
            ("echo 'gh auth login' >&2; exit 4", "gh not signed in"),
            (
                "echo '{\"data\":{\"repository\":null},\"errors\":[]}'; exit 1",
                "can't be seen",
            ),
            ("echo 'API rate limit exceeded' >&2; exit 1", "rate limited"),
        ] {
            let gh = fake_gh(dir.path(), body);
            let got = ask(&gh, "acme/shop", &[], None).unwrap_err();
            assert!(got.contains(why), "{got}");
        }
        // One that GitHub gives up on is asked again for fewer; a sign-in that can't see it gives way.
        let page = json!({"pageInfo": {"hasNextPage": true}, "nodes": []});
        let answer = json!({"data": {"repository": {"pullRequests": page}}});
        let unseen = r#"{"data":{"repository":null}}"#;
        for body in [
            format!("case \"$*\" in *first:25,*) echo '{answer}';; *) echo 'gh: HTTP 502' >&2; exit 1;; esac"),
            format!("[ \"$GH_TOKEN\" = not-a-token ] && echo '{answer}' || echo '{unseen}'"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let gh = fake_gh(dir.path(), &body);
            let token = Secret::new("not-a-token");
            assert!(!ask(&gh, "acme/shop", &[], Some(&token)).unwrap().all);
            assert_eq!(calls(dir.path()).len(), 2);
        }
        let gh = Path::new("/nonexistent/gh");
        assert!(ask(gh, "~/shop", &[], None)
            .unwrap_err()
            .contains("no project"));
    }
}
