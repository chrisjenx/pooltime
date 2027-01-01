//! What the sessions of a list's requests are at, for the state of each ([`crate::fleet::list::state`]):
//! by the same rules by which the assistant is told of them ([`super::news`]), so that a page never says
//! "stuck" of one that the assistant hears nothing of.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

use super::news::{desk_of, named, night, to_come, AWAY, OVER};
use super::{Head, ListError, ListStore};
use crate::fleet::list::checks::says;
use crate::fleet::list::news::{Told, IDLE};
use crate::fleet::list::open::{Kind, Open};
use crate::fleet::list::state::{Counts, Life, Look, Session, State, Stood, Why};
use crate::fleet::list::{Who, Whole};
use crate::fleet::proto::{ActivityKind, FleetSession, SessionState, SessionStatus, Snapshot};
use crate::fleet::server::registry::Whereabouts;
use crate::fleet::server::{covers, FleetState};

/// What of a list's surroundings the database has: what its assistant was told, and the machine that last
/// had each session of an open request.
#[derive(Clone, Debug, Default)]
pub struct Known {
    told: HashMap<String, Told>,
    last_on: HashMap<String, String>,
}

impl ListStore {
    /// What is [`Known`] of `list`, by its id. Where the sessions in `listed` are needs no asking.
    pub fn known(
        &self,
        id: &str,
        list: &Whole,
        listed: &HashSet<String>,
        now: u64,
    ) -> Result<Known, ListError> {
        let (desk, _) = {
            let mut conn = self.conn();
            let tx = conn.transaction()?;
            desk_of(&tx, id, now)?
        };
        let mut told = desk.told;
        told.retain(|_, t| t.which != OVER);
        let mut last_on = HashMap::new();
        let open = list.requests.values().filter(|r| r.closed_at.is_none());
        let who = open.flat_map(|r| &r.who);
        for w in who.filter(|w| !listed.contains(&w.id)) {
            if let Some(m) = self.last_on(&w.id)? {
                last_on.insert(w.id.clone(), m);
            }
        }
        Ok(Known { told, last_on })
    }
}

/// How a list stands for its owner.
pub struct Standing {
    pub states: BTreeMap<u64, Stood>,
    pub counts: Counts,
    pub open: Vec<Open>,
    /// Another one once any of it is: the sessions change it without a change of the list.
    pub mark: String,
}

/// The ids of the sessions in `snap`.
pub fn listed(snap: &Snapshot) -> HashSet<String> {
    let all = snap.sessions.iter().chain(&snap.offline_sessions);
    all.map(|s| s.info.session_id.clone()).collect()
}

/// Work out how `list` stands, with what its sessions do now; of what is closed only with `closed`.
pub fn standing(
    state: &FleetState,
    snap: &Snapshot,
    head: &Head,
    list: &Whole,
    known: &Known,
    now: u64,
    closed: bool,
) -> Standing {
    let open = list.all_open(&head.profile, &head.project, &snap.sessions, now);
    let session = |w: &Who| {
        let all = snap.sessions.iter().chain(&snap.offline_sessions);
        match all.into_iter().find(|s| s.info.is(&w.id)) {
            Some(s) => {
                // No machine says since when. A restart of this server forgets what it saw, not what it told:
                // that counts only then, as it may be about a question before this one.
                let asks = covers::for_assistant(&s.info).then(|| {
                    let told = known.told.get(&format!("waits:{}", w.id)).map(|t| t.at);
                    let seen = state.registry().asks_since(&s.info.session_id);
                    match seen {
                        Some((at, true)) => Some(at),
                        seen => told.into_iter().chain(seen.map(|(at, _)| at)).min(),
                    }
                });
                of(s, asks.flatten(), now)
            }
            None => Session {
                name: says(&w.name),
                life: unlisted(state, &w.id, known.last_on.get(&w.id)),
                says: None,
            },
        }
    };
    let look = Look {
        now,
        night: night(state, now),
        open: &open,
        told: &known.told,
        session: &session,
    };
    let states = list.states(&look, closed);
    let counts = list.counts(&states, &open);
    // Not what a session says: that changes all the time, and the snapshot has it. Nor what is closed: that
    // changes only with the list.
    let mut said = states.clone();
    said.retain(|_, s| s.state != Some(State::Closed));
    for w in said.values_mut().filter_map(|s| s.who.as_mut()) {
        w.says = None;
    }
    let keys: Vec<&str> = open.iter().map(|o| o.key.as_str()).collect();
    let text = serde_json::json!([said, keys]).to_string();
    let mark = crate::release::sha256_hex(text.as_bytes())[..16].to_owned();
    Standing {
        states,
        counts,
        open,
        mark,
    }
}

/// How much of `open` the assistant's row says: what waits for an answer by kind, what is to close, the
/// first of all, and `since` when the oldest waits (nothing stands still for what is to close, so that
/// counts only alone). Not what a session of the owner's own asks: that has a row itself.
pub fn asks(open: &[Open]) -> serde_json::Value {
    let its: Vec<&Open> = open.iter().filter(|o| !o.stands_itself).collect();
    let of = |kind: Kind| its.iter().filter(|o| o.kind == kind).count();
    let first = |kind: Kind| its.iter().find(|o| o.kind == kind).map(|o| &o.text);
    // A view of the version before names only questions and changes: with one of these, the first and the
    // oldest are of them.
    let old = |o: &&&Open| matches!(o.kind, Kind::Question | Kind::Change);
    let waits = |o: &&&Open| o.kind != Kind::Close;
    let order = [
        Kind::Question,
        Kind::Change,
        Kind::Announced,
        Kind::Step,
        Kind::Close,
    ];
    let oldest = its.iter().find(old).or(its.iter().find(waits));
    let since = oldest.or(its.first()).and_then(|o| o.at);
    serde_json::json!({
        "open": of(Kind::Question),
        "changes": of(Kind::Change),
        "announced": of(Kind::Announced),
        "steps": of(Kind::Step),
        "close": of(Kind::Close),
        "first": order.into_iter().find_map(first),
        "since": since,
    })
}

/// What a session is at that no machine lists, which was last seen on `machine`.
fn unlisted(state: &FleetState, id: &str, machine: Option<&String>) -> Life {
    let (reg, now) = (state.registry(), Instant::now());
    let moved = reg.moved_to(id).map(str::to_owned);
    let Some(at) = moved.as_ref().or(machine) else {
        return Life::Still(Why::Gone, None);
    };
    if let Whereabouts::Gone = reg.whereabouts(id, at, now) {
        return Life::Still(Why::Gone, None);
    }
    // On its way to another machine, or its machine is away.
    match reg.unheard_for(at, now) {
        Some(d) if d.as_millis() as u64 >= AWAY => Life::Still(Why::Offline, None),
        _ => Life::Waits(Some(format!("its machine, {at}, which is offline")), None),
    }
}

/// What `s` is at, which has asked its assistant something since `asks`.
pub fn of(s: &FleetSession, asks: Option<u64>, now: u64) -> Session {
    let i = &s.info;
    Session {
        name: says(&i.name),
        life: life(s, asks, now),
        says: i.detail.as_deref().map(says).filter(|d| !d.is_empty()),
    }
}

fn life(s: &FleetSession, asks: Option<u64>, now: u64) -> Life {
    let i = &s.info;
    let past = |at: u64| now.saturating_sub(at);
    if i.moving.is_some() {
        return Life::Works;
    }
    if let Some(at) = s.offline_since {
        return match past(at) < AWAY {
            true => Life::Waits(
                Some(format!("its machine, {}, which is offline", s.machine)),
                None,
            ),
            false => Life::Still(Why::Offline, Some(at)),
        };
    }
    let since = i.activity.as_ref().and_then(|a| a.since);
    if i.state == SessionState::Failed {
        return Life::Still(Why::Failed, i.finished_at);
    }
    // No answer can go into its dialog any more.
    if i.dialog_ended && i.status.is_none() {
        return Life::Still(Why::Ended, i.finished_at.or(since));
    }
    let kind = i.activity.as_ref().map(|a| a.kind);
    if covers::asks(i) {
        return match &i.with {
            Some(_) => Life::Waits(Some("an answer that another session gets".into()), None),
            // The assistant was told meanwhile.
            None if covers::for_assistant(i) => match asks {
                Some(at) if past(at) >= IDLE => Life::Still(Why::Idle, Some(at)),
                _ => Life::Waits(Some("an answer from the assistant".into()), None),
            },
            None => Life::Asks,
        };
    }
    if matches!(kind, Some(ActivityKind::Active | ActivityKind::Background)) {
        return Life::Works;
    }
    if to_come(i, now) {
        let what = match i.automated.as_ref().and_then(|a| a.waiting_on.as_ref()) {
            Some(on) if named(i, now) => {
                format!("an answer from {}", says(on))
            }
            _ => "the next run on its schedule".into(),
        };
        return Life::Waits(Some(what), i.runs_at);
    }
    if i.finished() {
        return Life::Still(Why::Ended, i.finished_at.or(since));
    }
    let checks = |p: &&crate::fleet::proto::PrInfo| {
        matches!(p.state.as_str(), "open" | "draft") && p.checks_pending > 0
    };
    if let Some(pr) = i.prs.iter().find(checks) {
        return Life::Waits(Some(format!("the checks of #{}", pr.number)), None);
    }
    match (kind, since) {
        (Some(ActivityKind::Idle | ActivityKind::Stalled), Some(at)) => match past(at) >= IDLE {
            true => Life::Still(Why::Idle, Some(at)),
            false => Life::Lately(at),
        },
        // An older agent doesn't say what it does.
        _ if i.status == Some(SessionStatus::Busy) || kind.is_none() => Life::Works,
        (_, Some(at)) if past(at) >= IDLE => Life::Still(Why::Idle, Some(at)),
        (_, at) => at.or(i.started_at).map_or(Life::Works, Life::Lately),
    }
}

#[cfg(test)]
mod tests;
