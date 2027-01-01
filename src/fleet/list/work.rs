//! What is done with a list, and what is refused: the assistant's side ([`Whole::sort`] and the like)
//! and the owner's answers. All of it works on the list alone; who may do it is the server's to say
//! ([`crate::fleet::server::routes`]).
//!
//! A refusal is a sentence for the assistant to act on.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Map;

use super::levels::{named_areas, seen, Decision};
use super::press::{Live, GRACE};
use super::steps::{Due, Why};
use super::{
    stages_for, Answer, By, Choice, Group, Leaves, LeftOut, Message, Next, Passed, Picture,
    Question, Request, Source, Stage, ToRun, Who, Whole,
};
use crate::fleet::claude::pulls::item;

/// Characters of a title.
pub(super) const MAX_TITLE: usize = 40;
/// Characters of a question, the decision first.
const MAX_QUESTION: usize = 140;
pub(super) const MAX_OPTIONS: usize = 4;
pub(super) const MAX_LABEL: usize = 80;
/// Characters of a line on how a request stands, or of what comes next.
pub(super) const MAX_LINE: usize = 160;
/// Characters of a note, a proof or a reason.
pub(super) const MAX_NOTE: usize = 2000;
/// The most that the owner is asked to run: whole, or they can't know what it does.
const MAX_RUN: usize = 900;
const MAX_RUN_LINES: usize = 10;
/// How many things of one sort a request or question takes.
pub(super) const MAX_MANY: usize = 20;
/// How many pull requests are left as they are.
const MAX_LEFT: usize = 100;
/// The furthest a next step may lie ahead.
pub(super) const FAR: u64 = 92 * 24 * 3600 * 1000;
/// Characters of a message that the overview has: of a longer one the assistant asks for the rest.
pub const SHOWN: usize = 4000;

/// Why something isn't done.
pub type Refused = String;
pub(super) type Done<T = ()> = Result<T, Refused>;

pub(super) fn refuse<T>(why: impl Into<String>) -> Done<T> {
    Err(why.into())
}

pub(super) fn some(text: &str) -> Option<&str> {
    Some(text.trim()).filter(|t| !t.is_empty())
}

/// `text` as `what`, on one line of 1 to `max` characters.
pub(super) fn short(what: &str, text: &str, max: usize) -> Done<String> {
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match one.chars().count() {
        0 => refuse(format!("{what} is empty")),
        n if n > max => refuse(format!("{what} has at most {max} characters, this has {n}")),
        _ => Ok(one),
    }
}

/// `text` as `what`, up to [`MAX_NOTE`] characters.
pub(super) fn note(what: &str, text: &str) -> Done<String> {
    match some(text) {
        None => refuse(format!("{what} is empty")),
        Some(t) if t.chars().count() > MAX_NOTE => {
            refuse(format!("{what} has at most {MAX_NOTE} characters"))
        }
        Some(t) => Ok(t.to_owned()),
    }
}

/// Words that say nothing by themselves: a message is sorted without them.
const FILLER: &[&str] = &[
    "and", "also", "oh", "ok", "okay", "so", "then", "plus", "but", "or", "please", "the", "a",
    "um", "well", "too",
];

/// The words of `text`, in lower case.
pub(super) fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// The parts of the owner's message `whole` that none of `quotes` covers, or the first quote that
/// isn't in it. Compared word by word, whatever the spaces and marks between.
pub(super) fn uncovered<'a>(whole: &str, quotes: &[&'a str]) -> Result<Vec<String>, &'a str> {
    let all = words(whole);
    let mut covered = vec![false; all.len()];
    for quote in quotes {
        let q = words(quote);
        let mut found = false;
        if !q.is_empty() && q.len() <= all.len() {
            for at in 0..=all.len() - q.len() {
                if all[at..at + q.len()] == q[..] {
                    covered[at..at + q.len()].fill(true);
                    found = true;
                }
            }
        }
        if !found {
            return Err(quote);
        }
    }
    let mut parts: Vec<Vec<&str>> = vec![Vec::new()];
    for (w, c) in all.iter().zip(covered) {
        match c {
            true => parts.push(Vec::new()),
            false => parts.last_mut().expect("one at least").push(w),
        }
    }
    parts.retain(|p| p.iter().any(|w| !FILLER.contains(w)));
    Ok(parts.into_iter().map(|p| p.join(" ")).collect())
}

/// A request as the assistant files it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct New {
    pub title: String,
    pub words: String,
    pub kind: Option<String>,
    pub part_of: Option<String>,
    pub links: Vec<String>,
}

/// What changes of a request; what is left out stays.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Set {
    pub title: Option<String>,
    pub line: Option<String>,
    pub links: Option<Vec<String>>,
    pub kind: Option<String>,
    pub part_of: Option<String>,
    pub next: Option<Step>,
    /// Where the owner finds what was done.
    pub live: Option<String>,
}

/// What comes next, as the assistant says it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Step {
    pub what: String,
    /// What it waits for, in words.
    #[serde(rename = "for")]
    pub waits_for: Option<String>,
    /// `4h`, `3d` or `2w` from now.
    pub look: Option<String>,
    pub after: Vec<String>,
}

/// A question as the assistant asks it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Ask {
    pub text: String,
    pub options: Vec<Choice>,
    pub pick: Option<usize>,
    pub why: String,
    pub detail: String,
    pub pictures: Vec<Picture>,
    pub run: Option<ToRun>,
    pub kind: String,
    pub for_good: bool,
    pub request: Option<String>,
    /// As the server found it, never as it was said.
    #[serde(skip)]
    pub need: Option<super::listed::Need>,
    pub stage: Option<String>,
    pub yes: Option<usize>,
    /// The areas it falls under, each with the level that would let the assistant decide it.
    pub areas: Option<BTreeMap<String, String>>,
    pub rule: Option<String>,
}

/// The number in `name` (`R12`) of a thing with `letter`.
pub fn number(letter: char, name: &str) -> Done<u64> {
    let name = name.trim();
    let digits = name.strip_prefix([letter, letter.to_ascii_lowercase()]);
    let n = digits.and_then(|d| d.parse().ok());
    n.ok_or_else(|| {
        format!("{name:?} is no {letter}…: they are called {letter}1, {letter}2 and so on")
    })
}

/// Milliseconds of `4h`, `3d` or `2w`.
fn span(text: &str) -> Option<u64> {
    let text = text.trim();
    let hours = match text.chars().last()? {
        'h' => 1,
        'd' => 24,
        'w' => 7 * 24,
        _ => return None,
    };
    let n: u64 = text[..text.len() - 1].trim_end().parse().ok()?;
    (n > 0).then(|| n.checked_mul(hours * 3600 * 1000))?
}

pub(super) fn many<T>(what: &str, all: &[T]) -> Done {
    match all.len() > MAX_MANY {
        true => refuse(format!("at most {MAX_MANY} {what}")),
        false => Ok(()),
    }
}

/// Whether the owner can read `run` whole before they run it.
pub(super) fn can_be_run(run: &ToRun) -> Done {
    let plain = |c: char| c == '\n' || (' '..='~').contains(&c);
    if some(&run.text).is_none() || !run.text.chars().all(plain) {
        return refuse("a command has plain characters only: what they copy must be what they see");
    }
    if run.text.len() > MAX_RUN || run.text.lines().count() > MAX_RUN_LINES {
        return refuse(
            "too long to read before running it: have a session put it in a script in the \
             repository, and give the line that runs that",
        );
    }
    short("the machine it is for (`on`)", &run.on, MAX_LABEL)?;
    Ok(())
}

impl Whole {
    pub(super) fn request(&self, name: &str) -> Done<u64> {
        let n = number('R', name)?;
        match self.requests.contains_key(&n) {
            true => Ok(n),
            false => refuse(format!("there is no R{n}")),
        }
    }

    /// An open request, to be changed.
    pub(super) fn open_request(&mut self, name: &str) -> Done<(u64, &mut Request)> {
        let n = self.request(name)?;
        let r = self.requests.get_mut(&n).expect("it is there");
        match r.closed_at {
            Some(_) => refuse(format!("R{n} is closed")),
            None => Ok((n, r)),
        }
    }

    fn known_kind(&self, kind: &str) -> Done<Option<String>> {
        let Some(kind) = some(kind) else {
            return Ok(None);
        };
        let mut all: Vec<&str> = (self.about.stages.iter())
            .flat_map(|s| s.kinds.iter().map(String::as_str))
            .collect();
        all.sort_unstable();
        all.dedup();
        match all.contains(&kind) {
            true => Ok(Some(kind.to_owned())),
            false => refuse(format!(
                "there is no kind {kind:?}. The stages have: {}",
                match all.is_empty() {
                    true => "none".into(),
                    false => all.join(", "),
                }
            )),
        }
    }

    /// The request that `n` (none: a new one) becomes a part of.
    fn whole_of(&self, n: Option<u64>, name: &str) -> Done<u64> {
        let whole = self.request(name)?;
        let its = &self.requests[&whole];
        if its.closed_at.is_some() {
            return refuse(format!("R{whole} is closed"));
        }
        if its.parent.is_some() || n == Some(whole) || n.is_some_and(|n| !self.parts(n).is_empty())
        {
            return refuse("there is only one level of parts");
        }
        Ok(whole)
    }

    /// A request from what the assistant says of it, without where it comes from.
    fn drafted(&self, new: New, now: u64) -> Done<Request> {
        many("links", &new.links)?;
        Ok(Request {
            title: short("a title", &new.title, MAX_TITLE)?,
            words: new.words.trim().to_owned(),
            from: None,
            answer: None,
            own: None,
            asked_at: now,
            kind: self.known_kind(new.kind.as_deref().unwrap_or_default())?,
            parent: match new.part_of.as_deref().and_then(some) {
                Some(p) => Some(self.whole_of(None, p)?),
                None => None,
            },
            who: Vec::new(),
            begun_at: None,
            links: new.links,
            line: String::new(),
            line_at: None,
            next: None,
            passed: Default::default(),
            waiting: BTreeMap::new(),
            turned_down: Vec::new(),
            live: None,
            fine: None,
            missing: None,
            closed_at: None,
            dropped: false,
            by_owner: false,
            told_at: None,
            note: None,
            different: None,
            more: Map::new(),
        })
    }

    fn file(&mut self, r: Request) -> u64 {
        self.last.request += 1;
        self.requests.insert(self.last.request, r);
        self.last.request
    }

    /// Say what became of all of a message of the owner's: requests with their exact words, and what is
    /// none, and why. Refused while a part of it is neither. The new requests' numbers.
    pub fn sort(
        &mut self,
        message: &str,
        requests: Vec<New>,
        mut left_out: Vec<LeftOut>,
        nothing: Option<&str>,
        now: u64,
    ) -> Done<Vec<u64>> {
        let n = number('M', message)?;
        let Some(m) = self.messages.get(&n) else {
            return refuse(format!("there is no M{n}"));
        };
        if m.sorted_at.is_some() {
            return refuse(format!("M{n} is sorted already: use list_add or list_set"));
        }
        let (whole, at) = (m.text.clone(), m.at);
        let unread = m.read_at.is_none() && whole.chars().count() > SHOWN;
        match nothing.and_then(some) {
            Some(_) if unread => {
                return refuse(format!(
                    "you have seen only the start of M{n}: read all of it with list_show and \
                     `message` first"
                ))
            }
            Some(why) if requests.is_empty() && left_out.is_empty() => left_out.push(LeftOut {
                quote: whole.clone(),
                why: note("the reason", why)?,
                more: Map::new(),
            }),
            Some(_) => {
                return refuse("`nothing` is for a message with no request in it: leave it out")
            }
            None => {
                if requests.is_empty() && left_out.is_empty() {
                    return refuse(
                        "say what became of it: `requests`, `left_out`, or `nothing` with the reason",
                    );
                }
                let quotes = (requests.iter().map(|r| r.words.as_str()))
                    .chain(left_out.iter().map(|l| l.quote.as_str()));
                match uncovered(&whole, &quotes.collect::<Vec<_>>()) {
                    Err(q) => {
                        return refuse(format!(
                            "these words are not in M{n}: {q:?}. Quote the owner exactly"
                        ))
                    }
                    Ok(missed) if !missed.is_empty() => {
                        return refuse(format!(
                            "nothing says what became of these parts of M{n}; add them to a \
                             request's words, or to left_out with the reason:\n- {}",
                            missed.join("\n- ")
                        ))
                    }
                    Ok(_) => {}
                }
                if left_out.iter().any(|l| some(&l.why).is_none()) {
                    return refuse("say why each part that is left out is no request");
                }
            }
        }
        let mut made = Vec::new();
        for new in requests {
            let mut r = self.drafted(new, at)?;
            r.from = Some(n);
            made.push(self.file(r));
        }
        let m = self.messages.get_mut(&n).expect("it is there");
        m.sorted_at = Some(now);
        m.left_out = left_out;
        Ok(made)
    }

    /// File a request that no message has the words of: one that comes from the owner's answer to
    /// question `answer`, else the assistant's own, with the reason `own`.
    pub fn add(
        &mut self,
        new: New,
        answer: Option<&str>,
        own: Option<&str>,
        now: u64,
    ) -> Done<u64> {
        if some(&new.words).is_none() {
            return refuse("say in `words` what is to be done");
        }
        let mut r = self.drafted(new, now)?;
        match (answer.and_then(some), own.and_then(some)) {
            (Some(q), None) => {
                let n = number('Q', q)?;
                let its = self.questions.get(&n);
                if its.is_some_and(|q| q.imported()) {
                    return refuse(format!(
                        "Q{n} was answered in the list before this one, which nobody saw here: file it \
                         with `own` and why, or ask them"
                    ));
                }
                if !its.is_some_and(|q| q.answer.is_some()) {
                    return refuse(format!("Q{n} has no answer of the owner's"));
                }
                r.answer = Some(n);
            }
            (None, Some(why)) => r.own = Some(note("`own`", why)?),
            _ => {
                return refuse(
                    "say where it comes from: `answer` (the question whose answer the owner gave), or \
                     `own` with why you file it yourself. What the owner wrote is sorted with list_sort, \
                     so that it stays theirs",
                )
            }
        }
        Ok(self.file(r))
    }

    /// Change what a request says of itself, and who is on it (`None`: as it was).
    pub fn set(&mut self, name: &str, set: Set, who: Option<Vec<Who>>, now: u64) -> Done<u64> {
        let (n, _) = self.open_request(name)?;
        let kind = set
            .kind
            .as_deref()
            .map(|k| self.known_kind(k))
            .transpose()?;
        let parent = match set.part_of.as_deref() {
            None => None,
            Some(p) => Some(match some(p) {
                Some(p) => Some(self.whole_of(Some(n), p)?),
                None => None,
            }),
        };
        let next = match set.next {
            None => None,
            Some(step) => Some(self.step(n, step, now)?),
        };
        if parent.is_some_and(|p| p != self.requests[&n].parent) {
            if let Some(no) = self.tied(n) {
                return refuse(format!(
                    "R{n} stays a part of what it is: there the owner gave no yes ({no}), and that holds for it too"
                ));
            }
        }
        let live = set.live.as_deref().and_then(some);
        let live = live.map(|l| seen("`live`", l, MAX_LINE)).transpose()?;
        many("links", set.links.as_deref().unwrap_or_default())?;
        if let Some(kind) = &kind {
            self.keeps_their_stages(n, kind.as_deref())?;
        }
        let r = self.requests.get_mut(&n).expect("it is open");
        if let Some(t) = set.title {
            r.title = short("a title", &t, MAX_TITLE)?;
        }
        if let Some(l) = set.line {
            r.line = short("the line", &l, MAX_LINE)?;
            r.line_at = Some(now);
        }
        if let Some(text) = live {
            let more = Map::new();
            r.live = Some(Live {
                text,
                at: now,
                more,
            });
        }
        if let Some(links) = set.links.filter(|l| *l != r.links) {
            r.links = links;
            // What a check said was of the others, also one that is there no more.
            r.passed.retain(|_, p| p.by != By::Check);
            r.waiting.clear();
        }
        r.kind = kind.unwrap_or_else(|| r.kind.take());
        r.parent = parent.unwrap_or(r.parent);
        if let Some(who) = who {
            many("sessions", &who)?;
            for w in &who {
                self.one_job(n, w)?;
            }
            let r = self.requests.get_mut(&n).expect("it is open");
            if !who.is_empty() {
                r.begun_at.get_or_insert(now);
                // Somebody has it now.
                r.next = None;
            }
            r.who = who;
        }
        if let Some(next) = next {
            self.requests.get_mut(&n).expect("it is open").next = next;
        }
        Ok(n)
    }

    /// Refused when request `n`, once it is of `kind`, would no longer go through a stage that it
    /// hasn't passed, and that is the owner's, or one that has a check, passed or not. The first kind it gets says what it is.
    fn keeps_their_stages(&self, n: u64, kind: Option<&str>) -> Done {
        let r = &self.requests[&n];
        let then = stages_for(&self.about.stages, kind);
        let asked = |s: &Stage| {
            let mut about = self.questions.values().filter(|q| q.request == Some(n));
            let asked = about.any(|q| q.stage.as_ref() == Some(&s.name));
            asked || self.missing_around(n, &s.name).is_some()
        };
        let goes = stages_for(&self.about.stages, r.kind.as_deref())
            .into_iter()
            .filter(|s| s.group == Group::Yours || s.check.is_some())
            // What a check passed counts for its links, and those may still change.
            .filter(|s| match r.passed.get(&s.name) {
                None => r.kind.is_some() || asked(s),
                Some(p) => s.check.is_some() && p.by == By::Check,
            })
            .find(|s| !then.iter().any(|t| t.name == s.name));
        match goes {
            Some(s) => refuse(format!(
                "as that kind R{n} would go past {:?}, which {}. If it was filed as the wrong kind, \
                 ask the owner to drop it, and file it anew",
                s.name,
                match s.group {
                    Group::Yours => "is the owner's",
                    _ => "a check tells",
                }
            )),
            None if r.kind.is_some() && kind.is_none() => {
                refuse("a request that has a kind keeps one: give the other kind")
            }
            None => Ok(()),
        }
    }

    /// The owner's last answer about `stage` of request `n`, when it was no yes: its question's
    /// number, and when. A yes that was not pressed passes nothing, so it doesn't end a no either.
    pub(super) fn turned_down(&self, n: u64, stage: &str) -> Option<(u64, u64)> {
        let its = |q: &Question| q.request == Some(n) && q.stage.as_deref() == Some(stage);
        let about = self.questions.iter().filter(|(_, q)| its(q));
        let last = about
            .filter_map(|(m, q)| Some((*m, q, q.answer.as_ref()?)))
            .filter(|(_, q, a)| {
                a.source == Source::Pressed || a.picked.is_none() || a.picked != q.yes
            })
            .max_by_key(|(m, _, a)| (a.at, *m))?;
        let (m, q, a) = last;
        (a.picked.is_none() || a.picked != q.yes).then_some((m, a.at))
    }

    /// A session has one job from its start to its end: what isn't a part of that goes to a new one,
    /// unless the owner asked for it in that very session.
    fn one_job(&self, n: u64, who: &Who) -> Done {
        let r = &self.requests[&n];
        let top = |n: u64, r: &Request| r.parent.unwrap_or(n);
        let its = |r: &Request| r.who.iter().any(|w| w.id == who.id);
        let message = r.from.and_then(|m| self.messages.get(&m));
        if its(r) || message.is_some_and(|m| m.session.as_deref() == Some(&who.id)) {
            return Ok(());
        }
        let jobs = self.requests.iter().filter(|(_, r)| its(r));
        let other: Vec<u64> = jobs.map(|(m, r)| top(*m, r)).collect();
        match other.first() {
            Some(job) if !other.contains(&top(n, r)) => refuse(format!(
                "{} has its job already: R{job}. One session, one job: start a new one for this. Only \
                 what that job needs or broke is a part of it (`part_of`)",
                who.name
            )),
            _ => Ok(()),
        }
    }

    /// The next step of request `n`; `None` when `step` says nothing.
    fn step(&self, n: u64, step: Step, now: u64) -> Done<Option<Next>> {
        if some(&step.what).is_none() && step.look.is_none() && step.after.is_empty() {
            return Ok(None);
        }
        let what = short("the next step", &step.what, MAX_LINE)?;
        let waits_for = step.waits_for.as_deref().and_then(some);
        let waits_for = waits_for.map(|w| seen("`for`", w, MAX_LINE)).transpose()?;
        many("things to wait for", &step.after)?;
        let mut after = Vec::new();
        for a in &step.after {
            let a = a.trim();
            if item(a).is_some() || a == "release" {
                after.push(a.to_owned());
                continue;
            }
            let other = self.request(a).map_err(|_| {
                format!(
                    "{a:?} is nothing to wait for: a request (R12), the link of a pull request or an \
                     issue, or `release`"
                )
            })?;
            if other == n {
                return refuse(format!("R{n} can't wait for itself"));
            }
            if self.requests[&other].closed_at.is_some() {
                return refuse(format!(
                    "R{other} is closed already: there is nothing to wait for"
                ));
            }
            after.push(format!("R{other}"));
        }
        let look = match step.look.as_deref() {
            None if after.is_empty() => {
                return refuse("say when it is looked at again: `look` (4h, 3d, 2w), or `after`")
            }
            // What it waits for may never happen.
            None => 7 * 24 * 3600 * 1000,
            Some(l) => match span(l) {
                Some(ms) if ms <= FAR => ms,
                Some(_) => return refuse("at most 13 weeks ahead: then it gets a new time"),
                None => return refuse(format!("`look` is 4h, 3d or 2w from now, not {l:?}")),
            },
        };
        let waits_for = waits_for.or_else(|| self.named(&after));
        Ok(Some(Next {
            what,
            waits_for,
            look: now + look,
            after,
            said_at: Some(now),
            over: Default::default(),
            more: Map::new(),
        }))
    }

    /// What a next step waits for, in words, where its assistant gave only the things themselves.
    fn named(&self, after: &[String]) -> Option<String> {
        let one = |a: &String| match item(a) {
            Some((_, n)) => format!("#{n}"),
            None if a == "release" => "the next release".into(),
            None => {
                let r = number('R', a).ok().and_then(|n| self.requests.get(&n));
                r.map_or(a.clone(), |r| {
                    format!("“{}”", super::checks::says(&r.title))
                })
            }
        };
        (!after.is_empty()).then(|| after.iter().map(one).collect::<Vec<_>>().join(", "))
    }

    /// The stage `name` that is for request `n`.
    pub(super) fn stage_of(&self, n: u64, name: &str) -> Done<&Stage> {
        let its = stages_for(&self.about.stages, self.requests[&n].kind.as_deref());
        its.iter().find(|s| s.name == name).copied().ok_or_else(|| {
            let all: Vec<_> = its.iter().map(|s| s.name.as_str()).collect();
            format!("R{n} has no stage {name:?}. It has: {}", all.join(", "))
        })
    }

    /// A stage that a session says it passed: never one of the owner's, nor one that a check tells.
    pub fn pass(&mut self, name: &str, stage: &str, proof: &str, now: u64) -> Done<u64> {
        let (n, _) = self.open_request(name)?;
        let s = self.stage_of(n, stage)?;
        if self.closes_with(n, stage) {
            return refuse(format!(
                "{stage} is the owner's, and their page asks them by itself: don't ask them too"
            ));
        }
        if s.group == Group::Yours {
            return refuse(format!(
                "{stage} is the owner's: ask them with list_ask, with `request`, `stage` and which \
                 option is the `yes`"
            ));
        }
        if let Some(check) = &s.check {
            return refuse(format!(
                "{stage} passes by its check ({check}), not by anybody's word"
            ));
        }
        self.mark(n, stage, By::Session, note("the proof", proof)?, None, now);
        Ok(n)
    }

    /// A stage of the owner's that something they wrote passes: `words`, exactly, in message `said_in`.
    /// Only where they agreed to that for the stage.
    pub fn pass_by_words(
        &mut self,
        name: &str,
        stage: &str,
        said_in: &str,
        said: &str,
        now: u64,
    ) -> Done<u64> {
        let (n, r) = self.open_request(name)?;
        let asked_at = r.asked_at;
        let s = self.stage_of(n, stage)?;
        if s.group != Group::Yours || !s.words {
            return refuse(format!(
                "{stage} doesn't pass by what the owner wrote somewhere: ask them with list_ask, with \
                 `request`, `stage` and which option is the `yes`"
            ));
        }
        let m = number('M', said_in)?;
        let Some(message) = self.messages.get(&m) else {
            return refuse(format!("there is no M{m}"));
        };
        if !matches!(message.source, Source::Pressed | Source::Typed) {
            return refuse(format!(
                "nobody knows whether the owner wrote M{m} themselves"
            ));
        }
        if message.picked {
            return refuse(format!(
                "M{m} is a choice that a session wrote, not the owner's own words: ask with list_ask"
            ));
        }
        if message.at <= asked_at {
            return refuse(format!("M{m} is no answer to R{n}: it is older"));
        }
        if let Some((q, at)) = self.turned_down(n, stage) {
            if message.at <= at && message.to != Some(q) {
                return refuse(format!("M{m} is older than their answer to Q{q}, no yes"));
            }
        }
        if self
            .missing_around(n, stage)
            .is_some_and(|at| message.at <= at)
        {
            return refuse(format!("M{m} is not newer than what they said is missing"));
        }
        let has = self.requests[&n].passed.get(stage).map(|p| p.by);
        if has.is_some_and(|by| by > By::Words) {
            return refuse(format!("R{n} has passed {stage} already"));
        }
        if uncovered(&message.text, &[said]).is_err() {
            return refuse(format!(
                "these words are not in M{m}: quote the owner exactly"
            ));
        }
        if words(said).len() < 3 {
            return refuse(
                "a word or two can be about anything: that counts only as the answer to a question. \
                 Ask it with list_ask",
            );
        }
        let used = |p: &Passed| p.message == Some(m);
        if self.requests.values().any(|r| r.passed.values().any(used)) {
            return refuse(format!(
                "M{m} has passed a stage already: ask with list_ask"
            ));
        }
        let proof = format!("in their words: {said:?}");
        let mark = self.mark(n, stage, By::Words, proof, None, now);
        mark.message = Some(m);
        Ok(n)
    }

    pub(super) fn mark(
        &mut self,
        n: u64,
        stage: &str,
        by: By,
        proof: String,
        question: Option<u64>,
        now: u64,
    ) -> &mut Passed {
        let new = Passed {
            by,
            proof,
            at: now,
            question,
            message: None,
            about: None,
            decision: None,
            more: Map::new(),
        };
        let r = self.requests.get_mut(&n).expect("it is there");
        let passed = r
            .passed
            .entry(stage.to_owned())
            .or_insert_with(|| new.clone());
        // What a session says never takes the place of what the owner or a check said.
        if by >= passed.by {
            *passed = new;
        }
        passed
    }

    /// A stage didn't pass after all, which a session or the assistant had said.
    pub fn unpass(&mut self, name: &str, stage: &str) -> Done<u64> {
        let (n, r) = self.open_request(name)?;
        match r.passed.get(stage).map(|p| p.by) {
            None => refuse(format!("R{n} has not passed {stage}")),
            Some(By::Session | By::Words) => {
                r.passed.remove(stage);
                Ok(n)
            }
            Some(_) => refuse(format!("{stage} was passed by the owner or a check")),
        }
    }

    /// Ask the owner. What is asked stays as it is from then on.
    pub fn ask(&mut self, a: Ask, now: u64) -> Done<u64> {
        let text = short("a question", &a.text, MAX_QUESTION)?;
        if let Some((n, _)) = self
            .questions
            .iter()
            .find(|(_, q)| q.open() && q.text == text)
        {
            return refuse(format!("Q{n} asks that already"));
        }
        if a.options.len() > MAX_OPTIONS {
            return refuse(format!(
                "at most {MAX_OPTIONS} options: own words are always the last choice"
            ));
        }
        let mut options = Vec::new();
        for o in a.options {
            let label = short("an option", &o.label, MAX_LABEL)?;
            if options.iter().any(|x: &Choice| x.label == label) {
                return refuse("two options say the same");
            }
            let text = o.text.trim().to_owned();
            options.push(Choice { label, text, ..o });
        }
        let one = |what: &str, n: Option<usize>| match n {
            Some(n) if n == 0 || n > options.len() => {
                refuse(format!("`{what}` is the number of an option, from 1"))
            }
            n => Ok(n),
        };
        let (pick, yes) = (one("pick", a.pick)?, one("yes", a.yes)?);
        if a.for_good && pick.is_some() {
            return refuse("what can't be undone gets no pick of yours: leave `pick` out");
        }
        if pick.is_some() && some(&a.why).is_none() {
            return refuse("say in one line why you pick that: `why`");
        }
        if let Some(r) = a.request.as_deref().and_then(some) {
            let n = self.request(r)?;
            if let Some(why) = self.just_answered(n) {
                return refuse(format!("nothing was asked: {why}"));
            }
        }
        let request = match a.request.as_deref().and_then(some) {
            Some(r) if a.stage.as_deref().and_then(some).is_none() => Some(self.request(r)?),
            Some(r) => Some(self.open_request(r)?.0),
            None => None,
        };
        let stage = match (request, a.stage.as_deref().and_then(some), yes) {
            (_, None, _) => None,
            (Some(r), Some(s), Some(_)) if self.stage_of(r, s)?.group == Group::Yours => {
                Some(s.to_owned())
            }
            (Some(_), Some(s), Some(_)) => {
                return refuse(format!("{s} isn't the owner's to pass"));
            }
            _ => return refuse(
                "`stage` and `yes` go together, with `request`: the option `yes` passes that stage",
            ),
        };
        let about = request.zip(stage.as_deref());
        if let Some(why) = about.and_then(|(r, s)| self.asked_already(r, s, now)) {
            return refuse(why);
        }
        if let Some((r, s)) = about {
            let parts = self.parts_at(r, s);
            if !parts.is_empty() {
                return refuse(format!(
                    "a yes to R{r} doesn't pass {s:?} for its parts, and they would be asked again: {}",
                    match self.closes_with(r, s) || self.closes_with(number('R', &parts[0])?, s) {
                        true => "their page asks them about all of it by itself".into(),
                        false => format!("ask about {}", parts.join(", ")),
                    }
                ));
            }
        }
        many("pictures", &a.pictures)?;
        if a.pictures.iter().any(|p| !p.path.starts_with(['/', '~'])) {
            return refuse("give each picture's full path");
        }
        if let Some(run) = &a.run {
            can_be_run(run)?;
        }
        let areas = match &a.areas {
            Some(areas) => named_areas(areas)?,
            None if stage.as_deref().is_some_and(|s| self.has_area(s)) => BTreeMap::new(),
            None => {
                return refuse(
                    "say in `areas` what a yes lets you do, such as {\"merge\": \"some\"}, or {} when it asks \
                     leave for nothing",
                )
            }
        };
        if yes.is_none() && !(areas.is_empty() && !a.for_good) {
            return refuse("say which option is the `yes` to what it asks leave for");
        }
        let areas = self.leave_for(areas, stage.as_deref(), a.for_good);
        let rule = match a.rule.as_deref().and_then(some) {
            Some(l) => Some(self.live_rule(l)?),
            None => None,
        };
        let detail = a.detail.trim();
        if detail.chars().count() > 4 * MAX_NOTE {
            return refuse(format!("`detail` has at most {} characters", 4 * MAX_NOTE));
        }
        let question = Question {
            text,
            options,
            pick,
            why: match some(&a.why) {
                Some(w) => short("`why`", w, 2 * MAX_LINE)?,
                None => String::new(),
            },
            detail: detail.to_owned(),
            pictures: a.pictures,
            run: a.run,
            kind: short(
                "`kind`, the sort of decision (look, wording, merge, …),",
                &a.kind,
                40,
            )?
            .to_lowercase(),
            for_good: a.for_good,
            request,
            need: a.need,
            stage,
            yes,
            areas,
            rule,
            at: now,
            answer: None,
            taken_at: None,
            settled_at: None,
            settled: None,
            more: Map::new(),
        };
        self.last.question += 1;
        self.questions.insert(self.last.question, question);
        Ok(self.last.question)
    }

    fn has_area(&self, stage: &str) -> bool {
        let mut all = self.about.stages.iter();
        all.any(|s| s.name == stage && s.area.is_some())
    }

    /// Take a question back that is none any more.
    pub fn settle(&mut self, name: &str, why: &str, now: u64) -> Done<u64> {
        let n = number('Q', name)?;
        let why = note("the reason", why)?;
        match self.questions.get_mut(&n) {
            None => refuse(format!("there is no Q{n}")),
            Some(q) if !q.open() => refuse(format!("Q{n} is not open")),
            Some(q) => {
                q.settled_at = Some(now);
                q.settled = Some(why);
                Ok(n)
            }
        }
    }

    /// Leave pull request `pull` (`#12`, or its link) of the list's `project` as it is, until somebody does
    /// something on it. Its name.
    pub fn leave(&mut self, project: &str, pull: &str, why: &str, now: u64) -> Done<String> {
        let pull = pull.trim();
        let n = match item(pull).filter(|_| pull.contains("/pull/")) {
            Some((of, n)) => {
                let own = project.split('/').take(2).collect::<Vec<_>>().join("/");
                if !of.eq_ignore_ascii_case(&own) {
                    return refuse(format!("{pull:?} is no pull request of this project"));
                }
                Some(n)
            }
            None => pull.strip_prefix('#').unwrap_or(pull).parse().ok(),
        };
        let Some(n) = n.filter(|n| *n > 0) else {
            return refuse(format!("{pull:?} is no pull request: give its number, #12"));
        };
        let why = short("the reason", why, MAX_LINE)?;
        let more = Map::new();
        let name = format!("#{n}");
        let new = !self.about.leaves.contains_key(&name);
        if new && self.about.leaves.len() >= MAX_LEFT {
            // The oldest may long be closed; if not, it comes up again.
            let all = self.about.leaves.iter();
            let oldest = all.min_by_key(|(_, l)| l.at).map(|(name, _)| name.clone());
            self.about.leaves.remove(&oldest.unwrap_or_default());
        }
        let leaves = Leaves { why, at: now, more };
        self.about.leaves.insert(name.clone(), leaves);
        Ok(name)
    }

    /// The owner answers question `n`: one of its options, or `own` words. They can change it until the
    /// assistant got it. `source` says how it came; only [`Source::Pressed`] passes a stage.
    pub fn answer(
        &mut self,
        n: u64,
        picked: Option<usize>,
        own: Option<&str>,
        source: Source,
        now: u64,
    ) -> Done {
        let Some(q) = self.questions.get(&n) else {
            return refuse(format!("there is no Q{n}"));
        };
        if q.settled_at.is_some() {
            return refuse(format!(
                "Q{n} was taken back: {}",
                q.settled.as_deref().unwrap_or("")
            ));
        }
        let own = own.and_then(some);
        // Maybe sent again, since nobody heard that it was here.
        let same = q.answer.as_ref().is_some_and(|a| {
            let words = a.message.and_then(|m| self.messages.get(&m));
            let words = words.map(|m| m.text.as_str());
            a.source == source && a.picked == picked && words == own
        });
        if q.taken_at.is_some() {
            if same {
                return Ok(());
            }
            return refuse(format!("the assistant has the answer to Q{n} already"));
        }
        let fits = match (picked, own) {
            (Some(p), None) => p > 0 && p <= q.options.len(),
            (None, Some(_)) => true,
            _ => false,
        };
        if !fits {
            return refuse("an answer is one of the options, or words");
        }
        let (request, stage, yes) = (q.request, q.stage.clone(), q.yes);
        let pressed = |a: &Answer| a.source == Source::Pressed;
        if source != Source::Pressed && picked == yes && q.answer.as_ref().is_some_and(pressed) {
            return refuse(format!("the owner answered Q{n} in a view already"));
        }
        let label = picked.map(|p| q.options[p - 1].label.clone());
        let before = q.answer.as_ref().and_then(|a| a.message);
        // The answer before this one goes, with all it did.
        if let Some(m) = before {
            if self.messages.get(&m).is_some_and(|m| m.sorted_at.is_some()) {
                if same {
                    return Ok(());
                }
                return refuse(format!("the assistant has the answer to Q{n} already"));
            }
            self.messages.remove(&m);
        }
        let undid = (self.questions.get_mut(&n)).and_then(|q| q.answer.as_mut()?.undid.take());
        for r in self.requests.values_mut() {
            r.passed.retain(|_, p| p.question != Some(n));
        }
        let open = |r: &u64| self.requests.get(r).is_some_and(|r| r.closed_at.is_none());
        let its = request.filter(open).zip(stage);
        let mut now_undid = None;
        if let Some((r, stage)) = &its {
            let r = self.requests.get_mut(r).expect("it is open");
            if let Some(p) = undid {
                r.passed.entry(stage.clone()).or_insert(p);
            }
            // Their last word on a stage counts: anything but the yes takes an earlier one back.
            if picked != yes || source == Source::Pressed {
                now_undid = r.passed.remove(stage);
            }
        }
        let message = own.map(|text| {
            let said = Message {
                text: text.to_owned(),
                at: now,
                source,
                key: None,
                session: None,
                session_name: None,
                to: Some(n),
                change: None,
                asked: None,
                picked: false,
                pictures: 0,
                about: None,
                seen_at: None,
                sorted_at: None,
                read_at: None,
                left_out: Vec::new(),
                more: Map::new(),
            };
            self.hear(said).0
        });
        self.questions.get_mut(&n).expect("it is there").answer = Some(Answer {
            picked,
            message,
            at: now,
            source,
            undid: now_undid,
            more: Map::new(),
        });
        if let Some((r, stage)) = &its {
            let no = self.turned_down(*r, stage).is_some();
            let r = self.requests.get_mut(r).expect("it is open");
            r.turned_down.retain(|s| s != stage);
            if no {
                r.turned_down.push(stage.clone());
            }
        }
        if let (Some((r, stage)), Some(label)) = (its, label) {
            if picked == yes && source == Source::Pressed {
                let proof = format!("Q{n}: {label:?}");
                self.mark(r, &stage, By::Owner, proof, Some(n), now);
            }
        }
        Ok(())
    }

    /// The questions about request `n`, or whose answer it comes from.
    pub fn asked_about(&self, n: u64) -> Vec<(u64, &Question)> {
        let from = self.requests.get(&n).and_then(|r| r.answer);
        let its = |(q, x): &(&u64, &Question)| x.request == Some(n) || from == Some(**q);
        let all = self.questions.iter().filter(its);
        all.map(|(q, x)| (*q, x)).collect()
    }

    /// What the owner answered to `q`, in words.
    pub fn answered(&self, q: &Question) -> Option<String> {
        let a = q.answer.as_ref()?;
        let words = a.message.and_then(|m| self.messages.get(&m));
        let label = a.picked.and_then(|p| q.options.get(p - 1));
        words
            .map(|m| m.text.clone())
            .or_else(|| label.map(|o| o.label.clone()))
    }

    /// Close request `name` as done. `different` says what came out other than the owner's words and
    /// later answers have it; without it, those are what the refusal says.
    pub fn close(
        &mut self,
        name: &str,
        done: &str,
        different: Option<&str>,
        now: u64,
    ) -> Done<u64> {
        let (n, _) = self.open_request(name)?;
        if let Some(why) = self.keeps_open(n) {
            return refuse(format!("R{n} is not done: {why}"));
        }
        let done = note("the note on what was done and decided", done)?;
        let Some(different) = different.and_then(some) else {
            let r = &self.requests[&n];
            let mut said = format!("- {}", r.words);
            for (q, x) in self.asked_about(n) {
                if let Some(a) = self.answered(x) {
                    let how = match x.imported() {
                        true => format!(" ({})", super::NO_YES),
                        false => String::new(),
                    };
                    said.push_str(&format!("\n- Q{q}: {} → {a}{how}", x.text));
                }
            }
            return refuse(format!(
                "compare what was done with what the owner said:\n{said}\nThen close it with \
                 `different`: what came out other than that, or \"nothing\""
            ));
        };
        let different = note("`different`", different)?;
        let r = self.requests.get_mut(&n).expect("it is open");
        r.closed_at = Some(now);
        r.note = Some(done);
        r.different = Some(different);
        self.off_with(n, now);
        Ok(n)
    }

    /// Close request `name` without its being done, with its parts and questions. The assistant may
    /// only do so with what it filed itself (`theirs` is false).
    pub fn drop_request(&mut self, name: &str, why: &str, theirs: bool, now: u64) -> Done<u64> {
        let (n, r) = self.open_request(name)?;
        if !theirs && r.own.is_none() {
            return refuse(format!(
                "R{n} is the owner's: only they drop it. Ask them with list_ask"
            ));
        }
        let why = note("the reason", why)?;
        let parts: Vec<u64> = (self.requests.iter())
            .filter(|(_, p)| p.parent == Some(n) && p.closed_at.is_none())
            .map(|(p, _)| *p)
            .collect();
        if !theirs && parts.iter().any(|p| self.requests[p].own.is_none()) {
            return refuse(format!("a part of R{n} is the owner's: only they drop it"));
        }
        if !theirs {
            for m in parts.iter().chain([&n]) {
                if let Some(why) = self.unread(*m) {
                    return refuse(why);
                }
            }
        }
        for m in parts.iter().chain([&n]) {
            let r = self.requests.get_mut(m).expect("it is there");
            r.closed_at = Some(now);
            r.dropped = true;
            r.by_owner = theirs;
            r.note = Some(why.clone());
            for q in self.questions.values_mut() {
                if q.request == Some(*m) && q.open() {
                    q.settled_at = Some(now);
                    q.settled = Some(format!("R{m} was dropped"));
                }
            }
            self.off_with(*m, now);
        }
        Ok(n)
    }

    /// An answer of the owner's about request `n` that nothing was done with yet.
    pub(super) fn unread(&self, n: u64) -> Option<String> {
        self.asked_about(n).into_iter().find_map(|(q, x)| {
            let a = x.answer.as_ref()?;
            if x.taken_at.is_none() {
                return Some(format!("the owner answered Q{q}: read it with list_show"));
            }
            let m = a.message?;
            let unsorted = self.messages.get(&m).is_some_and(|m| m.sorted_at.is_none());
            unsorted.then(|| format!("M{m}, their answer to Q{q}, is not sorted"))
        })
    }

    /// Why request `n` can't be closed as done; `None`: it can.
    fn keeps_open(&self, n: u64) -> Option<String> {
        let parts = self.requests.iter().filter(|(_, r)| r.parent == Some(n));
        let open: Vec<String> = (parts.filter(|(_, p)| p.closed_at.is_none()))
            .map(|(p, _)| format!("R{p}"))
            .collect();
        if !open.is_empty() {
            return Some(format!("parts of it are open: {}", open.join(", ")));
        }
        if let Some((q, _)) = self.asked_about(n).iter().find(|(_, q)| q.open()) {
            return Some(format!(
                "Q{q} about it waits for the owner. If it is none any more, take it back with \
                 list_settle"
            ));
        }
        if let Some(why) = self.unread(n) {
            return Some(why);
        }
        let left = self.left_of(n);
        let left: Vec<_> = left.iter().map(|s| s.name.as_str()).collect();
        (!left.is_empty()).then(|| format!("it has not passed: {}", left.join(", ")))
    }

    /// Whether the next step of request `n` has come: why, and since when.
    pub(super) fn next_over(&self, n: u64, now: u64) -> Option<(Why, u64)> {
        let next = self.requests.get(&n)?.next.as_ref()?;
        // When that was over; 0 for a request that is there no more.
        let over = |a: &String| match next.over.get(a) {
            Some(at) => Some(*at),
            None => match self.requests.get(&number('R', a).ok()?) {
                // One that the owner may still reopen isn't over.
                Some(r) => {
                    let sure = r.fine.as_ref().is_none_or(|f| f.told_at.is_some());
                    r.closed_at.filter(|_| sure)
                }
                None => Some(0),
            },
        };
        let over: Option<Vec<u64>> = next.after.iter().map(over).collect();
        if let Some(last) = over.and_then(|all| all.into_iter().max()) {
            return Some((Why::Happened, last));
        }
        (next.look <= now).then_some((Why::Time, next.look))
    }

    /// What the assistant has to do about request `n` now; `None`: it goes its way. `alive` says
    /// whether a session is there and has not ended.
    pub fn due(&self, n: u64, now: u64, alive: impl Fn(&str) -> bool) -> Option<Due> {
        let due = |why, text: String, since| Some(Due { why, text, since });
        let r = self.requests.get(&n).filter(|r| r.closed_at.is_none())?;
        let waits = |(_, q): &(u64, &Question)| q.open();
        let parts = self.parts(n);
        let announced = |d: &Decision| d.request == Some(n) && d.waits(now);
        if self.decisions.values().any(announced) {
            return None;
        }
        if self.asked_about(n).iter().any(waits) || parts.iter().any(|p| p.closed_at.is_none()) {
            return None;
        }
        // With a next step it goes its way until then, whoever is on it.
        if let Some(next) = &r.next {
            let (why, since) = self.next_over(n, now)?;
            let text = match why {
                Why::Happened => format!("what it waited for is over; next: {}", next.what),
                _ => format!("it is time to look; next: {}", next.what),
            };
            return due(why, text, since);
        }
        let moved = self.got_on(n);
        if self.keeps_open(n).is_none() && !self.about.stages.is_empty() {
            return due(Why::Close, "everything passed: close it".into(), moved);
        }
        if let Some(s) = self.stage(n).filter(|s| s.group == Group::Yours) {
            // After a no it is worked on again, until something passed since.
            // Where a press closes it, the list's page asks them by itself, and nothing stands still.
            if self.closes_with(n, &s.name) && !self.still_no_around(n, &s.name) {
                return None;
            }
            if self.unread(n).is_none() && self.asked_already(n, &s.name, now).is_some() {
                return None;
            }
            if self.step_to_ask(n, now).is_some() {
                let text = format!(
                    "it is at {:?}, the owner's, and no question asks them: list_ask, with `request`, \
                     `stage` and `yes`",
                    s.name
                );
                let said = r.live.as_ref().map_or(0, |l| l.at);
                return due(Why::Step, text, moved.max(said));
            }
            if !self.still_no_around(n, &s.name) {
                let text = match self.unread(n) {
                    Some(why) => why,
                    None => {
                        "it waits for the owner, and no question asks them (list_ask), nor do they \
                        know where to look (list_set, `live`)"
                            .into()
                    }
                };
                return due(Why::Yours, text, moved);
            }
        }
        if r.who.iter().any(|w| alive(&w.id)) {
            let since = self.beside(n, now, alive)?;
            let text =
                "its session has others too, and nothing was noted on it for a day: say how it \
                stands (`line`), or what comes next";
            return due(Why::Beside, text.into(), since);
        }
        let text = match r.who.first() {
            Some(w) => format!(
                "its session has ended ({}), and it has no next step",
                w.name
            ),
            None => "nobody is on it, and it has no next step".into(),
        };
        due(Why::Nobody, text, moved)
    }

    /// The assistant is told what came since: the owner can't change or take back any of it any more.
    pub fn tell(&mut self, now: u64) {
        self.lower_after_answers(now);
        for q in self.questions.values_mut().filter(|q| q.answer.is_some()) {
            q.taken_at.get_or_insert(now);
        }
        for r in self.requests.values_mut() {
            if r.by_owner {
                r.told_at.get_or_insert(now);
            }
            // Until then they can take it back.
            if let Some(f) = r.fine.as_mut().filter(|f| now >= f.at + GRACE) {
                f.told_at.get_or_insert(now);
            }
        }
        for m in self.messages.values_mut().filter(|m| m.sorted_at.is_none()) {
            // The rest of a longer one it has to ask for.
            if m.text.chars().count() <= SHOWN {
                m.read_at.get_or_insert(now);
            }
        }
        for c in self.changes.values_mut().filter(|c| c.verdict.is_some()) {
            c.taken_at.get_or_insert(now);
        }
        for d in self
            .decisions
            .values_mut()
            .filter(|d| d.undone_at.is_some())
        {
            d.told_at.get_or_insert(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const HOUR: u64 = 3600 * 1000;

    fn list() -> Whole {
        let stages = json!([
            {"name": "asked", "group": "waiting"},
            {"name": "building", "group": "moving"},
            {"name": "your look", "group": "yours", "kinds": ["screen"]},
            {"name": "your word", "group": "yours", "kinds": ["wording"], "words": true},
            {"name": "merged", "group": "moving", "check": "pr-merged", "kinds": ["code"]},
        ]);
        let mut l = Whole::default();
        l.about.stages = serde_json::from_value(stages).unwrap();
        l
    }

    fn say(l: &mut Whole, text: &str, at: u64, source: Source) -> u64 {
        let m = json!({"text": text, "at": at, "source": source});
        l.hear(serde_json::from_value(m).unwrap()).0
    }

    fn new(title: &str, words: &str) -> New {
        New {
            title: title.into(),
            words: words.into(),
            ..New::default()
        }
    }

    /// A request of the owner's, of `kind`, asked at 10.
    fn request(l: &mut Whole, title: &str, kind: &str) -> String {
        let m = say(l, title, 10, Source::Pressed);
        let new = New {
            kind: Some(kind.into()),
            ..new(title, title)
        };
        let made = l
            .sort(&format!("M{m}"), vec![new], vec![], None, 11)
            .unwrap();
        format!("R{}", made[0])
    }

    fn who(id: &str) -> Option<Vec<Who>> {
        Some(vec![Who {
            id: id.into(),
            name: format!("Shop: {id}"),
            more: Map::new(),
        }])
    }

    /// The refusal of `r`, which has `part` in it.
    fn refused<T: std::fmt::Debug>(r: Done<T>, part: &str) {
        let why = r.unwrap_err();
        assert!(why.contains(part), "{why:?} has no {part:?}");
    }

    #[test]
    fn every_word_of_a_message_needs_a_home() {
        let whole = "Paint the *shed*, and fix it.\nAlso: call Bob";
        let left = |q: &[&'static str]| uncovered(whole, q);
        let want = vec!["and fix it also call bob".to_owned()];
        assert_eq!(left(&["paint the shed"]), Ok(want));
        assert_eq!(left(&["Paint the shed", "fix it", "call bob"]), Ok(vec![]));
        let want = vec!["shed and".to_owned()];
        assert_eq!(left(&["paint the", "fix it", "call Bob"]), Ok(want));
        assert_eq!(left(&["paint the fence"]), Err("paint the fence"));
        assert_eq!(left(&["  "]), Err("  "));
        assert_eq!(uncovered("修复 it", &["it"]), Ok(vec!["修复".into()]));
    }

    #[test]
    fn a_message_is_sorted_whole_or_not_at_all() {
        let mut l = list();
        say(
            &mut l,
            "Paint the shed. Call Bob. Nice work!",
            10,
            Source::Typed,
        );
        let out = |quote: &str, why: &str| LeftOut {
            quote: quote.into(),
            why: why.into(),
            more: Map::new(),
        };
        let shed = || vec![new("Shed", "Paint the shed")];
        refused(l.sort("M1", shed(), vec![], None, 11), "call bob nice work");
        refused(
            l.sort("M1", vec![], vec![], None, 11),
            "say what became of it",
        );
        refused(l.sort("M2", shed(), vec![], None, 11), "no M2");
        let rest = |why: &str| vec![out("Call Bob", why), out("Nice work", "praise")];
        refused(l.sort("M1", shed(), rest(" "), None, 11), "say why");
        let two = vec![new("Shed", "Paint the shed"), new("", "Call Bob")];
        let mut half = l.clone();
        refused(half.sort("M1", two, rest("x"), None, 11), "title");
        assert_eq!(l.sort("M1", shed(), rest("done"), None, 11), Ok(vec![1]));
        assert_eq!(
            (l.requests[&1].from, l.requests[&1].asked_at),
            (Some(1), 10)
        );
        assert!(
            l.requests[&1].own.is_none(),
            "the owner's, whoever filed it"
        );
        refused(l.sort("M1", shed(), vec![], None, 12), "already");
        // Nothing to do is an answer; silence isn't.
        say(&mut l, "👍", 12, Source::Typed);
        refused(
            l.sort("M2", vec![], vec![], None, 13),
            "say what became of it",
        );
        assert_eq!(l.sort("m2", vec![], vec![], Some("thanks"), 13), Ok(vec![]));
        assert_eq!(l.messages[&2].left_out[0].quote, "👍");
    }

    #[test]
    fn a_finding_says_that_it_is_one() {
        let mut l = list();
        refused(
            l.add(new("Tidy", "tidy up"), None, None, 1),
            "where it comes from",
        );
        refused(
            l.add(new("Tidy", "tidy up"), Some("Q1"), None, 1),
            "no answer",
        );
        let n = l.add(new("Tidy", "tidy up"), None, Some("two of them clash"), 1);
        assert_eq!(
            l.requests[&n.unwrap()].own.as_deref(),
            Some("two of them clash")
        );
        refused(l.drop_request("R1", " ", false, 2), "reason");
        l.drop_request("R1", "not needed", false, 2).unwrap();
        let theirs = request(&mut l, "Shed", "");
        refused(l.drop_request(&theirs, "not needed", false, 2), "only they");
        l.drop_request(&theirs, "not needed", true, 2).unwrap();
        assert!(l.requests[&2].dropped);
    }

    #[test]
    fn a_session_has_one_job() {
        let mut l = list();
        let (a, b) = (request(&mut l, "Shed", ""), request(&mut l, "Fence", ""));
        l.set(&a, Set::default(), who("s1"), 20).unwrap();
        refused(l.set(&b, Set::default(), who("s1"), 20), "R1");
        l.drop_request(&a, "x", true, 21).unwrap();
        refused(
            l.set(&b, Set::default(), who("s1"), 22),
            "One session, one job",
        );
        l.set(&b, Set::default(), who("s2"), 22).unwrap();
        // A part of its job, and what the owner asked for in it, are its own.
        let part = New {
            part_of: Some(b.clone()),
            ..new("Gate", "the gate")
        };
        let part = l.add(part, None, Some("it broke that"), 23).unwrap();
        l.set(&format!("R{part}"), Set::default(), who("s2"), 24)
            .unwrap();
        let c = request(&mut l, "Roof", "");
        let from = l.requests[&4].from.unwrap();
        l.messages.get_mut(&from).unwrap().session = Some("s2".into());
        l.set(&c, Set::default(), who("s2"), 25).unwrap();
        let nested = Set {
            part_of: Some(b.clone()),
            ..Set::default()
        };
        l.set(&c, nested.clone(), None, 26).unwrap();
        refused(
            l.set(
                &b,
                Set {
                    part_of: Some(c),
                    ..nested
                },
                None,
                26,
            ),
            "one level",
        );
    }

    #[test]
    fn a_word_passes_only_what_no_check_and_no_owner_does() {
        let mut l = list();
        let r = request(&mut l, "Shed", "code");
        refused(l.pass(&r, "merged", "it says so", 20), "check");
        refused(l.pass(&r, "your look", "it says so", 20), "no stage");
        l.pass(&r, "building", "it says so", 20).unwrap();
        assert_eq!(l.stage(1).unwrap().name, "merged");
        l.unpass(&r, "building").unwrap();
        assert_eq!(l.stage(1).unwrap().name, "asked");
        let s = request(&mut l, "Cart", "screen");
        refused(l.pass(&s, "your look", "they like it", 20), "the owner's");
        l.mark(1, "building", By::Check, "x".into(), None, 21);
        l.pass(&r, "building", "y", 22).unwrap();
        assert_eq!(l.requests[&1].passed["building"].by, By::Check);
        refused(l.unpass(&r, "building"), "check");
    }

    /// The ways a model could make a yes of the owner's out of something else.
    #[test]
    fn the_owners_words_pass_only_what_they_are_about() {
        let mut l = list();
        let (look, word) = (
            request(&mut l, "Cart", "screen"),
            request(&mut l, "Text", "wording"),
        );
        let yes = "The new text is fine, take it";
        let m = |n: u64| format!("M{n}");
        let old = say(&mut l, yes, 5, Source::Typed);
        let start = say(&mut l, yes, 20, Source::Start);
        let relayed = say(&mut l, yes, 20, Source::Relayed);
        let typed = say(&mut l, yes, 20, Source::Typed);
        let quote = "the new text is fine";
        let mut by = |r: &str, stage: &str, m: &str, q: &str| l.pass_by_words(r, stage, m, q, 30);
        refused(by(&look, "your look", &m(typed), quote), "ask them");
        refused(by(&word, "your word", &m(old), quote), "older");
        refused(by(&word, "your word", &m(start), quote), "nobody knows");
        refused(by(&word, "your word", &m(relayed), quote), "nobody knows");
        refused(
            by(&word, "your word", &m(typed), "the text is perfect"),
            "not in",
        );
        refused(
            by(&word, "your word", &m(typed), "take it"),
            "a word or two",
        );
        by(&word, "your word", &m(typed), quote).unwrap();
        assert_eq!(l.requests[&2].passed["your word"].by, By::Words);
        let other = request(&mut l, "Title", "wording");
        refused(
            l.pass_by_words(&other, "your word", &m(typed), quote, 30),
            "already",
        );
    }

    fn ask(text: &str, options: &[&str]) -> Ask {
        let option = |l: &&str| serde_json::from_value(json!({"label": l})).unwrap();
        Ask {
            text: text.into(),
            options: options.iter().map(option).collect(),
            kind: "look".into(),
            areas: Some(BTreeMap::new()),
            ..Ask::default()
        }
    }

    #[test]
    fn only_the_owners_press_on_the_yes_passes_their_stage() {
        let mut l = list();
        let r = request(&mut l, "Cart", "screen");
        let look = || Ask {
            request: Some(r.clone()),
            stage: Some("your look".into()),
            yes: Some(1),
            ..ask("Build the cart like this?", &["Yes", "No"])
        };
        let mut no = look();
        no.yes = None;
        refused(l.ask(no, 20), "go together");
        let mut building = look();
        building.stage = Some("building".into());
        refused(l.ask(building, 20), "isn't the owner's");
        assert_eq!(l.ask(look(), 20), Ok(1));
        refused(l.ask(look(), 20), "Q1 asks that already");
        let passed = |l: &Whole| l.requests[&1].passed.contains_key("your look");

        l.answer(1, Some(1), None, Source::Typed, 21).unwrap();
        assert!(!passed(&l), "a machine said so");
        l.answer(1, Some(1), None, Source::Pressed, 21).unwrap();
        assert!(passed(&l));
        // Changed before anybody has it: as if the first had never been.
        l.answer(1, Some(2), None, Source::Pressed, 22).unwrap();
        assert!(!passed(&l));
        l.answer(1, None, Some("Yes, but smaller"), Source::Pressed, 23)
            .unwrap();
        assert!(!passed(&l));
        assert_eq!(l.answered(&l.questions[&1]).unwrap(), "Yes, but smaller");
        let m = l.last.message;
        assert_eq!(
            (l.messages[&m].to, l.messages[&m].sorted_at),
            (Some(1), None)
        );
        l.answer(1, Some(1), None, Source::Pressed, 24).unwrap();
        assert!(passed(&l) && !l.messages.contains_key(&m));
        l.tell(25);
        l.tell(26);
        assert_eq!(l.questions[&1].taken_at, Some(25));
        refused(l.answer(1, Some(2), None, Source::Pressed, 27), "already");
        // The same one again is one that was sent twice.
        l.answer(1, Some(1), None, Source::Pressed, 27).unwrap();
        assert!(passed(&l));
        for (picked, own) in [
            (Some(3), None),
            (Some(0), None),
            (None, None),
            (Some(1), Some("x")),
        ] {
            let mut l = list();
            l.ask(ask("Red?", &["Yes", "No"]), 1).unwrap();
            refused(
                l.answer(1, picked, own, Source::Pressed, 2),
                "one of the options",
            );
        }
    }

    /// Asked again after more work, a no takes the first yes back, and changing it brings that back.
    #[test]
    fn the_owners_last_answer_counts() {
        let mut l = list();
        let r = request(&mut l, "Cart", "screen");
        l.pass(&r, "building", "x", 19).unwrap();
        let again = |text: &str| Ask {
            request: Some(r.clone()),
            stage: Some("your look".into()),
            yes: Some(1),
            ..ask(text, &["Yes", "No"])
        };
        l.ask(again("Like this?"), 20).unwrap();
        let by = |l: &Whole| l.requests[&1].passed.get("your look").map(|p| p.question);
        let press = |l: &mut Whole, q, n, at| l.answer(q, Some(n), None, Source::Pressed, at);
        press(&mut l, 1, 1, 21).unwrap();
        refused(l.ask(again("And like this?"), 21), "they answered Q1");
        l.tell(21);
        l.ask(again("And like this?"), 21).unwrap();
        refused(l.ask(again("And now?"), 21), "Q2 asks them");
        press(&mut l, 2, 2, 22).unwrap();
        assert_eq!(by(&l), None);
        press(&mut l, 2, 1, 23).unwrap();
        assert_eq!(by(&l), Some(Some(2)));
        l.answer(2, None, Some("not yet"), Source::Pressed, 24)
            .unwrap();
        assert_eq!(by(&l), None);
        assert_eq!(
            l.questions[&2]
                .answer
                .as_ref()
                .unwrap()
                .undid
                .as_ref()
                .unwrap()
                .question,
            Some(1)
        );
        press(&mut l, 2, 2, 25).unwrap();
        l.tell(26);
        // It is worked on again; once that is built, they are asked again.
        l.set(&r, Set::default(), who("s1"), 27).unwrap();
        assert_eq!(l.due(1, 28, |_| true), None);
        refused(l.close(&r, "x", Some("nothing"), 28), "your look");
        l.pass(&r, "building", "y", 29).unwrap();
        assert_eq!(l.due(1, 30, |_| true), None);
        assert!(l.press(1).is_some(), "the page asks them by itself");
        // Nor does another kind get past them, or past a check.
        let code = request(&mut l, "Fence", "code");
        let wording = Set {
            kind: Some("wording".into()),
            ..Set::default()
        };
        refused(l.set(&code, wording, None, 30), "a check tells");
        for kind in ["code", ""] {
            let kind = Set {
                kind: Some(kind.into()),
                ..Set::default()
            };
            refused(l.set(&r, kind, None, 30), "kind");
        }
    }

    /// A yes to a part doesn't outweigh the no to the whole.
    #[test]
    fn a_no_to_the_whole_holds_whatever_its_parts_passed() {
        let mut l = list();
        let r = request(&mut l, "Shop", "screen");
        let part = New {
            part_of: Some(r.clone()),
            kind: Some("screen".into()),
            ..new("Cart", "the cart")
        };
        l.add(part, None, Some("a part"), 12).unwrap();
        l.mark(2, "your look", By::Owner, "Q".into(), None, 13);
        l.pass("R2", "building", "x", 13).unwrap();
        l.close("R2", "built", Some("nothing"), 14).unwrap();
        assert!(l.stage(1).is_none(), "its part did it all");
        let q = Ask {
            request: Some(r.clone()),
            stage: Some("your look".into()),
            yes: Some(1),
            ..ask("All like this?", &["Yes", "No"])
        };
        l.ask(q, 15).unwrap();
        l.answer(1, Some(2), None, Source::Pressed, 16).unwrap();
        assert_eq!(l.stage(1).unwrap().name, "your look");
        l.answer(1, Some(1), None, Source::Pressed, 17).unwrap();
        assert!(l.stage(1).is_none());
        l.answer(1, Some(2), None, Source::Pressed, 18).unwrap();
        l.tell(19);
        refused(l.close(&r, "built", Some("nothing"), 20), "your look");
    }

    /// Only a press takes a no back: a yes that a machine read passes nothing, so what the no holds
    /// stays held.
    #[test]
    fn a_typed_yes_takes_no_no_back() {
        let mut l = list();
        let r = request(&mut l, "Shop", "screen");
        let part = New {
            part_of: Some(r.clone()),
            kind: Some("screen".into()),
            ..new("Cart", "the cart")
        };
        l.add(part, None, Some("a part"), 12).unwrap();
        l.mark(2, "your look", By::Owner, "Q".into(), None, 13);
        l.pass("R2", "building", "x", 13).unwrap();
        l.close("R2", "built", Some("nothing"), 14).unwrap();
        let again = |text: &str| Ask {
            request: Some(r.clone()),
            stage: Some("your look".into()),
            yes: Some(1),
            ..ask(text, &["Yes", "No"])
        };
        l.ask(again("All like this?"), 15).unwrap();
        let at = |l: &Whole| l.stage(1).map(|s| s.name.clone());
        l.answer(1, Some(2), None, Source::Pressed, 16).unwrap();
        // Nor in the place of the no itself.
        for source in [Source::Typed, Source::Relayed, Source::Start] {
            refused(l.answer(1, Some(1), None, source, 16), "in a view");
        }
        l.tell(16);
        l.ask(again("And now?"), 16).unwrap();
        for source in [Source::Typed, Source::Relayed, Source::Start] {
            l.answer(2, Some(1), None, source, 17).unwrap();
            assert_eq!(at(&l).as_deref(), Some("your look"), "{source:?}");
            assert_eq!(l.requests[&1].turned_down, ["your look"], "{source:?}");
            assert_eq!(l.turned_down(1, "your look"), Some((1, 16)), "{source:?}");
        }
        // A no that was typed holds it as well.
        l.answer(2, Some(2), None, Source::Typed, 18).unwrap();
        assert_eq!(at(&l).as_deref(), Some("your look"));
        l.answer(2, Some(1), None, Source::Pressed, 19).unwrap();
        assert_eq!(at(&l), None);
    }

    /// Their own words as the answer count where they agreed to that, and older ones don't.
    #[test]
    fn an_answer_in_words_passes_a_stage_that_takes_words() {
        let mut l = list();
        let r = request(&mut l, "Text", "wording");
        let old = say(&mut l, "The new text is fine", 20, Source::Typed);
        let q = Ask {
            request: Some(r.clone()),
            stage: Some("your word".into()),
            yes: Some(1),
            ..ask("This text?", &["Yes", "No"])
        };
        l.ask(q, 21).unwrap();
        let yes = "Yes, take the new text";
        l.answer(1, None, Some(yes), Source::Pressed, 22).unwrap();
        let m = l.last.message;
        let mut by = |m, said| l.pass_by_words(&r, "your word", &format!("M{m}"), said, 23);
        refused(by(old, "the new text is fine"), "older than their answer");
        by(m, "take the new text").unwrap();
    }

    #[test]
    fn a_long_message_is_read_before_it_is_nothing() {
        let mut l = list();
        say(&mut l, &"log ".repeat(SHOWN), 1, Source::Typed);
        refused(
            l.sort("M1", vec![], vec![], Some("a log"), 2),
            "only the start",
        );
        l.messages.get_mut(&1).unwrap().read_at = Some(3);
        l.sort("M1", vec![], vec![], Some("a log"), 4).unwrap();
    }

    #[test]
    fn a_question_is_one_that_can_be_answered_from_what_it_shows() {
        let mut l = list();
        let base = || ask("Red?", &["Yes", "No"]);
        let run = |text: &str| {
            Some(ToRun {
                text: text.into(),
                on: "your laptop".into(),
                more: Map::new(),
            })
        };
        let picture = |path: &str| {
            let p = json!({"path": path});
            vec![serde_json::from_value(p).unwrap()]
        };
        for (a, why) in [
            (ask(&"x".repeat(141), &[]), "140"),
            (ask("Red?", &["Yes", "Yes"]), "the same"),
            (ask("Red?", &["1", "2", "3", "4", "5"]), "at most 4"),
            (
                Ask {
                    pick: Some(3),
                    ..base()
                },
                "number of an option",
            ),
            (
                Ask {
                    pick: Some(1),
                    ..base()
                },
                "why",
            ),
            (
                Ask {
                    pick: Some(1),
                    why: "x".into(),
                    for_good: true,
                    ..base()
                },
                "can't be undone",
            ),
            (
                Ask {
                    kind: "".into(),
                    ..base()
                },
                "kind",
            ),
            (
                Ask {
                    run: run("rm x\u{202e}"),
                    ..base()
                },
                "plain",
            ),
            (
                Ask {
                    run: run(&"x\n".repeat(11)),
                    ..base()
                },
                "too long",
            ),
            (
                Ask {
                    pictures: picture("shot.png"),
                    ..base()
                },
                "full path",
            ),
            (
                Ask {
                    request: Some("R9".into()),
                    ..base()
                },
                "no R9",
            ),
        ] {
            refused(l.ask(a, 1), why);
        }
        assert!(l.questions.is_empty());
        l.ask(base(), 1).unwrap();
        l.settle("Q1", "it went away", 2).unwrap();
        refused(
            l.answer(1, Some(1), None, Source::Pressed, 3),
            "it went away",
        );
        refused(l.settle("Q1", "again", 3), "not open");
    }

    #[test]
    fn closing_looks_back_at_what_the_owner_said() {
        let mut l = list();
        let r = request(&mut l, "Paint the shed green", "code");
        refused(l.close(&r, "painted", Some("nothing"), 20), "merged");
        l.mark(1, "merged", By::Check, "#1".into(), None, 20);
        let q = Ask {
            request: Some(r.clone()),
            ..ask("Which green?", &["Light", "Dark"])
        };
        l.ask(q, 21).unwrap();
        refused(
            l.close(&r, "painted", Some("nothing"), 21),
            "waits for the owner",
        );
        l.answer(1, Some(2), None, Source::Pressed, 22).unwrap();
        refused(l.close(&r, "painted", Some("nothing"), 22), "answered Q1");
        l.tell(22);
        let why = l.close(&r, "painted", None, 23).unwrap_err();
        assert!(
            why.contains("Paint the shed green") && why.contains("Dark"),
            "{why}"
        );
        let part = New {
            part_of: Some(r.clone()),
            ..new("Door", "the door")
        };
        l.add(part, None, Some("left over"), 24).unwrap();
        refused(l.close(&r, "painted", Some("nothing"), 25), "R2");
        l.drop_request("R2", "not needed", false, 26).unwrap();
        l.close(&r, "painted", Some("nothing"), 27).unwrap();
        assert!(l.stage(1).is_none());
        refused(l.close(&r, "painted", Some("nothing"), 28), "closed");
        refused(l.set(&r, Set::default(), None, 28), "closed");
    }

    /// Nothing that is open is ever without somebody on it, a question or a time.
    #[test]
    fn what_stands_still_comes_up() {
        let mut l = list();
        let (a, b) = (
            request(&mut l, "Shed", "code"),
            request(&mut l, "Fence", "screen"),
        );
        let due = |l: &Whole, n: u64, now: u64| {
            let due = l.due(n, now, |id| id == "s1");
            due.map(|d| d.text)
        };
        let has = |d: Option<String>, part: &str| {
            assert!(d.clone().is_some_and(|d| d.contains(part)), "{d:?}")
        };
        has(due(&l, 1, 20), "nobody is on it");
        l.set(&a, Set::default(), who("s1"), 20).unwrap();
        assert_eq!(due(&l, 1, 20), None);
        l.set(&a, Set::default(), who("s2"), 20).unwrap();
        has(due(&l, 1, 20), "has ended");
        let step = |what: &str, look: Option<&str>, after: &[&str]| Set {
            next: Some(Step {
                waits_for: None,
                what: what.into(),
                look: look.map(Into::into),
                after: after.iter().map(|a| a.to_string()).collect(),
            }),
            ..Set::default()
        };
        refused(
            l.set(&a, step("count", None, &[]), None, 20),
            "when it is looked at",
        );
        refused(
            l.set(&a, step("count", Some("soon"), &[]), None, 20),
            "4h, 3d or 2w",
        );
        refused(
            l.set(&a, step("count", Some("40w"), &[]), None, 20),
            "13 weeks",
        );
        refused(l.set(&a, step("count", None, &["R1"]), None, 20), "itself");
        refused(
            l.set(&a, step("count", None, &["Tuesday"]), None, 20),
            "nothing to wait for",
        );
        l.set(&a, step("count", Some("3h"), &["R2"]), None, 20)
            .unwrap();
        assert_eq!(due(&l, 1, 20 + 3 * HOUR - 1), None);
        has(due(&l, 1, 20 + 3 * HOUR), "time to look");

        l.pass(&b, "building", "x", 21).unwrap();
        assert_eq!(due(&l, 2, 22), None, "the page asks them by itself");
        let q = Ask {
            request: Some(b.clone()),
            stage: Some("your look".into()),
            yes: Some(1),
            ..ask("Like this?", &["Yes"])
        };
        l.ask(q, 22).unwrap();
        assert_eq!(due(&l, 2, 22), None);
        l.answer(1, Some(1), None, Source::Pressed, 23).unwrap();
        l.tell(23);
        has(due(&l, 2, 23), "close it");
        l.close(&b, "done", Some("nothing"), 24).unwrap();
        assert_eq!(due(&l, 2, 24), None);
        has(due(&l, 1, 25), "what it waited for is over");
        l.set(&a, step("", None, &[]), None, 26).unwrap();
        has(due(&l, 1, 27), "no next step");
    }

    /// What the owner asked and answered stays with the request that came of it.
    #[test]
    fn questions_go_with_their_requests() {
        let mut l = list();
        let r = request(&mut l, "Shed", "");
        for about in [Some(r.clone()), None, None] {
            let text = format!("Red {}?", l.last.question);
            let q = Ask {
                request: about,
                ..ask(&text, &["Yes"])
            };
            l.ask(q, 12).unwrap();
        }
        l.answer(1, None, Some("Blue"), Source::Pressed, 13)
            .unwrap();
        l.answer(2, Some(1), None, Source::Pressed, 13).unwrap();
        let m = l.last.message;
        l.sort(&format!("M{m}"), vec![], vec![], Some("an answer"), 14)
            .unwrap();
        l.tell(14);
        let gone = l.forget(100, 50, 20);
        assert_eq!(
            (gone.questions, gone.messages),
            (vec![2], vec![]),
            "the third waits"
        );
        l.drop_request(&r, "x", true, 101).unwrap();
        let gone = l.forget(200, 50, 20);
        assert_eq!((gone.requests, gone.questions), (vec![1], vec![1]));
        assert_eq!(gone.messages, [1, m]);
    }
}
