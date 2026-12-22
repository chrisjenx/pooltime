//! What an Assistant card leads with: what is going on, what it needs of the owner, and what
//! the assistant would say or do in their place, with why. The judge's own reading at shadow and
//! above; else a rule of thumb from the item, what its session has open and what it said, which
//! costs nothing and works for every item.

use pooltime_plugin::{Peek, ToolStatus};

use super::{
    asked, has_question, is_draft, one_line, plain_reason, plural, sent_and_open, sentence,
    stall_label, strip_question, AItem, Habit, Open, NOT_KEPT, SENT_KINDS,
};
use crate::config::Level;
use crate::fleet::guess::{self, act, cant_undo};
use crate::fleet::proto::{BriefPart, ItemBrief};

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
}

impl Rec {
    /// The words after "I'd do" (none for a reply).
    pub(super) fn words(&self) -> Option<String> {
        Some(match self {
            Rec::Say(_) | Rec::Parts => return None,
            Rec::TakeOff => "Take it off the list.".to_owned(),
            Rec::Open => "Open the session and answer there.".to_owned(),
            Rec::Leave(w) => (*w).to_owned(),
            Rec::Keep => "Keep it.".to_owned(),
            Rec::NoLean(w) => w.clone(),
        })
    }

    /// Whether `tab` acts on it (on one of several questions: [`Brief::acts`]).
    fn acts(&self) -> bool {
        !matches!(self, Rec::NoLean(_) | Rec::Parts)
    }
}

/// The card's brief.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Brief {
    /// What is going on, in a sentence or two.
    pub going_on: String,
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
    /// The owner always decides this one: a reply is sent only after a second question.
    pub always_ask: bool,
    /// What sending the recommended reply would do, when `enter` after `tab` must ask first
    /// (`deletes data`, `sends a message`): an item the owner always decides, or a reply or
    /// question the keyword screen hits.
    pub confirm: Option<String>,
    /// The reply is only a guess: it rests on no rule or past answer. Shown as `My guess`
    /// wherever it shows.
    pub guess: bool,
    /// What is being decided, in a few words.
    pub topic: Option<String>,
    /// The separate things it asks (none, or two and more).
    pub parts: Vec<BriefPart>,
    /// What to look at before answering.
    pub look_first: Option<String>,
}

impl Brief {
    /// Whether `tab` acts here: on question `at`, where it asks several.
    pub(super) fn acts(&self, at: usize) -> bool {
        match self.rec {
            Rec::Parts => self.parts.get(at).is_some_and(|p| p.pick.is_some()),
            _ => self.rec.acts(),
        }
    }

    /// The questions with a pick, and how many of them are guesses.
    pub(super) fn picks_of(&self) -> (usize, usize) {
        let some = self.parts.iter().filter(|p| p.pick.is_some()).count();
        (some, self.parts.iter().filter(|p| p.guessed()).count())
    }

    /// Whether there is an answer ready on the owner's own ground: the reply, or one to every
    /// question.
    pub(super) fn ready(&self) -> bool {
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

/// The reply to several questions, from the option picked for each (`None`: not yet):
/// "Colour: green. Size: not yet."
pub(super) fn built(parts: &[BriefPart], picks: &[Option<usize>]) -> String {
    parts
        .iter()
        .zip(BriefPart::labels(parts))
        .zip(picks)
        .filter_map(|((p, label), n)| {
            let option = p.options.get((*n)?)?;
            let end = if option.ends_with(['.', '!', '?', '…']) {
                ""
            } else {
                "."
            };
            Some(format!("{label}: {}{end}", after_colon(option)))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// How many of `picks` are what the assistant guessed.
pub(super) fn guessed_in(parts: &[BriefPart], picks: &[Option<usize>]) -> usize {
    parts
        .iter()
        .zip(picks)
        .filter(|(p, n)| n.is_some() && **n == p.pick && p.guessed())
        .count()
}

/// What sending the reply built from `picks` would do, when it must be asked first: screened as
/// a whole, every question and every option picked.
pub(super) fn confirm_built(
    i: &AItem,
    peek: Option<&Peek>,
    b: &Brief,
    picks: &[Option<usize>],
) -> Option<String> {
    let mut whole = vec![built(&b.parts, picks)];
    whole.extend(b.parts.iter().map(|p| p.ask.clone()));
    let does = confirm(i, question_text(i, peek), &whole.join("\n"))?;
    Some(match guessed_in(&b.parts, picks) {
        0 => does,
        1 => format!("{does}, 1 guess of mine"),
        n => format!("{does}, {n} guesses of mine"),
    })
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
        needs: rule.needs,
        needs_amber: rule.amber,
        rec: rule.rec,
        why: rule.why,
        rule: true,
        why_is_reason: false,
        basis: None,
        rule_say: None,
        always_ask: i.always_ask,
        confirm: None,
        guess: false,
        topic: None,
        parts: Vec::new(),
        look_first: None,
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
        b.confirm = confirm(i, question_text(i, f.peek), r).map(|does| {
            if b.guess {
                format!("{does}, my guess")
            } else {
                does
            }
        });
    }
    b
}

/// What sending `reply` to item `i` would do, when it must be asked once more: the item's
/// always-ask risk, else the act the keyword screen finds in what was asked or the reply, else
/// the one a judge held it for.
fn confirm(i: &AItem, question: Option<String>, reply: &str) -> Option<String> {
    use crate::fleet::server::assistant::act::screened_word;
    if i.always_ask {
        return Some(match super::risk_tag(i) {
            Some((t, _)) if t == "your call" => your_call(i).to_owned(),
            Some((t, _)) => t,
            None => "always yours".to_owned(),
        });
    }
    let held_for = i
        .reason
        .trim()
        .strip_prefix("keyword screen: ")
        .and_then(|r| screened_word(r.split(':').next().unwrap_or(r)));
    question
        .as_deref()
        .and_then(screened_word)
        .or_else(|| screened_word(reply))
        .or(held_for)
        .map(|w| act(w).does.to_owned())
}

/// What kind of call a decision about the direction of the work is, from the judge's reason
/// and the question: what is at stake, where "your call" would only say whose it is. A design call
/// only where something seen is named; taste alone is the product's.
fn your_call(i: &AItem) -> &'static str {
    let reason = i.reason.to_lowercase();
    let reason = reason
        .strip_prefix("hard limit: direction")
        .unwrap_or(&reason);
    let asked = i.question.as_deref().unwrap_or_default().to_lowercase();
    let said = format!("{reason} {asked}");
    let has = |words: &[&str]| {
        said.split(|c: char| !c.is_alphanumeric())
            .any(|w| words.contains(&w))
    };
    if has(&[
        "visual", "design", "designs", "look", "looks", "colour", "colours", "color", "layout",
        "mock", "mocks", "screen", "copy",
    ]) {
        "your design call"
    } else if has(&[
        "product",
        "taste",
        "scope",
        "quality",
        "rule",
        "policy",
        "feature",
        "customers",
        "users",
    ]) {
        "your product call"
    } else {
        "your call"
    }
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
    let asked: Vec<&str> = [i.question.as_deref(), jb.needs.as_deref()]
        .into_iter()
        .flatten()
        .collect();
    guess::barred(&guess::Asked {
        asked: &asked,
        reply,
        around: &around(i, jb),
        direction: about_direction(i),
    })
}

/// What is said around a question, for a bare yes to it.
fn around<'a>(i: &'a AItem, jb: &'a ItemBrief) -> Vec<&'a str> {
    let said = [
        jb.summary.as_deref(),
        jb.needs.as_deref(),
        Some(i.reason.as_str()),
    ];
    said.into_iter().flatten().collect()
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
            if p.guessed() {
                let reply = p.pick.map_or("", |n| p.options[n].as_str());
                let barred = guess::barred(&guess::Asked {
                    asked: &[p.ask.as_str(), p.label.as_str()],
                    reply,
                    around: &around(i, jb),
                    direction: about_direction(i),
                });
                if always || barred.is_some() || !p.guessable(jb.look_first.is_some(), reply) {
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

/// What picking the answer `reply` to item `i` would do, when it must be asked first: the act
/// the keyword screen finds in its words, or, for one that only says yes, in the question it says
/// yes to. One that declines or waits asks nothing.
pub(super) fn picked_act(i: &AItem, peek: Option<&Peek>, reply: &str) -> Option<String> {
    screened_act(reply).or_else(|| {
        let asked = question_text(i, peek).filter(|_| guess::bare_yes(reply))?;
        screened_act(&asked)
    })
}

/// What a reply whose words the keyword screen hits would do ("sends a message").
fn screened_act(reply: &str) -> Option<String> {
    crate::fleet::server::assistant::act::screened_word(reply).map(|w| act(w).does.to_owned())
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
    let s: String = one_line(s?).chars().filter(|c| !c.is_control()).collect();
    let s = guess::plain(&s);
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if s.chars().count() <= max {
        return Some(s.to_owned());
    }
    let cut: String = s.chars().take(max.saturating_sub(1)).collect();
    Some(format!("{}…", cut.trim_end()))
}

/// Lay the judge's brief `jb` over `b`: what it wrote replaces the rule of thumb, field by
/// field. A permission prompt is still opened, never answered with a reply, whatever it says.
fn from_judge(b: &mut Brief, i: &AItem, jb: &ItemBrief) {
    if let Some(s) = clean(jb.summary.as_deref(), 300) {
        b.going_on = s;
    }
    if let Some(n) = clean(jb.needs.as_deref(), 160) {
        b.needs_amber = !n.starts_with("Nothing");
        b.needs = n;
    }
    b.topic = clean(jb.topic.as_deref(), 24).map(|t| t.trim_end_matches('.').to_owned());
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
            b.why = why;
            b.why_is_reason = false;
            b.rule = false;
            b.rule_say = None;
            return;
        }
    }
    // A would-reply recommends the reply it would have sent, word for word: that is the one
    // that passed the screen, and agreeing to it counts as right.
    let reply = if would {
        clean(i.reply.as_deref(), 500)
    } else {
        clean(jb.recommend_reply.as_deref(), 500)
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
        Some("reply" | ItemBrief::GUESS) => reply.map(Rec::Say),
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
        Some(c @ ("high" | "medium" | "low")) => Some(format!("How sure: {c}. It rests on {on}.")),
        _ => None,
    }
}

/// The why-line: why, and (for a rule of thumb or a guess) that it is one. None for no lean.
/// `wide`: room for the long wording.
pub(super) fn why_line(b: &Brief, level_now: Level, wide: bool) -> Option<String> {
    if matches!(b.rec, Rec::NoLean(_)) {
        return None;
    }
    let mut out: Vec<String> = Vec::new();
    let several = matches!(b.rec, Rec::Parts);
    if several && b.picks_of().0 == 0 {
        return None;
    }
    let lead = match (b.guesses(), several) {
        (true, false) => Some("No rule or past answer of yours covers this."),
        (true, true) if b.picks_of().0 == b.picks_of().1 => {
            Some("No rule or past answer of yours covers these.")
        }
        (true, true) => Some("The guesses rest on no rule or past answer of yours."),
        _ => None,
    };
    out.extend(lead.map(str::to_owned));
    if let Some(w) = &b.why {
        out.push(if lead.is_some() {
            // The label says it is a guess already.
            let w = w.trim_start();
            let bare = ["a guess: ", "guess: "].iter().find_map(|g| {
                let lead = w.get(..g.len())?;
                lead.eq_ignore_ascii_case(g).then(|| &w[g.len()..])
            });
            super::capitalized(&sentence(bare.unwrap_or(w)))
        } else {
            format!("Why: {}", sentence(w))
        });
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
    // A reply sent only after `y` (an item the owner always decides, or a screened act): say
    // so.
    match (&b.rec, &b.confirm) {
        (Rec::Say(_), Some(_)) | (Rec::Parts, _) if b.always_ask => {
            out.push(
                if wide {
                    "Always yours: I'll ask y/n before it goes."
                } else {
                    "Always yours: y/n first."
                }
                .to_owned(),
            );
        }
        (Rec::Say(_), Some(does)) => {
            let does = does.trim_end_matches(", my guess");
            out.push(format!("This one {does}: I'll ask before sending."));
        }
        _ => {}
    }
    (!out.is_empty()).then(|| out.join(" "))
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
            return Some(guess::plain(&one_line(&q.question)));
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
        .map(|q| guess::plain(&strip_question(q, &labels)))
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
                "Nothing was asked. #{} has {}.",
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
            format!("Nothing was asked. #{} has checks still running.", p.number),
            false,
            Rec::Leave("Leave it until they end."),
            None,
        );
    }
    match ready.as_slice() {
        [] => {}
        [p] => {
            return rule(
                format!("Nothing was asked. #{} is ready and not merged.", p.number),
                false,
                // A merge is never a rule of thumb: only the owner's habit or the judge.
                Rec::NoLean("No suggestion: merging is yours to decide.".into()),
                None,
            );
        }
        _ => {
            return rule(
                "Nothing was asked. Its pull requests are ready and not merged.",
                false,
                Rec::NoLean("No suggestion: merging is yours to decide.".into()),
                None,
            )
        }
    }
    if let Some(r) = &o.running {
        return rule(
            "Nothing. It asked no question.",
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
    fixed(i, f.open)
}

/// The kind's own sentence, when there is nothing of the session's to go by.
fn fixed(i: &AItem, open: Option<&Open>) -> String {
    if SENT_KINDS.contains(&i.kind.as_str()) {
        return "It asked, and I answered.".into();
    }
    match i.stall.as_str() {
        "loose_ends" if !has_question(i) => {
            let Some(o) = open else {
                return "I can't see the session in the fleet now, so I can't say what it left \
                        open."
                    .into();
            };
            match (o.prs.len(), &o.running) {
                (0, Some(_)) => {
                    "The session finished its turn, but work it started is still running.".into()
                }
                (0, None) => "Nothing is open now. This will leave the list shortly.".into(),
                (1, None) => "The session finished, but its pull request is not merged.".into(),
                (_, None) => "The session finished, but its pull requests are not merged.".into(),
                (_, Some(_)) => "The session finished its turn, with a pull request not merged \
                                 and work still running."
                    .into(),
            }
        }
        "permission" => "It is waiting for your OK to run something.".into(),
        "offer" => "It finished and offered to do more.".into(),
        "silent_end" => "It stopped after a step failed, before its work was done.".into(),
        "buried_ask" => "It asked you something, then kept working.".into(),
        "waiting" => {
            "It said it is waiting. It has no watch running, so nothing will tell it.".into()
        }
        _ => "It stopped on a question for you.".into(),
    }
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
        let t = &t[super::list_mark(&t)..];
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
                if c == '.' && word.contains('.') {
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
