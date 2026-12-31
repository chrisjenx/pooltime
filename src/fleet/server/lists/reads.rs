//! Has each script that waits for the owner's yes read by a model on a machine, before or while they are asked
//! ([`crate::fleet::list::reading`]): one at a time for each list, whatever the list's assistant does. What
//! comes of it is noted on the change if that very script still waits. The script is run by nobody here.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::news::on_lists;
use super::{Head, ListError, ListStore, CHANGE};
use crate::fleet::agent::reads::LIMIT;
use crate::fleet::list::levels::Change;
use crate::fleet::list::reading::{to_read, Answer, Came, ToRead};
use crate::fleet::list::Whole;
use crate::fleet::proto::{capability, Command, CommandResult, MachineLocation};
use crate::fleet::server::FleetState;

/// How long the machine may take beside the model's own time.
const MORE: Duration = Duration::from_secs(30);

/// The lists that something is read for.
#[derive(Default)]
pub(super) struct Reads {
    busy: Mutex<HashSet<String>>,
}

/// Takes its list off the busy ones, however it ends.
struct Busy(Arc<Reads>, String);

impl Busy {
    fn on(reads: &Arc<Reads>, list: &str) -> Option<Busy> {
        let new = reads.locked().insert(list.to_owned());
        new.then(|| Busy(reads.clone(), list.to_owned()))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.locked().remove(&self.1);
    }
}

impl ListStore {
    /// The scripts that are to be read now, by list, and whether that list had enough of them today.
    fn unread(&self, now: u64) -> Result<Vec<(Head, Vec<ToRead>, bool)>, ListError> {
        let mut heads: BTreeMap<String, Head> = BTreeMap::new();
        for (head, _) in self.all()? {
            heads.insert(head.id.clone(), head);
        }
        let conn = self.conn();
        let mut q = conn.prepare("SELECT list, n, body FROM list_items WHERE kind = ?1")?;
        let rows = q.query_map([CHANGE], |r| {
            Ok((r.get(0)?, r.get::<_, i64>(1)? as u64, r.get(2)?))
        })?;
        let mut all: BTreeMap<String, Vec<(u64, Change)>> = BTreeMap::new();
        for row in rows {
            let (list, n, body): (String, u64, String) = row?;
            // One that this build can't read hides no other.
            if let Ok(c) = serde_json::from_str(&body) {
                all.entry(list).or_default().push((n, c));
            }
        }
        let one = |(list, changes): (String, Vec<(u64, Change)>)| {
            let (due, enough) = to_read(&changes, now);
            let head = heads.remove(&list).filter(|_| !due.is_empty())?;
            Some((head, due, enough))
        };
        Ok(all.into_iter().filter_map(one).collect())
    }
}

impl Reads {
    fn locked(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.busy.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Have what waits read: the first of each list. It answers once all that it began is over.
    pub async fn look(self: Arc<Self>, state: Arc<FleetState>, now: u64) {
        let all = on_lists(&state, move |l| l.unread(now)).await;
        let mut at_it = tokio::task::JoinSet::new();
        for (head, due, enough) in all.unwrap_or_default() {
            let Some(busy) = Busy::on(&self, &head.id) else {
                continue;
            };
            let state = state.clone();
            at_it.spawn(async move {
                let _busy = busy;
                one(&state, &head, due, enough, now).await;
            });
        }
        while at_it.join_next().await.is_some() {}
    }
}

async fn one(state: &FleetState, head: &Head, due: Vec<ToRead>, enough: bool, now: u64) {
    let Some(first) = due.first().cloned() else {
        return;
    };
    let digests = |all: &[ToRead]| all.iter().map(|w| w.digest.clone()).collect::<Vec<_>>();
    if first.is_over() {
        return note(state, head, digests(&[first]), Came::Down, now).await;
    }
    let machine = match reader(state, head, first.tries) {
        _ if enough => return note(state, head, digests(&due), Came::Enough, now).await,
        None => return note(state, head, digests(&due), Came::Nobody, now).await,
        Some(m) => m,
    };
    let (n, its) = (first.change, first.digest.clone());
    let begun = on_list(state, head, now, move |l| l.reads(n, &its, now)).await;
    if begun == Some(true) {
        let came = ask(state, head, &machine, &first).await;
        note(state, head, digests(&[first]), came, now).await;
    }
}

/// The machine that has a script of list `head` read: not the owner's own, nor the one with the assistant,
/// which may have written it, as long as there is another. After `tries` that failed the next one, if there are
/// several like it.
fn reader(state: &FleetState, head: &Head, tries: u8) -> Option<String> {
    let reg = state.registry();
    let all = reg.online_reports(Instant::now()).into_iter();
    let mut all: Vec<_> = all
        .filter(|r| r.capabilities.iter().any(|c| c == capability::SCRIPT_READS))
        .filter(|r| r.profiles.iter().any(|p| p.id == head.profile))
        .map(|r| {
            let own = r.location == Some(MachineLocation::Local);
            let its = head.machine.as_deref() == Some(r.machine.as_str());
            (own, its, r.machine.clone())
        })
        .collect();
    all.sort();
    let (own, its, _) = all.first()?.clone();
    all.retain(|m| (m.0, m.1) == (own, its));
    Some(all.swap_remove(usize::from(tries) % all.len()).2)
}

async fn ask(state: &FleetState, head: &Head, machine: &str, what: &ToRead) -> Came {
    let id = crate::util::random_hex(16);
    let command = Command::ReadScript {
        run: id.clone(),
        profile: head.profile.clone(),
        script: what.script.clone(),
        digest: what.digest.clone(),
    };
    let answer = state.call_quietly(machine, command, LIMIT + MORE).await;
    said(answer.ok(), &id, what)
}

/// What a machine's `answer` says of `what`, which it got as run `id`.
fn said(answer: Option<CommandResult>, id: &str, what: &ToRead) -> Came {
    let its = answer.filter(|a| a.ok).and_then(|a| a.read);
    match its.filter(|r| r.run == id && r.digest == what.digest) {
        Some(r) => Came::Said(Answer::of(&r.answer, &what.script)),
        None => Came::Down,
    }
}

async fn note(state: &FleetState, head: &Head, digests: Vec<String>, came: Came, now: u64) {
    on_list(state, head, now, move |l| {
        for its in &digests {
            l.read(its, &came, now);
        }
    })
    .await;
}

/// Change list `head` with `apply`; what that answered.
async fn on_list<T: Send + 'static>(
    state: &FleetState,
    head: &Head,
    now: u64,
    apply: impl FnOnce(&mut Whole) -> T + Send + 'static,
) -> Option<T> {
    let list = head.id.clone();
    let done = on_lists(state, move |l| {
        let who = ("pooltime", "read a script");
        l.change(&list, who, now, |_, l| Ok(apply(l)))
    });
    done.await.map(|(answered, _)| answered)
}

#[cfg(test)]
mod tests;
