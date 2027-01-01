//! GitHub's event subscriptions that nobody needs any more. An account has 100 of them, for all its
//! sessions on all machines; each lasts a day, and `gh event listen` leaves the one it made behind when it
//! ends. Once they are used up it refuses every wait ("Subscription limit exceeded"). So while half of
//! them are taken, those of pull requests that are merged or closed go.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

use crate::fleet::claude::pr_status::{
    ask_gh, failure_reason, parse_url, query, run_gh_to_end, PER_QUERY,
};

/// With fewer than this there is room, and none is touched.
const CROWDED: usize = 50;

#[derive(Debug, Deserialize)]
struct Subscription {
    id: String,
    #[serde(rename = "resourceUrl")]
    resource: String,
}

/// Delete them. How many went, or why it can't be told. Blocking.
pub fn tidy(gh: &Path) -> Result<usize, String> {
    let list = [
        "event",
        "subscription",
        "list",
        "-L",
        "200",
        "--json",
        "id,resourceUrl",
    ];
    let all: Vec<Subscription> = ask_gh(gh, &list, None, |out, err| {
        serde_json::from_str(out).map_err(|_| failure_reason(&format!("{out}\n{err}")))
    })?;
    if all.len() < CROWDED {
        return Ok(0);
    }
    let mut asked: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    for (repo, n) in all.iter().filter_map(|s| parse_url(&s.resource)) {
        let numbers = asked.entry(repo).or_default();
        if !numbers.contains(&n) {
            numbers.push(n);
        }
    }
    let mut over = std::collections::HashSet::new();
    for (repo, numbers) in &asked {
        for some in numbers.chunks(PER_QUERY) {
            // One that GitHub doesn't know, or can't show, stays.
            let found = query(gh, repo, some, None)?;
            let ended = |s: &str| matches!(s, "merged" | "closed");
            over.extend(
                (found.into_iter())
                    .filter(|(_, k)| ended(&k.state))
                    .map(|(n, _)| (repo.clone(), n)),
            );
        }
    }
    let mut gone = 0;
    for s in all {
        if !parse_url(&s.resource).is_some_and(|of| over.contains(&of)) {
            continue;
        }
        let delete = ["event", "subscription", "delete", &s.id];
        match run_gh_to_end(gh, &delete, None)? {
            (Some(0), ..) => gone += 1,
            // Another machine's agent was first.
            (_, _, err) if err.contains("was not found") || err.contains("HTTP 404") => {}
            (_, out, err) => return Err(failure_reason(&format!("{out}\n{err}"))),
        }
    }
    Ok(gone)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::claude::pr_status::tests::{calls, fake_gh};

    /// `n` subscriptions: every odd one's pull request is merged, and one is for something else.
    fn gh(dir: &Path, n: usize) -> std::path::PathBuf {
        let sub = |i: usize, url: String| format!(r#"{{"id":"sub_{i}","resourceUrl":"{url}"}}"#);
        let mut subs: Vec<String> = (1..n)
            .map(|i| sub(i, format!("https://github.com/acme/app/pull/{i}")))
            .collect();
        subs.push(sub(n, "https://github.com/acme/app/issues/1".into()));
        std::fs::write(dir.join("subs"), format!("[{}]", subs.join(","))).unwrap();
        for (file, range) in [("first", 1..51), ("rest", 51..n.max(51))] {
            let prs: Vec<String> = range
                .map(|i| {
                    let state = if i % 2 == 1 { "MERGED" } else { "OPEN" };
                    format!(
                        r#""p{i}":{{"number":{i},"title":"T","state":"{state}","isDraft":false}}"#
                    )
                })
                .collect();
            let all = format!(r#"{{"data":{{"repository":{{{}}}}}}}"#, prs.join(","));
            std::fs::write(dir.join(file), all).unwrap();
        }
        fake_gh(
            dir,
            &format!(
                "cd '{}'\ncase \"$*\" in\n  *'subscription list'*) cat subs;;\n  *graphql*p1:*) cat first;;\n  \
                 *graphql*) cat rest;;\n  *sub_3) echo 'subscription sub_3 was not found; it may have expired or been deleted' >&2; exit 1;;\nesac",
                dir.display()
            ),
        )
    }

    #[test]
    fn those_of_pull_requests_that_are_over_go() {
        let dir = tempfile::tempdir().unwrap();
        let gh = gh(dir.path(), 60);
        // 30 odd ones, of which another machine took one.
        assert_eq!(tidy(&gh), Ok(29));
        let calls = calls(dir.path());
        let deleted: Vec<_> = (calls.iter())
            .filter_map(|c| c.strip_prefix("event subscription delete sub_"))
            .collect();
        assert_eq!(deleted.len(), 30);
        assert!(deleted.iter().all(|i| i.parse::<u32>().unwrap() % 2 == 1));
        assert_eq!(calls.iter().filter(|c| c.contains("graphql")).count(), 2);
    }

    #[test]
    fn with_room_left_none_is_touched() {
        let dir = tempfile::tempdir().unwrap();
        let gh = gh(dir.path(), CROWDED - 1);
        assert_eq!(tidy(&gh), Ok(0));
        assert_eq!(calls(dir.path()).len(), 1);
        // A `gh` from before subscriptions, or an account without them.
        let dir = tempfile::tempdir().unwrap();
        let old = fake_gh(dir.path(), "echo 'unknown command \"event\"' >&2; exit 1");
        assert!(tidy(&old).is_err());
        assert_eq!(calls(dir.path()).len(), 1);
    }
}
