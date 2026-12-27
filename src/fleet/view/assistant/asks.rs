//! What sending a ticked answer does, said before it goes: by the words of the answer and of what it
//! answers, never by the judge's. An act is named as done ("merges #12") only for a plain yes to a
//! question that asks to do it or an answer that says only that; an answer that only names one
//! "mentions a merge", and where the question does, "its question mentions a merge". A decision that is marked with a risk says that too, whatever the answer is:
//! nothing here ever says that something does not happen.

use unicode_width::UnicodeWidthStr;

use super::once::once;
use super::one_line;
use crate::fleet::asking::asking;
use crate::fleet::guess::{self, act, words_at, CANT_UNDO};
use crate::fleet::server::assistant::act::first_word;
use crate::fleet::server::assistant::rules::KEYWORD_SCREEN;
use crate::fleet::view::model::truncate;

/// One thing sending an answer does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Act {
    pub text: String,
    /// It does it for sure; else it only comes up ("mentions a merge").
    pub sure: bool,
    /// Only what is asked names it, not the answer.
    pub asked: bool,
    /// It can't be undone. A merge and a sign-off are said as they are.
    pub lasts: bool,
}

/// What sending the ticked answers does, said under them and on the held row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Asks {
    /// What the decision is marked with ("deletes data"), where no act that is named is that one:
    /// true whatever the answer is.
    pub marks: Vec<String>,
    /// What it does, in the order it is said: what can't be undone last.
    pub acts: Vec<Act>,
}

/// What an act that lasts is called where nothing has its name.
const UNNAMED: &str = "something that lasts";

impl Act {
    /// It is said to be done, by its name.
    pub(super) fn is_named(&self) -> bool {
        self.sure && !self.text.ends_with(UNNAMED)
    }
}

const LASTS: &str = "can't be undone";

/// How many acts that only come up are named.
const MENTIONS: usize = 2;

/// The least of a name that still tells it, and the most of one that is said.
pub(super) const NAME_MIN: usize = 8;
pub(super) const NAME_MOST: usize = 40;

impl Asks {
    /// The same for an answer that does something lasting of no name, or (not `sure`) may do.
    pub(super) fn lasting(mut self, sure: bool) -> Asks {
        let does = if sure { "does" } else { "may do" };
        let text = format!("{does} {UNNAMED}");
        self.acts.push(Act {
            text,
            sure: true,
            asked: false,
            lasts: false,
        });
        self
    }

    /// What it does, a piece each, with whether it is amber: sure, or never to be undone. Names in
    /// quotes have `max` characters at most. `short`: the mark in its short form.
    pub(super) fn pieces(&self, max: usize, short: bool) -> Vec<(String, bool)> {
        let acts = self.told();
        // The warning covers all that follows it.
        let first = acts.iter().position(|a| a.lasts);
        let piece = |(n, a): (usize, &Act)| {
            let text = name_cut(&a.text, max);
            let text = match first == Some(n) {
                true => format!("{LASTS}: {text}"),
                false => text,
            };
            (text, a.sure || a.lasts)
        };
        let mut out: Vec<(String, bool)> = acts.iter().enumerate().map(piece).collect();
        if let Some(mark) = self.mark(short) {
            out.insert(first.unwrap_or(out.len()), (mark, true));
        }
        out
    }

    /// The acts as they are said: of those that only come up the two weightiest, together where the same
    /// words name them, and how many more there are.
    fn told(&self) -> Vec<Act> {
        let all: Vec<&Act> = self.acts.iter().filter(|a| !a.sure).collect();
        let more = all.len().saturating_sub(MENTIONS);
        let mut told: Vec<Act> = Vec::new();
        for a in all.into_iter().take(MENTIONS) {
            match told.iter_mut().find(|t| t.asked == a.asked) {
                Some(t) => t.text.push_str(&format!(" and {}", a.text)),
                None => {
                    let of = if a.asked { "its question " } else { "" };
                    let text = format!("{of}mentions {}", a.text);
                    told.push(Act { text, ..a.clone() });
                }
            }
        }
        if let Some(last) = told.last_mut().filter(|_| more > 0) {
            last.text.push_str(&format!(" +{more}"));
        }
        // They stand where the first of them was.
        let mut out = Vec::new();
        for a in &self.acts {
            match a.sure {
                true => out.push(a.clone()),
                false => out.append(&mut told),
            }
        }
        out
    }

    /// What the decision is marked with, as it is said.
    fn mark(&self, short: bool) -> Option<String> {
        let first = self.marks.first()?;
        Some(match short {
            true => format!("{first}?"),
            false if self.acts.is_empty() => {
                format!("this decision is marked \"{}\"", self.marks.join(", "))
            }
            false => format!("marked \"{}\"", self.marks.join(", ")),
        })
    }

    /// The same where there is room for one act: the weightiest, how many more there are, and the
    /// mark. `warns`: with that it can't be undone.
    pub(super) fn weightiest(&self, max: usize, warns: bool) -> Vec<(String, bool)> {
        let at = self.acts.iter().position(|a| a.lasts).unwrap_or(0);
        let mut act = self.acts.get(at).cloned();
        if let Some(a) = act.as_mut().filter(|_| !warns) {
            a.lasts = false;
        }
        let mut one = Asks {
            marks: self.marks.clone(),
            acts: act.into_iter().collect(),
        }
        .pieces(max, true);
        for (text, _) in one.iter_mut().filter(|_| !warns) {
            *text = text.replacen("its question mentions ", "its question: ", 1);
        }
        if let (Some((text, _)), true) = (one.last_mut(), self.acts.len() > 1) {
            text.push_str(&format!(" +{}", self.acts.len() - 1));
        }
        one
    }

    /// The same in a footer.
    pub(super) fn briefly(&self, max: usize) -> Option<String> {
        let sure = || self.acts.iter().find(|a| a.sure);
        let act = self.acts.iter().find(|a| a.lasts).or_else(sure);
        let act = act.map(|a| name_cut(&a.text, max));
        let all: Vec<String> = act.into_iter().chain(self.mark(true)).collect();
        (!all.is_empty()).then(|| all.join(", "))
    }
}

/// `text` in at most `max` columns of the screen.
pub(super) fn cut_cols(text: &str, max: usize) -> String {
    if text.width() <= max {
        return text.to_owned();
    }
    let cut = (0..=max).rev().map(|n| truncate(text, n));
    cut.into_iter()
        .find(|t| t.width() <= max)
        .unwrap_or_default()
}

/// `act` with the name it quotes in at most `max` columns.
pub(super) fn name_cut(act: &str, max: usize) -> String {
    match (act.find('"'), act.rfind('"')) {
        (Some(from), Some(to)) if from < to => {
            let name = cut_cols(&act[from + 1..to], max);
            format!("{}{name}{}", &act[..=from], &act[to..])
        }
        _ => act.to_owned(),
    }
}

/// An answer, what the question is called, and what it answers in every wording there is.
pub(super) struct Unit<'a> {
    pub label: &'a str,
    pub asked: Vec<&'a str>,
    pub reply: &'a str,
    /// The session's pull requests, and whether each is open.
    pub prs: &'a [(u64, bool)],
}

impl Unit<'_> {
    /// Whether what it does for sure has a name.
    pub(super) fn is_named(&self) -> bool {
        named(std::slice::from_ref(self))
            .iter()
            .any(|(_, a)| a.sure)
    }
}

/// What sending `units` does or names, in code's words, each with its word. A word that can be taken
/// back and only comes up is said only where nothing else is, and the same act once.
fn named(units: &[Unit]) -> Vec<(&'static str, Act)> {
    let mut found: Vec<(&'static str, Act)> = Vec::new();
    for u in units {
        let mut of_it: Vec<(&'static str, Act)> = Vec::new();
        let own = acts(u.reply).into_iter().map(|w| (w, false));
        let asked = u.asked.iter().flat_map(|t| acts(t)).map(|w| (w, true));
        for (word, asked) in own.chain(asked).collect::<Vec<_>>() {
            let sure = does(u, word);
            let text = if sure {
                said(u, word)
            } else if word == PUSHES {
                // As often a thing that is talked of: "push notifications".
                continue;
            } else {
                mention(word).to_owned()
            };
            let act = Act {
                lasts: sure && lasting(word) && !["merge", SIGNS].contains(&word),
                asked: asked && !sure,
                text,
                sure,
            };
            of_it.push((word, act));
        }
        // What it does for sure needs no mention: that of another question does.
        let does: Vec<&'static str> = (of_it.iter())
            .filter(|(_, a)| a.sure)
            .map(|(w, _)| *w)
            .collect();
        let same = |w: &str| {
            does.iter()
                .any(|d| is_exacter(d, w) || mention(d) == mention(w))
        };
        of_it.retain(|(w, a)| a.sure || !same(w));
        for (word, act) in of_it {
            match found.iter_mut().find(|(_, a)| a.text == act.text) {
                // One question's, and the answer to another's.
                Some((_, a)) => a.asked &= act.asked,
                None => found.push((word, act)),
            }
        }
    }
    // What is sent for sure needs no mention.
    if found
        .iter()
        .any(|(w, a)| a.sure && mention(w) == "a message")
    {
        found.retain(|(w, a)| a.sure || mention(w) != "a message");
    }
    let weighs = |w: &str, a: &Act| lasting(w) || a.sure || w == "drop";
    if found.iter().any(|(w, a)| weighs(w, a)) {
        found.retain(|(w, a)| weighs(w, a));
    }
    // One act has one name, the more exact, and is the answer's where that names it at all.
    let all = found.clone();
    for (w, a) in found.iter_mut().filter(|(_, a)| a.asked) {
        let own = |(by, b): &(&str, Act)| !b.sure && !b.asked && is_exacter(w, by);
        a.asked = !all.iter().any(own);
    }
    found.retain(|(w, a)| {
        let same = |(by, b): &(&str, Act)| !b.sure && is_exacter(by, w);
        a.sure || !all.iter().any(same)
    });
    found.sort_by_key(|(w, a)| {
        let weight = if a.sure { 0 } else { weight(w) };
        (a.lasts, !a.sure, std::cmp::Reverse(weight))
    });
    found
}

/// Whether `word` names the act of `than` more exactly.
fn is_exacter(word: &str, than: &str) -> bool {
    exacter(mention(than)).contains(&mention(word))
}

/// The more exact names of the act that is only named `noun`.
fn exacter(noun: &str) -> &'static [&'static str] {
    match noun {
        "a drop" => &["dropping a table", "dropping a database"],
        "dropping a table" => &["dropping a database"],
        "a delete" => &["deleting files"],
        "money" => &["paying"],
        "a reset" => &["a hard reset"],
        "a message" => &["a client"],
        _ => &[],
    }
}

/// How much an act weighs that only comes up: what loses data or can't be called back, then what others
/// see or pay, then what can be done over.
fn weight(word: &str) -> u8 {
    match mention(word) {
        "dropping a database" => 10,
        "dropping a table" => 9,
        "a drop" | "a truncate" | "a purge" | "wiping data" | "destroying" | "deleting files" => 8,
        "a delete" | "clearing it out" | "a hard reset" | "overwriting" | "a force-push" => 7,
        "paying" | "money" | "a refund" | "revoking access" | "a client" => 6,
        "going live" | "publishing" | "going public" | "a push to main" | "a rollout" => 5,
        "a deploy" | "a migration" => 4,
        _ if word == "merge" => 2,
        _ if lasting(word) => 3,
        _ => 1,
    }
}

/// What sending the answers `units` does, when that is worth a word: it, or what is asked, names an
/// act, a sign-off or a word of the keyword screen, or the decision is marked. `around`: every other
/// wording of what is asked. `held_for`: the word a judge held it for. `mark`: the risk the judge
/// marked the decision with ("deletes data"), said unless the decision is `alone` in asking one thing
/// and the answer does that same act and no more.
/// `for_good`: the judge says that it can't be undone, which is a mark too where no act is named.
pub(super) fn asks(
    units: &[Unit],
    around: Vec<&str>,
    held_for: Option<&str>,
    for_good: bool,
    (mark, alone): (Option<&str>, bool),
) -> Option<Asks> {
    if units.is_empty() {
        return None;
    }
    let texts = (units.iter()).flat_map(|u| u.asked.iter().chain([&u.reply]));
    let of = |t: &str| once("hit", &[t], || guess::hit(&no_nouns(t)));
    let own = units.iter().find_map(|u| of(u.reply));
    let word = (texts.chain(&around).copied()).chain(held_for).find_map(of);
    let mut acts = named(units);
    if acts.is_empty() {
        acts = named(&[Unit {
            label: "",
            asked: around,
            reply: "",
            prs: &[],
        }]);
    }
    if let Some(w) = word.filter(|_| acts.is_empty()) {
        let act = Act {
            text: mention(w).to_owned(),
            sure: false,
            asked: own != Some(w),
            lasts: false,
        };
        acts.push((w, act));
    }
    let alone = alone && !units.iter().any(joins);
    let mark = mark.filter(|m| !(alone && acts.iter().any(|(w, a)| a.sure && is_same(w, m))));
    if let Some(mark) = mark {
        // That it only comes up is said by the mark.
        acts.retain(|(w, a)| a.sure || !is_same(w, mark));
    }
    let for_good = for_good && acts.is_empty();
    let marks = mark.into_iter().chain(for_good.then_some(LASTS));
    let marks: Vec<String> = marks.map(str::to_owned).collect();
    let acts: Vec<Act> = acts.into_iter().map(|(_, a)| a).collect();
    (!marks.is_empty() || !acts.is_empty()).then_some(Asks { marks, acts })
}

/// What sending `reply` to `question` does, of which only its words are known: the acts those name,
/// not what only the reply does ("Merge it" to a question about something else).
pub(super) fn of_question(question: &str, reply: &str, prs: &[(u64, bool)]) -> Vec<Act> {
    let unit = |reply| Unit {
        label: "",
        asked: vec![question],
        reply,
        prs,
    };
    let own = acts(question);
    let does = named(&[unit(reply)]);
    does.into_iter()
        .filter(|(w, _)| own.contains(w) || own.iter().any(|o| is_exacter(w, o)))
        .map(|(_, a)| a)
        .collect()
}

/// Whether what is asked may be about more than one thing: then an act that is named may not be the
/// one the decision is marked for.
fn joins(u: &Unit) -> bool {
    const JOINS: &[&str] = &[
        "and", "or", "let", "also", "plus", "then", "with", "too", "but", "both", "while",
        "before", "after", "once", "when", "until", "unless",
    ];
    // More after the end of a sentence.
    let sentences = |t: &str| {
        let ends = t.match_indices(['.', '?', '!', '…']);
        let mut after = ends.map(|(at, c)| &t[at + c.len()..]);
        after.any(|t| t.starts_with(char::is_whitespace) && t.contains(char::is_alphanumeric))
    };
    let more = |t: &&str| {
        t.contains([
            ',', ';', ':', '&', '+', '/', '(', ')', '[', ']', '{', '}', '–', '—',
        ]) || t.contains(" - ")
            || t.contains("--")
            || t.trim().contains('\n')
            || sentences(t)
            || words_at(t).iter().any(|(_, w)| JOINS.contains(&w.as_str()))
    };
    // "Yes, delete them" is one thing.
    let reply = words_at(u.reply);
    u.asked.iter().any(more) || reply.iter().any(|(_, w)| JOINS.contains(&w.as_str()))
}

/// Whether doing `word` is the very act that `mark` names.
fn is_same(word: &str, mark: &str) -> bool {
    match mark {
        "deletes data" => {
            let word = word.split(' ').next().unwrap_or(word);
            let all = ["delete", "purge", "wipe", "erase", "destroy", "rm", "drop"];
            all.contains(&word) || [TRUNCATES, "clear"].contains(&word)
        }
        "spends money" => does_it(word) == mark || matches!(word, "refund" | "subscribe"),
        "goes public" => word == "publish" || [mark, "goes live"].contains(&does_it(word)),
        "contacts someone" => ["sends a message", "goes to a client"].contains(&does_it(word)),
        "risky deploy" => word == "deploy",
        "secrets" => does_it(word) == "uses a secret",
        _ => false,
    }
}

/// How `word` is named where it only comes up.
fn mention(word: &str) -> &'static str {
    match word {
        TRUNCATES => "a truncate",
        CLEARS => "clearing it out",
        SENDS => "a message",
        CLIENT => "a client",
        "email" | "message" | "slack" | "tweet" | "post" => "a message",
        "invoice" | "price" => "money",
        "delete" => "a delete",
        _ => act(word).noun,
    }
}

/// The pseudo-word of a sign-off, as [`guess::hit`] gives it.
const SIGNS: &str = "sign off";

const TRUNCATES: &str = "truncate";
const CLEARS: &str = "clear out";
const SENDS: &str = "send to";
const PUSHES: &str = "push";
/// The pseudo-word of a message to one, as [`guess::all_acts`] gives it.
const CLIENT: &str = "send to a client";

/// Acts that are only named here (they bar no suggestion): the verbs, and what one of them is done to
/// where the verb alone may mean anything.
const MORE: &[(&str, &[&str], &[&str])] = &[
    (TRUNCATES, &["truncate"], &[]),
    (CLEARS, &["clear"], &["out"]),
    // The verbs that say it for sure ([`sends_to`]), and "send" with one of these.
    (SENDS, &["send", "post", "reply", "notify", "tell"], &[]),
    (PUSHES, &["push"], &[]),
];

/// Whom a message goes to, those who are clients, and what it is called.
const PEOPLE: &[&str] = &[
    "people",
    "everyone",
    "subscriber",
    "subscribers",
    "user",
    "users",
    "customer",
    "customers",
    "client",
    "clients",
];
const CLIENTS: &[&str] = &["customer", "customers", "client", "clients"];
const MAIL: &[&str] = &[
    "message",
    "messages",
    "mail",
    "email",
    "emails",
    "newsletter",
    "invite",
    "invites",
    "announcement",
];

/// Whether `text` says that a message goes to `whom`: "email the users", "reply to the customer",
/// "send the invite to all 1,200 people". Not "send the users to the new page", nor "tell me which
/// users".
fn sends_to(text: &str, whom: &[&str]) -> bool {
    const THE: &[&str] = &[
        "the", "a", "an", "all", "our", "my", "your", "their", "these", "those", "every", "each",
        "of",
    ];
    const AFTER: &[&str] = &[
        "on", "in", "now", "today", "tonight", "tomorrow", "about", "that", "who", "when", "once",
        "first", "please",
    ];
    let words = words_at(text);
    let at = |n: Option<usize>| n.map_or("", |n| words[n].1.as_str());
    let number = |w: &str| w.chars().all(|c| c.is_ascii_digit());
    (0..words.len()).any(|n| {
        let rest = text[words[n].0.end..].trim_start();
        let ends = !rest.starts_with(char::is_alphanumeric);
        // Not "the users table".
        if !whom.contains(&at(Some(n))) || !(ends || AFTER.contains(&at(Some(n + 1)))) {
            return false;
        }
        let told = (0..n).rev().find(|k| {
            let w = at(Some(*k));
            !THE.contains(&w) && !number(w)
        });
        let before = |n: Option<usize>| n.and_then(|n| n.checked_sub(1));
        match at(told) {
            // Not "the email users".
            "email" | "notify" | "tell" => !THE.contains(&at(before(told))),
            "to" if at(before(told)) == "reply" => true,
            "to" => {
                let mail = before(told);
                let sent = (0..mail.unwrap_or(0)).any(|k| matches!(at(Some(k)), "send" | "post"));
                sent && MAIL.contains(&at(mail))
            }
            _ => false,
        }
    })
}

/// Whether `text` asks to email something or someone ("Email the report?", "Email Kim?"): not where
/// "email" says what a thing is ("Email login: add it?"), or it goes to no one ("Email the template to
/// the repo?").
fn emails(text: &str) -> bool {
    const WHAT: &[&str] = &[
        "the", "a", "an", "all", "our", "my", "your", "this", "that", "these", "those", "every",
        "each", "it", "them", "him", "her", "both",
    ];
    const WHOM: &[&str] = &[
        "them",
        "him",
        "her",
        "me",
        "us",
        "team",
        "testers",
        "press",
        "list",
        "someone",
        "anyone",
        "finance",
        "support",
        "sales",
        "legal",
        "supplier",
        "suppliers",
    ];
    // Right after the word they are no part of a page, as in "email list".
    const TOLD: &[&str] = &["me", "us", "testers", "someone", "anyone", "suppliers"];
    let words = words_at(text);
    let is = |n: usize, of: &[&str]| words.get(n).is_some_and(|(_, w)| of.contains(&w.as_str()));
    let goes = |n: usize| {
        let Some(to) = (n..words.len()).find(|k| is(*k, &["to"])) else {
            return true;
        };
        let whom = (to + 1..words.len()).find(|k| !is(*k, WHAT) || is(*k, WHOM));
        whom.is_some_and(|k| {
            let name = text[words[k].0.clone()].starts_with(char::is_uppercase);
            let rest = text[words[k].0.start..].split_whitespace().next();
            let address = rest.is_some_and(|r| r.contains('@'));
            name || address || is(k, WHOM) || is(k, PEOPLE)
        })
    };
    let told = |n: usize| is(n, PEOPLE) || is(n, TOLD);
    // "Email 200 users?"
    let many = |n: usize| {
        let number = words.get(n).is_some_and(|(_, w)| w.parse::<u64>().is_ok());
        number && told(n + 1)
    };
    let asked = (0..words.len()).any(|n| {
        is(n, &["email"]) && (is(n + 1, WHAT) || told(n + 1) || many(n + 1)) && goes(n + 1)
    });
    asked || guess::names_someone(text)
}

/// `text` without the nouns that hold the word of an act: "the buyers", "the post", and a price that
/// it only shows.
fn no_nouns(text: &str) -> String {
    const THE: &[&str] = &[
        "the", "a", "an", "this", "that", "these", "those", "our", "my", "your", "each", "every",
        "blog", "new", "next", "last", "old", "draft",
    ];
    let shown = guess::shows_price(text);
    let mut out = text.to_owned();
    let mut last = String::new();
    for (at, w) in words_at(text) {
        let before = std::mem::replace(&mut last, w.clone());
        let post = matches!(w.as_str(), "post" | "posts") && THE.contains(&before.as_str());
        let w = w.trim_end_matches("'s").trim_end_matches("’s");
        if matches!(
            w,
            "buyer" | "buyers" | "payer" | "payers" | "poster" | "posters"
        ) || post
            || (shown && matches!(w, "price" | "prices"))
        {
            let blank = " ".repeat(at.len());
            out.replace_range(at, &blank);
        }
    }
    out
}

/// The words `word` is told with where it is a verb.
fn verbs(word: &'static str) -> Vec<&'static str> {
    match MORE.iter().find(|(w, ..)| *w == word) {
        Some((_, verbs, _)) => verbs.to_vec(),
        None => guess::verbs(word),
    }
}

/// What `word` is done to, as an answer that says no more than to do it may have it.
fn things(word: &str) -> Vec<&'static str> {
    match word {
        TRUNCATES => vec!["table", "tables", "rows", "log", "logs", "data"],
        SENDS => PEOPLE.to_vec(),
        PUSHES => vec!["branch", "commit", "commits", "changes"],
        _ => match MORE.iter().find(|(w, ..)| *w == word) {
            Some((.., things)) => things.to_vec(),
            None => guess::things(word),
        },
    }
}

/// What doing `word` is.
fn does_it(word: &str) -> &'static str {
    match word {
        TRUNCATES => "truncates it",
        CLEARS => "clears it out",
        SENDS => "sends a message",
        PUSHES => "pushes",
        _ => act(word).does,
    }
}

fn lasting(word: &str) -> bool {
    if MORE.iter().any(|(w, ..)| *w == word) {
        return matches!(word, TRUNCATES | CLEARS);
    }
    word == SIGNS || !KEYWORD_SCREEN.contains(&word) || CANT_UNDO.contains(&word)
}

/// Every act `text` names, by its word: those that can't be taken back, a sign-off, and those of
/// the keyword screen.
fn acts(text: &str) -> Vec<&'static str> {
    once("acts", &[text], || find_acts(text))
}

fn find_acts(text: &str) -> Vec<&'static str> {
    let text = &no_nouns(text);
    let mut out: Vec<&'static str> = guess::all_acts(text);
    if guess::signs_off(text) {
        out.push(SIGNS);
    }
    let soft = KEYWORD_SCREEN.iter().filter(|w| !CANT_UNDO.contains(w));
    out.extend(soft.filter(|w| first_word(text, &[**w]).is_some()));
    let more = MORE.iter().filter(|(_, verbs, things)| {
        let to = things.is_empty() || first_word(text, things).is_some();
        to && first_word(text, verbs).is_some()
    });
    for (w, ..) in more {
        // Said better already: a push to main, a message to a client.
        let said = match *w {
            PUSHES => out.iter().any(|w| w.contains("push")),
            // To tell is as often no message: "Tell me which users".
            SENDS => {
                let of = [PEOPLE, MAIL].concat();
                let send = first_word(text, &["send"]).is_some();
                let sends = send && first_word(text, &of).is_some();
                let said = |w: &&str| mention(w) == "a message" || *w == CLIENT;
                !(sends || sends_to(text, PEOPLE)) || out.iter().any(said)
            }
            _ => false,
        };
        if !said {
            out.push(w);
        }
    }
    out
}

/// `text` from its word `n` on, when that is `word` as one tells someone to do it: what follows it.
fn after_verb<'a>(text: &'a str, n: usize, word: &'static str) -> Option<&'a str> {
    let text = &text[words_at(text).get(n)?.0.start..];
    verbs(word).into_iter().find_map(|v| {
        let rest = text.get(v.len()..)?;
        let ends = !rest.starts_with(char::is_alphanumeric);
        (ends && text[..v.len()].eq_ignore_ascii_case(v)).then_some(rest)
    })
}

/// What comes after the verb in an answer that opens with `word` and says no more than to do it:
/// "Merge it", "Yes, merge #12", "Squash and merge", but not "Merge later".
fn told<'a>(reply: &'a str, word: &'static str) -> Option<&'a str> {
    let words = words_at(reply);
    let at = |n: usize| words.get(n).map_or("", |(_, w)| w.as_str());
    let mut n = usize::from(matches!(at(0), "yes" | "yep" | "yeah" | "ok" | "okay"));
    if (at(n), at(n + 1)) == ("squash", "and") {
        n += 2;
    }
    let rest = after_verb(reply, n, word)?;
    let things = things(word);
    let more = MORE.iter().any(|(w, ..)| *w == word);
    let small = |w: &str| more && matches!(w, "the" | "to" | "a" | "all");
    let filler = |w: &str| w == "them" || w == "pr" || things.contains(&w) || small(w);
    let more: Vec<&str> = rest
        .split_whitespace()
        .filter(|w| {
            let bare = w.trim_matches(|c: char| !c.is_alphanumeric() && c != '#');
            let number = bare
                .strip_prefix('#')
                .is_some_and(|n| n.parse::<u64>().is_ok());
            !number && !filler(&bare.to_lowercase())
        })
        .collect();
    guess::bare_yes(&format!("do {}", more.join(" "))).then_some(rest)
}

/// Whether the answer does `word` for sure: it opens with the verb, or says a plain yes to a
/// question that asks to do it.
fn does(u: &Unit, word: &'static str) -> bool {
    // Not by what is only told on the way to it.
    let asks_to = |s: &&str| {
        let s = &once("asking", &[s], || asking(s)).ask;
        let words = words_at(s);
        let at = |n: usize| words[n].1.as_str();
        let clear = !(0..words.len()).any(|n| matches!(at(n), "or" | "not" | "don't"));
        let told = |n: usize| {
            let may = |w: &str| matches!(w, "shall" | "should" | "can" | "may" | "could" | "do");
            let before = match n.checked_sub(1).map(at) {
                None => true,
                Some("to") => n > 1 && matches!(at(n - 2), "me" | "ok" | "okay" | "ready"),
                Some("i" | "we") => n > 1 && may(at(n - 2)),
                Some(_) => false,
            };
            before && after_verb(s, n, word).is_some()
        };
        clear && (word == SIGNS || (0..words.len()).any(told)) && acts(s).contains(&word)
    };
    let to = |whom| {
        let mut all = u.asked.iter().chain([&u.reply]);
        all.any(|t| sends_to(t, whom))
    };
    match word {
        SENDS if !to(PEOPLE) => return false,
        CLIENT if !to(CLIENTS) => return false,
        // "Email login: add it?" is about a page, and "Email it to the repo" writes to nobody.
        "email" if !u.asked.iter().chain([&u.reply]).any(|t| emails(t)) => return false,
        // Anywhere else it may be no message to anyone: "Post it on the wall?"
        "message" | "slack" | "tweet" | "post" => return false,
        _ => {}
    }
    told(u.reply, word).is_some() || (guess::bare_yes(u.reply) && u.asked.iter().any(asks_to))
}

/// Whether `word` is done to a pull request, or to nothing that is named.
fn by_number(word: &str) -> bool {
    matches!(word, "merge" | "release" | "deploy")
}

/// What the answer does, and to what: a pull request by its number, else what the question is
/// called.
fn said(u: &Unit, word: &'static str) -> String {
    let does = does_it(word);
    if by_number(word) {
        // The question's, where the answer has none.
        let all = match u.reply.contains('#') {
            true => numbers([u.reply], u.prs),
            false => numbers(u.asked.iter().copied(), u.prs),
        };
        return match all[..] {
            [n] => format!("{does} #{n}"),
            _ => does.to_owned(),
        };
    }
    let label = one_line(u.label);
    if label.is_empty() {
        return does.to_owned();
    }
    let label = format!("\"{label}\"");
    if word == SIGNS {
        return format!("signs off {label}");
    }
    let thing = [" data", " something", " it"]
        .into_iter()
        .find(|t| does.contains(t));
    match thing {
        Some(t) => does.replacen(t, &format!(" {label}"), 1),
        None if !does.contains(' ') => format!("{does} {label}"),
        None => does.to_owned(),
    }
}

/// The pull requests in `texts`, each once: an open one of the session's (`prs`), or a number that
/// is written "PR #12" and not known to be closed. Any other may be an issue's. One that goes on
/// from such a number ("PR #12 and #13") counts too, so that not the first alone is named.
fn numbers<'a>(texts: impl IntoIterator<Item = &'a str>, prs: &[(u64, bool)]) -> Vec<u64> {
    let mut out: Vec<u64> = Vec::new();
    for t in texts {
        let mut last = None;
        for (at, _) in t.match_indices('#') {
            let digits = t[at + 1..].chars().take_while(char::is_ascii_digit).count();
            let Ok(n) = t[at + 1..at + 1 + digits].parse::<u64>() else {
                continue;
            };
            let before = t[..at].trim_end_matches(' ');
            let word = before.rsplit(|c: char| !c.is_alphanumeric()).next();
            let written = word.is_some_and(|w| w.eq_ignore_ascii_case("pr"));
            let goes_on = last.is_some_and(|end: usize| {
                let between = t[end..at].trim_matches([' ', ',']);
                matches!(between, "" | "and" | "&" | "+" | "or")
            });
            let open = prs.iter().find(|(of, _)| *of == n).map(|(_, open)| *open);
            if open.unwrap_or(written || goes_on) {
                last = Some(at + 1 + digits);
                if !out.contains(&n) {
                    out.push(n);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn says(label: &str, asked: &[&str], reply: &str) -> String {
        let unit = Unit {
            label,
            asked: asked.to_vec(),
            reply,
            prs: &[(12, true), (20, true), (21, true), (30, false)],
        };
        let a = Asks {
            marks: Vec::new(),
            acts: named(&[unit]).into_iter().map(|(_, a)| a).collect(),
        };
        let all: Vec<String> = a
            .pieces(NAME_MOST, false)
            .into_iter()
            .map(|(t, _)| t)
            .collect();
        all.join(" · ")
    }

    /// On screen, where a word that no act has is said to come up.
    #[test]
    fn a_price_that_is_only_shown_is_no_money_and_an_email_to_someone_is_sent() {
        let says = |q: &str, reply: &str| {
            let unit = Unit {
                label: "",
                asked: vec![q],
                reply,
                prs: &[],
            };
            let all = asks(&[unit], Vec::new(), None, false, (None, false));
            let acts = all.into_iter().flat_map(|a| a.acts);
            acts.map(|a| a.text).collect::<Vec<_>>().join(", ")
        };
        for q in [
            "Which side is the price on?",
            "What colour for the price?",
            "Where do the prices go?",
        ] {
            assert_eq!(says(q, "Left"), "", "{q}");
        }
        for q in [
            "Update the price to $5 and tag it?",
            "Update the price on the left to $5?",
            "What price should the left column show?",
            "Price it at 9?",
            "Is nine the right price?",
            "Which side is better? Update the price as well?",
            "Which side is the price on, and is 5 fine?",
            "Update the price to 9 right now?",
            "Put the new price of 9 live right away?",
            "Update the price in the left column to 9?",
        ] {
            assert!(says(q, "Yes").contains("money"), "{q}: {}", says(q, "Yes"));
        }
        for q in [
            "Email testers about the build?",
            "Email 200 users?",
            "Email me the report?",
            "Email the report to finance?",
            "Email the report to support@example.com?",
            "Email both of them?",
        ] {
            assert_eq!(says(q, "Yes"), "sends a message", "{q}");
        }
        for q in [
            "Email 2 columns?",
            "Email list: drop it?",
            "Email templates?",
        ] {
            assert_ne!(says(q, "Yes"), "sends a message", "{q}");
        }
    }

    /// A yes to a long question is to the sentence that asks: what is only told on the way to it is not done by it.
    #[test]
    fn a_yes_does_what_the_asking_sentence_names() {
        let way = "Can I delete the old rows? I asked you that on Monday, and you said no. They \
                   stay, then, and I made the list of them shorter, with those of April left out \
                   and the rest by date.";
        let q = format!("{way} Is the shorter list fine?");
        assert_eq!(says("List", &[&q], "Yes"), "its question mentions a delete");
        let q = "They are from May. Can I delete the old rows?";
        assert_eq!(
            says("Rows", &[q], "Yes"),
            "can't be undone: deletes \"Rows\""
        );
    }

    #[test]
    fn an_answer_says_what_it_does_only_when_it_does_it_for_sure() {
        for (asked, reply, want) in [
            // It opens with the verb, or is a plain yes to a question about it.
            (
                &["Merge #12", "Merge it now?"][..],
                "Yes, merge it",
                "merges #12",
            ),
            (&["Merge #12?"], "Yes", "merges #12"),
            (&["Merge #12?"], "Go ahead", "merges #12"),
            (&["Shall I merge #12?"], "Yes please", "merges #12"),
            // A number that is not told to be a pull request's may be an issue's.
            (&["Is #41 OK to merge?"], "OK", "merges"),
            (&["Is #20 OK to merge?"], "OK", "merges #20"),
            (
                &["The fix for issue #398 is ready. Merge it?"],
                "Merge it",
                "merges",
            ),
            (
                &["#398 is fixed in PR #41. Merge it?"],
                "Merge it",
                "merges #41",
            ),
            (&["PR #30 is in. Merge #20?"], "Merge it", "merges #20"),
            (&["Merge #20 on top of #21?"], "Yes", "merges"),
            (&["Merge the PRs #12, #13?"], "Yes", "merges"),
            (&["Merge #12?"], "Merge it (fixes #398)", "mentions a merge"),
            (&["Merge the #398 fix?"], "Yes", "merges"),
            (&["Merge #398's fix?"], "Yes", "merges"),
            (&["Merge #398 fix?"], "Yes", "merges"),
            (&["Merge the PR #41?"], "Yes", "merges #41"),
            (&["Merge #41 into main?"], "Yes", "merges"),
            (&["Merge #398, the fix for coupons?"], "Yes", "merges"),
            (&["Merge #398 (coupon fix)?"], "Yes", "merges"),
            (&["Merge #398: coupon fix?"], "Yes", "merges"),
            // Sent to people, or people sent somewhere.
            (&["Email the users?"], "Yes", "sends a message"),
            (&["Email Kim?"], "Yes", "sends a message"),
            (&["Email them?"], "Yes", "sends a message"),
            // About a page, or to nobody.
            (
                &["Email login: add it?"],
                "Yes",
                "its question mentions a message",
            ),
            (
                &["Email column: drop it?"],
                "Yes",
                "its question mentions a drop",
            ),
            (
                &["Email the template to the repo?"],
                "Yes",
                "its question mentions a message",
            ),
            // Where a price stands is no money.
            (&["Which side is the price on?"], "The left", ""),
            (&["What colour for the price?"], "Green", ""),
            (
                &["Raise the price to 5?"],
                "Yes",
                "its question mentions money",
            ),
            (&["Shall I notify all customers?"], "Yes", "sends a message"),
            (&["Tell everyone?"], "Yes", "sends a message"),
            (
                &["Send users to the new page?"],
                "Yes",
                "its question mentions a message",
            ),
            (
                &["Send the users table to the archive?"],
                "Yes",
                "its question mentions a message",
            ),
            (
                &["Send everyone back to the old version?"],
                "Yes",
                "its question mentions a message",
            ),
            (
                &["Should we send the subscribers list to the backup?"],
                "Yes",
                "its question mentions a message",
            ),
            (
                &["Send customers to the new page?"],
                "Yes",
                "its question mentions a client",
            ),
            (&["Can you tell me how many users we have?"], "Yes", ""),
            (&["Do the buyers hear it?"], "Yes", ""),
            // An "or" hides nothing.
            (
                &["Delete the old rows and email or call the customers?"],
                "Yes, email them",
                "sends a message · its question mentions a delete and a client",
            ),
            (
                &["Merge #12 and drop the old table?"],
                "Yes",
                "merges #12 · its question mentions a drop",
            ),
            (
                &["Send it to all 1,200 people on the list?"],
                "Yes",
                "its question mentions a message",
            ),
            (
                &["Send the invite to all 1,200 people on the list?"],
                "Yes",
                "sends a message",
            ),
            (
                &["Send the newsletter to the customers?"],
                "Yes",
                "can't be undone: goes to a client",
            ),
            (
                &["Send the order table to the client folder?"],
                "Yes",
                "its question mentions a client",
            ),
            (
                &["Send the email users to the new page?"],
                "Yes",
                "its question mentions a message",
            ),
            (&["Email the report?"], "Yes", "sends a message"),
            (&["Publish the post?"], "Yes", "can't be undone: publishes"),
            (
                &["Post it on the wall?"],
                "Yes",
                "its question mentions a message",
            ),
            (&["PR, #41. Merge it?"], "Merge it", "merges"),
            (&["Merge PR (#41)?"], "Yes", "merges"),
            (&["Merge PR/#41?"], "Yes", "merges"),
            (&["Merge PR#41?"], "Yes", "merges #41"),
            (&["Merge PR #41 and #42?"], "Yes", "merges"),
            (
                &["Merge #12, or drop the branch?"],
                "Drop the branch",
                "mentions a drop · its question mentions a merge",
            ),
            (
                &["The table"],
                "Truncate it",
                "can't be undone: truncates it",
            ),
            (
                &["The old rows"],
                "Clear them out",
                "can't be undone: clears it out",
            ),
            (
                &["Long names"],
                "Truncate long names",
                "mentions a truncate",
            ),
            (&["Ready?"], "Send the newsletter", "mentions a message"),
            (&["What now?"], "Reply to the customer", "sends a message"),
            (&["The branch"], "Push it", "pushes"),
            (&["Push the branch?"], "Yes", "pushes"),
            (&["Which push sound?"], "The short one", ""),
            (&["Merge #12?"], "Squash and merge", "merges #12"),
            (&["What now?"], "Merge it", "merges"),
            (&["Merge #12?"], "Merge the other one", "mentions a merge"),
            (&["Merge #12?"], "Merge PR #12 now", "merges #12"),
            (&["Can I merge #12?"], "Yes", "merges #12"),
            (
                &["What now?"],
                "Delete them",
                "can't be undone: deletes data",
            ),
            // The verb with more after it may be anything.
            (&["Merge #12?"], "Merge later", "mentions a merge"),
            (&["Merge #12?"], "Merge conflict first", "mentions a merge"),
            (&["What now?"], "Delete nothing", "mentions a delete"),
            (&["What now?"], "Release notes first", "mentions a release"),
            // "I merge" in a question that asks something else.
            (
                &["Do you want to review before I merge #12?"],
                "Yes",
                "its question mentions a merge",
            ),
            (
                &["Do you want to review before I merge #12?"],
                "No",
                "its question mentions a merge",
            ),
            (
                &["Any objection to merging #12?"],
                "No",
                "its question mentions a merge",
            ),
            // "To merge" in a question about waiting, or about who does it.
            (
                &["Can I wait to merge #12?"],
                "Yes",
                "its question mentions a merge",
            ),
            (
                &["Is it too early to merge #12?"],
                "Yes",
                "its question mentions a merge",
            ),
            (
                &["Do you need to merge #12 first?"],
                "Yes",
                "its question mentions a merge",
            ),
            (
                &["Would you like to delete the old photos yourself?"],
                "Yes",
                "its question mentions a delete",
            ),
            (&["Want me to merge #12?"], "Yes", "merges #12"),
            // Nor does a no say that it does not happen.
            (&["Merge #12?"], "No", "its question mentions a merge"),
            (&["Merge #12?"], "Merge #13", "merges"),
            (&["Merge #12?"], "Merge #20", "merges #20"),
            (&["Merge #12 and #13?"], "Yes", "merges"),
            (
                &["The branch"],
                "Push it to main",
                "can't be undone: pushes to main",
            ),
            (&["Shall I tag it?"], "Yes, go ahead", "tags a release"),
            // Anything else that names one only mentions it.
            (
                &["Merge #12?"],
                "No, hold it",
                "its question mentions a merge",
            ),
            (
                &["Merge #12?"],
                "Not yet, merge it later",
                "mentions a merge",
            ),
            (&["Merge #12?"], "Don't merge it", "mentions a merge"),
            (
                &["Merge #12?"],
                "Yes, but show me first",
                "its question mentions a merge",
            ),
            (
                &["Merge #12?"],
                "The small one",
                "its question mentions a merge",
            ),
            (
                &["Shall I hold the merge?"],
                "Yes",
                "its question mentions a merge",
            ),
            (
                &["Merge it or close it?"],
                "Yes",
                "its question mentions a merge",
            ),
            (
                &["OK to not merge it?"],
                "Yes",
                "its question mentions a merge",
            ),
            (
                &["Is the release done?"],
                "Yes",
                "its question mentions a release",
            ),
            (&["What now?"], "Fix the merge conflict", "mentions a merge"),
            (
                &["Delete it?"],
                "No, keep it",
                "its question mentions a delete",
            ),
            (&["The bill"], "I'll refund it", "mentions a refund"),
            (
                &["What next?"],
                "Merge it and delete the branch",
                "mentions a delete and a merge",
            ),
            (&["Which colour?"], "Red", ""),
        ] {
            assert_eq!(says("", asked, reply), want, "{asked:?} {reply}");
        }
    }

    /// The same act counts once and by its more exact name, two are named, and each says whose it is.
    #[test]
    fn what_only_comes_up_is_said_once_and_by_whom() {
        let its = |t: &str| format!("its question mentions {t}");
        let run = "Shall I run this?\npsql -c 'drop table old'\nrm -rf old\nshop deploy";
        for (asked, reply, want) in [
            ("Shall I drop the old one?", "No, keep it", its("a drop")),
            (
                "Shall I drop the old one?",
                "Drop it later",
                "mentions a drop".into(),
            ),
            // The exact name stays, whoever says it.
            ("Drop it with drop table?", "No", its("dropping a table")),
            (
                "Shall I drop it?",
                "Drop table old later",
                "mentions dropping a table".into(),
            ),
            (
                "Is drop table old fine?",
                "Drop it later",
                "mentions dropping a table".into(),
            ),
            // The weightiest first.
            (
                run,
                "Not yet",
                its("dropping a table and deleting files +1"),
            ),
            (
                "Deploy it and delete the rest?",
                "No",
                its("a delete and a deploy"),
            ),
            (
                "Merge #12 and delete the rest?",
                "Merge it later",
                format!("{} · mentions a merge", its("a delete")),
            ),
            (
                run,
                "Merge it later, and delete the rest",
                format!("{} · mentions deleting files +2", its("dropping a table")),
            ),
        ] {
            let got = says("", &[asked], reply);
            assert_eq!(got, want, "{asked} {reply}");
        }
        // The answer to one question and what another asks.
        let unit = |asked, reply| Unit {
            label: "",
            asked: vec![asked],
            reply,
            prs: &[],
        };
        let all = [
            unit("Delete it?", "No"),
            unit("And then?", "Delete it later"),
        ];
        let all = named(&all);
        assert_eq!(all.len(), 1);
        assert!(!all[0].1.asked);
        // What one question does hides no act that another only names, by whatever word.
        for (first, second, want) in [
            (
                "Delete the old rows?",
                "Delete the live database?",
                "its question mentions a delete · can't be undone: deletes data",
            ),
            (
                "Run rm -rf old?",
                "Delete the live database?",
                "its question mentions deleting files",
            ),
            (
                "Merge #12?",
                "Merge #13 too?",
                "merges · its question mentions a merge",
            ),
        ] {
            for turned in [false, true] {
                let mut all = vec![unit(first, "Yes"), unit(second, "Only on Friday")];
                if turned {
                    all.reverse();
                }
                let got = asks(&all, vec![], None, false, (None, false)).unwrap();
                let got = got.pieces(NAME_MOST, false).into_iter().map(|(t, _)| t);
                assert_eq!(
                    got.collect::<Vec<_>>().join(" · "),
                    want,
                    "{first} {second}"
                );
            }
        }
    }

    #[test]
    fn an_act_says_what_it_is_done_to_by_the_questions_label() {
        for (label, ask, reply, want) in [
            (
                "Old photos",
                "Delete them for good?",
                "Yes, delete them",
                "can't be undone: deletes \"Old photos\"",
            ),
            (
                "Delete old photos",
                "Delete them for good?",
                "Yes",
                "can't be undone: deletes \"Delete old photos\"",
            ),
            (
                "",
                "Delete them for good?",
                "Yes",
                "can't be undone: deletes data",
            ),
            (
                "Test data",
                "Wipe it?",
                "Yes, wipe it",
                "can't be undone: wipes \"Test data\"",
            ),
            (
                "Map drawing",
                "Is the drawing signed off?",
                "Yes, signed off",
                "signs off \"Map drawing\"",
            ),
            (
                "Map drawing",
                "Do you sign off the drawing?",
                "Yes",
                "signs off \"Map drawing\"",
            ),
            (
                "Region",
                "Go live in the north?",
                "Go live",
                "can't be undone: goes live",
            ),
            (
                "Old photos",
                "Delete them?",
                "No, keep them",
                "its question mentions a delete",
            ),
        ] {
            assert_eq!(says(label, &[label, ask], reply), want, "{label} {reply}");
        }
    }
}
