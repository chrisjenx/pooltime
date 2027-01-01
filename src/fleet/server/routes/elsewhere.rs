//! A file that the machine asked for doesn't have, found on the machine it is on.
//!
//! A path travels from one session to another as plain words: an assistant shows its owner another
//! session's question, or repeats a link, while the file lies where that other session runs. A view
//! knows only the session it shows, so it asks that one's machine. When there is no such file
//! there, the machines are asked where a session's own folder holds the path.

use std::time::{Duration, Instant};

use futures_util::stream::{FuturesUnordered, StreamExt};

use super::super::FleetState;
use super::CallError;
use crate::fleet::proto::{Command, CommandResult, FleetSession, Snapshot};

/// Longest the other machines are waited for.
const WAIT: Duration = Duration::from_secs(25);

/// Longest for the machine asked and the others together: a view gives up at 70 s, and should
/// hear why before.
const IN_ALL: Duration = Duration::from_secs(65);

/// Once a machine has the file, how long a likelier one may still take to say that it does too.
const GRACE: Duration = Duration::from_secs(2);

/// Whether an agent's refusal says that it has no such file (and not that it may not send it, or
/// that several could be meant).
pub(super) fn is_missing(error: &str) -> bool {
    error.starts_with("no file ") && !error.contains("which is ambiguous")
}

/// A machine that may have the file, by the session whose folder holds its path.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Place {
    machine: String,
    session: String,
    offline: bool,
}

/// `path` without the home folder it starts with (`~/x`, `/Users/me/x` and `/home/me/x` are all
/// `x`), as the same folder may be written either way. `None` for a path outside a home folder.
fn in_home(path: &str) -> Option<&str> {
    if let Some(rest) = path.strip_prefix("~/") {
        return Some(rest);
    }
    let rest = path
        .strip_prefix("/Users/")
        .or_else(|| path.strip_prefix("/home/"))?;
    rest.split_once('/').map(|(_, rest)| rest)
}

/// Whether `path` lies in `folder`: a real folder, not a whole home or disk.
fn holds(folder: &str, path: &str) -> bool {
    let under = |folder: &str, path: &str| {
        let folder = folder.trim_end_matches('/');
        !folder.is_empty()
            && path
                .strip_prefix(folder)
                .is_some_and(|rest| rest.starts_with('/'))
    };
    if path.starts_with("~/") || folder.starts_with("~/") {
        return matches!((in_home(folder), in_home(path)), (Some(f), Some(p)) if under(f, p));
    }
    let home = (folder.starts_with("/Users/") || folder.starts_with("/home/"))
        && in_home(folder).is_none_or(str::is_empty);
    !home && under(folder, path)
}

/// How deep a folder is, whatever the home folder it is in is called on that machine.
fn depth(folder: &str) -> usize {
    let folder = folder.trim_end_matches('/');
    in_home(folder).unwrap_or(folder).len()
}

/// How closely `s` is tied to `path`: the [`depth`] of its folder that holds it, the most for its own
/// job folder; `None` when it has nothing to do with it.
pub(super) fn closeness(s: &FleetSession, path: &str) -> Option<usize> {
    let job = &s.info.job_id;
    if !job.is_empty() && path.contains(&format!("/jobs/{job}/")) {
        return Some(usize::MAX);
    }
    [&s.info.cwd, &s.info.project_dir]
        .into_iter()
        .filter(|f| holds(f, path))
        .map(|f| depth(f))
        .max()
}

/// The folder of the git worktree that `path` lies in (`…/.claude/worktrees/NAME`), whose name is
/// not used twice as a checkout's own path is.
fn worktree(path: &str) -> Option<&str> {
    const IN: &str = "/.claude/worktrees/";
    let start = path.rfind(IN)? + IN.len();
    let name = path[start..].find('/')?;
    Some(&path[..start + name])
}

/// The machines other than `asked` that may have `path`, the likeliest first, each once.
///
/// The same checkout has the same path on many machines, and an old `report.png` in another one is
/// not the file that was meant: a path that is as much a session's of `asked` is not looked for.
fn places(snap: &Snapshot, asked: &str, path: &str) -> Vec<Place> {
    // `..` would climb out of the folder that seems to hold it.
    if path.split('/').any(|part| part == "..") {
        return Vec::new();
    }
    let own = snap
        .sessions
        .iter()
        .filter(|s| s.machine == asked)
        .filter_map(|s| closeness(s, path))
        .max()
        // In a worktree that no session there works in, its checkout says nothing.
        .filter(|own| worktree(path).is_none_or(|w| *own >= depth(w)));
    let mut found: Vec<(usize, Place)> = snap
        .sessions
        .iter()
        .map(|s| (s, false))
        .chain(snap.offline_sessions.iter().map(|s| (s, true)))
        .filter(|(s, _)| s.machine != asked)
        .filter_map(|(s, offline)| {
            let place = Place {
                machine: s.machine.clone(),
                session: s.info.session_id.clone(),
                offline,
            };
            Some((closeness(s, path)?, place))
        })
        .filter(|(close, _)| own.is_none_or(|own| *close > own))
        .collect();
    found.sort_by(|(a, _), (b, _)| b.cmp(a));
    let mut out: Vec<Place> = Vec::new();
    for (_, place) in found {
        if out.iter().all(|p| p.machine != place.machine) {
            out.push(place);
        }
    }
    out
}

/// A file from another machine than the one asked.
pub(super) struct Found {
    pub(super) machine: String,
    /// The session it was read for: what a page names opens for this one.
    pub(super) session: String,
    pub(super) result: CommandResult,
}

/// `path` from another machine than `asked`, which has no such file, as part of a request that came
/// at `since`; else what to tell whoever asked, with every machine it was looked for on.
pub(super) async fn read(
    state: &FleetState,
    asked: &str,
    path: &str,
    span: (Option<u64>, Option<u64>),
    since: Instant,
) -> Result<Found, String> {
    let wait = WAIT.min(IN_ALL.saturating_sub(since.elapsed()));
    let mut looked = vec![asked.to_owned()];
    let mut silent: Vec<String> = Vec::new();
    let mut refused = None;
    let mut asking: FuturesUnordered<_> = FuturesUnordered::new();
    // The places that have not answered yet.
    let mut open = std::collections::BTreeSet::new();
    for (at, p) in places(&state.snapshot(), asked, path)
        .into_iter()
        .enumerate()
    {
        if p.offline {
            silent.push(format!("{}, which may have it, is offline", p.machine));
            continue;
        }
        let command = Command::ReadFile {
            path: path.to_owned(),
            session_id: Some(p.session.clone()),
            offset: span.0,
            len: span.1,
        };
        open.insert(at);
        asking.push(async move {
            let got = state.call(&p.machine, command, wait).await;
            (at, p, got)
        });
    }
    // All are asked at once; the likeliest one that has it wins, unless it is slow to say so.
    let mut best: Option<(usize, Found)> = None;
    let mut until = tokio::time::Instant::now() + wait + GRACE;
    while let Ok(Some((at, p, got))) = tokio::time::timeout_at(until, asking.next()).await {
        open.remove(&at);
        let machine = p.machine;
        match got {
            // Another file of that name is not the one that was meant.
            Ok(result) if result.ok && result.path.as_deref().is_none_or(str::is_empty) => {
                if best.is_none() {
                    until = tokio::time::Instant::now() + GRACE;
                }
                if best.as_ref().is_none_or(|(b, _)| at < *b) {
                    let session = p.session;
                    best = Some((
                        at,
                        Found {
                            machine,
                            session,
                            result,
                        },
                    ));
                }
            }
            Ok(r) => match r.error.filter(|e| !r.ok && !e.starts_with("no file ")) {
                Some(e) => {
                    refused.get_or_insert(format!("{machine}: {e}"));
                }
                None => looked.push(machine),
            },
            Err(CallError::Timeout) => {
                silent.push(format!("{machine}, which may have it, did not answer"));
            }
            Err(CallError::Enqueue(e)) => silent.push(format!("{machine} may have it, but {e}")),
        }
        // Only a likelier one is worth waiting for.
        if let Some((b, _)) = &best {
            if open.first().is_none_or(|next| next > b) {
                break;
            }
        }
    }
    if let Some((_, found)) = best {
        return Ok(found);
    }
    // That machine has it, and says why it doesn't send it.
    if let Some(e) = refused {
        return Err(e);
    }
    looked[1..].sort();
    let mut said = format!("no file on {} at {path}", looked.join(" or "));
    for s in silent {
        said += &format!("; {s}");
    }
    Err(said)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::SessionInfo;

    fn session(machine: &str, id: &str, cwd: &str, project_dir: &str) -> FleetSession {
        FleetSession {
            machine: machine.into(),
            info: SessionInfo {
                session_id: id.into(),
                job_id: format!("job-{id}"),
                cwd: cwd.into(),
                project_dir: project_dir.into(),
                ..Default::default()
            },
            placement: None,
            offline_since: None,
        }
    }

    fn names(snap: &Snapshot, path: &str) -> Vec<String> {
        places(snap, "mini-1", path)
            .into_iter()
            .map(|p| format!("{} {}", p.machine, p.session))
            .collect()
    }

    #[test]
    fn a_path_is_looked_for_where_a_sessions_folder_holds_it() {
        let snap = Snapshot {
            sessions: vec![
                session("mini-1", "asked", "/Users/me/git", ""),
                session("mini-2", "near", "/Users/me/git/app", ""),
                session(
                    "mini-3",
                    "in-it",
                    "/Users/me/git/app/wt/a/",
                    "/Users/me/git/app",
                ),
                session("mini-3", "beside", "/Users/me/git/app/wt/ab", ""),
                session("mini-4", "home", "/Users/me", "/"),
                session("mini-5", "other", "/Users/me/git/shop", ""),
            ],
            offline_sessions: vec![session("laptop", "away", "/Users/me/git/app", "")],
            ..Default::default()
        };
        // The closest folder first; never the machine that was asked, nor one for a whole home.
        let all = vec!["mini-3 in-it", "mini-2 near", "laptop away"];
        assert_eq!(names(&snap, "/Users/me/git/app/wt/a/shot.png"), all);
        assert_eq!(names(&snap, "~/git/app/wt/a/shot.png"), all);
        assert_eq!(names(&snap, "/tmp/shot.png"), Vec::<String>::new());
        assert_eq!(names(&snap, "~/shot.png"), Vec::<String>::new());
        assert_eq!(
            names(&snap, "/Users/me/git/shop/../../x.png"),
            Vec::<String>::new()
        );
        // A session's job folder is its own, wherever it works.
        assert_eq!(
            names(&snap, "/Users/me/.claude/jobs/job-other/tmp/1.png"),
            vec!["mini-5 other"]
        );
    }

    #[test]
    fn the_same_checkout_on_another_machine_is_not_asked_for_a_sessions_own_file() {
        let repo = "/Users/me/git/app";
        let wt = "/Users/me/git/app/.claude/worktrees/";
        let snap = Snapshot {
            sessions: vec![
                session("mini-1", "asked", &format!("{wt}home"), repo),
                session("mini-2", "same", repo, ""),
                session("mini-3", "asks", &format!("{wt}bridge"), repo),
            ],
            ..Default::default()
        };
        assert_eq!(
            names(&snap, &format!("{repo}/report.png")),
            Vec::<String>::new()
        );
        assert_eq!(
            names(&snap, &format!("{wt}home/.scratch/1.png")),
            Vec::<String>::new()
        );
        // Nor does a longer name of the home folder make it a closer one.
        let long = Snapshot {
            sessions: vec![
                session("mini-1", "asked", "/home/me/git/app", ""),
                session("mini-2", "same", "/Users/example/git/app", ""),
            ],
            ..Default::default()
        };
        assert_eq!(names(&long, "~/git/app/report.png"), Vec::<String>::new());
        // Another session's worktree, and one that a subagent made.
        assert_eq!(
            names(&snap, &format!("{wt}bridge/.scratch/1.png")),
            vec!["mini-3 asks", "mini-2 same"]
        );
        assert_eq!(
            names(&snap, &format!("{wt}agent-1/1.png")),
            vec!["mini-2 same", "mini-3 asks"]
        );
    }

    #[test]
    fn only_a_file_that_is_not_there_is_looked_for_elsewhere() {
        assert!(is_missing("no file at /a/b.png"));
        assert!(is_missing(
            "no file named b.png in /a or mentioned in this session"
        ));
        assert!(!is_missing("refused: sensitive file /a/.env"));
        assert!(!is_missing(
            "no file named b.png in /a or mentioned in this session; 2 files in its repo end \
             with b.png, which is ambiguous (x/b.png, y/b.png)"
        ));
    }
}
