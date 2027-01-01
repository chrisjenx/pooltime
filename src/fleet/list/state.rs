//! The one state each open request has for its owner: whether it needs them, is stuck, is worked on,
//! waits, or nobody began it. The server works it out from the list and from what the sessions do, so
//! that every view says the same; how they do is its to tell ([`Session`]).

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::news::Told;
use super::open::{Kind, Open};
use super::steps::Why as Due;
use super::{Group, Request, Who, Whole};

const HOUR: u64 = 3600 * 1000;

/// What a request is at. Each open one has exactly one, and a part has one too, which isn't counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Something about it is open for the owner ([`Stood::asks`]).
    Answer,
    /// Every step but the owner's own has passed: a press closes it.
    Close,
    /// Their own step has come, and more comes after it: a press passes only that.
    Pass,
    /// It should move, and nobody and nothing moves it.
    Stuck,
    Working,
    /// Nobody has to act until something happens.
    Waiting,
    /// Nobody has begun it.
    Queued,
    /// Every step has passed, and none is the owner's: the assistant closes it.
    Finished,
    Closed,
    /// One that a newer server knows.
    #[serde(other)]
    Unknown,
}

/// Why a request is stuck.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// No session was ever on it, or none is named any more.
    Nobody,
    /// Its session is done or was stopped.
    Ended,
    /// Its session ended before it was done.
    Failed,
    /// No machine has its session any more.
    Gone,
    /// Its session did nothing for long.
    Idle,
    /// The machine of its session is away for long.
    Offline,
    /// The time of its next look passed, or what it waited for is over, and nobody took it up.
    Overdue,
    /// It is at a step of the owner's, and nobody asked them.
    Ask,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stuck {
    pub why: Why,
    /// Since when, where that is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// When the assistant was last told of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub told_at: Option<u64>,
}

/// The session that a state comes from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct By {
    pub id: String,
    pub name: String,
    /// Its last sign of life; none: it is at work right now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_at: Option<u64>,
    /// What it says it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub says: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Parts {
    pub done: usize,
    pub of: usize,
}

/// Since when what was done is there, and where the owner finds it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Live {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<String>,
}

/// What a request's `stands` says of its state, beside what it said before there were any
/// ([`Whole::stands`]). Times are the server's.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stood {
    /// None from a server before this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<State>,
    /// It is a part of another: inside that, and not counted.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub part: bool,
    /// For [`State::Answer`]: what is open about it, by [`Open::key`]. Each thing is at one request only.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub asks: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parts: Option<Parts>,
    /// Who works on it, or the session that it is stuck with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub who: Option<By>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stuck: Option<Stuck>,
    /// What it waits for, in words; none where nobody said it.
    #[serde(rename = "for", skip_serializing_if = "Option::is_none")]
    pub waits_for: Option<String>,
    /// When somebody looks at it again at the latest.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub look: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub live: Option<Live>,
    /// For [`State::Close`] and [`State::Pass`]: what the press is to. A view sends it back as it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub press: Option<Value>,
}

/// How many requests there are in each state; of `answer`, how many things are open for the owner, also
/// those about no request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Counts {
    pub answer: usize,
    pub close: usize,
    pub stuck: usize,
    pub working: usize,
    pub waiting: usize,
    pub queued: usize,
}

/// What a session is at, as far as its requests go.
#[derive(Clone, Debug, PartialEq)]
pub enum Life {
    /// At work, itself or with what it started.
    Works,
    /// Its turn is over, its last sign of life was lately.
    Lately(u64),
    /// Something is to come for it: what, and when at the latest.
    Waits(Option<String>, Option<u64>),
    /// It can't go on before its owner answers.
    Asks,
    /// Nothing moves it.
    Still(Why, Option<u64>),
}

/// A session of a request.
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub name: String,
    pub life: Life,
    pub says: Option<String>,
}

/// All that a state follows from beside the list.
pub struct Look<'a> {
    pub now: u64,
    /// The assistant is told of nothing that can wait until morning.
    pub night: bool,
    /// What is open for the owner ([`Whole::all_open`]).
    pub open: &'a [Open],
    /// What the assistant was told, and is still so, by what it is about.
    pub told: &'a HashMap<String, Told>,
    pub session: &'a dyn Fn(&Who) -> Session,
}

/// Said for what waits only until the assistant has read its owner's words.
const READS: &str = "the assistant, which has yet to act on what you said";
/// Said for a part whose whole they are asked about.
const ANSWER: &str = "the answer to a question about it";
/// And until it has seen that nobody is on it any more.
const SEES: &str = "the assistant, which has it next";
/// So long the assistant has for what a session left before that counts as stuck: until it is told, and
/// again from then.
const SOON: u64 = 5 * 60 * 1000;

impl Stood {
    fn is(state: State) -> Stood {
        Stood {
            state: Some(state),
            ..Stood::default()
        }
    }

    fn by(mut self, id: &str, s: &Session) -> Stood {
        self.who = Some(By {
            id: id.into(),
            name: s.name.clone(),
            active_at: match s.life {
                Life::Lately(at) => Some(at),
                Life::Still(_, at) => at,
                _ => None,
            },
            says: s.says.clone(),
        });
        self
    }

    fn waits(what: Option<String>, look: Option<u64>) -> Stood {
        Stood {
            waits_for: what,
            look,
            ..Stood::is(State::Waiting)
        }
    }
}

impl Whole {
    /// The state of every request that is open, and with `closed` of the others too.
    pub fn states(&self, look: &Look, closed: bool) -> BTreeMap<u64, Stood> {
        let asks = self.asks_by_request(look.open);
        let all = self.requests.iter();
        let all = all.filter(|(_, r)| closed || r.closed_at.is_none());
        all.map(|(n, _)| (*n, self.state(*n, look, &asks)))
            .collect()
    }

    /// How many there are of each.
    pub fn counts(&self, states: &BTreeMap<u64, Stood>, open: &[Open]) -> Counts {
        let of = |state| {
            let its = |s: &&Stood| !s.part && s.state == Some(state);
            states.values().filter(its).count()
        };
        Counts {
            answer: open.iter().filter(|o| o.kind != Kind::Close).count(),
            close: of(State::Close),
            stuck: of(State::Stuck),
            working: of(State::Working),
            waiting: of(State::Waiting),
            queued: of(State::Queued),
        }
    }

    /// The keys of `open` by the request they are about: what a session waits for is at the first open
    /// one that it is on, so that nothing stands twice.
    pub(super) fn asks_by_request(&self, open: &[Open]) -> HashMap<u64, Vec<String>> {
        let mut out: HashMap<u64, Vec<String>> = HashMap::new();
        // A step of theirs is a state of its own.
        for o in open
            .iter()
            .filter(|o| !matches!(o.kind, Kind::Step | Kind::Close))
        {
            let about = match &o.session {
                Some(s) => {
                    let on = |r: &Request| r.who.iter().any(|w| w.id == *s);
                    let mut all = self.requests.iter();
                    all.find(|(_, r)| r.closed_at.is_none() && on(r))
                        .map(|(n, _)| *n)
                }
                None => o.request,
            };
            let about = about.filter(|n| self.requests.contains_key(n));
            if let Some(n) = about {
                out.entry(n).or_default().push(o.key.clone());
            }
        }
        out
    }

    fn state(&self, n: u64, look: &Look, asks: &HashMap<u64, Vec<String>>) -> Stood {
        let r = &self.requests[&n];
        let mut s = match r.closed_at {
            Some(_) => Stood::is(State::Closed),
            None => self.open_state(n, look, asks),
        };
        s.part = r.parent.is_some();
        let parts = self.parts(n);
        s.parts = (!parts.is_empty()).then(|| Parts {
            done: parts.iter().filter(|p| p.closed_at.is_some()).count(),
            of: parts.len(),
        });
        let done = [State::Close, State::Pass, State::Finished, State::Closed];
        if s.state.is_some_and(|s| done.contains(&s)) && !r.dropped {
            let pressed = self.press(n).filter(|_| s.press.is_some());
            let (since, proof) = match &pressed {
                Some(p) => (p.live().0, p.live().1.map(str::to_owned)),
                None => self.live(n),
            };
            s.live = (since.is_some() || proof.is_some()).then_some(Live { since, proof });
        }
        s
    }

    fn open_state(&self, n: u64, look: &Look, asks: &HashMap<u64, Vec<String>>) -> Stood {
        let its = self.open_family(n);
        let asked = its.iter().filter_map(|m| asks.get(m)).flatten();
        let asked: Vec<String> = asked.cloned().collect();
        if !asked.is_empty() {
            return Stood {
                asks: asked,
                ..Stood::is(State::Answer)
            };
        }
        if let Some(press) = self.press(n) {
            return Stood {
                press: Some(press.shown()),
                ..Stood::is(if press.closes {
                    State::Close
                } else {
                    State::Pass
                })
            };
        }
        // A part says that it waits for the press on its whole.
        if let Some(closes) = self.waits_for_press(n) {
            return Stood::is(if closes { State::Close } else { State::Pass });
        }
        // Nor is one stuck while they are asked about its whole, or about another part.
        let is_part = self.requests[&n].parent.is_some();
        if let Some(s) = self.stage(n).filter(|s| is_part && s.group == Group::Yours) {
            // With their answer there it is the assistant's turn, as said below.
            let whole = self.requests[&n].parent.unwrap_or(n);
            let unread = self.unread(n).or(self.unread(whole)).is_some();
            if !unread && self.asked_already(n, &s.name, look.now).is_some() {
                return Stood::waits(Some(ANSWER.into()), None);
            }
            let no = self.still_no_around(n, &s.name);
            if !unread && !no && self.closes_with(n, &s.name) {
                return Stood::is(State::Close);
            }
        }
        let staged = !self.about.stages.is_empty();
        let passed = |m: &u64| staged && self.left_of(*m).is_empty();
        if its.iter().all(passed) {
            return Stood::is(State::Finished);
        }
        // One whose own work is over holds nothing up; and the whole counts beside its parts only with
        // somebody on it, or a next step to come.
        let over = |m: u64| {
            let theirs = |s: &&super::Stage| s.group == Group::Yours;
            staged && self.left_of(m).iter().all(theirs)
        };
        let r = &self.requests[&n];
        let pending = r.next.is_some() && self.next_over(n, look.now).is_none();
        let own = its.len() == 1 || !r.who.is_empty() || pending;
        let some = its.iter().filter(|m| own || **m != n);
        let (rest, some): (Vec<u64>, Vec<u64>) = some.partition(|m| over(**m));
        let mut all: Vec<Stood> = some.iter().map(|m| self.alone(*m, look)).collect();
        // After a no of theirs any of it may be worked on again, and nobody says which.
        let no = its.iter().any(|m| {
            let mut left = self.left_of(*m).into_iter();
            left.any(|s| s.group == Group::Yours && self.still_no_around(*m, &s.name))
        });
        if no {
            let rest: Vec<Stood> = rest.iter().map(|m| self.alone(*m, look)).collect();
            let works = |s: &&Stood| s.state == Some(State::Working);
            all.extend(rest.iter().filter(works).cloned());
            if all.is_empty() {
                all = rest;
            }
        }
        if all.is_empty() {
            all.push(self.alone(n, look));
        }
        let rank = |s: &Stood| {
            let active = s.who.as_ref().map(|w| w.active_at.unwrap_or(u64::MAX));
            (s.state, std::cmp::Reverse(active), s.look)
        };
        all.into_iter().min_by_key(rank).expect("one at least")
    }

    /// The state of request `n` itself, whatever its parts do.
    fn alone(&self, n: u64, look: &Look) -> Stood {
        let r = &self.requests[&n];
        let begun = r.begun_at.is_some() || !r.who.is_empty() || !r.passed.is_empty();
        let first = self.left_of(n).first().map(|s| s.group);
        let queued = match first {
            Some(g) => g == Group::Waiting,
            None => self.about.stages.is_empty() && !begun,
        };
        if queued {
            return Stood::is(State::Queued);
        }
        let on: Vec<(&Who, Session)> = r.who.iter().map(|w| (w, (look.session)(w))).collect();
        let with = |its: &dyn Fn(&Life) -> bool| {
            let its = on.iter().filter(|(_, s)| its(&s.life));
            its.max_by_key(|(_, s)| match s.life {
                Life::Lately(at) => Some(at),
                Life::Still(_, at) => at,
                _ => None,
            })
        };
        if let Some((w, s)) = with(&|l| *l == Life::Works) {
            return Stood::is(State::Working).by(&w.id, s);
        }
        let there = |id: &str| {
            let its = on.iter().filter(|(w, _)| w.id == id);
            its.map(|(_, s)| &s.life)
                .any(|l| !matches!(l, Life::Still(..)))
        };
        let due = self.due(n, look.now, there);
        // With parts open the next step of the whole is not followed up, so it holds nothing either.
        let followed = self.open_family(n).len() == 1;
        let late = self.next_over(n, look.now);
        if let Some(next) = r.next.as_ref().filter(|_| followed || late.is_none()) {
            let told = look.told.get(&format!("due:{n}")).map(|t| t.at);
            let told = told.filter(|at| late.is_some_and(|(_, since)| *at >= since));
            let Some((_, late)) = late else {
                return Stood::waits(next.waits_for.clone(), Some(next.look));
            };
            // It is given the time to take it up, and is told only by day.
            let since = told.unwrap_or(late);
            if look.now.saturating_sub(since) < HOUR || (look.night && told.is_none()) {
                return Stood::waits(next.waits_for.clone(), Some(next.look));
            }
            return self.stuck(n, Why::Overdue, Some(late), look);
        }
        if let Some((w, s)) = with(&|l| matches!(l, Life::Lately(_))) {
            return Stood::is(State::Working).by(&w.id, s);
        }
        if let Some((_, s)) = with(&|l| matches!(l, Life::Waits(..))) {
            let Life::Waits(what, look) = &s.life else {
                unreachable!("it was picked by that")
            };
            return Stood::waits(what.clone(), *look);
        }
        if let Some((_, s)) = with(&|l| *l == Life::Asks) {
            let what = format!("{}, which waits for an answer", s.name);
            return Stood::waits(Some(what), None);
        }
        // What they say of the whole is about its parts too.
        let whole = r.parent.unwrap_or(n);
        let heard = self.last_word(n).max(self.last_word(whole));
        if heard.is_some_and(|at| look.now.saturating_sub(at) < HOUR) {
            return Stood::waits(Some(READS.into()), None);
        }
        let s = match with(&|l| matches!(l, Life::Still(..))) {
            _ if (due.as_ref()).is_some_and(|d| matches!(d.why, Due::Yours | Due::Step)) => {
                self.stuck(n, Why::Ask, due.map(|d| d.since), look)
            }
            Some((w, s)) => {
                let Life::Still(why, at) = s.life else {
                    unreachable!("it was picked by that")
                };
                self.stuck(n, why, at, look).by(&w.id, s)
            }
            None => self.stuck(n, Why::Nobody, Some(self.got_on(n)), look),
        };
        // Until the assistant should have been told, and a while to take it up once it was.
        let has = s.stuck.as_ref().is_some_and(|x| {
            let time = match x.why {
                Why::Ask | Why::Nobody => HOUR,
                Why::Ended | Why::Failed => SOON,
                _ => return false,
            };
            let Some(told) = x.at.map(|at| at + time) else {
                return false;
            };
            look.now < x.told_at.map_or(told, |at| at.min(told)) + SOON
        });
        match has {
            true => Stood::waits(Some(SEES.into()), None),
            false => s,
        }
    }

    fn stuck(&self, n: u64, why: Why, at: Option<u64>, look: &Look) -> Stood {
        let who = self.requests[&n]
            .who
            .iter()
            .flat_map(|w| ["ended", "failed", "waits"].map(|sort| format!("{sort}:{}", w.id)));
        let told = who.chain([format!("due:{n}")]);
        let told = told.filter_map(|about| look.told.get(&about)).map(|t| t.at);
        // What it was told before it got stuck was about something else.
        let told = told.filter(|t| at.is_none_or(|at| *t >= at)).max();
        Stood {
            stuck: Some(Stuck {
                why,
                at,
                told_at: told,
            }),
            ..Stood::is(State::Stuck)
        }
    }

    /// When the owner last said something about request `n` that the assistant did nothing with yet.
    fn last_word(&self, n: u64) -> Option<u64> {
        let r = &self.requests[&n];
        let unsorted = |m: u64| self.messages.get(&m).filter(|m| m.sorted_at.is_none());
        let said = self.messages.iter().filter(|(_, m)| m.about == Some(n));
        let said = said.filter_map(|(m, _)| unsorted(*m)).map(|m| m.at);
        let answers = self.asked_about(n).into_iter().filter_map(|(_, q)| {
            let a = q.answer.as_ref()?;
            let new = q.taken_at.is_none() || a.message.and_then(unsorted).is_some();
            new.then_some(a.at)
        });
        // So long the assistant has to go on after what they let pass.
        let fine = r.fine.as_ref().filter(|_| r.closed_at.is_none());
        let fine = fine.map(|f| f.told_at.unwrap_or(f.at));
        said.chain(answers).chain(fine).max()
    }
}

#[cfg(test)]
mod tests;
