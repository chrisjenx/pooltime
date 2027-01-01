//! The owner's own step of a request, passed by their press on the list's page: *fine, close it* where
//! nothing else is left, *fine* where more comes after it, and *something is missing*. Who may press is the
//! server's to say ([`crate::fleet::server::routes`]): no tool of an assistant's leads here.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::checks::says;
use super::work::{refuse, Done};
use super::{its_own, left, By, Group, Request, Stage, Whole};

/// How long the assistant isn't told of a press: so long the owner can surely take it back.
pub const GRACE: u64 = 60 * 1000;

/// Where the owner finds what was done, in the assistant's words, and when it said so.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Live {
    pub text: String,
    pub at: u64,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// The owner pressed that a request is fine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fine {
    pub at: u64,
    /// The stages of this request that it passed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub passed: Vec<String>,
    /// For a part: the request that was pressed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub with: Option<u64>,
    /// The digest of what they were shown, to know the same press sent twice.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub shown: String,
    /// When the assistant was told: until then they can take it back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub told_at: Option<u64>,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// The owner said what is missing of a request: a no to these stages of theirs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Missing {
    /// The message with their words.
    pub message: u64,
    pub at: u64,
    #[serde(default)]
    pub stages: Vec<String>,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// A request that a press passes a step of, or closes, as the owner has it before them.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub request: u64,
    pub title: String,
    /// The stages of theirs that pass.
    pub stages: Vec<String>,
    /// When the last step before theirs passed.
    pub since: Option<u64>,
    /// Where they find it, or what a check said of it.
    pub proof: Option<String>,
    /// When the assistant last said where.
    pub said_at: Option<u64>,
}

/// What a press on *fine* does, and what the owner has before them with it.
#[derive(Clone, Debug, PartialEq)]
pub struct Press {
    /// Nothing else is left: it is closed with that, and its parts. Else only one step passes.
    pub closes: bool,
    /// The request it is on first; then for one that is closed, its open parts. For a step in the middle
    /// only the request at that step, which may be a part.
    pub items: Vec<Item>,
    /// The title of the request it is on.
    pub title: String,
}

impl Item {
    fn shown(&self) -> Value {
        json!({
            "request": format!("R{}", self.request),
            "title": self.title,
            "stages": self.stages,
            "since": self.since,
            "proof": self.proof,
            "said_at": self.said_at,
        })
    }
}

impl Press {
    /// Since when it is there, and where.
    pub fn live(&self) -> (Option<u64>, Option<&str>) {
        let first = self.items.first();
        first.map_or((None, None), |i| (i.since, i.proof.as_deref()))
    }

    /// As a view gets it, and sends it back with the press: all that it does.
    pub fn shown(&self) -> Value {
        let (since, proof) = self.live();
        let step = |i: &Item| {
            let of = |s: &String| json!({ "request": format!("R{}", i.request), "stage": s });
            i.stages.iter().map(of).collect::<Vec<_>>()
        };
        json!({
            "title": self.title,
            "closes": self.closes,
            "passes": self.items.iter().flat_map(step).collect::<Vec<_>>(),
            "since": since,
            "proof": proof,
            "items": self.items.iter().map(Item::shown).collect::<Vec<_>>(),
        })
    }

    /// Whether it passes `stage` of request `n`.
    pub fn passes(&self, n: u64, stage: &str) -> bool {
        let its = |i: &Item| i.request == n && i.stages.iter().any(|s| s == stage);
        self.items.iter().any(its)
    }
}

impl Fine {
    /// Whether this press closed `r`, and not the assistant later.
    pub fn closed(&self, r: &Request) -> bool {
        r.closed_at == Some(self.at)
    }
}

fn digest(shown: &Value) -> String {
    crate::release::sha256_hex(shown.to_string().as_bytes())
}

/// What a step that a press passed goes by.
const PRESSED: &str = "“fine”, pressed on the list's page";

/// Requests, each with the steps of theirs that a press passes.
type Steps = Vec<(u64, Vec<String>)>;

fn is_pressed(r: &Request, stage: &str) -> bool {
    let its = |p: &super::Passed| p.by == By::Owner && p.proof == PRESSED;
    r.passed.get(stage).is_some_and(its)
}

impl Whole {
    /// Request `n` and its open parts.
    pub(super) fn open_family(&self, n: u64) -> Vec<u64> {
        let parts = self.requests.iter();
        let parts = parts.filter(|(_, p)| p.parent == Some(n) && p.closed_at.is_none());
        [n].into_iter().chain(parts.map(|(p, _)| *p)).collect()
    }

    /// The stages that request `n` has yet to pass itself, in their order.
    pub(super) fn left_of(&self, n: u64) -> Vec<&Stage> {
        let (stages, r, parts) = (&self.about.stages, &self.requests[&n], self.parts(n));
        match parts.is_empty() {
            true => left(stages, r, &[]),
            false => its_own(stages, r, &parts),
        }
    }

    /// When the owner last said what is missing for `stage` of request `n`. Where a stage they said it of has
    /// another name now, nobody can tell which it is: it holds for each of theirs.
    pub(super) fn missing_at(&self, n: u64, stage: &str) -> Option<u64> {
        let there = |name: &String| self.about.stages.iter().any(|s| s.name == *name);
        let missing = self.requests.get(&n)?.missing.as_ref();
        let missing = missing.filter(|m| m.stages.iter().any(|s| s == stage || !there(s)));
        missing.map(|m| m.at)
    }

    /// [`Whole::missing_at`] for request `n` or what it is a part of: what is said of the whole holds for
    /// its parts.
    pub(super) fn missing_around(&self, n: u64, stage: &str) -> Option<u64> {
        let parent = self.requests.get(&n).and_then(|r| r.parent);
        let whole = parent.and_then(|p| self.missing_at(p, stage));
        self.missing_at(n, stage).max(whole)
    }

    /// Whether the owner said no to `stage` of request `n`, and nothing came of it since: of the whole
    /// comes what comes of any of its parts.
    pub(super) fn still_no(&self, n: u64, stage: &str) -> bool {
        let new = |r: &Request| {
            let passed = r.passed.values().map(|p| p.at);
            passed.chain(r.live.as_ref().map(|l| l.at)).max()
        };
        let parts = self.parts(n).into_iter().filter(|p| !p.dropped);
        let all = parts.chain(self.requests.get(&n)).filter_map(new);
        let built = all.max().unwrap_or(0);
        let answered = self.turned_down(n, stage).map(|(_, at)| at);
        answered
            .max(self.missing_at(n, stage))
            .is_some_and(|at| at >= built)
    }

    /// [`Whole::still_no`] for request `n` or what it is a part of.
    pub(super) fn still_no_around(&self, n: u64, stage: &str) -> bool {
        let parent = self.requests.get(&n).and_then(|r| r.parent);
        self.still_no(n, stage) || parent.is_some_and(|p| self.still_no(p, stage))
    }

    /// Since when what was done for request `n` is there, and where the owner finds it: by the last stage
    /// before theirs that passed, of it and its parts. `None`: nothing passed.
    pub fn live(&self, n: u64) -> (Option<u64>, Option<String>) {
        let all = self.requests.iter();
        let its = all.filter(|(m, r)| **m == n || (r.parent == Some(n) && !r.dropped));
        let mut last = Vec::new();
        for (m, r) in its {
            let stages = self.stages_of(*m).into_iter();
            let done = stages.filter(|s| !matches!(s.group, Group::Yours | Group::Waiting));
            last.extend(done.rev().find_map(|s| r.passed.get(&s.name)));
        }
        let last = last.into_iter().max_by_key(|p| p.at);
        let said = self.requests[&n].live.as_ref().map(|l| l.text.clone());
        // What a session says passed a stage is for the assistant, not for them.
        let checked = last.filter(|p| p.by == By::Check).map(|p| p.proof.clone());
        (last.map(|p| p.at), said.or(checked))
    }

    /// The steps of the owner's that request `n` and its open parts are at, whatever was said of them: with
    /// nothing else left, all of them (`true`), else the first that each is at.
    fn their_steps(&self, n: u64) -> (bool, Steps) {
        let yours = |s: &&&Stage| s.group == Group::Yours;
        let its = self.open_family(n).into_iter();
        let all: Vec<(u64, Vec<&Stage>)> = its.map(|m| (m, self.left_of(m))).collect();
        let only_theirs = all.iter().all(|(_, left)| left.iter().all(|s| yours(&s)));
        let closes = only_theirs && all.iter().any(|(_, left)| !left.is_empty());
        let steps = all.into_iter().map(|(m, left)| {
            let count = if closes { left.len() } else { 1 };
            let its = left.iter().take(count).filter(yours);
            (m, its.map(|s| s.name.clone()).collect())
        });
        (closes, steps.collect())
    }

    fn item(&self, n: u64, stages: Vec<String>) -> Item {
        let (since, proof) = self.live(n);
        let r = &self.requests[&n];
        Item {
            request: n,
            title: says(&r.title),
            stages,
            since,
            proof,
            said_at: r.live.as_ref().map(|l| l.at),
        }
    }

    /// The steps of request `n` and its open parts that a press can pass now, each with its request, and
    /// whether that closes it all. Of several in the middle one goes at a time, so that the owner sees what
    /// they pass.
    fn pressable(&self, n: u64) -> Option<(bool, Steps)> {
        self.requests.get(&n)?;
        // What they were asked about it comes first, and what the assistant makes of their answer.
        let busy = |m: &u64| self.is_asked(*m) || self.unread(*m).is_some();
        if self.open_family(n).iter().any(busy) {
            return None;
        }
        self.at_theirs(n)
    }

    fn is_asked(&self, n: u64) -> bool {
        self.asked_about(n).iter().any(|(_, q)| q.open())
    }

    /// [`Whole::pressable`], whatever they are asked meanwhile.
    fn at_theirs(&self, n: u64) -> Option<(bool, Steps)> {
        let r = self.requests.get(&n)?;
        if r.closed_at.is_some() || r.parent.is_some() {
            return None;
        }
        let (closes, mut steps) = self.their_steps(n);
        let no = |m: u64, stages: &[String]| stages.iter().any(|s| self.still_no_around(m, s));
        if closes {
            let any = steps.iter().any(|(m, s)| no(*m, s));
            return (!any).then_some((true, steps));
        }
        // Only where they know where to look.
        let said = |m: &u64| self.requests[m].live.is_some();
        steps.retain(|(m, s)| !s.is_empty() && said(m) && !no(*m, s));
        (!steps.is_empty()).then_some((false, steps))
    }

    /// What a press on *fine* would do for request `n` now; `None`: nothing of it is the owner's to pass.
    /// A part has none: it goes with what it is a part of.
    pub fn press(&self, n: u64) -> Option<Press> {
        let (closes, mut steps) = self.pressable(n)?;
        if !closes {
            steps.truncate(1);
        }
        Some(Press {
            closes,
            items: steps.into_iter().map(|(m, s)| self.item(m, s)).collect(),
            title: says(&self.requests[&n].title),
        })
    }

    /// Whether request `n` only waits for a press of the owner's, on it or on what it is a part of; and
    /// whether that closes it.
    pub(super) fn waits_for_press(&self, n: u64) -> Option<bool> {
        let top = self.requests.get(&n)?.parent.unwrap_or(n);
        let (closes, steps) = self.pressable(top)?;
        steps.iter().any(|(m, _)| *m == n).then_some(closes)
    }

    /// The step of request `n` itself that they know where to look for, with more after it, and that nothing
    /// asks them about. Their page alone doesn't reach them, and it stands still: the assistant asks.
    pub fn step_to_ask(&self, n: u64, now: u64) -> Option<&str> {
        let (closes, steps) = self.at_theirs(self.requests.get(&n)?.parent.unwrap_or(n))?;
        let (_, its) = steps.into_iter().find(|(m, _)| *m == n && !closes)?;
        let stage = self.about.stages.iter().find(|s| its.contains(&s.name))?;
        let asked = self.is_asked(n) || self.unread(n).is_some();
        let asked = asked || self.asked_already(n, &stage.name, now).is_some();
        (!asked).then_some(&stage.name)
    }

    /// The step of the owner's that request `n` is at, with more after it.
    pub fn step_in_the_middle(&self, n: u64) -> Option<&str> {
        let open = self.requests.get(&n)?.closed_at.is_none();
        let s = self.stage(n).filter(|s| open && s.group == Group::Yours)?;
        (!self.closes_with(n, &s.name)).then_some(&s.name)
    }

    /// Whether only the press that closes it passes `stage` of request `n`, now or after what came of a no.
    pub(super) fn closes_with(&self, n: u64, stage: &str) -> bool {
        let Some(r) = self.requests.get(&n).filter(|r| r.closed_at.is_none()) else {
            return false;
        };
        let (closes, steps) = self.their_steps(r.parent.unwrap_or(n));
        let passes = |(m, s): &(u64, Vec<String>)| *m == n && s.iter().any(|s| s == stage);
        closes && steps.iter().any(passes)
    }

    /// What has the owner's answer on `stage` of request `n` already, or is to get it, in words for the
    /// assistant: of that, its whole or a part of it. They are asked once.
    pub(super) fn asked_already(&self, n: u64, stage: &str, now: u64) -> Option<String> {
        let parent = |n: u64| self.requests.get(&n).and_then(|r| r.parent);
        let near = |m: Option<u64>| {
            m.is_some_and(|m| m == n || parent(m) == Some(n) || parent(n) == Some(m))
        };
        let same = |r: Option<u64>, s: &Option<String>| near(r) && s.as_deref() == Some(stage);
        let mut questions = (self.questions.iter()).filter(|(_, q)| same(q.request, &q.stage));
        if let Some((q, x)) = questions.find(|(_, q)| q.open() || q.unread()) {
            return Some(match x.open() {
                true => format!(
                    "Q{q} asks them about that stage already: take it back first (list_settle)"
                ),
                false => format!(
                    "they answered Q{q} about that stage: read it with list_show, without `request`"
                ),
            });
        }
        let mut decisions = self.decisions.iter();
        let waits = |d: &super::levels::Decision| same(d.request, &d.stage) && d.waits(now);
        let d = decisions.find(|(_, d)| waits(d))?.0;
        Some(format!(
            "D{d} is announced to them for that stage: call it off first (list_settle)"
        ))
    }

    /// The open parts of request `n` that are at `stage`: a yes to the whole doesn't pass it for them, and
    /// they would be asked about each again. One that is on its way there is asked about in its time; but
    /// where the whole has no work of its own, there is nothing else to ask about.
    pub(super) fn parts_at(&self, n: u64, stage: &str) -> Vec<String> {
        let r = &self.requests[&n];
        let own = r.begun_at.is_some() || !r.who.is_empty() || !r.passed.is_empty();
        let has = |m: &u64| {
            let left = self.left_of(*m);
            let at = left.iter().position(|s| s.name == stage);
            *m != n && at.is_some_and(|at| at == 0 || !own)
        };
        let parts = self.open_family(n).into_iter().filter(has);
        parts.map(|m| format!("R{m}")).collect()
    }

    /// Why nothing is asked about request `n` now: the owner answered about it, its whole or a part of that
    /// on their page, and the assistant doesn't know yet. What it is, it hears once it can't be taken back.
    pub(super) fn just_answered(&self, n: u64) -> Option<String> {
        let top = self.requests.get(&n).and_then(|r| r.parent).unwrap_or(n);
        let its = (self.requests.iter()).filter(|(m, r)| **m == top || r.parent == Some(top));
        let unsorted = |m: u64| self.messages.get(&m).is_some_and(|m| m.sorted_at.is_none());
        for (m, r) in its {
            if r.fine.as_ref().is_some_and(|f| f.told_at.is_none()) {
                return Some(format!(
                    "the owner is at R{m} on their page just now. Look with list_show, without \
                     `request`, in a minute, and ask then only what is still open"
                ));
            }
            if let Some(x) = r.missing.as_ref().filter(|x| unsorted(x.message)) {
                return Some(format!(
                    "the owner said what is missing of R{m} (M{}): sort that first (list_sort)",
                    x.message
                ));
            }
        }
        None
    }

    /// Whether what the owner pressed on request `n` is still so.
    fn fine_holds(&self, n: u64, fine: &Fine) -> bool {
        let its = self.requests.iter().filter(|(m, r)| {
            let with = r
                .fine
                .as_ref()
                .is_some_and(|f| f.with == Some(n) && f.at == fine.at);
            **m == n || with
        });
        let holds = |(_, r): (&u64, &Request)| {
            let passed = |f: &Fine| {
                let still = |s| r.passed.get(s).is_some_and(|p| p.by == By::Owner);
                f.passed.iter().all(still)
            };
            r.fine.as_ref().is_some_and(passed)
        };
        its.into_iter().all(holds)
    }

    /// The owner pressed *fine* on request `n`, with just `shown` before them. False: it isn't that, or
    /// not any more, and nothing was done.
    pub fn say_fine(&mut self, n: u64, shown: &Value, now: u64) -> bool {
        let digest = digest(shown);
        // Sent again, as its answer got lost.
        let its = self.requests.iter();
        let its = its.filter(|(m, r)| **m == n || r.parent == Some(n));
        let mut all = its.filter_map(|(m, r)| Some((*m, r.fine.as_ref()?)));
        let same = |f: &Fine| f.with.is_none() && f.shown == digest;
        if all.any(|(m, f)| same(f) && self.fine_holds(m, f)) {
            return true;
        }
        let Some(press) = self.press(n).filter(|p| p.shown() == *shown) else {
            return false;
        };
        // What is announced about it stands in its place, as a question does.
        let mut steps = (press.items.iter()).flat_map(|i| i.stages.iter().map(|s| (i.request, s)));
        if steps.any(|(m, s)| self.asked_already(m, s, now).is_some()) {
            return false;
        }
        for i in &press.items {
            for stage in &i.stages {
                self.mark(i.request, stage, By::Owner, PRESSED.to_owned(), None, now);
            }
        }
        let fine = |passed: &[String], with: Option<u64>| Fine {
            at: now,
            passed: passed.to_vec(),
            with,
            shown: match with {
                Some(_) => String::new(),
                None => digest.clone(),
            },
            told_at: None,
            more: Map::new(),
        };
        for i in &press.items {
            let r = self.requests.get_mut(&i.request).expect("it is open");
            // For a step in the middle it is that request's own, so that each can be taken back.
            let with = (press.closes && i.request != n).then_some(n);
            // One that the assistant doesn't know of yet goes with it, and is taken back with it.
            let before = r.fine.take().filter(|f| f.told_at.is_none());
            let mut passed = before.map_or(Vec::new(), |f| f.passed);
            passed.retain(|s| is_pressed(r, s) && !i.stages.contains(s));
            passed.extend(i.stages.iter().cloned());
            r.fine = Some(fine(&passed, with));
            if press.closes {
                r.closed_at = Some(now);
                r.note = Some(match &i.proof {
                    Some(p) => format!("you said it is fine · {p}"),
                    None => "you said it is fine".into(),
                });
                self.off_with(i.request, now);
            }
        }
        true
    }

    /// The owner takes back that request `n` is fine (the first of [`Press::items`]): all is as it was
    /// before. Only until its assistant was told ([`Whole::told_fine`]), or closed it itself.
    pub fn unsay_fine(&mut self, n: u64) -> Done {
        let Some(at) = (self.requests.get(&n))
            .and_then(|r| r.fine.as_ref())
            .filter(|f| f.with.is_none())
            .map(|f| f.at)
        else {
            return refuse(format!("there is no “fine” on R{n} to take back"));
        };
        if self.told_fine(n) {
            return refuse(format!(
                "the assistant knows already that R{n} is fine: tell it what is missing"
            ));
        }
        let its = |m: u64, f: &Fine| f.at == at && (m == n || f.with == Some(n));
        for (m, r) in &self.requests {
            let since = r.closed_at.is_some_and(|c| c != at);
            if since && r.fine.as_ref().is_some_and(|f| its(*m, f)) {
                return refuse(format!(
                    "R{m} was closed since: tell the assistant what is missing"
                ));
            }
        }
        for (m, r) in &mut self.requests {
            let Some(fine) = r.fine.take_if(|f| its(*m, f)) else {
                continue;
            };
            for s in &fine.passed {
                // An answer since then stays.
                if is_pressed(r, s) {
                    r.passed.remove(s);
                }
            }
            if r.closed_at == Some(at) {
                r.closed_at = None;
                r.note = None;
            }
        }
        Ok(())
    }

    /// The list as its assistant is to see it: without the presses that it isn't told of yet, as the owner
    /// may still take them back.
    pub fn as_told(&self) -> Whole {
        let mut l = self.clone();
        let new = |r: &Request| {
            r.fine
                .as_ref()
                .is_some_and(|f| f.with.is_none() && f.told_at.is_none())
        };
        let all: Vec<u64> = (self
            .requests
            .iter()
            .filter(|(_, r)| new(r))
            .map(|(n, _)| *n))
        .collect();
        for n in all {
            let _ = l.unsay_fine(n);
        }
        l
    }

    /// Whether the assistant was told that request `n` is fine.
    pub fn told_fine(&self, n: u64) -> bool {
        let fine = self.requests.get(&n).and_then(|r| r.fine.as_ref());
        fine.is_some_and(|f| f.told_at.is_some())
    }

    /// Message `message` of the owner's says what is missing of request `n`: a no to each step of theirs that
    /// it is at, also where a question about it came up meanwhile. Where it is at none (any more), it is a
    /// word about it like any other.
    pub fn say_missing(&mut self, n: u64, message: u64, now: u64) {
        let open = |r: &Request| r.closed_at.is_none() && r.parent.is_none();
        if !self.requests.get(&n).is_some_and(open) {
            return;
        }
        let (closes, steps) = self.their_steps(n);
        let family = self.open_family(n);
        // Of a finished one they speak of the whole; else of the one that they had before them.
        let on: Vec<(u64, Vec<String>)> = match (closes, self.press(n)) {
            (true, _) => {
                let mut all: Vec<String> = steps.into_iter().flat_map(|(_, s)| s).collect();
                all.sort();
                all.dedup();
                vec![(n, all)]
            }
            (false, Some(p)) => p.items.into_iter().map(|i| (i.request, i.stages)).collect(),
            // What they are asked meanwhile changes nothing of what they had before them.
            (false, None) => match self.at_theirs(n) {
                Some((_, steps)) => steps.into_iter().take(1).collect(),
                None => steps.into_iter().filter(|(_, s)| !s.is_empty()).collect(),
            },
        };
        for (m, stages) in on {
            // That answers what they were asked about it meanwhile.
            let its =
                |r: Option<u64>| r == Some(m) || (closes && r.is_some_and(|r| family.contains(&r)));
            for q in self
                .questions
                .values_mut()
                .filter(|q| q.open() && its(q.request))
            {
                if q.stage.as_ref().is_some_and(|s| stages.contains(s)) {
                    q.settled_at = Some(now);
                    q.settled = Some(format!("you said what is missing (M{message})"));
                }
            }
            for d in self
                .decisions
                .values_mut()
                .filter(|d| d.waits(now) && its(d.request))
            {
                if d.stage.as_ref().is_some_and(|s| stages.contains(s)) {
                    d.off_at = Some(now);
                    d.off = Some(format!("the owner said what is missing (M{message})"));
                }
            }
            let r = self.requests.get_mut(&m).expect("it is open");
            for s in &stages {
                if !r.turned_down.contains(s) {
                    r.turned_down.push(s.clone());
                }
            }
            // What they said before of another step holds on.
            let mut all = r.missing.take().map_or(Vec::new(), |m| m.stages);
            all.extend(stages);
            all.sort();
            all.dedup();
            r.missing = Some(Missing {
                message,
                at: now,
                stages: all,
                more: Map::new(),
            });
        }
    }
}

#[cfg(test)]
mod tests;
