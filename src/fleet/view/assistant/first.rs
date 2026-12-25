//! "Ask the session first": what a question lacks, as its item says it, as a suggestion the owner
//! ticks and gives like an answer, and what became of it. A ticked ask is part of the decision's
//! [`Reply`](super::reply::Reply) and a given one is an [`Answered`](super::sends::Answered): this
//! holds what is its own.

use std::time::Instant;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::block::{wrap_even, Frame};
use super::brief::{Brief, Rec};
use super::reply::Shown;
use super::rich::CardLines;
use super::sends::{Way, UNCONFIRMED};
use super::{item_label, AItem, App, State, ViewMode, SENT_KINDS};
use crate::fleet::ask::{self, Missing, Refusal};
use crate::fleet::proto::{server_capability, ItemBrief};
use crate::fleet::retry::Refused;
use crate::fleet::view::app::Action;
use crate::fleet::view::model::{age, pad};
use crate::fleet::view::ui::{AMBER, GREY, LAVENDER};

/// Where asking the session for what an item lacks stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stage {
    Offered,
    /// It can't be asked (any more).
    Barred,
    Waiting,
    Answered,
    Unanswered,
}

/// What a session owes the owner before they decide.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Owed {
    pub missing: Vec<Missing>,
    pub stage: Stage,
    /// When it was asked (Unix ms).
    pub at: Option<u64>,
    /// Why it can't be, where the server says.
    pub why: Option<Refusal>,
    /// To ask is one way, not what is suggested: what it lacks may stand where nobody looked.
    pub option: bool,
}

impl Owed {
    /// While it is offered or waited for there is no other suggestion.
    pub fn stands(&self) -> bool {
        matches!(self.stage, Stage::Offered | Stage::Waiting)
    }
}

/// What came of asking a session.
#[derive(Clone, Debug, PartialEq)]
pub enum AskEnd {
    /// It was asked.
    Asked,
    /// Nobody can say whether it was.
    Unsure,
    Refused(Refusal),
    /// The same, by a server without codes: its lists go on offering what it won't do.
    Untold(Refusal),
    /// It never reached the fleet server.
    NoServer,
}

/// The same, kept until the lists show it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Ended {
    /// The last request handed out before it: what that one brings may be older.
    seq: u64,
    fingerprint: String,
    how: How,
}

#[derive(Clone, Debug, PartialEq)]
enum How {
    Asked {
        at: u64,
        unsure: bool,
    },
    Refused {
        /// None: it may be asked again.
        lasts: Option<Refusal>,
        /// Later lists that offer it don't know better ([`AskEnd::Untold`]).
        untold: bool,
        /// What its decision says at the right of its title, until the page is left.
        said: Option<String>,
    },
}

/// The words after `not asked: ` for `why`, with the session's `name` in them.
fn why_not(why: Refusal, name: &str) -> String {
    let name = if name.is_empty() { "the session" } else { name };
    match why {
        Refusal::Dialog => format!("{name} has a dialog open"),
        Refusal::Asked => format!("{name} was asked once already"),
        Refusal::MovedOn => format!("{name} has moved on"),
        Refusal::Off => format!("the assistant is off for {name}"),
        Refusal::Attached | Refusal::Driving => format!("you have {name} open"),
        Refusal::Unreachable => format!("can't reach {name}"),
        Refusal::Busy => format!("something else is on its way to {name}"),
        Refusal::Working => format!("{name} is working again"),
        Refusal::Other => format!("{name} can't be asked now"),
    }
}

/// The note on the card of an item whose session can't be asked.
pub(super) fn why_barred(why: Option<Refusal>) -> &'static str {
    match why {
        Some(Refusal::Dialog) => "A dialog is open there, and only you can answer it.",
        Some(Refusal::Asked) => "It was asked once already.",
        Some(Refusal::MovedOn) => "It has moved on since.",
        Some(Refusal::Off) => "The assistant is off for it.",
        _ => "It can't take a message now, or it was asked once already.",
    }
}

/// How the server's error to an ask reads: by its code, or where an older server (1.61) gives none
/// by what it says.
pub fn ask_failed(e: &anyhow::Error) -> AskEnd {
    let Some(r) = crate::fleet::retry::refused(e) else {
        let connect = |c: &reqwest::Error| c.is_connect();
        let never = (e.chain()).any(|c| c.downcast_ref().is_some_and(connect));
        // Once the server had it, it may be asking.
        return if never {
            AskEnd::NoServer
        } else {
            AskEnd::Unsure
        };
    };
    if let Some(code) = &r.code {
        return Refusal::from_code(code).map_or(AskEnd::Unsure, AskEnd::Refused);
    }
    match by_words(r) {
        Some(why) if why.lasts() => AskEnd::Untold(why),
        Some(why) => AskEnd::Refused(why),
        None if r.status.is_server_error() => AskEnd::Unsure,
        None => AskEnd::Refused(Refusal::Unreachable),
    }
}

/// Why, by the words of a server that has no codes.
fn by_words(r: &Refused) -> Option<Refusal> {
    [
        ("a dialog or permission prompt is open", Refusal::Dialog),
        ("can't be asked", Refusal::Other),
        ("was asked already", Refusal::Asked),
        ("has moved on", Refusal::MovedOn),
        ("already resolved", Refusal::MovedOn),
        ("nothing is missing", Refusal::MovedOn),
        ("the assistant is off", Refusal::Off),
        ("open in a terminal", Refusal::Attached),
        ("you are driving", Refusal::Driving),
        ("another action on that item", Refusal::Busy),
        ("did not take the reply", Refusal::Unreachable),
    ]
    .into_iter()
    .find(|(words, _)| r.message.contains(words))
    .map(|(_, why)| why)
}

/// An ask that is held, on its row and in a status line: "asking for a picture".
pub(super) fn asking_words(missing: &[Missing]) -> String {
    format!("asking for {}", ask::short(missing))
}

impl Ended {
    /// `i` as it is, where a list asked for before this doesn't know it yet.
    fn show(&self, i: &mut AItem) {
        let Some(ask) = i.ask.as_deref_mut().filter(|a| a.state == "offered") else {
            return;
        };
        match &self.how {
            How::Asked { at, .. } => {
                ask.state = "waiting".to_owned();
                ask.at = Some(*at);
            }
            How::Refused {
                lasts: Some(why), ..
            } if self.fingerprint == i.fingerprint => {
                ask.state = "barred".to_owned();
                ask.why = Some(*why);
            }
            How::Refused { .. } => {}
        }
    }
}

impl State {
    /// Bring what came of the owner's asks to the lists just fetched as request `seq`, and forget
    /// what those know themselves.
    pub(super) fn show_asks(&mut self, seq: u64) {
        let Some(ov) = self.overview.as_mut() else {
            return;
        };
        let mut all: Vec<&mut AItem> = (ov.needs_you.iter_mut())
            .chain(&mut ov.to_check)
            .chain(&mut ov.handled)
            .collect();
        self.ended.retain(|id, e| {
            let old = seq <= e.seq;
            let Some(i) = all.iter_mut().find(|i| i.id == *id) else {
                return old;
            };
            let state = i.ask.as_ref().map(|a| a.state.clone()).unwrap_or_default();
            let offered = state == "offered";
            if let (How::Asked { unsure, .. }, false) = (&e.how, old) {
                if !offered || !unsure {
                    return false;
                }
                // It did not get there, as far as anyone can say.
                e.how = How::Refused {
                    lasts: None,
                    untold: false,
                    said: Some(UNCONFIRMED.to_owned()),
                };
            }
            if let How::Refused {
                lasts,
                untold: false,
                said,
            } = &mut e.how
            {
                if !old && offered {
                    // It can be asked again.
                    *lasts = None;
                    if said.is_none() {
                        return false;
                    }
                }
            }
            let refused = matches!(e.how, How::Refused { .. });
            let same = e.fingerprint == i.fingerprint && (offered || state == "barred");
            if refused && !same {
                return false;
            }
            e.show(i);
            true
        });
    }

    /// Why the session of item `id` was not asked, for the right of its title.
    pub(super) fn not_asked(&self, id: i64) -> Option<&str> {
        match &self.ended.get(&id)?.how {
            How::Refused { said, .. } => said.as_deref(),
            How::Asked { .. } => None,
        }
    }

    /// The page is left: why a session was not asked has been read. That one can't be stays.
    pub(super) fn asks_read(&mut self) {
        self.ended.retain(|_, e| match &mut e.how {
            How::Refused { lasts, said, .. } => {
                *said = None;
                lasts.is_some()
            }
            How::Asked { .. } => true,
        });
    }

    /// What was asked for from here and not confirmed, or refused, as lines for after the view.
    pub(super) fn asks_unsent(&self) -> Vec<String> {
        let line = |i: &AItem, missing: &[Missing], why: Option<&str>| {
            let name = match i.name.as_str() {
                "" => "a session",
                name => name,
            };
            let what = ask::listed(missing);
            let l = match why {
                Some(why) => {
                    let l = format!("pooltime: {name} was not asked for {what} ({why}).");
                    match self.listed(i.id).is_some_and(|i| i.resolution.is_none()) {
                        true => format!("{l} It is still in Needs you."),
                        false => l,
                    }
                }
                None => format!(
                    "pooltime: not confirmed: asking {name} for {what} (no answer from the fleet \
                     server). It may have arrived."
                ),
            };
            l.chars().filter(|c| !c.is_control()).collect::<String>()
        };
        let mut out: Vec<String> = Vec::new();
        for a in &self.answered {
            if let Some(m) = a.words.reply.asking() {
                let held = matches!(a.way, Way::Held { .. });
                out.push(line(&a.item, m, held.then_some("it was still held")));
            }
        }
        for id in self.ended.keys() {
            let Some(i) = self.listed(*id) else {
                continue;
            };
            let given = self.answered.iter().any(|a| a.item.id == *id);
            if given || i.resolution.as_deref() == Some("answered") {
                // The owner has answered since: nothing is left to ask for.
                continue;
            }
            let missing = i.ask.as_ref().map(|a| a.missing.clone());
            if matches!(self.ended[id].how, How::Asked { unsure: true, .. }) {
                out.push(line(i, &missing.unwrap_or_default(), None));
                continue;
            }
            let Some(said) = self.not_asked(*id) else {
                continue;
            };
            let why = said.strip_prefix("not asked: ").unwrap_or(said);
            out.push(line(i, &missing.unwrap_or_default(), Some(why)));
        }
        out
    }
}

impl App {
    /// What the session of item `i` owes the owner. None where there is something to look at
    /// first, and for a reply already sent.
    pub(super) fn owed(&self, i: &AItem) -> Option<Owed> {
        let ask = i.ask.as_deref().filter(|a| !a.missing.is_empty())?;
        let look = i.brief.as_deref().and_then(|b| b.look_first.as_deref());
        // Unless there is nothing to look at: then that is what it owes.
        let own = |m: &Missing| matches!(m, Missing::Link | Missing::Steps);
        let link = ask.missing.iter().any(own);
        let look = look.is_some_and(|l| !l.trim().is_empty()) && !link;
        if SENT_KINDS.contains(&i.kind.as_str()) || look {
            return None;
        }
        let can = || {
            let known = &self.snap.server_capabilities;
            known.iter().any(|c| c == server_capability::ASSISTANT_ASK)
        };
        Some(Owed {
            missing: ask.missing.clone(),
            stage: match ask.state.as_str() {
                "offered" if can() => Stage::Offered,
                "waiting" => Stage::Waiting,
                "answered" => Stage::Answered,
                "unanswered" => Stage::Unanswered,
                _ => Stage::Barred,
            },
            at: ask.at,
            why: ask.why,
            // What may have it is named: to ask is one way, not the suggestion.
            option: match ask.missing.as_slice() {
                [Missing::Steps] => (i.brief.as_deref()).is_some_and(ItemBrief::steps_elsewhere),
                [Missing::Link] => crate::fleet::looks::maybe(&i.looks),
                _ => false,
            },
        })
    }

    /// Whether the session of `i` was asked and is at work on that: no decision for now.
    pub(super) fn ask_waits(&self, i: &AItem) -> bool {
        self.owed(i).is_some_and(|o| o.stage == Stage::Waiting)
    }

    /// Whether `missing` can be asked for item `i` as it is now.
    fn ask_fits(&self, i: &AItem, missing: &[Missing]) -> bool {
        self.owed(i)
            .is_some_and(|o| o.stage == Stage::Offered && o.missing == missing)
    }

    /// Lay what the session owes over the brief `b` of item `i`: while it is offered or waited for,
    /// that is the one suggestion, and no answer is marked as one.
    pub(super) fn lay_owed(&self, i: &AItem, b: &mut Brief) {
        let Some(o) = self.owed(i) else {
            return;
        };
        if o.stage == Stage::Offered && matches!(b.rec, Rec::Leave(_)) {
            // Nothing is needed: there is nothing to ask for.
            return;
        }
        if o.stands() {
            if !matches!(b.rec, Rec::Parts) {
                let under = std::mem::replace(&mut b.rec, Rec::TakeOff);
                b.rec = Rec::Ask(Box::new(under));
            }
            for p in &mut b.parts {
                p.pick = None;
            }
            (b.guess, b.rule, b.why_is_reason) = (false, false, false);
            (b.why, b.basis) = (None, None);
        }
        if o.stage == Stage::Waiting {
            b.needs_amber = false;
        }
        b.owed = Some(o);
    }

    /// `tab` where asking is offered: tick it. An answer that is there stays.
    pub(super) fn tick_ask(&mut self, now: Instant) -> Action {
        let given = self.assistant.answers();
        if let Some(r) = given {
            if r.asking().is_none() {
                let text = if r.has_typed() {
                    "you have your own words here: ctrl+c clears them, then tab agrees"
                } else {
                    "you have an answer here: esc clears it, then tab agrees"
                };
                self.set_status(text, false, now);
            }
            return Action::None;
        }
        let owed = self.card_brief().and_then(|(_, b)| b.owed);
        if let (Some(o), Some(r)) = (owed, self.reply_mut()) {
            r.ask = Some(o.missing);
        }
        self.note_asks();
        self.part_in_sight();
        Action::None
    }

    /// Untick every ask that is not offered any more, or for something else now.
    pub(super) fn asks_fit(&mut self) {
        let ids: Vec<(i64, Option<bool>)> = (self.assistant.replies.iter())
            .filter_map(|(id, r)| {
                let missing = r.ask.as_deref()?;
                let i = self.assistant.listed(*id);
                let offered = i.and_then(|i| self.owed(i));
                let offered = offered.is_some_and(|o| o.stage == Stage::Offered);
                let fits = i.is_some_and(|i| self.ask_fits(i, missing));
                Some((*id, (!fits).then_some(offered)))
            })
            .collect();
        for (id, gone) in ids {
            let r = self.assistant.replies.get_mut(&id);
            if let Some((other, r)) = gone.zip(r) {
                r.ask = None;
                // Still offered, but not as it was ticked.
                r.changed |= other;
            }
        }
    }

    /// Before a held ask goes: whether its question is as it was and still lacks the same. If not
    /// it is off its way, and its decision says why where the owner can't see it.
    pub(super) fn held_ask_stands(&mut self, id: i64, now: Instant) -> bool {
        let Some(a) = self.assistant.answer_of(id) else {
            return false;
        };
        let (Some(missing), true) = (
            a.words.reply.asking().map(<[_]>::to_vec),
            self.assistant.overview.is_some(),
        ) else {
            return true;
        };
        let i = self.assistant.listed(id).cloned();
        let same = i
            .filter(|i| i.resolution.is_none() && i.fingerprint == a.item.fingerprint)
            .map(|i| (self.ask_fits(&i, &missing), self.owed(&i)));
        let why = match same {
            Some((true, _)) => return true,
            Some((false, Some(o))) => match o.stage {
                Stage::Barred => o.why.unwrap_or(Refusal::Other),
                Stage::Offered => Refusal::MovedOn,
                // Asked meanwhile: its row says so.
                _ => {
                    self.assistant.answered.retain(|a| a.item.id != id);
                    return false;
                }
            },
            _ => Refusal::MovedOn,
        };
        // The lists know what is so: only said.
        self.not_asked_for(id, None, false, why, now);
        false
    }

    /// What came of asking the session of item `id`.
    pub fn assistant_asked(&mut self, id: i64, end: AskEnd, now: Instant) {
        let sure = end == AskEnd::Asked;
        match end {
            AskEnd::Asked | AskEnd::Unsure => {
                let at = self.wall_ms();
                let how = How::Asked { at, unsure: !sure };
                let Some(i) = self.ask_ended(id, how) else {
                    return;
                };
                let st = &self.assistant;
                let shown = self.mode == ViewMode::Assistant && st.page_has(id) && !st.card_open();
                if sure && !shown && !st.writing() {
                    let missing = i.ask.map(|a| a.missing).unwrap_or_default();
                    let name = match i.name.as_str() {
                        "" => "the session",
                        name => name,
                    };
                    let text = format!("asked {name} for {}", ask::listed(&missing));
                    self.set_status(text, false, now);
                }
            }
            AskEnd::Refused(why) | AskEnd::Untold(why) => {
                let lasts = Some(why).filter(|w| w.lasts());
                self.not_asked_for(id, lasts, end == AskEnd::Untold(why), why, now);
            }
            AskEnd::NoServer => {
                let said = "not asked: can't reach the fleet server".to_owned();
                self.ask_refused(id, None, false, said, now);
            }
        }
    }

    fn not_asked_for(
        &mut self,
        id: i64,
        lasts: Option<Refusal>,
        untold: bool,
        why: Refusal,
        now: Instant,
    ) {
        let item = self.assistant.answer_of(id).map(|a| &*a.item);
        let name = item.or(self.assistant.listed(id)).map(|i| i.name.clone());
        let said = format!("not asked: {}", why_not(why, &name.unwrap_or_default()));
        self.ask_refused(id, lasts, untold, said, now);
    }

    fn ask_refused(
        &mut self,
        id: i64,
        lasts: Option<Refusal>,
        untold: bool,
        said: String,
        now: Instant,
    ) {
        let how = How::Refused {
            lasts,
            untold,
            said: Some(said.clone()),
        };
        let Some(i) = self.ask_ended(id, how) else {
            return;
        };
        let st = &self.assistant;
        // Where its row can't say it.
        let shown = self.mode == ViewMode::Assistant && st.page_has(id) && !st.card_open();
        if !shown || st.listed(id).is_none_or(|i| i.resolution.is_some()) {
            self.set_status(format!("{}: {said}", item_label(&i)), true, now);
        }
    }

    /// The ask of item `id` is off its way, as `how`: its row says so from now on.
    fn ask_ended(&mut self, id: i64, how: How) -> Option<AItem> {
        let st = &mut self.assistant;
        let at = (st.answered.iter())
            .position(|a| a.item.id == id && a.words.reply.asking().is_some())?;
        let item = *st.answered.remove(at).item;
        // One that lasts is about the question it was refused for; any other is only said, until
        // the item is another than now.
        let now = st.listed(id).map(|i| i.fingerprint.clone());
        let own = matches!(how, How::Refused { lasts: Some(_), .. });
        let fingerprint = now.filter(|_| !own);
        let e = Ended {
            seq: st.asked,
            fingerprint: fingerprint.unwrap_or_else(|| item.fingerprint.clone()),
            how,
        };
        let ov = st.overview.iter_mut();
        let listed = ov.flat_map(|ov| ov.needs_you.iter_mut().chain(&mut ov.to_check));
        for i in listed.filter(|i| i.id == id) {
            e.show(i);
        }
        if let Some(i) = st.page.as_mut().and_then(|p| p.item_mut(id)) {
            e.show(i);
        }
        st.ended.insert(id, e);
        // The server knows more by now, whatever its version says.
        st.refetch = true;
        Some(item)
    }

    /// What a decision's row says of its ask, in place of a suggestion.
    pub(super) fn owed_hint(&self, o: &Owed) -> Span<'static> {
        let grey = Style::new().fg(GREY);
        let what = ask::short(&o.missing);
        match o.stage {
            Stage::Offered if o.option && o.missing == [Missing::Link] => {
                Span::styled("links that may be it", grey)
            }
            Stage::Offered if o.option => Span::styled("I found no steps", grey),
            Stage::Offered => Span::styled(format!("I'd ask for {what}"), grey),
            Stage::Waiting => Span::styled(format!("asked for {what}"), grey),
            Stage::Answered => Span::styled("the session answered", Style::new().fg(AMBER)),
            Stage::Unanswered => Span::styled("asked, no answer", grey),
            Stage::Barred => Span::styled(format!("missing {what}"), grey),
        }
    }

    /// The line on what the session owes, first of the answers: what it lacks, whether it was
    /// asked, or the suggestion to ask, which is ticked like an answer.
    pub(super) fn owed_line(
        &self,
        out: &mut CardLines,
        o: &Owed,
        shown: &Shown,
        f: &Frame,
        now_ms: u64,
    ) {
        let grey = Style::new().fg(GREY);
        let list = ask::listed(&o.missing);
        let ago = age(now_ms, o.at);
        let key = |k: &str, w: &str| {
            vec![
                Span::styled(k.to_owned(), Style::new().fg(LAVENDER)),
                Span::styled(format!(" {w}"), grey),
            ]
        };
        let given = shown.reply.answers() > 0 || shown.writing || shown.noting || shown.waiting;
        let asking = shown.reply.asking().is_some();
        let ticked = asking && !shown.writing && !shown.waiting;
        let (mut mark, mut right) = ("", Vec::new());
        let (head, text, style) = match o.stage {
            Stage::Offered => {
                let text = format!("Ask the session for {list} first");
                let style = if ticked {
                    mark = "✓  ";
                    Style::new().add_modifier(Modifier::BOLD)
                } else if given && !(asking && shown.waiting) {
                    grey
                } else {
                    right = key("tab", if o.option { "ask" } else { "agree" });
                    Style::new()
                };
                (if o.option { "Or" } else { "I'd do" }, text, style)
            }
            Stage::Waiting => ("Asked", format!("for {list}, {ago} ago"), grey),
            Stage::Answered => {
                if !f.full {
                    right = key("o", "session");
                }
                let text = format!("for {list}: the session answered, look first");
                ("Asked", text, Style::new().fg(AMBER))
            }
            Stage::Unanswered => ("Asked", format!("for {list} {ago} ago: no answer"), grey),
            Stage::Barred => ("Missing", list, Style::new()),
        };
        let right_w: usize = right.iter().map(Span::width).sum();
        let taken = mark.chars().count() + if right_w > 0 { right_w + 2 } else { 0 };
        let room = f.edge.saturating_sub(f.text + taken).max(8);
        for (n, l) in wrap_even(&text, room).into_iter().enumerate() {
            let (head, mark) = match n {
                0 => (head, mark.to_owned()),
                _ => ("", " ".repeat(mark.chars().count())),
            };
            let lead = format!("{}{}", " ".repeat(f.indent), pad(head, f.text - f.indent));
            out.push(Line::from(vec![
                Span::styled(lead, grey),
                Span::styled(mark, style),
                Span::styled(l, style),
            ]));
            if n == 0 && right_w > 0 {
                out.right_align(right.clone(), f.edge);
            }
        }
    }
}
