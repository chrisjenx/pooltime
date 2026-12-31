//! What the owner types in this machine's sessions, sent to the fleet server for an assistant's list
//! ([`crate::fleet::words`]). Only the sessions that the server named in its answer to a report are
//! read: without a list, none.
//!
//! `words.json` in the fleet folder says how far each was read and sent. It is no more than a short cut:
//! the server knows each row that it has, so a conversation is read anew without harm where the file is
//! gone, on another machine say. A session that is gone is read a last time.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::profiles::ProfileSet;
use super::runner::Link;
use crate::fleet::claude::transcript::job_transcript;
use crate::fleet::claude::typed::{self, started_by, Open, Read};
use crate::fleet::proto::SessionInfo;
use crate::fleet::retry;
use crate::fleet::words::{Heard, Wanted, PATH};

const FILE: &str = "words.json";
/// How often the transcripts are looked at.
const EVERY: Duration = Duration::from_secs(2);
/// How long after the server didn't answer it is tried again.
const AGAIN: Duration = Duration::from_secs(10);
const SEND: Duration = Duration::from_secs(5);
/// How long the removal of a session waits for its last words.
const LAST: Duration = Duration::from_secs(10);

/// How far a session was read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Place {
    list: String,
    since: u64,
    /// The profile's folder and the job, to find its transcript.
    dir: PathBuf,
    job: String,
    transcript: PathBuf,
    to: u64,
    mark: String,
    #[serde(skip_serializing_if = "Open::is_empty")]
    open: Open,
}

#[derive(Debug, Default)]
struct Known {
    places: BTreeMap<String, Place>,
    /// The sessions of the last report that a list wants. `None` before the first.
    wanted: Option<Vec<String>>,
    /// As it is in the file.
    saved: BTreeMap<String, Place>,
    loaded: bool,
}

/// The sessions that are read here.
#[derive(Debug, Default)]
pub struct Words {
    known: Mutex<Known>,
    /// One look at a time.
    turn: tokio::sync::Mutex<()>,
}

/// What came of sending the words of a session.
#[derive(Debug, PartialEq, Eq)]
enum Sent {
    /// All of them are there.
    All,
    /// No list wants them.
    Unwanted,
    /// The server didn't take these: later.
    Later,
    /// It can't be reached.
    Away,
}

impl Words {
    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn load(&self, state_dir: &Path) {
        let mut k = self.known();
        if !std::mem::replace(&mut k.loaded, true) {
            let file = std::fs::read(state_dir.join(FILE)).ok();
            let places: BTreeMap<String, Place> =
                (file.and_then(|f| serde_json::from_slice(&f).ok())).unwrap_or_default();
            k.saved.clone_from(&places);
            for (id, p) in places {
                k.places.entry(id).or_insert(p);
            }
        }
    }

    fn save(&self, state_dir: &Path) {
        let mut k = self.known();
        if k.places == k.saved {
            return;
        }
        let text = serde_json::to_vec(&k.places).unwrap_or_default();
        match crate::fsutil::atomic_write(&state_dir.join(FILE), &text, 0o600) {
            Ok(()) => k.saved = k.places.clone(),
            Err(e) => tracing::warn!("{FILE}: {e:#}"),
        }
    }

    /// What the server said to the last report, with the `sessions` in it.
    pub fn want(&self, wanted: Vec<Wanted>, sessions: &[SessionInfo], profiles: &ProfileSet) {
        let mut k = self.known();
        let mut ids = Vec::new();
        for w in wanted {
            let Some(s) = sessions.iter().find(|s| s.session_id == w.session) else {
                continue;
            };
            let p = s.profile.as_deref().map(|id| profiles.get(id));
            let Some(p) = p.unwrap_or(Some(profiles.default())) else {
                continue;
            };
            let place = k.places.entry(w.session.clone()).or_default();
            if place.list != w.list {
                *place = Place {
                    list: w.list,
                    ..Place::default()
                };
            }
            place.since = w.since;
            place.dir.clone_from(&p.dir);
            place.job.clone_from(&s.job_id);
            ids.push(w.session);
        }
        k.wanted = Some(ids);
    }

    /// Read the sessions and send what is new, until the agent stops.
    pub async fn run(&self, link: &Link, state_dir: &Path) {
        self.load(state_dir);
        loop {
            let wait = match self.look(link, state_dir).await {
                true => EVERY,
                false => AGAIN,
            };
            tokio::time::sleep(wait).await;
        }
    }

    /// One look at each session; `false` when the server didn't take all.
    async fn look(&self, link: &Link, state_dir: &Path) -> bool {
        let _turn = self.turn.lock().await;
        let (ids, wanted) = {
            let k = self.known();
            let Some(wanted) = k.wanted.clone() else {
                return true;
            };
            (k.places.keys().cloned().collect::<Vec<_>>(), wanted)
        };
        let mut answers = true;
        for id in ids {
            match self.send(link, &id).await {
                Sent::Away => {
                    answers = false;
                    break;
                }
                // Those of the other sessions may well go.
                Sent::Later => answers = false,
                // Gone, and all of it was sent; or the list is.
                Sent::All if !wanted.contains(&id) => self.forget(&id),
                Sent::Unwanted => self.forget(&id),
                Sent::All => {}
            }
        }
        self.save(state_dir);
        answers
    }

    fn forget(&self, id: &str) {
        let mut k = self.known();
        k.places.remove(id);
        if let Some(w) = &mut k.wanted {
            w.retain(|w| w != id);
        }
    }

    /// Send the last words of `session`, which is about to be removed. Waits for that, but not long.
    pub async fn last(&self, link: &Link, session: &str) {
        let send = async {
            let _turn = self.turn.lock().await;
            self.send(link, session).await
        };
        if let Ok(Sent::Later | Sent::Away) | Err(_) = tokio::time::timeout(LAST, send).await {
            tracing::warn!(%session, "the last words typed in it may not have reached its list");
        }
    }

    /// Send what is new in session `id`.
    async fn send(&self, link: &Link, id: &str) -> Sent {
        loop {
            let Some(place) = self.known().places.get(id).cloned() else {
                return Sent::All;
            };
            let (sid, p) = (id.to_owned(), place.clone());
            let read = tokio::task::spawn_blocking(move || next(&sid, p)).await;
            let Ok(Some((next, read))) = read else {
                return Sent::All;
            };
            let done = !read.more && read.typed.is_empty() && next.transcript == place.transcript;
            if !read.typed.is_empty() {
                let body = Heard {
                    session: id.to_owned(),
                    now: crate::util::now_ms(),
                    typed: read.typed,
                };
                let sent = link.send(reqwest::Method::POST, PATH, Some(&body), SEND);
                if let Err(e) = sent.await {
                    let status = retry::refused(&e).map(|r| r.status.as_u16());
                    if matches!(status, Some(403 | 404)) {
                        return Sent::Unwanted;
                    }
                    tracing::debug!(session = %id, "words not sent: {e:#}");
                    return match status {
                        Some(_) => Sent::Later,
                        None => Sent::Away,
                    };
                }
            }
            let mut k = self.known();
            if let Some(p) = k.places.get_mut(id).filter(|p| p.list == place.list) {
                (p.transcript, p.to) = (next.transcript, next.to);
                (p.mark, p.open) = (next.mark, next.open);
            }
            if done {
                return Sent::All;
            }
        }
    }
}

/// What is new in session `id`, and the place after it; `None` when it has no transcript. One that goes
/// on in another file is read to the end of the old one first.
fn next(id: &str, place: Place) -> Option<(Place, Read)> {
    let now = job_transcript(&place.dir, Some(&place.job), id);
    let old = place.transcript.clone();
    let len = |p: &Path| std::fs::metadata(p).map(|m| m.len()).ok();
    let known = !old.as_os_str().is_empty() && len(&old).is_some();
    let moved = now.as_ref().is_some_and(|n| *n != old);
    let read = |path: &Path, from: (u64, &str, &Open)| {
        let mut read = typed::read(path, from, place.since).ok()?;
        for t in read.typed.iter_mut().filter(|t| t.start.is_some()) {
            t.start = Some(started_by(&place.dir, &place.job, t.at));
        }
        Some(read)
    };
    let at = |path: PathBuf, r: &Read| Place {
        transcript: path,
        to: r.to,
        mark: r.mark.clone(),
        open: r.open.clone(),
        ..place.clone()
    };
    if known {
        if len(&old) == Some(place.to) && !moved {
            return Some((place, Read::default()));
        }
        let r = read(&old, (place.to, &place.mark, &place.open))?;
        if !moved || r.more || !r.typed.is_empty() {
            return Some((at(old, &r), r));
        }
    }
    let new = now?;
    let r = read(&new, (0, "", &Open::new()))?;
    Some((at(new, &r), r))
}

#[cfg(test)]
mod tests;
