//! Taking over the list of a try-out assistant (#659), which kept it in files on one machine: what is
//! in them ([`Files`], read by [`read`]) and what becomes of it on a list of pooltime's
//! ([`Whole::take_over`]).
//!
//! The files are data. A session could have written any of them, so nothing in them is the owner's yes
//! here: their words come in as [`Source::Imported`], a stage that they passed there passes nothing,
//! and scripts, stages and rules are only proposed. What was known there stays readable in the field
//! `before` of each thing.
//!
//! What was taken is remembered ([`Taken`]), also when it is gone from the list again: a second run adds
//! only what is new in the files, and changes nothing that is there.

pub mod read;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::de::{SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Map, Value};

use super::checks::Fact;
use super::levels::{Area, Change, NewCheck, NewRule, NewStage, Said, What};
use super::work::{
    can_be_run, number, refuse, some, words, Done, FAR, MAX_LABEL, MAX_LINE, MAX_MANY, MAX_NOTE,
    MAX_OPTIONS, MAX_TITLE,
};
use super::{
    Answer, By, Choice, Group, Last, LeftOut, Message, Next, Passed, Picture, Question, Request,
    Source, ToRun, Who, Whole, MAX_TEXT,
};
use crate::fleet::claude::peek::redact;
use crate::fleet::proto::hides;

/// The field of a message, request or question that says how it was on the list before.
const BEFORE: &str = "before";
/// Words that the server saw this close to those of the files are the same.
const SAME_TIME: u64 = 10 * 60 * 1000;
/// Characters of a question that a session asked, which had no limit there.
const MAX_ASKED: usize = 2000;
/// How many names a line of the plan has.
const NAMED: usize = 12;
/// What a request had there and a script gets no more: here that is `request` and `links`.
const NOT_GIVEN: &[&str] = &[
    "title",
    "words",
    "who",
    "kind",
    "parent",
    "passed",
    "images",
    "asked_at",
    "last_sign",
    "done_at",
];

/// The most of each kind of thing that files may have. Far more than one assistant ever had; a list is
/// held for as long as they are gone through.
pub const MOST: usize = 5000;
const MOST_STAGES: usize = 50;
const MOST_RULES: usize = 200;

/// A list of at most [`MOST`], refused before more is kept in memory.
fn few<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Vec<T>, D::Error> {
    struct Few<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Few<T> {
        type Value = Vec<T>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "at most {MOST} things")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut all: A) -> Result<Vec<T>, A::Error> {
            let mut out = Vec::new();
            while let Some(x) = all.next_element()? {
                if out.len() == MOST {
                    return Err(serde::de::Error::invalid_length(MOST + 1, &self));
                }
                out.push(x);
            }
            Ok(out)
        }
    }
    d.deserialize_seq(Few(std::marker::PhantomData))
}

/// What the files of a try-out assistant say, as far as it is taken over. Times are seconds, as there.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Files {
    pub title: String,
    pub project: String,
    /// The profile's id, as pooltime calls it.
    pub profile: String,
    /// When that assistant began: with title and project it says which one it was.
    pub since: String,
    /// The name of its session.
    pub assistant: String,
    #[serde(deserialize_with = "few")]
    pub stages: Vec<OldStage>,
    #[serde(deserialize_with = "few")]
    pub requests: Vec<OldRequest>,
    #[serde(deserialize_with = "few")]
    pub messages: Vec<OldMessage>,
    #[serde(deserialize_with = "few")]
    pub questions: Vec<OldQuestion>,
    #[serde(deserialize_with = "few")]
    pub rules: Vec<OldRule>,
    /// The ids of the sessions it knew, by name.
    pub sessions: BTreeMap<String, String>,
    /// What was noted on each request.
    pub notes: BTreeMap<String, Vec<OldNote>>,
    /// The requests that the owner closed as they were.
    pub closed_by_owner: Vec<String>,
    /// The scripts that its stages name.
    pub scripts: BTreeMap<String, String>,
    /// How many things it decided by itself.
    pub decisions: usize,
    /// What could not be read, and why.
    #[serde(deserialize_with = "few")]
    pub unread: Vec<String>,
}

impl Files {
    /// Which assistant's files these are: they stay its own however they change.
    pub fn from(&self) -> String {
        let which = [&self.title, &self.project, &self.since].map(|s| s.replace('\n', " "));
        crate::release::sha256_hex(which.join("\n").as_bytes())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OldStage {
    pub name: String,
    pub group: String,
    pub check: String,
    pub kinds: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OldPass {
    pub by: String,
    pub proof: String,
    pub at: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OldNote {
    pub at: f64,
    pub text: String,
}

/// What a request waited for: `request`, `issue` or `release`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OldAfter {
    pub kind: String,
    /// `R12`, or the number of an issue.
    pub id: Value,
    pub repo: String,
    pub done: Option<String>,
    pub at_done: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OldNext {
    pub what: String,
    pub look: f64,
    pub after: Vec<OldAfter>,
    pub at: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OldRequest {
    pub id: String,
    pub title: String,
    pub words: String,
    pub from: Option<String>,
    pub own: bool,
    pub state: String,
    pub kind: Option<String>,
    pub who: Vec<String>,
    pub links: Vec<String>,
    pub parent: Option<String>,
    pub passed: BTreeMap<String, OldPass>,
    pub asked_at: f64,
    pub last_sign: f64,
    pub done_at: Option<f64>,
    pub note: Option<String>,
    pub next: Option<OldNext>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OldLeftOut {
    pub quote: String,
    pub why: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OldMessage {
    pub id: String,
    pub at: f64,
    pub text: String,
    pub images: Vec<String>,
    /// `owner`, `worker NAME`, `start of NAME` or `session NAME`.
    pub source: String,
    pub status: String,
    pub left_out: Vec<OldLeftOut>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OldChoice {
    pub label: String,
    pub description: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OldPicture {
    pub path: String,
    pub caption: String,
    pub session: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OldRun {
    pub text: String,
    pub on: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OldQuestion {
    pub id: String,
    pub text: String,
    pub options: Vec<String>,
    /// What stood under the options.
    pub told: Vec<OldChoice>,
    pub pick: Option<usize>,
    pub why: String,
    /// The requests it is about, with commas.
    #[serde(rename = "for")]
    pub about: String,
    /// `assistant`, or the session that asked.
    pub who: String,
    pub key: String,
    pub detail: String,
    pub open: bool,
    pub at: f64,
    pub answer: Option<String>,
    pub answered_at: Option<f64>,
    pub settled: Option<String>,
    pub kind: String,
    /// It asked for a rule.
    pub rule: Option<String>,
    pub command: Option<OldRun>,
    pub pictures: Vec<OldPicture>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OldRule {
    pub id: String,
    pub text: String,
    pub kind: String,
    pub ended: bool,
}

/// What of the files is on a list, or was: by its name there (`R12`, `rule L1`, `check site`,
/// `stages`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Taken {
    /// Which assistant's files they were.
    pub from: Option<String>,
    pub items: BTreeMap<String, Took>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Took {
    /// Its number on the list.
    pub n: u64,
    /// A digest of how it stood in the files.
    pub was: String,
}

/// What the owner says about a take-over, and what the server knows.
pub struct With<'a> {
    /// The area of a rule whose files don't tell, by its name there (`L3`).
    pub areas: &'a BTreeMap<String, String>,
    /// Scripts not to propose.
    pub without: &'a [String],
    /// Goes into the digests, so that they say nothing to who doesn't have the list.
    pub salt: &'a str,
    /// How long closed requests and sorted messages are kept, as for [`Whole::forget`].
    pub keep: (u64, u64),
    pub now: u64,
}

/// What a take-over does, in lines for the owner. It is the same for the same files and list.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Plan {
    pub takes: Vec<String>,
    /// What waits for their yes on the list's page.
    pub proposes: Vec<String>,
    /// What is left out, and why.
    pub left: Vec<String>,
    /// What else they have to know.
    pub know: Vec<String>,
}

/// `text` on one line of at most `max` characters, credentials masked and nothing hidden in it.
pub fn line(text: &str, max: usize) -> String {
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let one = redact(&one);
    let mut shown = one.chars().filter(|c| !c.is_control() && !hides(*c));
    let mut out: String = shown.by_ref().take(max).collect();
    if shown.next().is_some() {
        out.pop();
        out.push('…');
    }
    out
}

/// `text` as it is but for masked credentials, cut to [`MAX_TEXT`].
fn whole(text: &str) -> String {
    let mut out = redact(text);
    out.truncate(out.floor_char_boundary(MAX_TEXT));
    out
}

/// As much of a message as is kept.
fn start(text: &str) -> &str {
    &text[..text.floor_char_boundary(MAX_TEXT)]
}

fn squash(text: &str) -> String {
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    one.to_lowercase()
}

fn ms(at: f64) -> u64 {
    // A float that is no time becomes 0.
    (at * 1000.0) as u64
}

/// `3 requests`, `1 request`.
fn many(n: usize, what: &str) -> String {
    match n {
        1 => format!("1 {what}"),
        n => format!("{n} {what}s"),
    }
}

/// `R1, R2 and 3 more`.
fn names(all: &[String]) -> String {
    match all.len().saturating_sub(NAMED) {
        0 => all.join(", "),
        more => format!("{} and {more} more", all[..NAMED].join(", ")),
    }
}

/// How the words of a message were known there.
fn known(source: &str) -> String {
    let place = |s: &str| line(s, MAX_LABEL);
    if source == "owner" {
        "typed in the assistant's chat".into()
    } else if let Some(s) = source.strip_prefix("worker ") {
        format!("read in {:?}", place(s))
    } else if let Some(s) = source.strip_prefix("start of ") {
        format!("the start of {:?}, maybe another session's words", place(s))
    } else {
        "in a way that they don't say".into()
    }
}

/// The session that a message's source names.
fn place(source: &str) -> Option<&str> {
    let mut all = ["worker ", "start of "].into_iter();
    all.find_map(|p| source.strip_prefix(p))
}

/// The number for something that had `old`: the same, unless that was given here already.
fn numbered(last: &mut u64, old: u64) -> u64 {
    *last = old.max(*last + 1);
    *last
}

/// Those of `all` that have a number of `letter`, in its order, and each only once.
fn in_order<'a, T>(
    letter: char,
    all: &'a [T],
    id: impl Fn(&T) -> &str,
    left: &mut Vec<String>,
) -> Vec<(u64, &'a T)> {
    let mut out = BTreeMap::new();
    for x in all {
        // Numbers past this are nobody's count.
        match number(letter, id(x)).ok().filter(|n| *n < 1 << 32) {
            Some(n) if !out.contains_key(&n) => {
                out.insert(n, x);
            }
            Some(n) => left.push(format!(
                "{letter}{n}: it is there twice, the second is left out"
            )),
            None => left.push(format!("{:?}: that is no name", line(id(x), 20))),
        }
    }
    out.into_iter().collect()
}

/// The area that a rule of `kind` falls under, where there is no doubt.
fn area_of(kind: &str) -> Option<Area> {
    Some(match kind {
        "look" => Area::Look,
        "merge" => Area::Merge,
        "release" | "deploy" => Area::Release,
        "start" => Area::Start,
        "clean-up" | "cleanup" => Area::Cleanup,
        "money" | "spend" => Area::Money,
        "delete" | "data" => Area::Irreversible,
        _ => return None,
    })
}

/// `script` with a first line that pooltime knows, where another says the same.
fn first_line(script: &str) -> String {
    let (first, rest) = script.split_once('\n').unwrap_or((script, ""));
    let new = match first.trim_end() {
        // pooltime starts it isolated (`-I`) by itself.
        "#!/usr/bin/env -S python3 -I"
        | "#!/usr/bin/env -S python3"
        | "#!/usr/bin/python3"
        | "#!/usr/bin/python3 -I" => "#!/usr/bin/env python3",
        "#!/usr/bin/env sh" => "#!/bin/sh",
        _ => return script.into(),
    };
    format!("{new}\n{rest}")
}

/// What `script` speaks of that it had there and gets here no more.
fn asks_for(script: &str) -> Vec<&'static str> {
    let speaks = |k: &&&str| {
        let quoted = [format!("\"{k}\""), format!("'{k}'"), format!(".{k}")];
        quoted.iter().any(|q| script.contains(q.as_str()))
    };
    NOT_GIVEN.iter().filter(speaks).copied().collect()
}

/// How it stands with something that was proposed.
#[derive(Clone, Copy, PartialEq)]
enum Stands {
    /// Not proposed, or it was over without an answer.
    New,
    Waits,
    Yes,
    No,
}

/// Words as they are looked for in others: whatever the case and the spaces, and word by word.
struct Heard {
    squashed: String,
    words: String,
}

impl Heard {
    fn new(text: &str) -> Heard {
        Heard {
            squashed: squash(text),
            words: format!(" {} ", words(text).join(" ")),
        }
    }

    fn has(&self, quote: &str) -> bool {
        let quote = Heard::new(quote);
        let by_word = !quote.words.trim().is_empty() && self.words.contains(&quote.words);
        by_word || !quote.squashed.is_empty() && self.squashed.contains(&quote.squashed)
    }
}

/// One take-over, at work.
struct Work<'a> {
    l: &'a mut Whole,
    taken: &'a mut Taken,
    f: &'a Files,
    with: &'a With<'a>,
    plan: Plan,
    /// What is there already, and stands otherwise in the files by now.
    moved: Vec<String>,
    /// The messages that answers in the owner's own words became, with the question of each.
    answers: BTreeMap<u64, u64>,
    /// What each request there is a part of, and which of them have parts.
    parents: HashMap<&'a str, Option<&'a str>>,
    wholes: HashSet<&'a str>,
    /// Whether each of the files' stages is the owner's, or one that nothing passes, by its name here.
    theirs: HashMap<String, bool>,
}

impl Whole {
    /// Take over what `f` has and this list doesn't, and say what that is.
    pub fn take_over(&mut self, taken: &mut Taken, f: &Files, with: &With<'_>) -> Done<Plan> {
        for (n, most, what) in [
            (f.stages.len(), MOST_STAGES, "stages"),
            (f.rules.len(), MOST_RULES, "rules"),
        ] {
            if n > most {
                return refuse(format!(
                    "the files have {n} {what}, and at most {most} are read"
                ));
            }
        }
        let from = f.from();
        match &taken.from {
            Some(had) if *had != from => {
                return refuse("this list has taken over another assistant's files already")
            }
            _ => taken.from = Some(from),
        }
        for (rule, area) in with.areas {
            let there = f.rules.iter().any(|r| r.id == *rule);
            if !there || !Area::ALL.iter().any(|a| a.id() == area) {
                let all = Area::ALL.map(Area::id).join(", ");
                return refuse(format!(
                    "{:?} is no rule with an area: name one of the files' rules (L3) and one of {all}",
                    line(&format!("{rule}={area}"), 60)
                ));
            }
        }
        if let Some(s) = with.without.iter().find(|s| !f.scripts.contains_key(*s)) {
            return refuse(format!("the files have no script {:?}", line(s, MAX_TITLE)));
        }
        let mut theirs = HashMap::new();
        for s in &f.stages {
            let moves = matches!(s.group.as_str(), "moving" | "done");
            *theirs.entry(line(&s.name, MAX_TITLE)).or_default() |= !moves;
        }
        let mut work = Work {
            theirs,
            l: self,
            taken,
            f,
            with,
            plan: Plan::default(),
            moved: Vec::new(),
            answers: BTreeMap::new(),
            parents: (f.requests.iter())
                .map(|r| (r.id.as_str(), r.parent.as_deref()))
                .collect(),
            wholes: f
                .requests
                .iter()
                .filter_map(|r| r.parent.as_deref())
                .collect(),
        };
        work.all();
        Ok(work.plan)
    }
}

impl Work<'_> {
    fn digest(&self, x: &impl Serialize) -> String {
        let text = serde_json::to_string(x).unwrap_or_default();
        let all = format!("{}\n{text}", self.with.salt);
        crate::release::sha256_hex(all.as_bytes())[..16].to_owned()
    }

    /// Whether `name` was taken before.
    fn had(&mut self, name: &str, x: &impl Serialize) -> bool {
        let was = self.digest(x);
        let Some(took) = self.taken.items.get(name) else {
            return false;
        };
        if took.was != was {
            self.moved.push(name.to_owned());
        }
        true
    }

    fn took(&mut self, name: String, n: u64, x: &impl Serialize) {
        let was = self.digest(x);
        self.taken.items.insert(name, Took { n, was });
    }

    /// The number here of what is called `name` there.
    fn here(&self, name: &str) -> Option<u64> {
        let name = name.trim().to_uppercase();
        self.taken.items.get(&name).map(|t| t.n)
    }

    /// A time that is over.
    fn past(&self, at: f64) -> u64 {
        ms(at).min(self.with.now)
    }

    fn session(&self, name: &str) -> Option<&String> {
        let id = self.f.sessions.get(name)?;
        let plain = |c: char| c.is_ascii_alphanumeric() || c == '-';
        (!id.is_empty() && id.len() <= 64 && id.chars().all(plain)).then_some(id)
    }

    fn all(&mut self) {
        let before = self.l.last.clone();
        let there = self.taken.items.clone();
        let messages = self.messages();
        let requests = self.requests();
        let questions = self.questions();
        // What is over for longer than a list keeps it would go within the hour.
        let gone = (self.l.clone()).forget(self.with.now, self.with.keep.0, self.with.keep.1);
        let old = |all: Vec<u64>, new: &BTreeSet<u64>| -> Vec<u64> {
            all.into_iter().filter(|n| new.contains(n)).collect()
        };
        let gone_messages = old(gone.messages, &messages);
        let gone_requests = old(gone.requests, &requests);
        let gone_questions = old(gone.questions, &questions);
        let with_question = |n: &u64| {
            self.answers
                .get(n)
                .is_some_and(|q| gone_questions.contains(q))
        };
        (self.l.messages).retain(|n, _| !gone_messages.contains(n) && !with_question(n));
        self.l.requests.retain(|n, _| !gone_requests.contains(n));
        self.l.questions.retain(|n, _| !gone_questions.contains(n));
        self.taken.items.retain(|name, t| {
            let its = match name.chars().next() {
                Some('M') => &gone_messages,
                Some('R') => &gone_requests,
                Some('Q') => &gone_questions,
                _ => return true,
            };
            there.contains_key(name) || !its.contains(&t.n)
        });
        // A number that was left out is given to nothing else: something may still speak of it.
        let highest = |was: u64, now: Option<&u64>| now.map_or(was, |n| was.max(*n));
        let there_too = |letter: char, ids: &mut dyn Iterator<Item = &String>| {
            let all = ids.filter_map(|id| number(letter, id).ok());
            all.filter(|n| *n < 1 << 32).max().unwrap_or(0)
        };
        let before = Last {
            message: (before.message)
                .max(there_too('M', &mut self.f.messages.iter().map(|m| &m.id))),
            request: (before.request)
                .max(there_too('R', &mut self.f.requests.iter().map(|r| &r.id))),
            question: (before.question)
                .max(there_too('Q', &mut self.f.questions.iter().map(|q| &q.id))),
            ..before
        };
        let new = self.l.questions.iter_mut();
        for (_, q) in new.filter(|(n, _)| questions.contains(n)) {
            q.request = q.request.filter(|r| !gone_requests.contains(r));
        }
        for n in &requests {
            let Some(next) = self.l.requests.get_mut(n).and_then(|r| r.next.as_mut()) else {
                continue;
            };
            let had = next.after.len();
            let gone = |a: &String| number('R', a).is_ok_and(|r| gone_requests.contains(&r));
            next.after.retain(|a| !gone(a));
            // All that it waited for is long over.
            if had > 0 && next.after.is_empty() {
                next.look = next.look.min(self.with.now);
            }
        }
        self.l.last.message = highest(before.message, self.l.messages.keys().next_back());
        self.l.last.request = highest(before.request, self.l.requests.keys().next_back());
        self.l.last.question = highest(before.question, self.l.questions.keys().next_back());

        self.count(&there);
        for (gone, what) in [
            (gone_requests.len(), "closed request"),
            (gone_questions.len(), "answered question"),
            (gone_messages.len(), "sorted message"),
        ] {
            if gone > 0 {
                let what = many(gone, what);
                let why = "over for longer than a list keeps such things";
                self.plan.left.push(format!("{what}: {why}"));
            }
        }
        self.propose();
        if !self.moved.is_empty() {
            self.plan.left.push(format!(
                "{}: taken before, and changed in the files since. The list keeps what it has",
                names(&self.moved)
            ));
        }
        if self.f.decisions > 0 {
            self.plan.left.push(format!(
                "{} that the assistant made by your rules: only in the files",
                many(self.f.decisions, "decision")
            ));
        }
        let history = "who changed what when, but for the notes: only in the files";
        self.plan.left.push(history.into());
        if self.l.questions.values().any(|q| !q.pictures.is_empty()) {
            let pictures = "the pictures themselves: they stay where they are";
            self.plan.left.push(pictures.into());
        }
        let unread = self.f.unread.iter().map(|u| line(u, 2 * MAX_LINE));
        self.plan.left.extend(unread);
    }

    /// Say how much was taken.
    fn count(&mut self, there: &BTreeMap<String, Took>) {
        let new = |letter: char| -> Vec<u64> {
            let its = self.taken.items.iter();
            let its =
                its.filter(|(name, _)| name.starts_with(letter) && !there.contains_key(*name));
            // Not `rule L1` and the like.
            let its = its.filter(|(name, _)| number(letter, name).is_ok());
            its.map(|(_, t)| t.n).collect()
        };
        let mut takes = Vec::new();
        let requests: Vec<_> = new('R')
            .iter()
            .filter_map(|n| self.l.requests.get(n))
            .collect();
        let of = |n: usize, what: &str| (n > 0).then(|| format!("{n} {what}"));
        if !requests.is_empty() {
            let open = requests.iter().filter(|r| r.closed_at.is_none()).count();
            let parts = requests.iter().filter(|r| r.parent.is_some()).count();
            let next = requests.iter().filter(|r| r.next.is_some()).count();
            let notes = |r: &&Request| {
                let all = r.more.get(BEFORE).and_then(|b| b["notes"].as_array());
                all.map_or(0, Vec::len)
            };
            let about = [
                of(open, "open"),
                of(requests.len() - open, "closed"),
                of(parts, "a part of another"),
                of(next, "with a next step"),
                of(requests.iter().map(notes).sum(), "notes on them"),
            ];
            let about: Vec<_> = about.into_iter().flatten().collect();
            let all = many(requests.len(), "request");
            takes.push(format!("{all}: {}", about.join(", ")));
        }
        let messages: Vec<_> = new('M')
            .iter()
            .filter_map(|n| self.l.messages.get(n))
            .collect();
        if !messages.is_empty() {
            let unsorted = messages.iter().filter(|m| m.sorted_at.is_none()).count();
            let seen = messages.iter().filter(|m| m.source != Source::Imported);
            let about = [
                of(unsorted, "not sorted yet"),
                of(seen.count(), "that pooltime has seen itself"),
            ];
            let about: Vec<_> = about.into_iter().flatten().collect();
            let about = match about.is_empty() {
                true => String::new(),
                false => format!(": {}", about.join(", ")),
            };
            takes.push(format!("{}{about}", many(messages.len(), "message")));
        }
        let questions: Vec<_> = new('Q')
            .iter()
            .filter_map(|n| self.l.questions.get(n))
            .collect();
        if !questions.is_empty() {
            let answered = questions.iter().filter(|q| q.answer.is_some()).count();
            let open = questions.iter().filter(|q| q.open()).count();
            let pictures: usize = questions.iter().map(|q| q.pictures.len()).sum();
            let about = [
                of(answered, "answered"),
                of(open, "open"),
                of(
                    pictures,
                    "pictures, as paths: the files stay where they are",
                ),
            ];
            let about: Vec<_> = about.into_iter().flatten().collect();
            let all = many(questions.len(), "question");
            takes.push(format!("{all}: {}", about.join(", ")));
        }
        self.plan.takes = takes;
    }

    /// The numbers of the new ones.
    fn messages(&mut self) -> BTreeSet<u64> {
        let mut seen: HashMap<String, Vec<(u64, u64)>> = HashMap::new();
        for (n, m) in &self.l.messages {
            if matches!(m.source, Source::Pressed | Source::Typed) {
                seen.entry(squash(&m.text)).or_default().push((*n, m.at));
            }
        }
        let mut others = Vec::new();
        let mut same = BTreeSet::new();
        let (mut new, mut cut) = (BTreeSet::new(), Vec::new());
        for (old, m) in in_order('M', &self.f.messages, |m| &m.id, &mut self.plan.left) {
            let name = format!("M{old}");
            if self.had(&name, m) {
                continue;
            }
            let theirs =
                |s: &str| s == "owner" || s.starts_with("worker ") || s.starts_with("start of ");
            if !theirs(&m.source) {
                others.push(name);
                continue;
            }
            let (at, text) = (self.past(m.at), whole(&m.text));
            // What an agent sent since the list was made is there, and better known.
            let its = seen.get(&squash(&text)).into_iter().flatten();
            let mut its = its.filter(|(n, a)| a.abs_diff(at) < SAME_TIME && !same.contains(n));
            if let Some((n, _)) = its.next() {
                same.insert(*n);
                self.took(name, *n, m);
                continue;
            }
            if text.len() < redact(&m.text).len() {
                cut.push(name.clone());
            }
            let session = place(&m.source);
            let mut left_out: Vec<LeftOut> = (m.left_out.iter())
                .map(|l| LeftOut {
                    quote: whole(&l.quote),
                    why: line(&l.why, MAX_NOTE),
                    more: Map::new(),
                })
                .collect();
            if m.status == "note" {
                left_out.push(LeftOut {
                    quote: text.clone(),
                    why: "kept as a note in the list before".into(),
                    more: Map::new(),
                });
            }
            let pictures: Vec<_> = m.images.iter().map(|p| line(p, MAX_NOTE)).collect();
            let before = json!({ "id": name, "known": known(&m.source), "pictures": pictures });
            let message = Message {
                text,
                at,
                source: Source::Imported,
                key: None,
                session: session.and_then(|s| self.session(s)).cloned(),
                session_name: session.map(|s| line(s, MAX_LABEL)),
                to: None,
                change: None,
                asked: None,
                picked: false,
                pictures: pictures.len() as u32,
                about: None,
                seen_at: None,
                sorted_at: matches!(m.status.as_str(), "sorted" | "note").then_some(at),
                read_at: None,
                left_out,
                more: Map::from_iter([(BEFORE.to_owned(), before)]),
            };
            let n = numbered(&mut self.l.last.message, old);
            self.l.messages.insert(n, message);
            new.insert(n);
            self.took(name, n, m);
        }
        if !others.is_empty() {
            let why = "what a session wrote, not you";
            self.plan.left.push(format!("{}: {why}", names(&others)));
        }
        if !cut.is_empty() {
            let most = MAX_TEXT / 1024;
            let cut = names(&cut);
            (self.plan.left).push(format!("the end of {cut}: a message has {most} KB at most"));
        }
        new
    }

    /// Why request `r` isn't the owner's, where the files don't bear it out; `None`: it is.
    fn not_theirs(
        &self,
        r: &OldRequest,
        from: Option<u64>,
        said: &HashMap<&str, Heard>,
    ) -> Option<&'static str> {
        if r.own {
            return Some("");
        }
        let its = (r.from.as_deref()).filter(|_| from.is_some());
        let Some(m) = its.and_then(|f| said.get(f)) else {
            return Some("no message says it: ");
        };
        let there = r.words.trim() == "*" || m.has(&r.words);
        (!there).then_some("their message doesn't have these words: ")
    }

    /// The numbers of the new ones.
    fn requests(&mut self) -> BTreeSet<u64> {
        let mut new = Vec::new();
        for (old, r) in in_order('R', &self.f.requests, |r| &r.id, &mut self.plan.left) {
            let name = format!("R{old}");
            if !self.had(&name, r) {
                let n = numbered(&mut self.l.last.request, old);
                self.took(name, n, r);
                new.push((n, r));
            }
        }
        let named: HashSet<&str> = new.iter().filter_map(|(_, r)| r.from.as_deref()).collect();
        let named = self
            .f
            .messages
            .iter()
            .filter(|m| named.contains(m.id.as_str()));
        let said: HashMap<&str, Heard> = named
            .map(|m| (m.id.as_str(), Heard::new(start(&m.text))))
            .collect();
        let closed: HashSet<&String> = self.f.closed_by_owner.iter().collect();
        // A kind that no stage has would go past all that are for some kinds, the owner's too.
        let kinds: HashSet<String> = match self.l.about.stages.is_empty() {
            true => {
                let all = self.f.stages.iter().flat_map(|s| &s.kinds);
                all.map(|k| line(k, MAX_TITLE)).collect()
            }
            false => {
                let all = self.l.about.stages.iter().flat_map(|s| &s.kinds);
                all.cloned().collect()
            }
        };
        let (mut kindless, mut whole_of) = (Vec::new(), HashSet::new());
        let (mut again, mut found, mut unknown) = (Vec::new(), Vec::new(), BTreeSet::new());
        for (n, r) in &new {
            let from = (r.from.as_deref()).and_then(|m| self.here(m));
            let from = from.filter(|m| self.l.messages.contains_key(m));
            // `*` is all of the message, which a file could name again and again: once is enough.
            let all_of_it = r.words.trim() == "*";
            let own = match all_of_it && !r.own && from.is_some() && !whole_of.insert(from) {
                true => Some("another request has all of that message: "),
                false => self.not_theirs(r, from, &said),
            };
            let kind = r.kind.as_deref().map(|k| line(k, MAX_TITLE));
            if kind.as_ref().is_some_and(|k| !kinds.contains(k)) {
                kindless.push(r.id.clone());
            }
            if own.is_some_and(|why| !why.is_empty()) {
                found.push(r.id.clone());
            }
            let words = match from.filter(|_| all_of_it && own.is_none()) {
                Some(m) => self.l.messages[&m].text.clone(),
                None => whole(&r.words),
            };
            let (passed, theirs) = self.passed(r);
            if theirs && r.done_at.is_none() {
                again.push(r.id.clone());
            }
            let mut who = Vec::new();
            for name in r.who.iter().filter(|w| **w != self.f.assistant) {
                match self.session(name) {
                    Some(id) if who.len() < MAX_MANY => who.push(Who {
                        id: id.clone(),
                        name: line(name, MAX_LABEL),
                        more: Map::new(),
                    }),
                    _ if r.done_at.is_none() => {
                        unknown.insert(line(name, MAX_LABEL));
                    }
                    _ => {}
                }
            }
            let fine = |l: &&String| {
                let plain = !l.contains(|c: char| c.is_control() || c.is_whitespace() || hides(c));
                l.starts_with("https://") && plain && l.len() <= MAX_NOTE
            };
            let links = r.links.iter().filter(fine).take(MAX_MANY);
            let links: Vec<String> = links.map(|l| redact(l)).collect();
            if links.len() < r.links.len() {
                let gone = many(r.links.len() - links.len(), "link");
                let why = format!("only whole ones (https://…) go along, {MAX_MANY} at most");
                self.plan.left.push(format!("{gone} of {}: {why}", r.id));
            }
            let last = self.past(r.last_sign);
            let begun = !r.who.is_empty() || !r.passed.is_empty();
            let by_owner = closed.contains(&r.id);
            let request = Request {
                title: match line(&r.title, MAX_TITLE) {
                    t if t.is_empty() => r.id.clone(),
                    t => t,
                },
                words: words.clone(),
                from: from.filter(|_| own.is_none()),
                answer: None,
                own: own.map(|why| line(&format!("{why}{words}"), MAX_NOTE)),
                asked_at: self.past(r.asked_at),
                kind: kind.filter(|k| kinds.contains(k)),
                parent: self.parent(r),
                who,
                begun_at: begun.then_some(last),
                links,
                line: line(&r.state, MAX_LINE),
                line_at: some(&r.state).map(|_| last),
                next: r.next.as_ref().and_then(|x| self.next(*n, r, x)),
                passed,
                waiting: BTreeMap::new(),
                turned_down: Vec::new(),
                closed_at: r.done_at.map(|at| self.past(at)),
                // Without all of its stages it got nowhere, whoever said so.
                dropped: r.done_at.is_some() && by_owner,
                by_owner: false,
                told_at: None,
                note: r.note.as_deref().and_then(some).map(|n| line(n, MAX_NOTE)),
                different: None,
                more: Map::from_iter([(BEFORE.to_owned(), self.was(r))]),
            };
            self.l.requests.insert(*n, request);
        }
        if !kindless.is_empty() {
            self.plan.left.push(format!(
                "the kind of {}: no stage is for it, so they go through all stages",
                names(&kindless)
            ));
        }
        if !again.is_empty() {
            self.plan.know.push(format!(
                "What you had passed there is history here and passes nothing: {} may ask you again",
                names(&again)
            ));
        }
        if !found.is_empty() {
            self.plan.know.push(format!(
                "{}: no message of yours has these words, so they count as the assistant's own finding",
                names(&found)
            ));
        }
        if !unknown.is_empty() {
            let all: Vec<_> = unknown.iter().map(|n| format!("{n:?}")).collect();
            self.plan.left.push(format!(
                "who is on it, for {}: the files don't say which session that is",
                names(&all)
            ));
        }
        new.into_iter().map(|(n, _)| n).collect()
    }

    /// What passed for `r` here, and whether the owner had passed something. A check looks anew, and a
    /// yes of the owner's is only one when the server saw it.
    fn passed(&self, r: &OldRequest) -> (BTreeMap<String, Passed>, bool) {
        let mut out = BTreeMap::new();
        for (name, p) in r.passed.iter().take(MOST_STAGES) {
            // As it is written here: a name that only looks like another is that one.
            let name = line(name, MAX_TITLE);
            let theirs = self.theirs.get(&name).is_none_or(|t| *t);
            let mut now = self.l.about.stages.iter().filter(|s| s.name == name);
            let kept = now.any(|s| s.group == Group::Yours || s.check.is_some());
            let proof = match p.by.as_str() {
                "session" => line(&p.proof, MAX_LINE),
                "check" => line(
                    &format!("a check of the list before said: {}", p.proof),
                    MAX_LINE,
                ),
                _ => continue,
            };
            if theirs || kept {
                continue;
            }
            let pass = Passed {
                by: By::Session,
                proof,
                at: self.past(p.at),
                question: None,
                message: None,
                about: None,
                decision: None,
                more: Map::new(),
            };
            out.insert(name, pass);
        }
        (out, r.passed.values().any(|p| p.by == "owner"))
    }

    /// How `r` was there, for whoever looks it up.
    fn was(&self, r: &OldRequest) -> Value {
        let passed = r.passed.iter().take(MOST_STAGES).map(|(name, p)| {
            let by = match p.by.as_str() {
                "owner" => "the user, as those files say: no yes of theirs here".into(),
                by => line(by, MAX_TITLE),
            };
            let p = json!({ "by": by, "proof": line(&p.proof, MAX_LINE), "at": self.past(p.at) });
            (line(name, MAX_TITLE), p)
        });
        let mut v = json!({ "id": r.id, "passed": passed.collect::<Map<_, _>>() });
        let notes = self.f.notes.get(&r.id).into_iter().flatten();
        let notes =
            notes.map(|n| json!({ "at": self.past(n.at), "text": line(&n.text, MAX_NOTE) }));
        let notes: Vec<Value> = notes.collect();
        if !notes.is_empty() {
            v["notes"] = notes.into();
        }
        if line(&r.state, MAX_LINE) != line(&r.state, MAX_NOTE) {
            v["state"] = line(&r.state, MAX_NOTE).into();
        }
        v
    }

    /// The request that `r` is a part of: only one that is no part itself.
    fn parent(&mut self, r: &OldRequest) -> Option<u64> {
        let name = r.parent.as_deref().and_then(some)?;
        let whole = self.parents.get(name).is_some_and(Option::is_none);
        let fine = whole && name != r.id && !self.wholes.contains(r.id.as_str());
        let n = self.here(name).filter(|_| fine);
        if n.is_none() {
            let what = format!("that {} is a part of {:?}", r.id, line(name, 20));
            self.plan
                .left
                .push(format!("{what}: there is no such whole"));
        }
        n
    }

    fn next(&mut self, n: u64, r: &OldRequest, next: &OldNext) -> Option<Next> {
        if r.done_at.is_some() {
            return None;
        }
        let what = some(&next.what).map(|w| line(w, MAX_LINE))?;
        let own = self.f.project.split('/').take(2).collect::<Vec<_>>();
        let own = own.join("/");
        let (mut after, mut over, mut last) = (Vec::new(), BTreeMap::new(), None);
        for a in next.after.iter().take(MAX_MANY) {
            let done = a
                .done
                .is_some()
                .then(|| self.past(a.at_done.unwrap_or(0.0)));
            last = last.max(done);
            let name = match a.kind.as_str() {
                "request" => a.id.as_str().and_then(|r| self.here(r)),
                "issue" => {
                    let link = format!("https://github.com/{}/issues/{}", a.repo, a.id);
                    if let Some((repo, id)) = crate::fleet::claude::pulls::item(&link) {
                        // Only what was read of it.
                        let link = format!("https://github.com/{repo}/issues/{id}");
                        over.extend(done.map(|at| (link.clone(), at)));
                        after.push(link);
                        continue;
                    }
                    None
                }
                "release" if a.repo.eq_ignore_ascii_case(&own) => {
                    over.extend(done.map(|at| ("release".to_owned(), at)));
                    after.push("release".into());
                    continue;
                }
                _ => None,
            };
            match name.filter(|m| *m != n) {
                Some(m) => after.push(format!("R{m}")),
                None if done.is_some() => {}
                None => self.plan.left.push(format!(
                    "a thing that {} waits for: pooltime can't see it happen. It is looked at in its time",
                    r.id
                )),
            }
        }
        // All it waited for is over, and none of it can be named here.
        let look = match (after.is_empty(), last) {
            (true, Some(at)) => at,
            _ => ms(next.look).min(self.with.now + FAR),
        };
        Some(Next {
            what,
            look,
            after,
            said_at: Some(self.past(next.at)),
            over,
            more: Map::new(),
        })
    }

    /// The numbers of the new ones.
    fn questions(&mut self) -> BTreeSet<u64> {
        let mut new = BTreeSet::new();
        let (mut open, mut rules, mut dialogs) = (Vec::new(), Vec::new(), Vec::new());
        for (old, q) in in_order('Q', &self.f.questions, |q| &q.id, &mut self.plan.left) {
            let name = format!("Q{old}");
            if self.had(&name, q) {
                continue;
            }
            if q.open && q.rule.is_some() {
                rules.push(name);
                continue;
            }
            if q.open && q.who != "assistant" && !q.key.contains(":needs:") {
                dialogs.push(name);
                continue;
            }
            let n = numbered(&mut self.l.last.question, old);
            let question = self.question(n, q);
            if question.open() {
                open.push(name.clone());
            }
            self.l.questions.insert(n, question);
            new.insert(n);
            self.took(name, n, q);
        }
        if !open.is_empty() {
            self.plan.know.push(format!(
                "Still open: {}. Your answer reaches the assistant, but passes no stage: what takes your yes it asks anew",
                names(&open)
            ));
        }
        for (all, why) in [
            (
                rules,
                "a rule that you haven't answered: the assistant proposes it anew",
            ),
            (
                dialogs,
                "open in the dialog of its session, from where it gets on the page",
            ),
        ] {
            if !all.is_empty() {
                self.plan.left.push(format!("{}: {why}", names(&all)));
            }
        }
        new
    }

    fn question(&mut self, n: u64, q: &OldQuestion) -> Question {
        let told = |label: &str| {
            let its = q.told.iter().find(|t| t.label == label);
            its.map(|t| line(&t.description, MAX_NOTE))
                .unwrap_or_default()
        };
        let options = q.options.iter().take(MAX_OPTIONS).map(|o| Choice {
            label: line(o, MAX_LABEL),
            text: told(o),
            more: Map::new(),
        });
        let options: Vec<Choice> = options.collect();
        let ended = self.past(q.answered_at.unwrap_or(q.at));
        let about: Vec<&str> = q.about.split(',').filter_map(some).collect();
        let request = about.iter().find_map(|r| self.here(r));
        let answer = q.answer.as_deref().and_then(some).filter(|_| !q.open);
        let answer = answer.map(|a| {
            let picked = q.options.iter().take(options.len()).position(|o| o == a);
            let message = picked.is_none().then(|| {
                self.l.last.message += 1;
                let said = Message {
                    text: whole(a),
                    at: ended,
                    source: Source::Imported,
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
                    sorted_at: Some(ended),
                    read_at: None,
                    left_out: Vec::new(),
                    more: Map::from_iter([(
                        BEFORE.to_owned(),
                        json!({ "known": format!("the answer to {}", q.id) }),
                    )]),
                };
                self.l.messages.insert(self.l.last.message, said);
                self.answers.insert(self.l.last.message, n);
                self.l.last.message
            });
            Answer {
                picked: picked.map(|p| p + 1),
                message,
                at: ended,
                source: Source::Imported,
                undid: None,
                more: Map::new(),
            }
        });
        let run = q.command.as_ref().map(|c| ToRun {
            text: c.text.clone(),
            on: line(&c.on, MAX_LABEL),
            more: Map::new(),
        });
        let run = run.filter(|r| {
            // Masked, it would be another command.
            let fine = can_be_run(r).is_ok() && redact(&r.text) == r.text;
            if !fine {
                let what = format!("the command in {}", q.id);
                self.plan
                    .left
                    .push(format!("{what}: it can't be shown whole"));
            }
            fine
        });
        let real = |p: &&OldPicture| p.path.starts_with(['/', '~']);
        let pictures = q
            .pictures
            .iter()
            .filter(real)
            .take(MAX_MANY)
            .map(|p| Picture {
                path: line(&p.path, MAX_NOTE),
                caption: line(&p.caption, MAX_LINE),
                session: self.session(&p.session).cloned(),
                more: Map::new(),
            });
        let over = (!q.open && answer.is_none()).then(|| {
            let why = q.settled.as_deref().and_then(some);
            line(why.unwrap_or("no longer asked there"), MAX_NOTE)
        });
        let about = about.iter().take(MAX_MANY).map(|r| line(r, 20));
        let about: Vec<_> = about.collect();
        let before = json!({ "id": q.id, "who": line(&q.who, MAX_LABEL), "about": about });
        Question {
            text: line(&q.text, MAX_ASKED),
            pick: q.pick.filter(|p| *p > 0 && *p <= options.len()),
            options,
            why: line(&q.why, 2 * MAX_LINE),
            detail: line(&q.detail, 4 * MAX_NOTE),
            pictures: pictures.collect(),
            run,
            kind: match line(&q.kind, 40).to_lowercase() {
                k if k.is_empty() => "other".into(),
                k => k,
            },
            for_good: false,
            request,
            // An answer to it passes nothing and allows nothing.
            stage: None,
            yes: None,
            areas: BTreeMap::new(),
            rule: None,
            at: self.past(q.at),
            taken_at: answer.as_ref().map(|a| a.at),
            answer,
            settled_at: over.as_ref().map(|_| ended),
            settled: over,
            more: Map::from_iter([(BEFORE.to_owned(), before)]),
        }
    }

    /// How it stands with the change that was proposed for `name`.
    fn stands(&self, name: &str) -> Stands {
        let Some(took) = self.taken.items.get(name) else {
            return Stands::New;
        };
        match self.l.changes.get(&took.n) {
            Some(c) if c.open() => Stands::Waits,
            Some(c) => match c.verdict.as_ref().map(|v| v.said) {
                Some(Said::Yes) => Stands::Yes,
                Some(_) => Stands::No,
                // The level changed, or the assistant took it back: this run may bring it again.
                None => Stands::New,
            },
            // Answered long ago.
            None => Stands::No,
        }
    }

    /// Lay `what` before the owner; `x` is what it is made of in the files.
    fn put(&mut self, name: String, what: What, why: &str, x: &impl Serialize) -> Done {
        self.l.is_new(&what)?;
        let change = Change {
            what,
            why: why.into(),
            examples: Vec::new(),
            counted: None,
            said: None,
            said_in: None,
            at: self.with.now,
            verdict: None,
            reading: None,
            read_tries: 0,
            read_tried_at: 0,
            taken_at: None,
            settled_at: None,
            settled: None,
            more: Map::new(),
        };
        let n = self.l.put_forward(change);
        self.took(name, n, x);
        Ok(())
    }

    /// Scripts, stages and rules, for the owner's yes on the page: the stages once every script that one
    /// of them names is answered.
    fn propose(&mut self) {
        let (mut waits, mut runs) = (Vec::new(), BTreeSet::new());
        let mut named: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for s in &self.f.stages {
            if let Some(c) = s.check.split_whitespace().next() {
                if Fact::of(c).is_none() {
                    let stage = line(&s.name, MAX_TITLE);
                    named.entry(c.to_owned()).or_default().push(stage);
                }
            }
        }
        for (name, stages) in &named {
            match self.script(name, stages) {
                Ok(Stands::Yes) => {
                    runs.insert(name.clone());
                }
                Ok(Stands::No) => {}
                Ok(_) => waits.push(name.clone()),
                Err(why) => {
                    let name = line(name, MAX_TITLE);
                    self.plan.left.push(format!("the script {name:?}: {why}"));
                }
            }
        }
        self.stages(&waits, &runs);
        self.rules();
    }

    /// Propose the script `name`, unless that is done; how it stands then, or why it can't be.
    fn script(&mut self, name: &str, stages: &[String]) -> Result<Stands, String> {
        let Some(script) = self.f.scripts.get(name) else {
            return Err("it is not among the files".into());
        };
        let script = first_line(script);
        let approved = self
            .l
            .about
            .checks
            .get(name)
            .map(|c| c.script == script.trim_end());
        if approved == Some(true) {
            return Ok(Stands::Yes);
        }
        if self.with.without.iter().any(|w| w == name) {
            return Err("you left it out".into());
        }
        let mut with_more = self.f.stages.iter().map(|s| s.check.split_whitespace());
        if with_more.any(|mut c| c.next() == Some(name) && c.next().is_some()) {
            return Err(
                "a stage gives it arguments, and here it gets only the request's links".into(),
            );
        }
        let key = format!("check {name}");
        let stands = self.stands(&key);
        if stands != Stands::New {
            self.had(&key, &script);
        }
        match stands {
            Stands::New => {}
            // The one they approved runs on. None: their yes was taken back since.
            Stands::Yes if approved.is_none() => return Ok(Stands::No),
            s => return Ok(s),
        }
        if approved.is_some() {
            return Err("you approved another script of that name here, which stays".into());
        }
        let its: Vec<_> = stages.iter().map(|s| format!("{s:?}")).collect();
        let does = line(
            &format!("tells whether {} has passed", its.join(", ")),
            MAX_LINE,
        );
        let new = NewCheck {
            name: name.into(),
            does,
            script: script.clone(),
        };
        let what = match self.l.check_change(&new)? {
            What::Check { script, .. } if redact(&script) != script => {
                return Err("something in it looks like a credential".into())
            }
            what => what,
        };
        let why = "From the list before this one, whose stages went by it. Your yes there doesn't count here: read it first.";
        self.put(key, what, why, &script)?;
        self.plan
            .proposes
            .push(format!("the script {name:?}, which {}", new.does));
        let speaks = asks_for(&script);
        if !speaks.is_empty() {
            self.plan.know.push(format!(
                "The script {name:?} speaks of {}. Here a script is told only `request` and `links`: if it needs \
                 more of the request, leave it out (--without {name}) and have the assistant propose another",
                speaks.join(", ")
            ));
        }
        Ok(Stands::Waits)
    }

    fn stages(&mut self, waits: &[String], runs: &BTreeSet<String>) {
        const KEY: &str = "stages";
        if self.f.stages.is_empty() {
            return;
        }
        if self.stands(KEY) != Stands::New {
            self.had(KEY, &self.f.stages);
            return;
        }
        if !self.l.about.stages.is_empty() {
            let why = "the list has stages of its own, which stay";
            self.plan.left.push(format!("the stages: {why}"));
            return;
        }
        if !waits.is_empty() {
            let waits: Vec<_> = waits
                .iter()
                .map(|w| format!("{:?}", line(w, MAX_TITLE)))
                .collect();
            self.plan.know.push(format!(
                "The stages come after your yes or no to {}: run this again then",
                names(&waits)
            ));
            return;
        }
        let mut new = Vec::new();
        for s in &self.f.stages {
            let group = match s.group.as_str() {
                "waiting" => Group::Waiting,
                "moving" => Group::Moving,
                "yours" => Group::Yours,
                "done" => Group::Done,
                other => {
                    let what = format!("the stages: {:?} is no group of stages", line(other, 20));
                    return self.plan.left.push(what);
                }
            };
            let named = s.check.split_whitespace().next();
            let can = matches!(group, Group::Moving | Group::Done);
            let check = named.filter(|c| can && (Fact::of(c).is_some() || runs.contains(*c)));
            if let (Some(c), None) = (named, check) {
                self.plan.know.push(format!(
                    "The stage {:?} is proposed without its check {:?}: a session's word passes it",
                    line(&s.name, MAX_TITLE),
                    line(c, MAX_TITLE)
                ));
            }
            new.push(NewStage {
                name: line(&s.name, MAX_TITLE),
                group,
                words: false,
                kinds: s.kinds.clone(),
                area: None,
                check: check.map(str::to_owned),
            });
        }
        let what = self.l.stages_change(&new);
        let why =
            "The stages of the list before this one. Those that are yours pass only by your press.";
        match what.and_then(|what| self.put(KEY.into(), what, why, &self.f.stages)) {
            Ok(()) => {
                let all: Vec<_> = new.into_iter().map(|s| s.name).collect();
                self.plan
                    .proposes
                    .push(format!("the stages {}", all.join(" → ")));
            }
            Err(why) => self.plan.left.push(format!("the stages: {why}")),
        }
    }

    fn rules(&mut self) {
        for r in &self.f.rules {
            let short = format!("the rule {} ({:?})", line(&r.id, 20), line(&r.text, 60));
            if r.ended {
                self.plan.left.push(format!("{short}: you ended it there"));
                continue;
            }
            let key = format!("rule {}", r.id);
            if self.stands(&key) != Stands::New {
                self.had(&key, r);
                continue;
            }
            let said = self.with.areas.get(&r.id).map(String::as_str);
            let said = said.and_then(|id| Area::ALL.into_iter().find(|a| a.id() == id));
            let Some(area) = said.or_else(|| area_of(&r.kind)) else {
                self.plan.left.push(format!(
                    "{short}: nothing says which area it is for. Name it with --area {}=…, one of {}",
                    line(&r.id, 20),
                    [Area::Merge, Area::Release, Area::Look, Area::Start, Area::Cleanup]
                        .map(Area::id)
                        .join(", ")
                ));
                continue;
            };
            if matches!(area, Area::Money | Area::Irreversible) {
                let why = "for money and what can't be undone a rule comes from you alone";
                self.plan.left.push(format!("{short}: {why}"));
                continue;
            }
            if self.l.rules_of(Some(area)).any(|(_, x)| x.text == r.text) {
                continue;
            }
            let new = NewRule {
                area: area.id().into(),
                text: r.text.clone(),
                today: "It asks you each time.".into(),
            };
            let why = "A rule of the list before this one. Your yes there doesn't count here.";
            let what = self.l.rule_change(&new);
            match what.and_then(|what| self.put(key, what, why, r)) {
                Ok(()) => {
                    let what = format!("{short}, for {}", area.name());
                    self.plan.proposes.push(what);
                }
                Err(why) => self.plan.left.push(format!("{short}: {why}")),
            }
        }
    }
}

#[cfg(test)]
mod tests;
