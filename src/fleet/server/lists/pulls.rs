//! The open pull requests of a list's project that nobody goes on with, and what its requests wait for on
//! GitHub. A machine that has the project asks there, once an hour with one call, also across restarts of the
//! server; a call that fails counts as one.

use std::time::{Duration, Instant};

use rusqlite::{params, OptionalExtension, Transaction};

use super::news::on_lists;
use super::{json, Head, ListError, ListStore, DAY};
use crate::fleet::list::news::{links_to, Item, Kind};
use crate::fleet::list::{Question, Whole};
use crate::fleet::proto::{
    capability, valid_github_project, Command, FleetSession, OpenPull, Pulls, SessionInfo, Snapshot,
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
/// How long what GitHub said is good for: past that a pull request may long have moved.
const GOOD: u64 = 3 * EVERY;
/// From when a pull request stands still.
const STILL: u64 = DAY;
const WAIT: Duration = Duration::from_secs(60);
/// How the branches of the bots that make releases begin.
const RELEASES: [&str; 2] = ["release-please--", "changeset-release/"];

/// What is known from GitHub for a list.
#[derive(Default)]
pub(super) struct Known {
    asked_at: u64,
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
        said: said.and_then(|s| serde_json::from_str(&s).ok()),
    })
}

/// `owner/repo` of a list's project, where it is one on GitHub.
fn repo(project: &str) -> Option<String> {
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
    fn asks(&self, id: &str, now: u64) -> Result<bool, ListError> {
        let n = self.conn().execute(
            "INSERT INTO list_pulls (list, asked_at) VALUES (?1, ?2)
             ON CONFLICT (list) DO UPDATE SET asked_at = ?2 WHERE asked_at <= ?3",
            params![id, now as i64, now.saturating_sub(EVERY) as i64],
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
        let note = |_: &mut Head, l: &mut Whole| {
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

/// Have a machine ask GitHub for the list, where it is time.
pub(super) async fn ask(state: &FleetState, head: &Head, links: Vec<String>, now: u64) {
    let Some(repo) = repo(&head.project) else {
        return;
    };
    // Another one each time: one whose sign-in can't see the project doesn't stop it for good.
    let machine = {
        let reg = state.registry();
        let reports = reg.online_reports(Instant::now()).into_iter();
        let has = reports.filter(|r| {
            let asks = r.capabilities.iter().any(|c| c == capability::PULLS);
            let there = r.repos.iter().filter_map(|p| p.project.as_deref());
            let mut there = there.chain(r.sessions.iter().map(|s| s.project.as_str()));
            asks && there.any(|p| in_repo(p, &repo))
        });
        let mut has: Vec<String> = has.map(|r| r.machine.clone()).collect();
        has.sort();
        match has.len() {
            0 => return,
            n => has.swap_remove((now / EVERY) as usize % n),
        }
    };
    let id = head.id.clone();
    if on_lists(state, move |l| l.asks(&id, now)).await != Some(true) {
        return;
    }
    let command = Command::Pulls {
        project: repo,
        links,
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
            return;
        }
    };
    let id = head.id.clone();
    on_lists(state, move |l| l.said(&id, &said, now)).await;
}

/// Whether it is time to ask again.
pub(super) fn is_time(known: &Known, now: u64) -> bool {
    now.saturating_sub(known.asked_at) >= EVERY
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
