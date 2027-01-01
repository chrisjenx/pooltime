//! What the sessions of a list's requests are at, for the state of each ([`crate::fleet::list::state`]):
//! by the same rules by which the assistant is told of them ([`super::news`]), so that a page never says
//! "stuck" of one that the assistant hears nothing of.

use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

use super::news::{desk_of, named, night, to_come, AWAY, OVER};
use super::{Head, ListError, ListStore};
use crate::fleet::list::news::{Told, IDLE};
use crate::fleet::list::open::{Kind, Open};
use crate::fleet::list::state::{Counts, Life, Look, Session, Stood, Why};
use crate::fleet::list::{Who, Whole};
use crate::fleet::proto::{ActivityKind, FleetSession, SessionState, SessionStatus, Snapshot};
use crate::fleet::server::registry::Whereabouts;
use crate::fleet::server::{covers, FleetState};

/// Characters of what a session says it does.
const MAX_SAYS: usize = 160;

/// What of a list's surroundings the database has: what its assistant was told, and the machine that last
/// had each session of an open request.
#[derive(Clone, Debug, Default)]
pub struct Known {
    told: HashMap<String, Told>,
    last_on: HashMap<String, String>,
}

impl ListStore {
    /// What is [`Known`] of `list`, by its id.
    pub fn known(&self, id: &str, list: &Whole, now: u64) -> Result<Known, ListError> {
        let (desk, _) = {
            let mut conn = self.conn();
            let tx = conn.transaction()?;
            desk_of(&tx, id, now)?
        };
        let mut told = desk.told;
        told.retain(|_, t| t.which != OVER);
        let mut last_on = HashMap::new();
        let open = list.requests.values().filter(|r| r.closed_at.is_none());
        for w in open.flat_map(|r| &r.who) {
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

/// Work out how `list` stands, with what its sessions do now.
pub fn standing(
    state: &FleetState,
    snap: &Snapshot,
    head: &Head,
    list: &Whole,
    known: &Known,
    now: u64,
) -> Standing {
    let open = list.all_open(&head.profile, &head.project, &snap.sessions, now);
    let session = |w: &Who| {
        let all = snap.sessions.iter().chain(&snap.offline_sessions);
        match all.into_iter().find(|s| s.info.is(&w.id)) {
            Some(s) => of(s, now),
            None => Session {
                name: w.name.clone(),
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
    let states = list.states(&look);
    let counts = list.counts(&states, &open);
    // Not what a session says: that changes all the time, and the snapshot has it.
    let mut said = states.clone();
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
    let order = [
        Kind::Question,
        Kind::Announced,
        Kind::Change,
        Kind::Step,
        Kind::Close,
    ];
    let waits = its.iter().find(|o| o.kind != Kind::Close);
    let since = waits.or(its.first()).and_then(|o| o.at);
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

/// What `s` is at.
pub fn of(s: &FleetSession, now: u64) -> Session {
    let i = &s.info;
    let detail = i.detail.as_deref().map(crate::fleet::view::model::plain);
    let detail = detail.filter(|d| !d.is_empty());
    Session {
        name: i.name.clone(),
        life: life(s, now),
        says: detail.map(|d| d.chars().take(MAX_SAYS).collect()),
    }
}

fn life(s: &FleetSession, now: u64) -> Life {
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
            None => Life::Asks,
        };
    }
    if matches!(kind, Some(ActivityKind::Active | ActivityKind::Background)) {
        return Life::Works;
    }
    if to_come(i, now) {
        let what = match i.automated.as_ref().and_then(|a| a.waiting_on.as_ref()) {
            Some(on) if named(i, now) => {
                format!("an answer from {}", crate::fleet::view::model::plain(on))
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
        (_, at) => Life::Lately(at.or(i.started_at).unwrap_or(now)),
    }
}

#[cfg(test)]
mod tests;
