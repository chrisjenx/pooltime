//! What an Assistant card leads with: what is going on, what it needs of the owner, and what
//! the assistant would say or do in their place, with why. The judge's own reading at shadow and
//! above; else a rule of thumb from the item, what its session has open and what it said, which
//! costs nothing and works for every item.

use pooltime_plugin::{Peek, ToolStatus};

use super::asks::{asks, Asks, Unit};
use super::first::{Owed, Stage};
use super::once::once;
use super::{
    asked, has_question, is_draft, one_line, plain_reason, plural, sent_and_open, sentence,
    stall_label, strip_question, AItem, Habit, Open, NOT_KEPT, SENT_KINDS,
};
use crate::config::Level;
use crate::fleet::asking::asking;
use crate::fleet::guess::{self, act};
use crate::fleet::proto::{why_kept, BriefFact, BriefPart, FactState, ItemBrief};

/// The ready-made reply for work left running after the session seemed finished.
pub(super) const STOP_LEFT_RUNNING: &str =
    "Stop what you left running, unless something still needs it.";
/// The ready-made reply for checks that failed.
pub(super) const FIX_CHECKS: &str = "The checks failed. Fix them.";
/// How long work may run after the session's last word before it looks left over.
const LEFT_RUNNING_MS: u64 = 3600 * 1000;

/// What the assistant would do in the owner's place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Rec {
    /// Send these words ("I'd say").
    Say(String),
    /// Take it off the list.
    TakeOff,
    /// Open the session: only it can answer (a permission prompt).
    Open,
    /// Leave it on the list, and go on to the next.
    Leave(&'static str),
    /// Keep the reply the assistant sent.
    Keep,
    /// No suggestion, and why.
    NoLean(String),
    /// It asks several things: each has its own ([`Brief::parts`]).
    Parts,
    /// Ask the session for what it lacks first, or it was asked and is at work on that
    /// ([`Brief::owed`]): what is recommended without that.
    Ask(Box<Rec>),
}

impl Rec {
    /// The words after "I'd do" (none for a reply).
    pub(super) fn words(&self) -> Option<String> {
        Some(match self {
            Rec::Say(_) | Rec::Parts | Rec::Ask(_) => return None,
            Rec::TakeOff => "Take it off the list.".to_owned(),
            Rec::Open => "Open the session and answer there.".to_owned(),
            Rec::Leave(w) => (*w).to_owned(),
            Rec::Keep => "Keep it.".to_owned(),
            Rec::NoLean(w) => none_said(w),
        })
    }

    /// Whether `tab` acts on it (on one of several questions: [`Brief::acts`]).
    fn acts(&self) -> bool {
        !matches!(self, Rec::NoLean(_) | Rec::Parts | Rec::Ask(_))
    }

    /// What is recommended where the session is not asked first.
    pub(super) fn under(&self) -> &Rec {
        match self {
            Rec::Ask(r) => r,
            r => r,
        }
    }
}

/// Why there is no suggestion, for the line whose label says that there is none.
fn none_said(why: &str) -> String {
    let Some(why) = why.strip_prefix("No suggestion") else {
        return why.to_owned();
    };
    let why = why.trim_start_matches([':', '.', ' ']);
    // What that there is none says already.
    let told = sentences(why)
        .into_iter()
        .filter(|s| !s.to_lowercase().starts_with("no rule or past answer"));
    super::capitalized(&told.collect::<Vec<_>>().join(" "))
}

/// The card's brief.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Brief {
    /// What is going on, in a sentence or two: the facts, where there are any.
    pub going_on: String,
    /// The same a fact each, as the judge wrote it.
    pub facts: Vec<BriefFact>,
    /// What it needs of the owner.
    pub needs: String,
    /// Something is needed (amber); else `Nothing …` (grey).
    pub needs_amber: bool,
    pub rec: Rec,
    /// Why, without "Why: ".
    pub why: Option<String>,
    /// A rule of thumb, not something that read the session: the why-line says so.
    pub rule: bool,
    /// The why-line is the judge's reason (Notes doesn't repeat it).
    pub why_is_reason: bool,
    /// What the judge's recommendation rests on: `rule`, `habit`, `precedent`, `session` or
    /// `guess`.
    pub basis: Option<String>,
    /// The reply the rule of thumb would give, when it gives one: a ready-made reply of the
    /// same kind leaves the numbered answers when something else is recommended.
    pub rule_say: Option<String>,
    /// The owner always decides this one.
    pub always_ask: bool,
    /// The reply is only a guess: it rests on no rule or past answer. Shown as `My guess`
    /// wherever it shows.
    pub guess: bool,
    /// What is being decided, in a few words.
    pub topic: Option<String>,
    /// The separate things it asks (none, or two and more).
    pub parts: Vec<BriefPart>,
    /// What to look at before answering.
    pub look_first: Option<String>,
    /// What the session owes the owner before they decide, and whether it was asked for it.
    pub owed: Option<Owed>,
}

impl Brief {
    /// Whether asking the session first is what is suggested.
    pub(super) fn offers(&self) -> bool {
        (self.owed.as_ref()).is_some_and(|o| o.stage == Stage::Offered)
    }

    /// Whether `tab` acts here: on question `at`, where it asks several.
    pub(super) fn acts(&self, at: usize) -> bool {
        match self.rec {
            _ if self.offers() => true,
            Rec::Parts => self.parts.get(at).is_some_and(|p| p.pick.is_some()),
            _ => self.rec.acts(),
        }
    }

    /// The questions with a pick, and how many of them are guesses.
    pub(super) fn picks_of(&self) -> (usize, usize) {
        let some = self.parts.iter().filter(|p| p.pick.is_some()).count();
        (some, self.parts.iter().filter(|p| p.guessed()).count())
    }

    /// Whether there is an answer ready on the owner's own ground: the reply, or one to a
    /// question of several.
    pub(super) fn ready(&self) -> bool {
        match self.rec {
            Rec::Say(_) => !self.guess,
            Rec::Parts => self.parts.iter().any(|p| p.pick.is_some() && !p.guessed()),
            _ => false,
        }
    }

    /// [`Brief::ready`], and nothing of it is left to answer.
    pub(super) fn all_ready(&self) -> bool {
        match self.rec {
            Rec::Say(_) => !self.guess,
            Rec::Parts => self.picks_of() == (self.parts.len(), 0),
            _ => false,
        }
    }

    /// Whether what it suggests, or some of it, is a guess.
    pub(super) fn guesses(&self) -> bool {
        match self.rec {
            Rec::Say(_) => self.guess,
            Rec::Parts => self.picks_of().1 > 0,
            _ => false,
        }
    }

    /// The label of a line that gives no suggestion, when there is something to look at first.
    pub(super) fn looks(&self) -> Option<&'static str> {
        let none = matches!(self.rec, Rec::NoLean(_));
        (none && self.look_first.is_some()).then_some("Look first")
    }

    /// What a recommended reply is called: grounded, or not.
    pub(super) fn says(&self) -> &'static str {
        if self.guess {
            "My guess"
        } else {
            "I'd say"
        }
    }
}

/// The reply to several questions, each with what it sends: the owner's own `words` as they are,
/// else the option picked (`None`: no answer yet). "Colour: green." is one line, "Size: not yet."
/// the next.
pub(super) fn said(
    parts: &[BriefPart],
    picks: &[Option<usize>],
    words: &[Option<&str>],
) -> Vec<Option<String>> {
    parts
        .iter()
        .zip(BriefPart::labels(parts))
        .zip(picks)
        .zip(words)
        .map(|(((p, label), n), own)| {
            if let Some(own) = own {
                return Some(format!("{label}: {own}"));
            }
            let option = p.options.get((*n)?)?;
            let end = if option.ends_with(['.', '!', '?', '…']) {
                ""
            } else {
                "."
            };
            Some(format!("{label}: {}{end}", after_colon(option)))
        })
        .collect()
}

/// What sending the reply built from `picks` does ([`asks`]). `own`: another question has the owner's
/// own words, so what the decision as a whole names may be about those: they are not looked at.
pub(super) fn asks_built(
    i: &AItem,
    peek: Option<&Peek>,
    b: &Brief,
    picks: &[Option<usize>],
    own: bool,
    prs: &[(u64, bool)],
) -> Option<Asks> {
    let units: Vec<Unit> = (b.parts.iter().zip(picks))
        .filter_map(|(p, n)| {
            Some(Unit {
                label: &p.label,
                asked: vec![p.label.as_str(), p.ask.as_str()],
                reply: p.options.get((*n)?)?,
                prs,
            })
        })
        .collect();
    asks_of(i, peek, &units, (!own, b.parts.len() == 1))
}

/// What sending `reply` to item `i` does: the same for one agreed with and one picked by its number.
pub(super) fn asks_one(
    i: &AItem,
    peek: Option<&Peek>,
    reply: &str,
    prs: &[(u64, bool)],
) -> Option<Asks> {
    let asked = question_text(i, peek);
    let topic = i.brief.as_deref().and_then(|b| b.topic.as_deref());
    let unit = Unit {
        label: topic.unwrap_or_default(),
        asked: all_asked(i, asked.as_deref()),
        reply,
        prs,
    };
    asks_of(i, peek, &[unit], (true, true))
}

/// Whether `open`, the question that is open in the session of item `i` in the words of its machine,
/// is in the words of the item's own.
pub(super) fn is_its_question(i: &AItem, peek: Option<&Peek>, open: &str) -> bool {
    let labels: Vec<&str> = match asked(peek) {
        [q] => q.options.iter().map(|o| o.label.as_str()).collect(),
        _ => i.suggested_answers.iter().map(String::as_str).collect(),
    };
    let open = guess::plain(&strip_question(open, &labels));
    let parts = i
        .brief
        .iter()
        .flat_map(|b| b.parts.iter().map(|p| p.ask.as_str()));
    let peeked = asked(peek).iter().map(|q| q.question.as_str());
    question_text(i, peek).is_some_and(|q| q == open)
        || parts
            .chain(peeked)
            .any(|q| guess::plain(&one_line(q)) == open)
}

/// `whole`: what the decision as a whole names is about `units`. `alone`: it asks one thing.
pub(super) fn asks_of(
    i: &AItem,
    peek: Option<&Peek>,
    units: &[Unit],
    (whole, alone): (bool, bool),
) -> Option<Asks> {
    let question = question_text(i, peek);
    // What a judge held it for.
    let held_for = i.reason.trim().strip_prefix("keyword screen: ");
    let held_for = held_for.map(|r| r.split(':').next().unwrap_or(r));
    let for_good = i.brief.as_deref().is_some_and(|b| b.irreversible);
    let (around, held_for) = match whole {
        true => (all_asked(i, question.as_deref()), held_for),
        false => (Vec::new(), None),
    };
    let mark = red_mark(i);
    asks(units, around, held_for, for_good, (mark.as_deref(), alone))
}

/// The risk item `i` is marked with. A matter of taste or direction is none, and nor is what only is
/// always the owner's.
pub(super) fn red_mark(i: &AItem) -> Option<String> {
    let tag = super::risk_tag(i).filter(|(tag, red)| *red && tag != "your call");
    tag.map(|(tag, _)| tag)
}

/// What a brief is made from, besides the item.
#[derive(Clone, Copy, Default)]
pub(super) struct BriefIn<'a> {
    /// What the session has open now (none: it isn't in the fleet).
    pub open: Option<&'a Open>,
    /// The session's peek, when it is about this item.
    pub peek: Option<&'a Peek>,
    /// The session's message the item is about.
    pub said: Option<&'a str>,
    /// Claude Code's own summary of the session.
    pub detail: Option<&'a str>,
    /// A waiting session's own sentence about what it waits on.
    pub waits: Option<&'a (String, &'static str)>,
    /// What a waiting session waits on.
    pub waits_on: Option<&'static str>,
    /// The numbered answers the card offers.
    pub picks: &'a [String],
    pub now_ms: u64,
}

/// The brief of item `i`: the judge's reading where it gave one, else a rule of thumb.
pub(super) fn brief(i: &AItem, f: &BriefIn) -> Brief {
    let rule = rule_of_thumb(i, f);
    let mut b = Brief {
        going_on: going_on(i, f),
        facts: Vec::new(),
        needs: rule.needs,
        needs_amber: rule.amber,
        rec: rule.rec,
        why: rule.why,
        rule: true,
        why_is_reason: false,
        basis: None,
        rule_say: None,
        always_ask: i.always_ask,
        guess: false,
        topic: None,
        parts: Vec::new(),
        look_first: None,
        owed: None,
    };
    if let Rec::Say(s) = &b.rec {
        b.rule_say = Some(s.clone());
    }
    if let Some((rec, why)) = judged(i) {
        // A held item's reply with nothing of the owner's under it: an older server files one
        // as it files any.
        let basis = i
            .brief
            .as_ref()
            .and_then(|jb| jb.recommend_basis.as_deref());
        b.guess = i.kind == "would_hold" && !ItemBrief::grounded(basis);
        b.why_is_reason = why.is_some();
        b.rec = rec;
        b.why = why;
        b.rule = false;
        if let Rec::Say(r) = b.rec.clone() {
            let none = ItemBrief::default();
            let no = no_guess(i, i.brief.as_deref().unwrap_or(&none), &r).filter(|_| b.guess);
            if let Some(no) = no {
                (b.rec, b.guess, b.why) =
                    (Rec::NoLean(format!("No suggestion: {no}")), false, None);
            }
        }
    }
    if !SENT_KINDS.contains(&i.kind.as_str()) {
        if let Some(jb) = &i.brief {
            from_judge(&mut b, i, jb);
        }
        if b.rule {
            if let Some(h) = &i.habit {
                from_habit(&mut b, i, f, h);
            }
        }
    }
    if let Rec::Say(r) = &mut b.rec {
        // Claude Code's mark is no part of what is sent.
        *r = guess::plain(r);
    }
    b
}

/// Every wording of what item `i` asks.
fn all_asked<'a>(i: &'a AItem, asked: Option<&'a str>) -> Vec<&'a str> {
    let jb = i.brief.as_deref();
    let judges = [
        i.question.as_deref(),
        jb.and_then(|b| b.needs.as_deref()),
        jb.and_then(|b| b.topic.as_deref()),
    ];
    asked
        .into_iter()
        .chain(judges.into_iter().flatten())
        .collect()
}

/// All that `a` says, to know it again.
fn parts_in<'a>(a: &'a guess::Asked, signs: bool) -> Vec<&'a str> {
    let flags = [a.direction, a.for_good, signs].map(|f| if f { "1" } else { "0" });
    // The two lists are not one.
    let all = flags
        .into_iter()
        .chain([a.reply])
        .chain(a.asked.iter().copied());
    all.chain(["\n"]).chain(a.around.iter().copied()).collect()
}

/// [`guess::barred`].
fn barred(a: &guess::Asked) -> Option<String> {
    once("barred", &parts_in(a, false), || guess::barred(a))
}

/// [`guess::needs_a_rule`].
fn needs_a_rule(a: &guess::Asked, signs: bool) -> bool {
    let of = parts_in(a, signs);
    once("needs a rule", &of, || guess::needs_a_rule(a, signs))
}

/// [`guess::plain`].
fn plain(text: &str) -> String {
    once("plain", &[text], || guess::plain(text))
}

/// [`guess::cant_undo`].
fn cant_undo(asked: Option<&str>, reply: &str) -> Option<&'static str> {
    let of = [asked.map_or("", |_| "1"), asked.unwrap_or(""), reply];
    once("can't undo", &of, || guess::cant_undo(asked, reply))
}

/// Why no guess may stand on item `i`, whatever a server said ("belt and braces"): what the
/// server drops ([`ItemBrief::tidy`]), for one that doesn't.
fn no_guess(i: &AItem, jb: &ItemBrief, reply: &str) -> Option<String> {
    if i.stall == "permission" || (i.always_ask && !about_direction(i)) {
        return Some("this one is always yours.".into());
    }
    if let Some(look) = &jb.look_first {
        return Some(format!("look at {look} first."));
    }
    barred(&guess::Asked {
        asked: &all_asked(i, None),
        reply,
        around: &around(i, jb),
        direction: about_direction(i),
        for_good: jb.irreversible,
    })
    .map(|_| why_barred(i, jb, reply).unwrap_or_else(|| judges_why(jb)))
}

/// Why, by what is asked and the answers alone: an act that is only told on the way to the question is
/// no reason.
fn why_barred(i: &AItem, jb: &ItemBrief, reply: &str) -> Option<String> {
    let asks: Vec<String> = (all_asked(i, None).into_iter())
        .map(|t| once("asking", &[t], || asking(t)).ask)
        .collect();
    let asks: Vec<&str> = asks.iter().map(String::as_str).collect();
    let answers: Vec<&str> = i.suggested_answers.iter().map(String::as_str).collect();
    barred(&guess::Asked {
        asked: &asks,
        reply,
        around: &answers,
        direction: about_direction(i),
        for_good: jb.irreversible,
    })
}

/// What the judge says of its answer, for where nothing else says why there is none.
fn judges_why(jb: &ItemBrief) -> String {
    let why = jb.recommend_why.as_deref().map(one_line);
    why.filter(|w| !w.is_empty())
        .unwrap_or_else(|| "this one is yours.".into())
}

/// Whether what `basis` rests on is only like this: a habit, or a past answer nobody cited.
fn only_like(i: &AItem, basis: Option<&str>) -> bool {
    match basis.map(|b| b.trim().to_lowercase()).as_deref() {
        Some("habit") => true,
        Some("precedent") => i.precedent.as_deref().is_none_or(|p| p.trim().is_empty()),
        _ => false,
    }
}

/// Why what the owner answered before is no ground for `reply` to a held item, as the server drops
/// it too.
fn no_ground(i: &AItem, jb: &ItemBrief, reply: &str) -> Option<String> {
    if i.kind != "would_hold" && i.kind != "held" {
        return None;
    }
    if !only_like(i, jb.recommend_basis.as_deref()) {
        return None;
    }
    let of = guess::Asked {
        asked: &all_asked(i, None),
        reply,
        around: &around(i, jb),
        direction: about_direction(i),
        for_good: jb.irreversible,
    };
    needs_a_rule(&of, false).then(|| {
        let for_good = || jb.irreversible.then(|| "this can't be undone.".into());
        let why = why_barred(i, jb, reply).or_else(for_good);
        why.unwrap_or_else(|| judges_why(jb))
    })
}

/// What is said around a question, for a bare yes to it: as much as the server reads.
fn around<'a>(i: &'a AItem, jb: &'a ItemBrief) -> Vec<&'a str> {
    let said = [
        jb.summary.as_deref(),
        jb.needs.as_deref(),
        jb.recommend_why.as_deref(),
        Some(i.reason.as_str()),
    ];
    let facts = jb.facts.iter().map(|f| f.text.as_str());
    let answers = i.suggested_answers.iter().map(String::as_str);
    said.into_iter()
        .flatten()
        .chain(facts)
        .chain(answers)
        .collect()
}

fn about_direction(i: &AItem) -> bool {
    i.reason.trim().starts_with("hard limit: direction")
}

/// The questions of `jb` as the view shows them: whole ones only, with no guess where none may
/// be.
fn parts_of(i: &AItem, jb: &ItemBrief) -> Vec<BriefPart> {
    let always = i.stall == "permission" || (i.always_ask && !about_direction(i));
    let parts: Vec<BriefPart> = jb
        .parts
        .iter()
        .take(4)
        .filter_map(|p| {
            let options: Vec<String> = p
                .options
                .iter()
                .map(|o| guess::plain(&one_line(o)))
                .collect();
            let mut p = BriefPart {
                label: clean(Some(&p.label), 40).unwrap_or_default(),
                ask: clean(Some(&p.ask), 200)?,
                pick: p.pick.filter(|n| *n < options.len()),
                basis: p.basis.clone(),
                sign_off: p.sign_off,
                left_out: p.left_out,
                options,
            };
            let habit = only_like(i, p.basis.as_deref());
            if p.guessed() || (habit && p.pick.is_some()) {
                let reply = p.pick.map_or("", |n| p.options[n].as_str());
                let mut around = around(i, jb);
                around.extend(p.options.iter().map(String::as_str));
                let asked = [p.ask.as_str(), p.label.as_str()];
                let asked = guess::Asked {
                    asked: &asked,
                    reply,
                    around: &around,
                    direction: about_direction(i),
                    for_good: jb.irreversible,
                };
                let no = if habit {
                    needs_a_rule(&asked, p.sign_off == Some(true))
                } else {
                    always
                        || barred(&asked).is_some()
                        || !p.guessable(jb.look_first.is_some(), reply)
                };
                if no {
                    p.pick = None;
                }
            }
            (p.options.len() > 1).then_some(p)
        })
        .collect();
    if parts.len() == jb.parts.len() && parts.len() > 1 {
        parts
    } else {
        Vec::new()
    }
}

/// How many times the owner must have done the same for it to be the recommendation.
const HABIT_AT: u32 = 3;

/// Lay the owner's habit `h` over the rule of thumb: the reply they gave the last like items,
/// or taking it off the list as they did, in place of what the rule would do. Never for a
/// permission prompt, an item they always decide or checks that failed; for a question only a
/// reply that is one of its answers now. A reply for an act that can't be taken back
/// ([`crate::fleet::guess::CANT_UNDO`]) is no lean, only a fact on the no-lean line ("You merged the last 4 like this
/// (1).").
fn from_habit(b: &mut Brief, i: &AItem, f: &BriefIn, h: &Habit) {
    if i.stall == "permission" || i.always_ask {
        return;
    }
    if matches!(&b.rec, Rec::Say(s) if s == FIX_CHECKS) {
        return;
    }
    let reply = h
        .top_reply
        .as_deref()
        .map(one_line)
        .filter(|r| !r.is_empty() && h.top_count >= HABIT_AT);
    let asks = !matches!(
        i.stall.as_str(),
        "loose_ends" | "waiting" | "offer" | "silent_end"
    );
    // In the answer's own words where it is one of them (its number then picks it too).
    let reply = reply.and_then(|r| {
        let n = f
            .picks
            .iter()
            .position(|p| super::answer_key(p) == super::answer_key(&r));
        match n {
            Some(n) => Some((one_line(&f.picks[n]), Some(n + 1))),
            None if asks => None,
            None => Some((r, None)),
        }
    });
    let question = question_text(i, f.peek);
    let like = like_phrase(i);
    match reply {
        Some((r, n)) => {
            if let Some(word) = cant_undo(question.as_deref(), &r) {
                // Not a lean: what they did, as a fact beside "No suggestion".
                if let Rec::NoLean(text) = &mut b.rec {
                    let count = if h.top_count == h.of {
                        format!("the last {}", h.of)
                    } else {
                        format!("{} of the last {}", h.top_count, h.of)
                    };
                    let did = if first_in(&r, word) {
                        format!("You {}", act(word).past)
                    } else {
                        format!("You said \"{r}\" to")
                    };
                    let number = n.map(|n| format!(" ({n})")).unwrap_or_default();
                    text.push_str(&format!(" {did} {count} like this{number}."));
                }
                return;
            }
            b.rec = Rec::Say(r);
            b.why = Some(format!(
                "you said this {} {like}.",
                times(h.top_count, h.of)
            ));
        }
        None if h.dismissed >= HABIT_AT => {
            b.rec = Rec::TakeOff;
            b.why = Some(if h.dismissed == h.of {
                format!("you took the last {} like this off the list.", h.of)
            } else {
                format!(
                    "you took {} of the last {} like this off the list.",
                    h.dismissed, h.of
                )
            });
        }
        None => return,
    }
    b.rule = false;
    b.why_is_reason = false;
    b.basis = Some("habit".into());
}

/// Whether `word` (one that can't be taken back) is in `text`.
fn first_in(text: &str, word: &'static str) -> bool {
    crate::fleet::server::assistant::act::first_word(text, &[word]).is_some()
}

/// "the last 3 times", "3 of the last 5 times".
fn times(n: u32, of: u32) -> String {
    if n == of {
        format!("the last {n} times")
    } else {
        format!("{n} of the last {of} times")
    }
}

/// The like items, in words true of each of them (they share the project and the kind of
/// stall, nothing more): "a pooltime session left something open".
fn like_phrase(i: &AItem) -> String {
    let p = if i.project.is_empty() {
        "the"
    } else {
        i.project.as_str()
    };
    match i.stall.as_str() {
        "loose_ends" => format!("a {p} session left something open"),
        "waiting" => format!("a {p} session was waiting"),
        "offer" => format!("a {p} session offered more"),
        "silent_end" => format!("a {p} session stopped partway"),
        "buried_ask" => format!("a {p} session asked and kept working"),
        _ => format!("a {p} session asked you something"),
    }
}

/// One line of the judge's text, as the view shows it: no control characters, at most `max`
/// characters (the server cuts too; the view doesn't count on it).
fn clean(s: Option<&str>, max: usize) -> Option<String> {
    let s = s?;
    let s = once("clean", &[s], || {
        let s: String = one_line(s).chars().filter(|c| !c.is_control()).collect();
        guess::plain(&s)
    });
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if s.chars().count() <= max {
        return Some(s.to_owned());
    }
    Some(super::home::clip(s, max))
}

/// Lay the judge's brief `jb` over `b`: what it wrote replaces the rule of thumb, field by
/// field. A permission prompt is still opened, never answered with a reply, whatever it says.
fn from_judge(b: &mut Brief, i: &AItem, jb: &ItemBrief) {
    if let Some(s) = clean(jb.summary.as_deref(), 300) {
        b.going_on = s;
    }
    b.facts = jb
        .facts
        .iter()
        .filter_map(|f| {
            Some(BriefFact {
                state: f.state,
                text: clean(Some(&f.text), ItemBrief::FACT_MAX)?,
            })
        })
        .take(ItemBrief::FACTS)
        .collect();
    if !b.facts.is_empty() {
        let texts: Vec<&str> = b.facts.iter().map(|f| f.text.as_str()).collect();
        b.going_on = format!("{}.", texts.join(". "));
    }
    if let Some(n) = clean(jb.needs.as_deref(), 160) {
        // Something is asked only where it isn't left as it is.
        b.needs_amber = !jb.leaves() && !n.starts_with("Nothing");
        b.needs = n;
    }
    b.topic = clean(jb.topic.as_deref(), ItemBrief::TOPIC_MAX)
        .map(|t| t.trim_end_matches('.').to_owned());
    b.look_first = clean(jb.look_first.as_deref(), 40);
    let why = clean(jb.recommend_why.as_deref(), 160).map(|w| after_colon(&w));
    let would = i.kind == "would_reply";
    let permission = i.stall == "permission";
    if !would && !permission {
        b.parts = parts_of(i, jb);
    }
    if !b.parts.is_empty() {
        // One whole reply of the judge's own stands over questions it picked nothing for.
        let whole = b.picks_of().0 == 0 && !b.rule && matches!(b.rec, Rec::Say(_));
        if whole {
            b.parts.clear();
            if !matches!(
                jb.recommend_action.as_deref(),
                Some("reply" | ItemBrief::GUESS)
            ) {
                return;
            }
        } else {
            b.rec = Rec::Parts;
            b.guess = false;
            let picks = jb.parts.iter().filter(|p| p.pick.is_some()).count();
            b.why = why.map(|w| {
                if picks > b.picks_of().0 {
                    why_kept(&b.parts, &w)
                } else {
                    w
                }
            });
            b.why_is_reason = false;
            b.rule = false;
            b.rule_say = None;
            return;
        }
    }
    // A would-reply recommends the reply it would have sent, word for word: that is the one
    // that passed the screen, and agreeing to it counts as right.
    let reply = if would {
        clean(i.reply.as_deref(), usize::MAX)
    } else {
        // Never cut: what is shown is what is sent.
        clean(jb.recommend_reply.as_deref(), usize::MAX)
    };
    let guess = !would && jb.is_guess();
    // What to look at has its own label, and says why there is no suggestion.
    let look = |l: &str| {
        Some(Rec::NoLean(format!(
            "{l} · no suggestion until you've seen it"
        )))
    };
    let no_lean = |w: Option<String>| {
        Some(Rec::NoLean(w.map_or_else(
            || "No suggestion.".to_owned(),
            |w| format!("No suggestion: {}", lower_first(&w)),
        )))
    };
    let rec = match jb.recommend_action.as_deref() {
        _ if permission => Some(Rec::Open),
        _ if guess => match reply {
            Some(r) => match no_guess(i, jb, &r) {
                Some(_) if b.look_first.is_some() => look(b.look_first.as_deref().unwrap_or("")),
                Some(why) => no_lean(Some(why)),
                None => {
                    b.guess = true;
                    Some(Rec::Say(r))
                }
            },
            None => None,
        },
        Some("reply" | ItemBrief::GUESS) => match reply {
            Some(r) if !would => match no_ground(i, jb, &r) {
                Some(why) => no_lean(Some(why)),
                None => Some(Rec::Say(r)),
            },
            r => r.map(Rec::Say),
        },
        Some("dismiss") => Some(Rec::TakeOff),
        Some("open") => Some(Rec::Open),
        Some("wait") => Some(Rec::Leave("Leave it: it clears by itself.")),
        Some("none") => match &b.look_first {
            Some(l) => look(l),
            None => no_lean(why.clone()),
        },
        _ => None,
    };
    let Some(rec) = rec else {
        return;
    };
    let no_lean = matches!(rec, Rec::NoLean(_));
    if !guess {
        b.guess = false;
    }
    b.rec = rec;
    b.why = if no_lean { None } else { why };
    b.why_is_reason = false;
    b.rule = false;
    b.basis = jb.recommend_basis.clone();
}

/// `s` to follow "Why: " or another lead-in: lower-cased, unless it opens on a name ("CI",
/// "PR #412").
pub(super) fn after_colon(s: &str) -> String {
    let mut c = s.chars();
    match (c.next(), c.next()) {
        (Some(_), Some(second)) if second.is_lowercase() => lower_first(s),
        _ => s.to_owned(),
    }
}

/// `s` with its first letter lower-cased, to follow "No suggestion: ".
fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_lowercase().chain(c).collect(),
        None => String::new(),
    }
}

/// The Notes line on what the judge's recommendation rests on and how sure it was. None for a
/// guess: the judge was sure about leaving the item to the owner, not about its guess.
pub(super) fn rests_on(b: &Brief, confidence: Option<&str>) -> Option<String> {
    if b.guesses() {
        return None;
    }
    let on = match b.basis.as_deref()? {
        "rule" => "a standing rule of yours",
        "habit" => "your past answers",
        "precedent" => "what I found in memory, the repo or the transcript",
        _ => return None,
    };
    // Only with how sure it was: alone it repeats the why-line.
    match confidence {
        Some(c @ ("high" | "medium" | "low")) => Some(format!("{c}. It rests on {on}.")),
        _ => None,
    }
}

/// Why, for the line under the answers, and (for a rule of thumb) that it is one. None for no
/// suggestion. That it is a guess has its own place.
pub(super) fn why_line(b: &Brief, level_now: Level) -> Option<String> {
    if matches!(b.rec, Rec::NoLean(_)) {
        return None;
    }
    if matches!(b.rec, Rec::Parts) && b.picks_of().0 == 0 {
        return None;
    }
    let mut out: Vec<String> = Vec::new();
    if let Some(w) = &b.why {
        let w = w.trim_start();
        let bare = ["a guess: ", "guess: "].iter().find_map(|g| {
            let lead = w.get(..g.len())?;
            lead.eq_ignore_ascii_case(g).then(|| &w[g.len()..])
        });
        out.push(super::capitalized(&sentence(bare.unwrap_or(w))));
    }
    // Opening the session and keeping a sent reply are no guess: no tail for them.
    if b.rule && !matches!(b.rec, Rec::Open | Rec::Keep) {
        out.push(
            if level_now == Level::Watch {
                "A rule of thumb: at watch I haven't read it."
            } else {
                "A rule of thumb."
            }
            .to_owned(),
        );
    }
    (!out.is_empty()).then(|| out.join(" "))
}

/// What the why of a guess starts with when its session has answered what it was asked since.
const BEFORE: &str = "Before it answered: ";

/// Whether its guess was made before its session answered.
fn from_before(b: &Brief) -> bool {
    let guess = b.guess || b.parts.iter().any(BriefPart::guessed);
    guess && b.why.is_some() && b.owed.as_ref().is_some_and(|o| o.stage == Stage::Answered)
}

/// [`why_line`] as it is shown.
pub(super) fn why_shown(b: &Brief, level_now: Level) -> Option<String> {
    let why = why_line(b, level_now)?;
    Some(if from_before(b) {
        format!("{BEFORE}{why}")
    } else {
        why
    })
}

/// [`why_line`] of several questions, where each says why: what it says of each, without its label,
/// and what is about them all under the last with a suggestion. A why is why it was picked: none for
/// a question without.
pub(super) fn why_of_parts(b: &Brief) -> Vec<String> {
    let mut of = vec![String::new(); b.parts.len()];
    let mut rest = String::new();
    // The level is only said of a rule of thumb, which has no questions.
    let Some(why) = why_line(b, Level::Shadow) else {
        return of;
    };
    let mut on: Option<usize> = None;
    for s in sentences(&why) {
        let named = b.parts.iter().enumerate().find_map(|(n, p)| {
            let lead = format!("{}:", p.label);
            let head = s.get(..lead.len()).filter(|_| lead.len() > 1)?;
            head.eq_ignore_ascii_case(&lead)
                .then(|| (n, s[lead.len()..].trim_start()))
        });
        let (to, text) = match named {
            Some((n, text)) => {
                on = Some(n);
                (&mut of[n], super::capitalized(text))
            }
            None => (on.map_or(&mut rest, |n| &mut of[n]), s),
        };
        if !to.is_empty() {
            to.push(' ');
        }
        to.push_str(&text);
    }
    if let Some(last) = b.parts.iter().rposition(|p| p.pick.is_some()) {
        of[last] = format!("{} {rest}", of[last]).trim().to_owned();
    }
    for (why, p) in of.iter_mut().zip(&b.parts) {
        if p.pick.is_none() {
            why.clear();
        }
    }
    if let Some(first) = of.iter_mut().find(|w| !w.is_empty() && from_before(b)) {
        first.insert_str(0, BEFORE);
    }
    of
}

/// What the judge would have said, for an item it read (filed at shadow or above): its reply.
/// Never for a permission prompt or an always-ask item (nothing backs a one-key reply there),
/// and only for what it would have done (a held item's reply isn't one).
fn judged(i: &AItem) -> Option<(Rec, Option<String>)> {
    if !matches!(i.kind.as_str(), "would_reply" | "would_hold")
        || i.stall == "permission"
        || i.always_ask
        || !i.level.judges()
    {
        return None;
    }
    let reply = i.reply.as_deref().map(one_line).filter(|r| !r.is_empty())?;
    let reason = one_line(&i.reason);
    let why = (!reason.is_empty() && reason != "listed for you").then(|| {
        if i.kind == "would_reply" {
            reason.clone()
        } else {
            plain_reason(&reason, i.level).0
        }
    });
    Some((Rec::Say(reply), why))
}

struct Rule {
    needs: String,
    amber: bool,
    rec: Rec,
    why: Option<String>,
}

fn rule(needs: impl Into<String>, amber: bool, rec: Rec, why: Option<String>) -> Rule {
    Rule {
        needs: needs.into(),
        amber,
        rec,
        why,
    }
}

/// The question the item carries, as the session asked it: its open prompt's (one question),
/// else the server's one-line form without what the server adds.
pub(super) fn question_text(i: &AItem, peek: Option<&Peek>) -> Option<String> {
    let qs = asked(peek);
    if let [q] = qs {
        if !q.question.trim().is_empty() {
            return Some(plain(&one_line(&q.question)));
        }
    }
    let labels: Vec<&str> = match qs {
        [q] => q.options.iter().map(|o| o.label.as_str()).collect(),
        _ => i.suggested_answers.iter().map(String::as_str).collect(),
    };
    i.question
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(|q| plain(&strip_question(q, &labels)))
}

/// The rule of thumb, by the kind of stall and what is open (design table 3.2), with no lean
/// where what was asked or the reply names an act that can't be taken back ([`crate::fleet::guess::CANT_UNDO`]). Only
/// those two: never the rest of what the session said.
fn rule_of_thumb(i: &AItem, f: &BriefIn) -> Rule {
    let mut r = rule_by_stall(i, f);
    if let Rec::Say(reply) = &r.rec {
        let question = question_text(i, f.peek);
        if let Some(word) = cant_undo(question.as_deref(), reply) {
            r.rec = Rec::NoLean(format!(
                "No suggestion: {} is yours to decide.",
                act(word).noun
            ));
            r.why = None;
        }
    }
    r
}

fn rule_by_stall(i: &AItem, f: &BriefIn) -> Rule {
    let question = question_text(i, f.peek);
    if SENT_KINDS.contains(&i.kind.as_str()) {
        return if sent_and_open(i) {
            rule("Nothing. Check what I said.", false, Rec::Keep, None)
        } else if i.resolution.as_deref() == Some("undone") {
            rule(
                "Nothing: you undid it.",
                false,
                Rec::NoLean("Nothing left to do here.".into()),
                None,
            )
        } else {
            rule(
                "Nothing.",
                false,
                Rec::NoLean("Nothing left to do here.".into()),
                None,
            )
        };
    }
    let always = || Rec::NoLean("No suggestion: this one is always yours.".into());
    match i.stall.as_str() {
        "permission" => {
            let what = permission_what(question.as_deref(), f.peek);
            let needs = match what {
                Some(w) => format!("Allow or deny: {w}"),
                None => "Allow or deny what it wants to run.".to_owned(),
            };
            rule(
                needs,
                true,
                Rec::Open,
                Some(
                    "I never answer these for you, and a typed line may not reach the prompt."
                        .into(),
                ),
            )
        }
        "offer" => {
            let needs = match question.as_deref().map(offer_text) {
                Some(q) => format!("Yes or no: {q}"),
                None => "Yes or no: it offered to do more.".to_owned(),
            };
            if i.always_ask {
                return rule(needs, true, always(), None);
            }
            rule(
                needs,
                true,
                Rec::Say("Yes, go ahead".into()),
                Some("it offered the next step itself.".into()),
            )
        }
        "waiting" => waiting(i, f),
        "silent_end" => {
            let failed = f.peek.and_then(|p| {
                p.tools
                    .iter()
                    .rev()
                    .find(|t| t.status == ToolStatus::Error)
                    .map(|t| {
                        let s = one_line(&t.summary);
                        if s.is_empty() {
                            t.name.clone()
                        } else {
                            format!("{} · {s}", t.name)
                        }
                    })
            });
            let needs = match failed {
                Some(t) => format!("It stopped after a step failed: {t}"),
                None => "It stopped after a step failed.".to_owned(),
            };
            if i.always_ask {
                return rule(needs, true, always(), None);
            }
            rule(
                needs,
                true,
                Rec::Say("Carry on".into()),
                Some("it stopped partway, with its work left.".into()),
            )
        }
        "loose_ends" if !has_question(i) && question.is_none() => loose_ends(i, f),
        stall => {
            let needs = question.clone().unwrap_or_else(|| {
                if i.text_stored {
                    stall_label(stall).to_owned()
                } else {
                    NOT_KEPT.to_owned()
                }
            });
            if i.always_ask {
                return rule(needs, true, always(), None);
            }
            if stall == "buried_ask" {
                return rule(
                    needs,
                    true,
                    Rec::NoLean("No suggestion: it kept working without your answer.".into()),
                    None,
                );
            }
            // The session's own pick, then Claude Code's suggested reply.
            if let [q] = asked(f.peek) {
                if !q.multi_select {
                    if let Some(o) = q.options.iter().find(|o| o.recommended()) {
                        let label = one_line(&o.label.replace("(Recommended)", ""));
                        return rule(
                            needs,
                            true,
                            Rec::Say(label),
                            Some("the session's own pick.".into()),
                        );
                    }
                }
            }
            if let Some(s) = f
                .peek
                .and_then(|p| p.suggested_reply.as_deref())
                .map(one_line)
                .filter(|s| !s.is_empty())
            {
                return rule(
                    needs,
                    true,
                    Rec::Say(s),
                    Some("Claude Code's own suggestion.".into()),
                );
            }
            rule(
                needs,
                true,
                Rec::NoLean("No suggestion: this one is yours to pick.".into()),
                None,
            )
        }
    }
}

/// A loose end that asks nothing: by what its session has open now.
fn loose_ends(i: &AItem, f: &BriefIn) -> Rule {
    let Some(o) = f.open else {
        return rule(
            "Nothing I can see: the session isn't in the fleet now.",
            false,
            Rec::NoLean("No suggestion: I can't see the session.".into()),
            None,
        );
    };
    let age = f.now_ms.saturating_sub(i.created_at);
    let ready: Vec<_> = o.prs.iter().filter(|p| !is_draft(p)).collect();
    if let Some(p) = ready.iter().find(|p| p.checks_failed > 0) {
        return rule(
            format!(
                "I found no question. #{} has {}.",
                p.number,
                plural(p.checks_failed, "failed check", "failed checks")
            ),
            true,
            Rec::Say(FIX_CHECKS.into()),
            Some(format!(
                "{} on #{} failed.",
                plural(p.checks_failed, "check", "checks"),
                p.number
            )),
        );
    }
    if let Some(r) = o.running.as_deref().filter(|_| age < LEFT_RUNNING_MS) {
        return rule(
            "Nothing. It carries on when the work reports back.",
            false,
            Rec::Leave("Leave it."),
            Some(format!(
                "it stopped {} ago and {}.",
                crate::fleet::view::model::age(f.now_ms, Some(i.created_at)),
                still_working(r)
            )),
        );
    }
    if let Some(p) = ready.iter().find(|p| p.checks_pending > 0) {
        return rule(
            format!(
                "I found no question. #{} has checks still running.",
                p.number
            ),
            false,
            Rec::Leave("Leave it until they end."),
            None,
        );
    }
    match ready.as_slice() {
        [] => {}
        [p] => {
            return rule(
                format!(
                    "I found no question. #{} is ready and not merged.",
                    p.number
                ),
                false,
                // A merge is never a rule of thumb: only the owner's habit or the judge.
                Rec::NoLean("No suggestion: merging is yours to decide.".into()),
                None,
            );
        }
        _ => {
            return rule(
                "I found no question. Its pull requests are ready and not merged.",
                false,
                Rec::NoLean("No suggestion: merging is yours to decide.".into()),
                None,
            )
        }
    }
    if let Some(r) = &o.running {
        return rule(
            "Nothing. I found no question.",
            false,
            Rec::Say(STOP_LEFT_RUNNING.into()),
            Some(format!("it reads as finished, so {}.", left_over(r))),
        );
    }
    if !o.prs.is_empty() {
        return rule(
            "Nothing. It is still a draft.",
            false,
            Rec::Leave("Leave it."),
            None,
        );
    }
    rule(
        "Nothing. Nothing is open now.",
        false,
        Rec::Leave("Leave it: it leaves the list by itself."),
        None,
    )
}

/// A waiting session: by what it waits on and how its PR's checks stand.
fn waiting(i: &AItem, f: &BriefIn) -> Rule {
    let ci = matches!(f.waits_on, Some("CI" | "the checks"));
    let pr = f.open.and_then(|o| {
        o.prs
            .iter()
            .find(|p| !is_draft(p))
            .or_else(|| o.prs.first())
    });
    if i.always_ask {
        return rule(
            "A nudge, when what it waits on is done.",
            true,
            Rec::NoLean("No suggestion: this one is always yours.".into()),
            None,
        );
    }
    match (ci, pr) {
        (true, Some(p)) if p.checks_failed > 0 => rule(
            "The checks failed and it doesn't know.",
            true,
            Rec::Say(FIX_CHECKS.into()),
            Some(format!(
                "{} on #{} failed.",
                plural(p.checks_failed, "check", "checks"),
                p.number
            )),
        ),
        (true, Some(p)) if p.checks_pending > 0 => rule(
            format!(
                "Nothing yet: {} still running.",
                plural(p.checks_pending, "check is", "checks are")
            ),
            false,
            Rec::Leave("Leave it until they end."),
            None,
        ),
        (true, Some(p)) if p.checks_passed > 0 => rule(
            "A nudge: the checks passed and it doesn't know.",
            true,
            Rec::Say("CI is done, carry on".into()),
            Some(if p.checks_passed == 1 {
                format!("the check on #{} passed.", p.number)
            } else {
                format!("all {} checks on #{} passed.", p.checks_passed, p.number)
            }),
        ),
        _ => rule(
            "A nudge, when what it waits on is done.",
            true,
            Rec::NoLean("No suggestion: tell it to carry on once that is done.".into()),
            None,
        ),
    }
}

/// "the monitor looks left over", "the background shells look left over".
fn left_over(running: &str) -> String {
    of_running(running, "the", "looks left over", "look left over")
}

/// "its monitor is still working", "its shells are still working".
fn still_working(running: &str) -> String {
    of_running(running, "its", "is still working", "are still working")
}

/// `running` ("2 background shells") as "`the` shells `many`", or with `one` for one.
fn of_running(running: &str, the: &str, one: &str, many: &str) -> String {
    let mut words = running.split_whitespace();
    let count = words.next().and_then(|n| n.parse::<u32>().ok());
    // "2 background shells" reads as "the shells".
    let rest: Vec<&str> = words.filter(|w| *w != "background").collect();
    match count {
        Some(1) if !rest.is_empty() => format!("{the} {} {one}", rest.join(" ")),
        Some(_) if !rest.is_empty() => format!("{the} {} {many}", rest.join(" ")),
        _ => format!("{the} {running} {one}"),
    }
}

/// What a permission prompt asks to run: its question without Claude Code's lead-in, else the
/// running tool the peek shows.
fn permission_what(question: Option<&str>, peek: Option<&Peek>) -> Option<String> {
    let from_question = question.map(|q| {
        let q = q.trim();
        [
            "Claude wants to run: ",
            "Claude wants to run ",
            "wants to run: ",
        ]
        .iter()
        .find_map(|p| q.strip_prefix(p))
        .unwrap_or(q)
        .trim()
        .to_owned()
    });
    from_question.filter(|q| !q.is_empty()).or_else(|| {
        peek.and_then(|p| {
            p.tools
                .iter()
                .rev()
                .find(|t| t.status == ToolStatus::Running)
                .map(|t| {
                    let s = one_line(&t.summary);
                    if s.is_empty() {
                        t.name.clone()
                    } else {
                        s
                    }
                })
        })
    })
}

/// An offer as a yes-or-no: without its "Want me to" ("also check the docs site?").
fn offer_text(q: &str) -> String {
    let q = q.trim();
    for lead in [
        "Do you want me to ",
        "Want me to ",
        "Should I ",
        "Shall I ",
        "Would you like me to ",
    ] {
        if let Some(rest) = q.strip_prefix(lead) {
            return rest.to_owned();
        }
    }
    q.to_owned()
}

/// What is going on: a waiting session's own sentence; else the first sentence of the session's
/// message, with its closing one when it has several paragraphs; else Claude Code's summary;
/// else a fixed sentence for the kind.
fn going_on(i: &AItem, f: &BriefIn) -> String {
    if i.stall == "waiting" && !SENT_KINDS.contains(&i.kind.as_str()) {
        if let Some((q, _)) = f.waits {
            let q = one_line(q);
            let q = q.trim_end_matches('.');
            return format!("It said \"{q}\". It has no watch running, so nothing will tell it.");
        }
        if let Some(on) = f.waits_on {
            return format!(
                "It said it is waiting on {on}. It has no watch running, so nothing will tell it."
            );
        }
    }
    if let Some(s) = f.said.and_then(summary_of) {
        return s;
    }
    if let Some(d) = f.detail.map(one_line).filter(|d| !d.is_empty()) {
        return sentence(&d);
    }
    fixed(i)
}

/// The kind's own sentence, when there is nothing of the session's to go by: only where neither the
/// title nor what it needs says as much. Else nothing.
fn fixed(i: &AItem) -> String {
    if SENT_KINDS.contains(&i.kind.as_str()) {
        return String::new();
    }
    match i.stall.as_str() {
        "buried_ask" => "It asked you something, then kept working.",
        "waiting" => "It said it is waiting. It has no watch running, so nothing will tell it.",
        _ => "",
    }
    .into()
}

/// The first sentence of `text`, and the first of its last paragraph when it has several and
/// that one is short: "<first> … <last>". Markdown marks (headings, bold, list marks, code
/// fences) are dropped; links stay, for the card to show as links.
pub(super) fn summary_of(text: &str) -> Option<String> {
    let ps = paragraphs(text);
    let first = first_sentence(ps.first()?).trim().to_owned();
    if first.is_empty() {
        return None;
    }
    if ps.len() > 1 {
        let last = first_sentence(ps.last()?).trim();
        if !last.is_empty() && last != first && super::rich::plain_text(last).chars().count() < 100
        {
            return Some(format!("{first} … {last}"));
        }
    }
    Some(first)
}

/// `text`'s paragraphs (a blank line ends one), each on one line, without markdown marks.
fn paragraphs(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut fence = false;
    for raw in text.lines() {
        let t = raw.trim();
        if t.starts_with("```") {
            fence = !fence;
            continue;
        }
        if fence {
            continue;
        }
        if t.is_empty() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        let t = t.trim_start_matches('#').trim().replace("**", "");
        let t = &t[crate::fleet::asking::list_mark(&t)..];
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(t.trim());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// `text` a sentence each, without their full stops being touched.
pub(super) fn sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        let one = first_sentence(rest);
        out.push(one.trim().to_owned());
        rest = rest[one.len()..].trim_start();
    }
    out
}

/// What goes before a blocked fact.
pub(super) const BLOCKED: &str = "Blocked";

/// The sentences of an older brief that show at most.
const TOLD: usize = 3;

/// What is going on, a line each, with what goes before it: the facts by their state; else the
/// sentences of an older brief, all under one label, the last with `…` where some are left out.
pub(super) fn told(b: &Brief) -> Vec<(&'static str, String)> {
    if !b.facts.is_empty() {
        // What holds it up first: the last ones go where there is no room.
        let of = |s, l: &'static str| {
            let these = b.facts.iter().filter(move |f| f.state == s);
            these.map(move |f| (l, f.text.clone()))
        };
        return of(FactState::Blocked, BLOCKED)
            .chain(of(FactState::Open, "Now"))
            .chain(of(FactState::Done, "Done"))
            .collect();
    }
    let all: Vec<String> = sentences(&b.going_on)
        .iter()
        // "First … last": the message between them is left out.
        .map(|s| s.trim_start_matches(['…', ' ']))
        .map(|s| s.trim_end_matches(['.', ' ']).to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    let more = all.len() > TOLD;
    all.into_iter()
        .take(TOLD)
        .enumerate()
        .map(|(n, s)| {
            let cut = more && n + 1 == TOLD && !s.ends_with('…');
            ("Going on", if cut { format!("{s}…") } else { s })
        })
        .collect()
}

/// The first sentence of `p`: up to a `.`, `!` or `?` before a space or the end, outside any
/// brackets, and not one that closes an abbreviation ("e.g.").
fn first_sentence(p: &str) -> &str {
    let mut depth = 0usize;
    for (k, c) in p.char_indices() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            '.' | '!' | '?' if depth == 0 => {
                let end = k + c.len_utf8();
                if !p[end..].chars().next().is_none_or(char::is_whitespace) {
                    continue;
                }
                let word = p[..k].rsplit(char::is_whitespace).next().unwrap_or("");
                let short = word.contains('.') && !word.contains(|c: char| c.is_ascii_digit());
                if c == '.' && short {
                    continue;
                }
                return &p[..end];
            }
            _ => {}
        }
    }
    p
}

/// The kind of stall in a word or two, for the card's header.
pub(super) fn kind_word(i: &AItem, open: Option<&Open>) -> &'static str {
    if SENT_KINDS.contains(&i.kind.as_str()) {
        return "answered";
    }
    match i.stall.as_str() {
        "permission" => "wants your OK",
        "offer" => "offer",
        "waiting" => "waiting",
        "silent_end" => "stopped partway",
        "buried_ask" => "asked earlier",
        "loose_ends" if has_question(i) => "question",
        "loose_ends" => match open {
            Some(o) if o.prs.is_empty() && o.running.is_some() => "still running",
            _ => "left open",
        },
        _ => "question",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_is_the_first_sentence_and_a_short_closing_one() {
        let text = "The overlap is a real bug, filed as ABC-1 (Backlog). More detail here.\n\n\
                    - What happens: two lines overlap, e.g. on 400 wide.\n\n\
                    Screenshots:\n- [a.png](file:///tmp/a.png)\n\n\
                    That closes the last follow-up.";
        assert_eq!(
            summary_of(text).unwrap(),
            "The overlap is a real bug, filed as ABC-1 (Backlog). … That closes the last follow-up."
        );
        assert_eq!(
            summary_of("**Done.** e.g. this stays. Next").unwrap(),
            "Done."
        );
        assert_eq!(
            summary_of("Use e.g. the cache. Then go.").unwrap(),
            "Use e.g. the cache."
        );
    }

    #[test]
    fn left_over_names_the_running_work() {
        assert_eq!(left_over("1 monitor"), "the monitor looks left over");
        assert_eq!(
            left_over("2 background shells"),
            "the shells look left over"
        );
        assert_eq!(
            left_over("background work"),
            "the background work looks left over"
        );
    }

    #[test]
    fn an_offer_reads_as_yes_or_no() {
        assert_eq!(
            offer_text("Want me to also check the docs site?"),
            "also check the docs site?"
        );
    }
}
