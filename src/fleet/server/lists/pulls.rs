//! The open pull requests of a list's project that nobody goes on with, and what its requests wait for on
//! GitHub. A machine that has the project asks there, once an hour with one call, also across restarts of the
//! server; a call that fails counts as one. While a stage waits for one of pooltime's own checks
//! ([`crate::fleet::list::checks`]) it is asked every ten minutes, in the same call.

use std::time::{Duration, Instant};

use rusqlite::{params, OptionalExtension, Transaction};

use super::news::on_lists;
use super::{json, Head, ListError, ListStore, DAY};
use crate::fleet::claude::pulls::MOST_LINKS;
use crate::fleet::list::news::{links_to, Item, Kind};
use crate::fleet::list::{Question, Running, Whole};
use crate::fleet::proto::{
    capability, valid_github_project, Command, FleetSession, MachineLocation, MachineReport,
    OpenPull, Pulls, SessionInfo, Snapshot,
};
use crate::fleet::server::notices::plain;
use crate::fleet::server::FleetState;

pub(super) const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS list_pulls (
        list TEXT PRIMARY KEY,
        asked_at INTEGER NOT NULL,
        said_at INTEGER NOT NULL DEFAULT 0,
        said TEXT
    );";

const EVERY: u64 = 3600 * 1000;
/// While a check waits for it, as long as the last call was answered.
pub(super) const SOON: u64 = 10 * 60 * 1000;
/// How long what GitHub said is good for: past that a pull request may long have moved.
pub(super) const GOOD: u64 = 3 * EVERY;
/// From when a pull request stands still.
const STILL: u64 = DAY;
const WAIT: Duration = Duration::from_secs(60);
/// How the branches of the bots that make releases begin.
const RELEASES: [&str; 2] = ["release-please--", "changeset-release/"];

/// What is known from GitHub for a list.
#[derive(Clone, Default)]
pub(super) struct Known {
    asked_at: u64,
    /// The last call was answered.
    answered: bool,
    pub said: Option<Pulls>,
}

pub(super) fn known(tx: &Transaction<'_>, id: &str, now: u64) -> Result<Known, ListError> {
    let sql = "SELECT asked_at, said_at, said FROM list_pulls WHERE list = ?1";
    let row = tx.query_row(sql, [id], |r| {
        let ms = |i| Ok::<_, rusqlite::Error>(r.get::<_, i64>(i)? as u64);
        Ok((ms(0)?, ms(1)?, r.get::<_, Option<String>>(2)?))
    });
    let Some((asked_at, said_at, said)) = row.optional()? else {
        return Ok(Known::default());
    };
    let said = said.filter(|_| now.saturating_sub(said_at) < GOOD);
    Ok(Known {
        asked_at,
        answered: said_at >= asked_at,
        said: said.and_then(|s| serde_json::from_str(&s).ok()),
    })
}

/// `owner/repo` of a list's project, where it is one on GitHub.
pub(super) fn repo(project: &str) -> Option<String> {
    let mut parts = project.split('/');
    let repo = format!("{}/{}", parts.next()?, parts.next()?);
    valid_github_project(&repo).then_some(repo)
}

/// Whether `project` is `repo` or a folder in it.
fn in_repo(project: &str, repo: &str) -> bool {
    let start = project.get(..repo.len());
    start.is_some_and(|s| s.eq_ignore_ascii_case(repo))
        && matches!(project.as_bytes().get(repo.len()), None | Some(b'/'))
}

/// What the open requests of `l` wait for and nobody has seen to be over.
pub(super) fn waited_for(l: &Whole) -> Vec<String> {
    let open = l.requests.values().filter(|r| r.closed_at.is_none());
    let mut all: Vec<String> = (open.filter_map(|r| r.next.as_ref()))
        .flat_map(|n| n.after.iter().filter(|a| !n.over.contains_key(*a)))
        .filter(|a| a.starts_with("https://"))
        .cloned()
        .collect();
    all.sort();
    all.dedup();
    all
}

/// The links that GitHub is asked about: what requests wait for, and what their checks are about; and
/// those of them for which a release matters. Where they are too many, others come first each time.
fn links(l: &Whole, now: u64) -> (Vec<String>, Vec<String>) {
    let (mut all, mut released) = (waited_for(l), Vec::new());
    all.truncate(MOST_LINKS / 2);
    let (mut waiting, passed): (Vec<_>, Vec<_>) = l.to_ask().into_iter().partition(|r| r.0);
    if !waiting.is_empty() {
        let first = (now / SOON) as usize % waiting.len();
        waiting.rotate_left(first);
    }
    for (_, its, release) in waiting.into_iter().chain(passed) {
        // All links of a request, or none: some say nothing of the whole.
        let new: Vec<_> = its.iter().filter(|l| !all.contains(l)).cloned().collect();
        if all.len() + new.len() > MOST_LINKS {
            continue;
        }
        all.extend(new);
        if release {
            released.extend(its);
        }
    }
    (all, released)
}

/// Those of them that a session's own pull requests say are over: known at once, without asking.
pub(super) fn seen_over(snap: &Snapshot, l: &Whole) -> Vec<String> {
    let all = snap.sessions.iter().chain(&snap.offline_sessions);
    let over: Vec<&str> = (all.flat_map(|s| &s.info.prs))
        .filter(|p| matches!(p.state.as_str(), "merged" | "closed"))
        .map(|p| p.url.as_str())
        .collect();
    let mut waited = waited_for(l);
    waited.retain(|a| {
        let link = std::slice::from_ref(a);
        over.iter().any(|url| links_to(link, url))
    });
    waited
}

impl ListStore {
    /// Note that GitHub is asked for list `id` now. False where somebody else just did.
    fn asks(&self, id: &str, every: u64, now: u64) -> Result<bool, ListError> {
        let n = self.conn().execute(
            "INSERT INTO list_pulls (list, asked_at) VALUES (?1, ?2)
             ON CONFLICT (list) DO UPDATE SET asked_at = ?2 WHERE asked_at <= ?3",
            params![id, now as i64, now.saturating_sub(every) as i64],
        )?;
        Ok(n > 0)
    }

    fn said(&self, id: &str, said: &Pulls, now: u64) -> Result<(), ListError> {
        let sql = "UPDATE list_pulls SET said_at = ?2, said = ?3 WHERE list = ?1";
        self.conn()
            .execute(sql, params![id, now as i64, json(said)?])?;
        self.see_over(id, &said.over, Some(said), now)
    }

    /// Note on list `id` that `over` are over, and what else GitHub `said`.
    pub(super) fn see_over(
        &self,
        id: &str,
        over: &[String],
        said: Option<&Pulls>,
        now: u64,
    ) -> Result<(), ListError> {
        let released = said.and_then(|s| s.released_at);
        let note = |h: &mut Head, l: &mut Whole| {
            let links = said.and_then(|s| s.links.as_ref());
            if let Some(links) = links.filter(|_| l.about.running == Running::On) {
                l.see_facts(links, &repo(&h.project).unwrap_or_default(), now);
            }
            let open = l.requests.values_mut().filter(|r| r.closed_at.is_none());
            for n in open.filter_map(|r| r.next.as_mut()) {
                for a in &n.after {
                    let out = a == "release" && n.said_at.is_some_and(|at| released > Some(at));
                    if out || over.contains(a) {
                        n.over.entry(a.clone()).or_insert(now);
                    }
                }
            }
            if let Some(said) = said {
                let as_it_was = |(name, left): (&String, &crate::fleet::list::Leaves)| {
                    let its = said.open.iter().find(|p| format!("#{}", p.number) == *name);
                    its.map_or(!said.all, |p| p.moved_at <= left.at)
                };
                l.about.leaves.retain(|name, left| as_it_was((name, left)));
            }
            Ok(())
        };
        self.change(id, ("server", "looked at GitHub"), now, note)?;
        Ok(())
    }
}

/// The machines that are up, have `repo` and can do `what`, or why there is none: each with whether the
/// owner works at it, those last. `sessions`: one that has a session in it will do.
pub(super) fn who_has(
    state: &FleetState,
    repo: &str,
    what: &str,
    sessions: bool,
) -> Result<Vec<(bool, String)>, String> {
    let reg = state.registry();
    let has = |r: &&MachineReport| {
        let there = r.repos.iter().filter_map(|p| p.project.as_deref());
        let at_it = r.sessions.iter().map(|s| s.project.as_str());
        let mut there = there.chain(at_it.filter(|_| sessions));
        there.any(|p| in_repo(p, repo))
    };
    let all: Vec<_> = (reg.online_reports(Instant::now()).into_iter())
        .filter(has)
        .collect();
    let able = |r: &&&MachineReport| r.capabilities.iter().any(|c| c == what);
    let mut names: Vec<_> = (all.iter().filter(able))
        // One that nobody works at comes first.
        .map(|r| {
            (
                r.location == Some(MachineLocation::Local),
                r.machine.clone(),
            )
        })
        .collect();
    names.sort();
    let mut old: Vec<&str> = all.iter().map(|r| r.machine.as_str()).collect();
    old.sort();
    match (names.is_empty(), old.is_empty()) {
        (false, _) => Ok(names),
        (true, true) => Err(format!("no machine that is up has {repo}")),
        (true, false) => Err(too_old(&old.join(", "))),
    }
}

fn too_old(machines: &str) -> String {
    format!("the pooltime on {machines} is too old to run checks: update it")
}

/// Change list `head` with `note`, where that changes anything of it as it `was`.
pub(super) async fn note(
    state: &FleetState,
    head: &Head,
    was: &Whole,
    note: impl Fn(&mut Whole) + Send + 'static,
) {
    let mut now = was.clone();
    note(&mut now);
    if now == *was {
        return;
    }
    let (id, at) = (head.id.clone(), crate::util::now_ms());
    let apply = move |_: &mut Head, l: &mut Whole| {
        if l.about.running == Running::On {
            note(l);
        }
        Ok(())
    };
    on_lists(state, move |l| {
        l.change(&id, ("server", "looked at a check"), at, apply)
    })
    .await;
}

/// Have a machine ask GitHub for the list, where it is time. What its checks wait for says so when none can.
pub(super) async fn ask(state: &FleetState, head: &Head, l: &Whole, known: &Known, now: u64) {
    let silent = |why: String| async move {
        // What was said a while ago is worth more than that nobody can be asked just now.
        if !tells_links(known) && l.waits_for_a_fact() {
            note(state, head, l, move |l| l.no_facts(&why, now)).await;
        }
    };
    let Some(repo) = repo(&head.project) else {
        return silent("the project of this list is not on GitHub".into()).await;
    };
    let (links, released) = links(l, now);
    let able = match !links.is_empty() || l.waits_for_a_fact() {
        false => Err(String::new()),
        true => who_has(state, &repo, capability::LIST_CHECKS, true),
    };
    let able = able.or_else(|_| who_has(state, &repo, capability::PULLS, true));
    // Another one each time: one whose sign-in can't see the project doesn't stop it for good.
    let machine = match able {
        Ok(mut has) => {
            has.sort_by(|a, b| a.1.cmp(&b.1));
            let n = (now / EVERY) as usize % has.len();
            has.swap_remove(n).1
        }
        Err(why) => return silent(why).await,
    };
    let (id, every) = (head.id.clone(), every(state, head, known, l));
    if on_lists(state, move |l| l.asks(&id, every, now)).await != Some(true) {
        return;
    }
    let command = Command::Pulls {
        project: repo,
        links,
        released,
        profile: head.profile.clone(),
    };
    let said = match state.call(&machine, command, WAIT).await {
        Ok(r) => r.pulls.filter(|_| r.ok).ok_or(r.error.unwrap_or_default()),
        Err(e) => Err(e.to_string()),
    };
    let said = match said {
        Ok(said) => said,
        Err(why) => {
            tracing::info!(list = %head.id, %machine, %why, "no word from GitHub for an assistant's list");
            return silent(format!("GitHub could not be asked on {machine}: {why}")).await;
        }
    };
    let (id, checks) = (head.id.clone(), said.links.is_some());
    on_lists(state, move |l| l.said(&id, &said, now)).await;
    if !checks {
        silent(too_old(&machine)).await;
    }
}

/// Whether the last answer says how each link stands: an older pooltime's doesn't.
fn tells_links(known: &Known) -> bool {
    known.said.as_ref().is_some_and(|s| s.links.is_some())
}

fn every(state: &FleetState, head: &Head, known: &Known, l: &Whole) -> u64 {
    // One that was updated since the last answer can say it now.
    let able = || {
        let repo = repo(&head.project);
        repo.is_some_and(|r| who_has(state, &r, capability::LIST_CHECKS, true).is_ok())
    };
    let waits = known.answered && l.to_ask().iter().any(|r| r.0);
    let soon = waits && (tells_links(known) || able());
    if soon {
        SOON
    } else {
        EVERY
    }
}

/// Whether it is time to ask again.
pub(super) fn is_time(state: &FleetState, head: &Head, known: &Known, l: &Whole, now: u64) -> bool {
    now.saturating_sub(known.asked_at) >= every(state, head, known, l)
}

/// The open pull requests that stand still, with nobody on them and nothing on the list about them.
pub(super) fn still(
    snap: &Snapshot,
    head: &Head,
    l: &Whole,
    said: &Pulls,
    at_work: impl Fn(&str) -> bool,
    now: u64,
) -> Vec<Item> {
    let Some(repo) = repo(&head.project) else {
        return Vec::new();
    };
    let of_release = |p: &OpenPull| {
        let branch = p.branch.as_deref().unwrap_or_default();
        RELEASES.iter().any(|r| branch.starts_with(r))
    };
    let open: Vec<_> = l
        .requests
        .values()
        .filter(|r| r.closed_at.is_none())
        .collect();
    let mut out = Vec::new();
    for p in &said.open {
        let (name, url) = (
            format!("#{}", p.number),
            format!("https://github.com/{repo}/pull/{}", p.number),
        );
        let left = l
            .about
            .leaves
            .get(&name)
            .is_some_and(|x| p.moved_at <= x.at);
        if left || of_release(p) || now.saturating_sub(p.moved_at) < STILL {
            continue;
        }
        // A request is followed up itself; and what the owner is asked about waits for them.
        if open.iter().any(|r| links_to(&r.links, &url))
            || l.questions
                .values()
                .any(|q| q.open() && asks_about(q, &url))
        {
            continue;
        }
        let same = |u: &str| u.eq_ignore_ascii_case(&url);
        let on_branch = |i: &SessionInfo| {
            let its = p.branch.is_some() && i.worktree_branch == p.branch;
            its && in_repo(&i.project, &repo)
        };
        // Conversations name many: the one it is at is the newest that is open. Of some a machine can't say
        // how they are; this one is open.
        let is_at = |i: &SessionInfo| {
            let open = |s: &str| matches!(s, "open" | "draft");
            let mut prs = i.prs.iter();
            let at = prs.find(|x| open(&x.state) || x.state.is_empty() && same(&x.url));
            on_branch(i) || at.is_some_and(|x| same(&x.url))
        };
        let has = |i: &SessionInfo| on_branch(i) || i.prs.iter().any(|x| same(&x.url));
        let with_job = |i: &SessionInfo| {
            let mut who = open.iter().flat_map(|r| &r.who);
            who.any(|w| w.id == i.session_id)
        };
        let all = || snap.sessions.iter().chain(&snap.offline_sessions);
        let taken = |s: &FleetSession| {
            let i = &s.info;
            let asks = i.dialog.is_some() && !i.dialog_ended || !i.prompt_hooks.is_empty();
            is_at(i) && (at_work(&i.session_id) || with_job(i)) || asks && has(i)
        };
        if all().any(taken) {
            continue;
        }
        let whose: Vec<_> = (all().filter(|s| is_at(&s.info)).take(3))
            .map(|s| format!("\"{}\"", plain(&s.info.name)))
            .collect();
        let days = match now.saturating_sub(p.moved_at) / DAY {
            1 => "a day".into(),
            n => format!("{n} days"),
        };
        out.push(Item {
            about: format!("pull:{}", p.number),
            which: p.moved_at.to_string(),
            kind: Kind::Still,
            since: p.moved_at + STILL,
            line: format!(
                "{url}{}: nothing was done on it for {days}, no session is on it{} and no request links it",
                if p.draft { " (draft)" } else { "" },
                match whose.is_empty() {
                    true => String::new(),
                    false => format!(" (last was {})", whose.join(", ")),
                },
            ),
        });
    }
    out
}

/// Whether question `q` names the pull request at `url`.
fn asks_about(q: &Question, url: &str) -> bool {
    let options = q.options.iter().flat_map(|o| [&o.label, &o.text]);
    let all = [&q.text, &q.why, &q.detail].into_iter().chain(options);
    let run = q.run.iter().map(|r| &r.text);
    let words = all.chain(run).flat_map(|t| t.split_whitespace());
    let words: Vec<String> = words.map(str::to_owned).collect();
    links_to(&words, url)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// All links of a request are asked about together, and each request has its turn.
    #[test]
    fn many_links_take_turns() {
        let mut l = Whole::default();
        let stage = json!([{"name": "out", "group": "done", "check": "in-release"}]);
        l.about.stages = serde_json::from_value(stage).unwrap();
        for n in 0..5u64 {
            let its: Vec<_> = (0..20)
                .map(|i| format!("https://github.com/acme/shop/pull/{}", n * 20 + i + 1))
                .collect();
            let r = json!({"title": "x", "words": "x", "asked_at": 1, "links": its});
            l.requests.insert(n + 1, serde_json::from_value(r).unwrap());
        }
        let mut seen = std::collections::HashSet::new();
        for turn in 0..5 {
            let (all, released) = links(&l, turn * SOON);
            assert_eq!((all.len(), released.len()), (40, 40));
            for r in l.requests.values() {
                let asked = r.links.iter().filter(|x| all.contains(x)).count();
                assert!(asked == 0 || asked == r.links.len());
            }
            seen.extend(all);
        }
        assert_eq!(seen.len(), 100);
    }
}
