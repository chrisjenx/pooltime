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
use crate::fleet::proto::ItemBrief;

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
}

impl Rec {
    /// The words after "I'd do" (none for a reply).
    pub(super) fn words(&self) -> Option<String> {
        Some(match self {
            Rec::Say(_) => return None,
            Rec::TakeOff => "Take it off the list.".to_owned(),
            Rec::Open => "Open the session and answer there.".to_owned(),
            Rec::Leave(w) => (*w).to_owned(),
            Rec::Keep => "Keep it.".to_owned(),
            Rec::NoLean(w) => w.clone(),
        })
    }

    /// Whether `tab` acts on it.
    pub(super) fn acts(&self) -> bool {
        !matches!(self, Rec::NoLean(_))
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
    };
    if let Rec::Say(s) = &b.rec {
        b.rule_say = Some(s.clone());
    }
    if let Some((rec, why)) = judged(i) {
        b.why_is_reason = why.is_some();
        b.rec = rec;
        b.why = why;
        b.rule = false;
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
    if let Rec::Say(r) = &b.rec {
        b.confirm = confirm(i, f, r);
    }
    b
}

/// What sending `reply` to item `i` would do, when it must be asked once more: the item's
/// always-ask risk, else the act the keyword screen finds in what was asked or the reply, else
/// the one a judge held it for.
fn confirm(i: &AItem, f: &BriefIn, reply: &str) -> Option<String> {
    use crate::fleet::server::assistant::act::screened_word;
    if i.always_ask {
        return Some(super::risk_tag(i).map_or_else(|| "always yours".to_owned(), |(r, _)| r));
    }
    let question = question_text(i, f.peek);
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

/// What a reply whose words the keyword screen hits would do ("sends a message").
pub(super) fn screened_act(reply: &str) -> Option<String> {
    crate::fleet::server::assistant::act::screened_word(reply).map(|w| act(w).does.to_owned())
}

/// Acts that can't be taken back: a rule of thumb or a habit never leans on a reply where what
/// was asked or the reply names one. The rest of the keyword screen keeps the lean, and the send
/// asks first ([`confirm`]).
const CANT_UNDO: &[&str] = &[
    "merge",
    "release",
    "deploy",
    "publish",
    "delete",
    "purge",
    "migrate",
    "force-push",
    "push --force",
    "push -f",
    "pay",
    "paid",
    "rm -rf",
    "rm -fr",
    "drop table",
    "drop database",
];

/// A screened word in words: the act as a noun ("a merge"), what the owner did ("merged") and
/// what a reply does ("merges").
struct Act {
    noun: &'static str,
    past: &'static str,
    does: &'static str,
}

fn act(word: &str) -> Act {
    let (noun, past, does) = match word {
        "merge" => ("a merge", "merged", "merges"),
        "release" => ("a release", "released", "releases"),
        "deploy" => ("a deploy", "deployed", "deploys"),
        "publish" => ("publishing", "published", "publishes"),
        "delete" => ("deleting", "deleted", "deletes"),
        "purge" => ("a purge", "purged", "purges data"),
        "migrate" => ("a migration", "migrated", "migrates data"),
        "force-push" | "push --force" | "push -f" => {
            ("a force-push", "force-pushed", "force-pushes")
        }
        "pay" | "paid" | "purchase" | "invoice" | "price" => ("paying", "paid", "spends money"),
        "tag" => ("a tag", "tagged", "tags a release"),
        "public" => ("going public", "went public", "goes public"),
        "drop table" => ("dropping a table", "dropped a table", "drops a table"),
        "drop database" => (
            "dropping a database",
            "dropped a database",
            "drops a database",
        ),
        "drop" => ("a drop", "dropped", "drops data"),
        "rm -rf" | "rm -fr" | "rm -r" => ("deleting files", "deleted files", "deletes files"),
        "email" | "message" | "slack" | "tweet" | "post" => {
            ("a message out", "sent a message", "sends a message")
        }
        _ => ("a secret", "used a secret", "uses a secret"),
    };
    Act { noun, past, does }
}

/// The act that can't be taken back in what was asked or in the reply.
fn cant_undo(asked: Option<&str>, reply: &str) -> Option<&'static str> {
    use crate::fleet::server::assistant::act::first_word;
    asked
        .and_then(|a| first_word(a, CANT_UNDO))
        .or_else(|| first_word(reply, CANT_UNDO))
}

/// How many times the owner must have done the same for it to be the recommendation.
const HABIT_AT: u32 = 3;

/// Lay the owner's habit `h` over the rule of thumb: the reply they gave the last like items,
/// or taking it off the list as they did, in place of what the rule would do. Never for a
/// permission prompt, an item they always decide or checks that failed; for a question only a
/// reply that is one of its answers now. A reply for an act that can't be taken back
/// ([`CANT_UNDO`]) is no lean, only a fact on the no-lean line ("You merged the last 4 like this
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

/// Whether `word` (one of [`CANT_UNDO`]) is in `text`.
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
    let why = clean(jb.recommend_why.as_deref(), 160).map(|w| after_colon(&w));
    // A would-reply recommends the reply it would have sent, word for word: that is the one
    // that passed the screen, and agreeing to it counts as right.
    let reply = if i.kind == "would_reply" {
        clean(i.reply.as_deref(), 500)
    } else {
        clean(jb.recommend_reply.as_deref(), 500)
    };
    let permission = i.stall == "permission";
    let rec = match jb.recommend_action.as_deref() {
        _ if permission => Some(Rec::Open),
        Some("reply") => reply.map(Rec::Say),
        Some("dismiss") => Some(Rec::TakeOff),
        Some("open") => Some(Rec::Open),
        Some("wait") => Some(Rec::Leave("Leave it: it clears by itself.")),
        Some("none") => Some(Rec::NoLean(why.clone().map_or_else(
            || "No suggestion.".to_owned(),
            |w| format!("No suggestion: {}", lower_first(&w)),
        ))),
        _ => None,
    };
    let Some(rec) = rec else {
        return;
    };
    let no_lean = matches!(rec, Rec::NoLean(_));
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

/// The Notes line on what the judge's recommendation rests on and how sure it was.
pub(super) fn rests_on(b: &Brief, confidence: Option<&str>) -> Option<String> {
    let on = match b.basis.as_deref()? {
        "rule" => "a standing rule of yours",
        "habit" => "your past answers",
        "precedent" => "what I found in memory, the repo or the transcript",
        "session" => "the session's own recommendation",
        "guess" => "a guess",
        _ => return None,
    };
    // Only with how sure it was: alone it repeats the why-line.
    match confidence {
        Some(c @ ("high" | "medium" | "low")) => Some(format!("How sure: {c}. It rests on {on}.")),
        _ => None,
    }
}

/// The why-line: why, and (for a rule of thumb) that it is one. None for no lean.
pub(super) fn why_line(b: &Brief, level_now: Level) -> Option<String> {
    if matches!(b.rec, Rec::NoLean(_)) {
        return None;
    }
    // Opening the session and keeping a sent reply are no guess: no tail for them.
    let guess = b.rule && !matches!(b.rec, Rec::Open | Rec::Keep);
    let tail = guess.then_some(if level_now == Level::Watch {
        "A rule of thumb: at watch I haven't read it."
    } else {
        "A rule of thumb."
    });
    let line = match (&b.why, tail) {
        (Some(w), Some(t)) => Some(format!("Why: {} {t}", sentence(w))),
        (Some(w), None) => Some(format!("Why: {}", sentence(w))),
        (None, Some(t)) => Some(t.to_owned()),
        (None, None) => None,
    };
    // A reply sent only after `y` (an item the owner always decides, or a screened act): say
    // so.
    let asks = match (&b.rec, &b.confirm) {
        (Rec::Say(_), Some(_)) if b.always_ask => {
            Some("This one is always yours: I'll ask before sending.".to_owned())
        }
        (Rec::Say(_), Some(does)) => Some(format!("This one {does}: I'll ask before sending.")),
        _ => None,
    };
    match (line, asks) {
        (Some(l), Some(a)) => Some(format!("{l} {a}")),
        (l, a) => l.or(a),
    }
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
            return Some(one_line(&q.question));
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
        .map(|q| strip_question(q, &labels))
}

/// The rule of thumb, by the kind of stall and what is open (design table 3.2), with no lean
/// where what was asked or the reply names an act that can't be taken back ([`CANT_UNDO`]). Only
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
