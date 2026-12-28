//! The owner's answers on their way: held for a few seconds so a wrong one can be taken back,
//! then sent, then confirmed by the server, or back with their words and why. An answer is in
//! exactly one of these places, and only the server's own answer makes it "sent".

use std::time::{Duration, Instant};

use super::asks::{self, cut_cols, Act, Asks, NAME_MOST};
use super::reply::Reply;
use super::{clock, item_label, AItem, App, Confirm, State, ViewMode, AGREE_AFTER};
use crate::fleet::proto::FleetSession;
use crate::fleet::view::app::{referenced, Action};
use crate::fleet::view::model::{move_under_way, needs_input, work_group, Group};
use crate::fleet::view::newest::{Passed, Place};

/// How long an answer given on a project's page waits before it goes: `u` takes it back. A flag
/// that is dismissed waits as long.
pub(in crate::fleet::view) const HOLD: Duration = Duration::from_secs(5);

/// The words of an answer, with the answers at their questions they are made from and what
/// sending the ticked ones does ([`Reply::asks`]). Kept with the words wherever they go, so words
/// that come back are at their questions, and ask again before they go again.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Words {
    pub text: String,
    pub reply: Reply,
    /// What they do where they went past a refusal to another question than their own.
    pub anyway: Option<Asks>,
    /// Where they go past a refusal: what their session asked when the owner said so, if anything.
    /// They answer that, and nothing it asks later.
    pub past: Option<Option<String>>,
    /// The dialog they were given in.
    pub fill: Option<Box<super::dialog::Fill>>,
}

impl Words {
    /// What sending them does.
    pub(super) fn asks(&self) -> Option<&Asks> {
        self.anyway.as_ref().or(self.reply.asks.as_ref())
    }
}

/// How far an answer has got.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Way {
    Held {
        due: Instant,
        /// The owner left the page or quit: it goes now, whatever `due` or a move says.
        now: bool,
        /// Its session is moving to another machine: it goes once the session is up there.
        waits: bool,
    },
    Sending,
    /// The server confirmed it, at this Unix time in milliseconds.
    Sent {
        at: u64,
        asked: u64,
    },
}

impl Way {
    /// Whether it is with the session's machine: what follows is more words.
    pub fn there(&self) -> bool {
        matches!(self, Way::Sent { .. })
    }
}

/// An answer the owner gave: held, on its way or sent.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Answered {
    pub item: Box<AItem>,
    pub words: Words,
    pub force: bool,
    /// More words for a session already answered: they go as a plain reply, not as the item's
    /// answer (the item is resolved).
    pub more: bool,
    pub way: Way,
    /// The machine its session was on when it went.
    pub machine: Option<String>,
    /// What went in front of the words, as the server has it: the question, for a session that went on
    /// since.
    pub in_front: Option<String>,
    /// The answer that was sent before these further words: its line is back when they are
    /// taken back.
    pub before: Option<Box<Answered>>,
    /// These words had come back before: taken back again, they are where they were.
    pub returned: Option<Box<Returned>>,
}

impl Answered {
    /// Whether the session may need to be told what it is an answer to: it did something since, or the
    /// answer goes past a refusal. The server decides, and says so once it went ([`Answered::in_front`]).
    pub fn goes_named(&self) -> bool {
        let asks = self.words.reply.asking().is_some();
        !self.more && !asks && (self.force || self.item.since.is_some())
    }
}

/// Why an answer that was to go past a refusal came back.
const ASKS_ANOTHER: &str = "the session asks something else now";
const ASKS_NOTHING: &str = "the session no longer asks that";

/// What a held row says where the answer may go with its question.
pub(super) const WITH_ITS: &str = "with its question · ";

/// Words that a machine has and could not wake their session for: they go when that next starts, so
/// they are never sent again from here. Nothing that is written, sent or taken back beside a note
/// changes it. It is dropped when its session was seen to start on that machine; once that moved the
/// note is lost, and the owner's to take up or clear.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Note {
    pub id: u64,
    /// The decision or the session they were for ([`Answered::item`]).
    pub item: Box<AItem>,
    pub text: String,
    /// The machine that has them; none until the view has seen their session.
    pub machine: Option<String>,
    /// When they were queued (Unix ms).
    pub at: u64,
    /// The session did not run when they were queued, or was seen not to since: once it does, it has
    /// started.
    pub idle: bool,
    /// The session was seen on another machine. A move leaves no queue behind, so they don't go, even
    /// if it comes back.
    pub lost: bool,
    /// The owner took it off its row, where it can't be stopped from going.
    pub hidden: bool,
}

impl Note {
    /// Where it is queued.
    pub fn on(&self) -> String {
        let on = self.machine.as_deref().unwrap_or("its machine");
        format!("queued on {on}")
    }

    pub fn shows(&self) -> bool {
        self.lost || !self.hidden
    }

    /// What `p`, where its session is now, says of it. Whether it went.
    fn seen(&mut self, p: &Place) -> bool {
        let on = self.machine.get_or_insert_with(|| p.machine.clone());
        self.lost |= p.machine != *on;
        if self.lost || p.offline {
            return false;
        }
        let went = self.idle && p.runs;
        self.idle |= !p.runs;
        went
    }
}

/// Where `s` is, and whether it runs.
pub(in crate::fleet::view) fn place(s: &FleetSession) -> Place {
    Place {
        machine: s.machine.clone(),
        offline: s.offline_since.is_some(),
        runs: runs(s),
    }
}

/// Whether a session has a process: that has sent what was queued for it as it started.
fn runs(s: &FleetSession) -> bool {
    s.info.status.is_some() || work_group(&s.info) == Group::Working
}

/// An answer that did not go through: its words, and why.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Returned {
    pub item: Box<AItem>,
    pub words: Words,
    pub reason: String,
    /// The server takes it with `force`: sending it again asks "Send anyway?".
    pub force: bool,
    /// The server gave no answer in time, so it may have arrived.
    pub unconfirmed: bool,
    pub more: bool,
    /// The server has an answer and can't say whether it is this one (a profile that keeps no
    /// text): it is not asked again.
    pub cant_say: bool,
    /// Its words were taken up at its questions: while any are kept there they are not here too.
    pub taken_up: bool,
}

impl Returned {
    /// What its decision says at the right of its title.
    pub fn said(&self) -> String {
        if self.unconfirmed {
            self.reason.clone()
        } else {
            format!("not sent: {}", self.reason)
        }
    }
}

/// How many answers came back, `unsure` of them without a word whether they arrived.
pub(super) fn did_not_go(n: usize, unsure: usize) -> String {
    match n == unsure {
        true => format!("{n} not confirmed"),
        false => format!("{n} not sent"),
    }
}

/// The reason of an answer the server did not confirm in time.
pub const UNCONFIRMED: &str = "not confirmed: no answer from the fleet server";
/// The reason of an answer to an item that has one.
pub const ALREADY: &str = "already answered";

/// What is held until `due` says of it: `sends in 3s`.
pub(super) fn sends_in(due: Instant, now: Instant) -> String {
    let left = due.saturating_duration_since(now).as_millis();
    format!("sends in {}s", left.div_ceil(1000))
}

/// `the session has moved on` with the session's name in it.
fn name_it(reason: &str, item: &AItem) -> String {
    match reason.strip_prefix("the session ") {
        Some(rest) if !item.name.is_empty() => format!("{} {rest}", item.name),
        _ => reason.to_owned(),
    }
}

/// Whether `answer`, as it was sent, has the owner's words `w`: as they are, or as its note.
fn says(answer: &str, w: &str) -> bool {
    let lines = |t: &str| {
        t.lines()
            .map(str::trim)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let (all, w) = (lines(answer), lines(w));
    let is = |a: &[String]| {
        let first = a[0] == w[0] || a[0].ends_with(&format!(" {}", w[0]));
        first && a[1..] == w[1..]
    };
    !w.is_empty() && all.windows(w.len()).any(is)
}

/// `line` for the terminal the view closed in: nothing in a session's text or the owner's may
/// control it, hide or turn around.
fn printed(line: &str) -> String {
    let shows = |c: &char| !c.is_control() && !crate::fleet::looks::unseen(*c);
    line.chars().filter(shows).collect()
}

/// What a lost note says after its machine.
const MOVED: &str = "but the session moved";

impl State {
    /// The notes of item `id`, oldest first.
    pub(super) fn notes_of(&self, id: i64) -> impl Iterator<Item = &Note> {
        self.notes.iter().filter(move |n| n.item.id == id)
    }

    /// Whether an answer to `id` is queued, and may still go.
    pub(super) fn noted(&self, id: i64) -> bool {
        self.notes_of(id).any(|n| !n.lost)
    }

    /// Whether `id` has a note to show.
    pub(super) fn note_shows(&self, id: i64) -> bool {
        self.notes_of(id).any(Note::shows)
    }

    /// Whether words for `id` were queued and don't go: they are the owner's again.
    pub(super) fn note_lost(&self, id: i64) -> bool {
        self.notes_of(id).any(|n| n.lost)
    }

    /// Whether `id` has words of the owner's beside its notes.
    fn taken_line(&self, id: i64) -> bool {
        self.answer_of(id).is_some() || self.has_words(id) || self.returned.contains_key(&id)
    }

    /// Whether item `id` was answered here.
    pub(super) fn taken(&self, id: i64) -> bool {
        self.answer_of(id).is_some() || self.noted(id)
    }

    /// The answer to item `id`, when the owner gave one that is held, on its way or sent.
    pub(super) fn answer_of(&self, id: i64) -> Option<&Answered> {
        self.answered.iter().find(|a| a.item.id == id)
    }

    /// Item `id` as the lists have it now.
    pub(super) fn listed(&self, id: i64) -> Option<&AItem> {
        let ov = self.overview.as_ref()?;
        ov.items().find(|i| i.id == id)
    }

    /// When the newest answer that is held goes.
    pub(super) fn held_until(&self) -> Option<Instant> {
        self.answered.iter().rev().find_map(|a| match a.way {
            Way::Held {
                due, now: false, ..
            } => Some(due),
            _ => None,
        })
    }

    /// How many answers came back and wait on their decision.
    pub fn returned_count(&self) -> usize {
        self.returned.len()
    }

    /// Everything held goes at the next [`App::assistant_tick`]: the owner left the page.
    pub(super) fn hurry(&mut self) {
        for a in &mut self.answered {
            if let Way::Held { now, .. } = &mut a.way {
                *now = true;
            }
        }
    }

    /// Take the answer to `id` off its way and keep its words with why it did not go.
    pub(super) fn give_back(&mut self, id: i64, reason: String, force: bool, unconfirmed: bool) {
        let Some(n) = self.answered.iter().position(|a| a.item.id == id) else {
            return;
        };
        let a = self.answered.remove(n);
        self.returned.insert(
            id,
            Returned {
                reason: name_it(&reason, &a.item),
                item: a.item,
                words: a.words,
                force,
                unconfirmed,
                more: a.more,
                cant_say: false,
                taken_up: false,
            },
        );
    }

    /// The server's assistant went away: what was held can't be sent. Whether there was any.
    pub(super) fn give_back_held(&mut self) -> bool {
        let ids: Vec<i64> = self
            .answered
            .iter()
            .filter(|a| matches!(a.way, Way::Held { .. }))
            .map(|a| a.item.id)
            .collect();
        for id in &ids {
            let asks = |a: &Answered| a.item.id == *id && a.words.reply.asking().is_some();
            if let Some(n) = self.answered.iter().position(asks) {
                // Nothing of the owner's is in it: it is ticked again.
                let a = self.answered.remove(n);
                self.put_back(*id, a.words.reply);
                continue;
            }
            let why = "the assistant is off on the fleet server".to_owned();
            self.give_back(*id, why, false, false);
        }
        !ids.is_empty()
    }
}

impl App {
    /// Put an answer on its way, held for [`HOLD`].
    pub(super) fn assistant_give(&mut self, item: AItem, words: Words, force: bool, now: Instant) {
        let st = &mut self.assistant;
        let id = item.id;
        let returned = st.returned.remove(&id).map(Box::new);
        // What is asked for is no answer: there is nothing to send it past.
        let asks = words.reply.asking().is_some();
        let force = force && !asks;
        let sent = |a: &Answered| a.way.there();
        let more = id < 0
            || returned.as_ref().is_some_and(|r| r.more)
            || st.noted(id)
            || st.answer_of(id).is_some_and(sent);
        let before = st
            .answered
            .iter()
            .position(|a| a.item.id == id)
            .map(|n| Box::new(st.answered.remove(n)));
        st.answered.push(Answered {
            item: Box::new(item),
            words,
            force,
            more,
            way: Way::Held {
                due: now + HOLD,
                now: false,
                waits: false,
            },
            machine: None,
            in_front: None,
            before,
            returned,
        });
    }

    /// Take back the newest held answer; its item and words.
    pub(super) fn assistant_take_back(&mut self) -> Option<Answered> {
        let st = &mut self.assistant;
        let n = st
            .answered
            .iter()
            .rposition(|a| matches!(a.way, Way::Held { .. }))?;
        let mut a = st.answered.remove(n);
        if let Some(b) = a.before.take() {
            st.answered.insert(n, *b);
        }
        if let Some(r) = a.returned.take() {
            st.returned.insert(a.item.id, *r);
        }
        Some(a)
    }

    /// Whether the item of `a` is still open as it was answered: listed, unresolved and about
    /// the same stop of its session.
    fn answer_fits(&self, a: &Answered) -> bool {
        // Nothing fetched to check against: the server decides.
        if a.more || self.assistant.overview.is_none() {
            return true;
        }
        self.assistant.listed(a.item.id).is_some_and(|i| {
            i.resolution.is_none() && (a.force || i.fingerprint == a.item.fingerprint)
        })
    }

    /// Whether `a`, which goes past a refusal, would answer another question than the one that was open
    /// when the owner said so. Not known of a session that is away or moves.
    fn asks_another(&self, a: &Answered) -> bool {
        let Some(was) = &a.words.past else {
            return false;
        };
        let here = self.assistant_session_of(&a.item).is_some_and(|s| {
            let moving = s.info.moving.as_ref().is_some_and(move_under_way);
            s.offline_since.is_none() && !moving
        });
        here && self.asked_now(&a.item) != *was
    }

    /// The answers to send now: each held one that is due, after a last look at its item. One
    /// whose item is no longer open goes back with its words instead. Called on every turn of
    /// the view's loop.
    pub fn assistant_tick(&mut self, now: Instant) -> Vec<Action> {
        let mut out: Vec<Action> = std::mem::take(&mut self.assistant.settle)
            .into_iter()
            .map(|(id, text)| Action::AssistantSettle { id, text })
            .collect();
        let saw = std::mem::take(&mut self.assistant.saw).into_iter();
        out.extend(saw.map(|(id, job)| Action::AssistantSaw { id, job }));
        let by_question = self.dialog_by_question();
        let held: Vec<i64> = self
            .assistant
            .answered
            .iter()
            .filter(|a| matches!(a.way, Way::Held { .. }))
            .map(|a| a.item.id)
            .collect();
        for id in held {
            let Some(a) = self.assistant.answer_of(id) else {
                continue;
            };
            let asks = a.words.reply.asking().is_some();
            if asks && !self.held_ask_stands(id, now) {
                continue;
            }
            let Some(a) = self.assistant.answer_of(id) else {
                continue;
            };
            if !asks && !self.answer_fits(a) {
                self.assistant
                    .give_back(id, "the session has moved on".into(), false, false);
                self.dialog_returned(id, false);
                self.assistant_came_back(id, "", now);
                continue;
            }
            if !asks && self.asks_another(a) {
                let why = match self.asked_now(&a.item) {
                    Some(_) => ASKS_ANOTHER,
                    None => ASKS_NOTHING,
                };
                self.assistant.give_back(id, why.into(), true, false);
                self.dialog_returned(id, false);
                self.assistant_came_back(id, "", now);
                continue;
            }
            let Way::Held {
                due,
                now: hurry,
                waits,
            } = a.way
            else {
                continue;
            };
            let s = self
                .snap
                .sessions
                .iter()
                .find(|s| s.info.session_id == a.item.session_id);
            let moving = s.is_some_and(|s| s.info.moving.as_ref().is_some_and(move_under_way));
            let away = s.is_none_or(|s| s.offline_since.is_some());
            let wait = moving || (waits && away);
            let go = hurry || (now >= due && !wait);
            let (text, force, more) = (a.words.text.clone(), a.force, a.more);
            let session_id = a.item.session_id.clone();
            let machine = s
                .map(|s| s.machine.clone())
                .or_else(|| self.assistant.last_on.get(&session_id).cloned());
            let Some(a) = self.assistant.answered.iter_mut().find(|a| a.item.id == id) else {
                continue;
            };
            if !go {
                if let Way::Held { waits, .. } = &mut a.way {
                    *waits = wait;
                }
                continue;
            }
            a.way = Way::Sending;
            a.machine = machine;
            let fill = a.words.fill.as_deref().filter(|_| by_question);
            let answers = fill.map(super::dialog::Fill::answers);
            out.push(if asks {
                Action::AssistantAsk(id)
            } else if more {
                Action::AssistantSay {
                    id,
                    session_id,
                    text,
                }
            } else if let Some(answers) = answers {
                Action::AssistantAnswers {
                    id,
                    answers,
                    text,
                    force,
                }
            } else {
                Action::AssistantAnswer { id, text, force }
            });
        }
        out
    }

    /// Everything held, to send now, for quitting.
    pub fn assistant_flush(&mut self, now: Instant) -> Vec<Action> {
        self.assistant.hurry();
        self.assistant_tick(now)
    }

    /// What to print after the view closed: a line for each answer the server did not confirm.
    pub fn assistant_unsent(&self) -> Vec<String> {
        let st = &self.assistant;
        // `None`: the server may have it, so neither "not sent" nor "still in Needs you".
        let line = |item: &AItem, text: &str, why: Option<&str>| {
            let name = if item.name.is_empty() {
                "a session"
            } else {
                item.name.as_str()
            };
            let words = super::one_line(text);
            let files = st.image_files(item.id, text);
            let l = match why {
                Some(why) => {
                    let mut l = format!("pooltime: not sent to {name}: \"{words}\" ({why}).");
                    if st.listed(item.id).is_some_and(|i| i.resolution.is_none()) {
                        l.push_str(" It is still in Needs you.");
                    }
                    l
                }
                None => format!(
                    "pooltime: not confirmed: \"{words}\" to {name} (no answer from the fleet \
                     server). It may have arrived: check the session before answering again."
                ),
            };
            printed(&format!("{l}{files}"))
        };
        // As they are now, where they were taken up again.
        let up = |id: &i64| (st.replies.get(id)).filter(|r| st.is_up(*id) && r.answers() > 0);
        (st.returned.iter())
            // The words of its that are kept have a line below.
            .filter(|(id, r)| r.unconfirmed || up(id).is_some() || !st.is_up(**id))
            .map(|(id, r)| {
                let why = (!r.unconfirmed).then_some(r.reason.as_str());
                let text = up(id).map_or_else(|| r.words.text.clone(), Reply::text);
                line(&r.item, &text, why)
            })
            .chain((st.fills.iter()).filter_map(|(id, f)| {
                // What came back has a line of its own.
                let back = st.returned.get(id).map_or("", |r| &r.words.text);
                let words: Vec<&str> = f.words().filter(|w| !says(back, w)).collect();
                let own = !words.is_empty();
                own.then(|| line(&f.item, &words.join(" "), Some("you had not sent it")))
            }))
            .chain((st.replies.iter()).filter_map(|(id, r)| {
                let own = r.has_typed() && !(st.returned.contains_key(id) && st.is_up(*id));
                let kept = r.kept().iter().filter_map(|g| g.typed()).map(str::to_owned);
                let text: Vec<String> = own.then(|| r.text()).into_iter().chain(kept).collect();
                let why = Some("you had not sent it");
                (!text.is_empty()).then(|| line(&r.item, &text.join(" "), why))
            }))
            .chain(
                (st.starts.iter())
                    .filter(|(_, i)| !i.text.trim().is_empty())
                    .map(|(key, i)| {
                        let words = super::one_line(&i.text);
                        let images = st.start_images.get(key).cloned().unwrap_or_default();
                        let files = super::images::files_of(&referenced(&i.text, images));
                        let project = &key.1;
                        let l = format!("pooltime: not started in {project}: \"{words}\".{files}");
                        printed(&l)
                    }),
            )
            .chain(
                st.answered
                    .iter()
                    .filter(|a| !a.way.there())
                    .filter(|a| a.words.reply.asking().is_none())
                    .map(|a| {
                        let held = matches!(a.way, Way::Held { .. });
                        line(&a.item, &a.words.text, held.then_some("it was still held"))
                    }),
            )
            .chain(st.notes.iter().map(|n| {
                let words = super::one_line(&n.text);
                let name = match n.item.name.as_str() {
                    "" => "a session",
                    name => name,
                };
                let on = n.on();
                let l = match n.lost {
                    true => {
                        format!("pooltime: not sent to {name}: \"{words}\" ({on}, {MOVED}).")
                    }
                    false => format!(
                        "pooltime: {on} for {name}: \"{words}\". It goes when that session next \
                         starts."
                    ),
                };
                printed(&l)
            }))
            .chain(st.asks_unsent())
            .collect()
    }

    /// What the server put in front of the answer to item `id`, which it has.
    pub fn assistant_sent_with(&mut self, id: i64, in_front: Option<String>) {
        let mut all = self.assistant.answered.iter_mut();
        if let Some(a) = all.find(|a| a.item.id == id) {
            a.in_front = in_front;
        }
    }

    /// The server has the answer to item `id`.
    pub fn assistant_sent(&mut self, id: i64, now: Instant) {
        let (at, asked) = (self.wall_ms(), self.assistant.asked);
        let st = &mut self.assistant;
        // The line shows on the page it was given on; elsewhere the footer says it.
        let shown = self.mode == ViewMode::Assistant && st.page_has(id) && !st.card_open();
        if !st.has_words(id) {
            st.images.remove(&id);
        }
        let mut name = None;
        if let Some(a) = st.answered.iter_mut().find(|a| a.item.id == id) {
            a.way = Way::Sent { at, asked };
            a.before = None;
            a.returned = None;
            name = Some(a.item.name.clone());
            if !a.more {
                let key = (a.item.profile.clone(), a.item.project.clone());
                st.tally.entry(key).or_insert((0, at)).0 += 1;
            }
        }
        if !shown && !st.writing() {
            let text = match name.filter(|n| !n.is_empty()) {
                Some(n) => format!("answer sent to {n}"),
                None => "answer sent".to_owned(),
            };
            self.set_status(text, false, now);
        }
    }

    /// The server refused an answer in a way `force` gets past: the words go back to their
    /// decision with why, and `enter` there asks before it sends them anyway.
    pub fn assistant_conflict(&mut self, id: i64, text: String, reason: String, now: Instant) {
        self.assistant_returned(id, &text, reason, true, false);
        self.assistant_came_back(id, &text, now);
    }

    /// An answer did not go through and nothing gets past that (or, `unconfirmed`, nobody can
    /// say whether it did): the words go back to their decision with why.
    pub fn assistant_restore(
        &mut self,
        id: i64,
        text: String,
        reason: String,
        unconfirmed: bool,
        now: Instant,
    ) {
        self.assistant_returned(id, &text, reason, false, unconfirmed);
        self.assistant_came_back(id, &text, now);
    }

    /// The machine has the answer to item `id` and could not wake its session: a note of it stays.
    pub fn assistant_queued(&mut self, id: i64, now: Instant) {
        let at = self.wall_ms();
        let st = &mut self.assistant;
        let sent = |a: &Answered| a.item.id == id && a.way == Way::Sending;
        let Some(n) = st.answered.iter().position(sent) else {
            return;
        };
        let a = st.answered.remove(n);
        // What was sent before it has its line again.
        st.answered.extend(a.before.map(|b| *b));
        st.note_ids += 1;
        let note = Note {
            id: st.note_ids,
            item: a.item,
            text: a.words.text,
            machine: a.machine,
            at,
            idle: true,
            lost: false,
            hidden: false,
        };
        let said = format!("{}: {}", item_label(&note.item), note.on());
        // Where it is now: it may have moved meanwhile. If it seems to run, that is from before: a
        // start counts from here on. One that is not listed did not run, or it would not be queued.
        let mut note = note;
        let now_at = self.placed(&note.item.session_id);
        if let Some(p) = now_at.filter(|p| !p.offline) {
            note.idle = !p.runs;
            note.seen(&p);
        }
        self.assistant.notes.push(note);
        if self.mode != ViewMode::Assistant || !self.assistant.writing() {
            let text = format!("{said}, which could not wake it: goes when it next starts");
            self.set_status(text, false, now);
        }
    }

    /// Where a session is by the newest list, one that the view did not get itself included.
    fn placed(&self, session_id: &str) -> Option<Place> {
        match self.assistant.passed.get(session_id) {
            Some(passed) => passed.clone(),
            None => (self.snap.sessions.iter())
                .find(|s| s.info.session_id == session_id)
                .map(place),
        }
    }

    /// What a new snapshot says of the notes: those whose session started since went.
    pub(in crate::fleet::view) fn notes_seen(&mut self) {
        self.assistant.passed.clear();
        for s in &self.snap.sessions {
            let on = self.assistant.last_on.entry(s.info.session_id.clone());
            on.or_default().clone_from(&s.machine);
        }
        self.notes_placed();
    }

    /// The same of a list that the view may not get itself, as a newer one took its place: what it
    /// said of the sessions that changed.
    pub(in crate::fleet::view) fn sessions_passed(&mut self, passed: Vec<Passed>, now: Instant) {
        for (id, place) in &passed {
            let was_on = self.assistant.last_on.get(id);
            let left = was_on.filter(|on| place.as_ref().is_none_or(|p| p.machine != **on));
            if let (Some(on), Some(links)) = (left, &self.links) {
                links.left(on, id, now);
            }
            if let Some(p) = place {
                let on = self.assistant.last_on.entry(id.clone());
                on.or_default().clone_from(&p.machine);
            }
        }
        self.assistant.passed.extend(passed);
        // A list that changed nothing tells a note something too: where its session is.
        self.notes_placed();
    }

    fn notes_placed(&mut self) {
        let notes = self.assistant.notes.iter();
        let places: Vec<_> = notes.map(|n| self.placed(&n.item.session_id)).collect();
        let mut places = places.into_iter();
        let st = &mut self.assistant;
        let lost = |st: &State| st.notes.iter().filter(|n| n.lost).count();
        let before = lost(st);
        st.notes
            .retain_mut(|n| !places.next().flatten().is_some_and(|p| n.seen(&p)));
        if lost(st) > before {
            // One that was hidden needs its row.
            self.page_sync(Instant::now());
        }
    }

    /// What `n` says after its words. `short`: on a narrow line.
    pub(super) fn note_tail(&self, n: &Note, short: bool) -> String {
        let on = n.on();
        if n.lost {
            return format!("{on}, {MOVED}: not sent");
        }
        if n.machine.is_some() && self.assistant_session_of(&n.item).is_none() {
            return format!("{on}, which doesn't list the session now");
        }
        match short {
            true => on,
            false => format!("{on} · goes when it next starts"),
        }
    }

    /// The item under the cursor, where it has a lost note.
    pub(super) fn lost_here(&self) -> Option<i64> {
        self.assistant
            .here()
            .filter(|id| self.assistant.note_lost(*id))
    }

    /// `space` on lost notes: their words are the owner's draft again, before what is there.
    pub(super) fn take_lost(&mut self, id: i64) {
        let writable = self.page_can_write();
        let st = &mut self.assistant;
        let lost = st.notes.iter().filter(|n| n.item.id == id && n.lost);
        let (words, items): (Vec<_>, Vec<_>) =
            lost.map(|n| (n.text.clone(), n.item.clone())).unzip();
        st.notes.retain(|n| !(n.item.id == id && n.lost));
        if writable {
            self.say_open();
            self.assistant.write_before(words);
        } else if let Some(item) = items.into_iter().next() {
            // Its decision is closed: they go to the session as words that came back do.
            // What is written there, at however many questions, goes on after them.
            let mut words = words;
            if let Some(mut draft) = st.replies.remove(&id) {
                draft.drop_picks();
                let (now, kept) = draft.split();
                words.extend(now.has_typed().then(|| now.text()));
                st.replies.extend(kept.map(|r| (id, r)));
            }
            let text = words.join("\n");
            let back = Returned {
                words: Words {
                    reply: Reply::own((*item).clone(), &text),
                    text,
                    anyway: None,
                    past: None,
                    fill: None,
                },
                item,
                reason: "the session moved".into(),
                force: false,
                unconfirmed: false,
                more: true,
                cant_say: false,
                taken_up: false,
            };
            st.returned.insert(id, back);
            self.say_open();
        }
        self.say_edited();
    }

    /// `x` on a note: the oldest lost one is cleared, with its words said once more; one that may
    /// still go is only taken off its row. Whether there was one.
    pub(super) fn clear_note(&mut self, now: Instant) -> bool {
        let Some(id) = self.assistant.here() else {
            return false;
        };
        let notes = &mut self.assistant.notes;
        let said = if let Some(n) = notes.iter().position(|n| n.item.id == id && n.lost) {
            let n = notes.remove(n);
            format!("cleared: \"{}\"", super::one_line(&n.text))
        } else {
            let mut on = None;
            for n in notes.iter_mut().filter(|n| n.item.id == id && n.shows()) {
                n.hidden = true;
                on = on.or(Some(n.machine.clone().unwrap_or("its machine".into())));
            }
            let Some(on) = on else {
                return false;
            };
            // A decision has no other line; words that wait there keep it.
            let words = self.assistant.taken_line(id);
            if let Some(p) = self.assistant.page.as_mut().filter(|_| !words) {
                p.order.retain(|x| *x != id);
            }
            format!("hidden here; {on} may still send it")
        };
        self.page_sync(now);
        self.set_status(said, false, now);
        true
    }

    fn assistant_returned(
        &mut self,
        id: i64,
        text: &str,
        reason: String,
        force: bool,
        unconfirmed: bool,
    ) {
        let settle = unconfirmed || reason == ALREADY;
        if self.assistant.answer_of(id).is_some() {
            let closed = reason == ALREADY;
            self.assistant.give_back(id, reason, force, unconfirmed);
            self.dialog_returned(id, closed);
        } else if let Some(item) = self.assistant.listed(id).cloned() {
            self.assistant.returned.insert(
                id,
                Returned {
                    reason: name_it(&reason, &item),
                    words: Words {
                        text: text.to_owned(),
                        reply: Reply::own(item.clone(), text),
                        anyway: None,
                        past: None,
                        fill: None,
                    },
                    item: Box::new(item),
                    force,
                    unconfirmed,
                    more: false,
                    cant_say: false,
                    taken_up: false,
                },
            );
        }
        // Whether it did arrive (a lost answer, or one that was sent twice).
        if settle && reason_is_checked(self.assistant.returned.get(&id)) {
            self.assistant.settle.push((id, text.to_owned()));
        }
    }

    /// The answers to `id`, back from their way, are in their dialog again where that is still open.
    fn dialog_returned(&mut self, id: i64, closed: bool) {
        let open = self
            .assistant
            .listed(id)
            .is_some_and(|i| i.resolution.is_none());
        let st = &mut self.assistant;
        let Some(r) = st.returned.get_mut(&id).filter(|_| open && !closed) else {
            return;
        };
        if let Some(f) = r.words.fill.take() {
            r.taken_up = true;
            self.dialog_back(*f, true);
        }
    }

    /// The question that is open in the session the y/n `c` is about, where the view knows it. Sent
    /// past the refusal, the words answer that one, whatever they were given to.
    pub(super) fn open_question(&self, c: &Confirm) -> Option<String> {
        self.asked_now(&self.assistant.returned.get(&c.id)?.item)
    }

    /// The question that is open in the session of `item` now, where the view knows it.
    fn asked_now(&self, item: &AItem) -> Option<String> {
        let s = self.assistant_session_of(item)?;
        let needs = s.info.needs.as_deref().filter(|_| needs_input(&s.info))?;
        let q = super::one_line(needs.strip_prefix("answer: ").unwrap_or(needs));
        (!q.is_empty()).then_some(q)
    }

    /// Where the words of `c` go past the refusal, and what they do there: the open question, if it is
    /// known, and the acts it names. None: it is the one they were for, and they do what they do for
    /// it (`asks`).
    fn elsewhere(&self, c: &Confirm, asks: Option<&Asks>) -> Option<(Option<String>, Asks)> {
        let Some(open) = self.open_question(c) else {
            return Some((None, Asks::default()));
        };
        let item = self.assistant.card_item();
        let prs = item.as_ref().map(|i| self.prs_of(i)).unwrap_or_default();
        // Allowing a command is no sign-off.
        let about = open.strip_prefix("approve ").unwrap_or(&open);
        let acts = asks::of_question(about, &c.text, &prs);
        let own = item.filter(|i| {
            let peek = self.assistant.card.as_ref().and_then(|c| c.peek.as_ref());
            super::brief::is_its_question(i, super::item_peek(i, peek), &open)
        });
        // The same words ("Continue?") may be asked about something else: what is done for sure has
        // to be in them.
        let sure = |all: &[Act]| all.iter().any(Act::is_named);
        let plain = asks.map_or(&[][..], |a| &a.acts);
        if own.is_some() && (sure(&acts) || !sure(plain)) {
            return None;
        }
        // Then it may be the decision's own as well, with its risk.
        let marks = own.and_then(|i| super::brief::red_mark(&i));
        let marks = marks.into_iter().collect();
        Some((Some(open), Asks { marks, acts }))
    }

    /// What `y` does, and whether that is what the answer does for its own question (`asks`).
    pub(super) fn anyway(&self, asks: Option<&Asks>) -> (Vec<(String, bool)>, bool) {
        let Some(c) = &self.assistant.confirm else {
            return (Vec::new(), false);
        };
        let Some((open, does)) = self.elsewhere(c, asks) else {
            let all = asks.map(|a| a.pieces(NAME_MOST, false));
            return (all.unwrap_or_default(), true);
        };
        // They are whole above.
        let words = cut_cols(&super::one_line(&c.text), 30);
        let text = match open {
            Some(q) => format!("answers \"{}\" with \"{words}\"", cut_cols(&q, 100)),
            None => format!("sends \"{words}\" to whatever it asks now"),
        };
        let does = does.pieces(NAME_MOST, false);
        ([(text, true)].into_iter().chain(does).collect(), false)
    }

    /// The same for the held row and the footer, once `y` was pressed: None where the answer does what
    /// it does for its own question.
    pub(super) fn anyway_held(&self, c: &Confirm, asks: Option<&Asks>) -> Option<Asks> {
        let (open, mut does) = self.elsewhere(c, asks)?;
        let text = match open {
            Some(q) => format!("answers \"{q}\""),
            None => "goes to whatever it asks now".to_owned(),
        };
        let act = Act {
            text,
            sure: true,
            asked: false,
            lasts: false,
        };
        does.acts.insert(0, act);
        Some(does)
    }

    /// The y/n that is asked: why the server wants a second thought. `own`: the question that is open
    /// is the one it was for, which the line above does not say.
    pub(super) fn asked_lines(&self, own: bool) -> Vec<String> {
        let Some(c) = &self.assistant.confirm else {
            return Vec::new();
        };
        // A reason that names the session needs no label before it.
        let lead = if c.reason.starts_with(&c.label) {
            String::new()
        } else {
            format!("{}: ", c.label)
        };
        let open = self.open_question(c).filter(|_| own);
        let open = open.map(|q| format!("It asks now: \"{}\"", cut_cols(&q, 100)));
        let send = format!("{lead}{}. Send anyway? y send · n cancel", c.reason);
        open.into_iter().chain([send]).collect()
    }

    /// Say that the answer to `id` came back: on its own line of its page, which takes neither
    /// the footer nor the keys from what is being written; elsewhere in the status line.
    fn assistant_came_back(&mut self, id: i64, text: &str, now: Instant) {
        let Some(r) = self.assistant.returned.get(&id) else {
            // Nothing here knows the item: the words are said once at least.
            self.set_status(
                format!("an answer was not sent: \"{}\"", super::one_line(text)),
                true,
                now,
            );
            return;
        };
        let (said, unconfirmed) = (r.said(), r.unconfirmed);
        let label = item_label(&r.item);
        let st = &self.assistant;
        if self.mode != ViewMode::Assistant {
            let text = if unconfirmed {
                format!(
                    "{label}: the answer may still be delivered: the server did not answer in \
                     time; check the session before answering again"
                )
            } else {
                format!("{label}: {said}. Answer it again from the Assistant mode (ctrl+n)")
            };
            self.set_status(text, true, now);
        } else if st.page_has(id) && !st.card_open() {
            self.page_came_back(id, now);
        } else {
            self.set_status(format!("{label}: {said}"), true, now);
        }
    }

    /// What the server says of an answer nobody confirmed: it has these words (`Some(true)`),
    /// it does not (`Some(false)`), or it could not be asked (`None`).
    pub fn assistant_settled(&mut self, id: i64, arrived: Option<bool>, now: Instant) {
        let Some(r) = self.assistant.returned.get_mut(&id) else {
            return;
        };
        match arrived {
            Some(true) => {
                let Some(r) = self.assistant.returned.remove(&id) else {
                    return;
                };
                let st = &mut self.assistant;
                // What was written there since is for its session, and its line stays open.
                let writes = st.field == Some(super::Field::Dialog(id));
                let sent = |w: &&str| !writes && r.words.text.contains(w);
                let more: Vec<String> = (st.fills.remove(&id).iter())
                    .flat_map(|f| f.words().filter(|w| !sent(w)).map(str::to_owned))
                    .collect();
                if !writes && st.replies.get(&id).is_some_and(Reply::has_words) {
                    // Beside what is there already.
                    let r = st.replies.get_mut(&id);
                    r.into_iter()
                        .for_each(|r| more.iter().for_each(|w| r.keep(w)));
                } else if writes || !more.is_empty() {
                    let mut own = Reply::own((*r.item).clone(), &more.join("\n"));
                    own.at = Some(0);
                    st.replies.insert(id, own);
                }
                if writes {
                    st.field = Some(super::Field::Say(id));
                }
                let same = (st.replies.get(&id)).is_some_and(|x| x.text() == r.words.text);
                if st.says_at(id) {
                    // More words for its session from now on: seen first.
                    st.enter_after =
                        Some((now + AGREE_AFTER, "your answer did arrive: look again"));
                } else if same {
                    // Taken up again and as they were: they are the session's now.
                    self.reply_words(id);
                }
                self.assistant.answered.push(Answered {
                    item: r.item,
                    words: r.words,
                    force: false,
                    more: r.more,
                    way: Way::Sending,
                    machine: None,
                    in_front: None,
                    before: None,
                    returned: None,
                });
                self.assistant_sent(id, now);
            }
            Some(false) => {
                r.unconfirmed = false;
                r.reason = ALREADY.to_owned();
            }
            None => {}
        }
    }

    /// The server has an answer to item `id` and keeps no text to tell whose: what became of the
    /// owner's stays unconfirmed, and is not asked about again.
    pub fn assistant_cant_say(&mut self, id: i64) {
        if let Some(r) = self.assistant.returned.get_mut(&id) {
            r.cant_say = true;
        }
    }

    /// Words in the dialog of a decision that closed are words to its session.
    pub(super) fn dialogs_close(&mut self) {
        let st = &mut self.assistant;
        let Some(ov) = &st.overview else {
            return;
        };
        let listed: Vec<i64> = (ov.needs_you.iter())
            .chain(&ov.to_check)
            .chain(&ov.jobs)
            .map(|i| i.id)
            .collect();
        let profile = st.fetched.as_ref().and_then(|(_, p, _)| p.clone());
        let here = |i: &AItem| profile.as_ref().is_none_or(|p| *p == i.profile);
        let gone = |id: &i64| !listed.contains(id);
        let out = |id: &i64| st.answered.iter().any(|a| a.item.id == *id);
        (st.shown).retain(|id, _| !gone(id) || out(id) || st.returned.contains_key(id));
        let closed: Vec<i64> = (st.fills.iter())
            .filter(|(id, f)| here(&f.item) && gone(id))
            .map(|(id, _)| *id)
            .collect();
        for id in closed {
            let Some(f) = st.fills.remove(&id) else {
                continue;
            };
            let mut words: Vec<String> = f.words().map(str::to_owned).collect();
            let back = st.returned.get_mut(&id);
            if st.field == Some(super::Field::Dialog(id)) {
                // The line that is being written stays open, on the same words.
                let own = f.slot().map(|s| s.words.clone()).unwrap_or_default();
                if let Some(at) = words.iter().position(|w| w == own.text.trim()) {
                    words.remove(at);
                }
                let mut r = Reply::new((*f.item).clone(), &[]);
                r.of[0].words = own;
                r.at = Some(0);
                if let Some(back) = back {
                    words.retain(|w| !says(&back.words.text, w));
                    back.taken_up = false;
                    back.words.fill = Some(Box::new(f));
                }
                words.iter().for_each(|w| r.keep(w));
                st.replies.insert(id, r);
                st.field = Some(super::Field::Say(id));
                continue;
            }
            if back.is_none() && !words.is_empty() && !st.replies.contains_key(&id) {
                let r = Reply::own((*f.item).clone(), &words.join("\n"));
                st.replies.insert(id, r);
                continue;
            }
            // Beside an answer that came back, which has its own line, and what is written there.
            let sent = back.as_ref().map(|r| r.words.text.clone());
            let item = (*f.item).clone();
            if let Some(r) = back {
                r.taken_up = false;
                // For when it is asked again.
                r.words.fill = Some(Box::new(f));
            }
            let more = |w: &&String| !sent.as_ref().is_some_and(|t| says(t, w));
            for w in words.iter().filter(more) {
                let r = st.replies.entry(id);
                r.or_insert_with(|| Reply::new(item.clone(), &[])).keep(w);
            }
        }
    }

    /// After a fetch: forget the sent answers it no longer lists an item for (but those the open
    /// page shows), let an item the server lists again be open again, and ask about the answers
    /// nobody confirmed whose item is gone.
    pub(super) fn assistant_answers_seen(&mut self, seq: u64) {
        let listed: Vec<i64> = self
            .assistant
            .overview
            .iter()
            .flat_map(|ov| ov.needs_you.iter().chain(&ov.to_check))
            .map(|i| i.id)
            .collect();
        let st = &mut self.assistant;
        let profile = st.fetched.as_ref().and_then(|(_, p, _)| p.clone());
        let page: Vec<i64> = st.page.iter().flat_map(|p| p.order.clone()).collect();
        st.answered.retain(|a| match a.way {
            Way::Sent { asked, .. } => {
                if listed.contains(&a.item.id) {
                    seq <= asked
                } else {
                    // A session's row has its own words again after the next fetch.
                    page.contains(&a.item.id) || (a.item.id < 0 && seq <= asked)
                }
            }
            _ => true,
        });
        self.dialogs_close();
        let st = &mut self.assistant;
        // Its line stays open with what is written on it, also while that is nothing.
        let writes = match st.field {
            Some(super::Field::Say(id)) => Some(id),
            _ => None,
        };
        // What is ticked for a decision that closed is done with; the owner's own words never are.
        st.replies.retain(|id, r| {
            let here = profile.as_ref().is_none_or(|p| *p == r.item.profile);
            if *id < 0 || !here || listed.contains(id) {
                return true;
            }
            r.drop_picks();
            r.has_words() || writes == Some(*id)
        });
        let ask: Vec<(i64, String)> = st
            .returned
            .iter()
            .filter(|(id, r)| r.unconfirmed && !r.cant_say && !listed.contains(id))
            .map(|(id, r)| (*id, r.words.text.clone()))
            .collect();
        for a in ask {
            if !st.settle.contains(&a) {
                st.settle.push(a);
            }
        }
        // What came back for a decision that is listed again, and words to it, are in its dialog.
        let back = st.returned.iter().filter(|(_, r)| r.words.fill.is_some());
        for id in back.map(|(id, _)| *id).collect::<Vec<_>>() {
            self.dialog_returned(id, false);
        }
        let st = &self.assistant;
        let kept = st.replies.iter();
        let kept = kept.filter(|(id, r)| (r.has_words() && r.ask.is_none()) || st.says_at(**id));
        let again = kept.filter_map(|(id, _)| st.listed(*id).cloned());
        for i in again.collect::<Vec<_>>() {
            if let Some(f) = self.dialog_fill(&i) {
                let (given, asleep) = (f.given, f.asleep);
                self.dialog_back(f, asleep);
                if let Some(f) = self.assistant.fills.get_mut(&i.id) {
                    f.given = given;
                }
            }
        }
        let st = &mut self.assistant;
        // Nothing is typed where nothing would keep it.
        st.field
            .take_if(|f| matches!(f, super::Field::Say(id) if !st.replies.contains_key(id)));
    }

    /// What an answered decision says after `you said "…"`; its last part is a key when it can
    /// be taken back. `short`: a narrow page.
    pub(super) fn answer_tail(&self, a: &Answered, short: bool, now: Instant) -> (String, bool) {
        match &a.way {
            Way::Held {
                now: true, waits, ..
            } if !waits => ("sending…".into(), false),
            Way::Held { waits: true, .. } => ("waits for the move".into(), true),
            Way::Held { due, .. } => {
                let with = if a.goes_named() { WITH_ITS } else { "" };
                (format!("{with}{}", sends_in(*due, now)), true)
            }
            Way::Sending => ("sending…".into(), false),
            Way::Sent { at, .. } => {
                let mut t = format!("sent {}", clock(*at));
                if !short {
                    let s = self.assistant_session_of(&a.item);
                    let again = s.is_some_and(|s| work_group(&s.info) == Group::Working);
                    let done = s.and_then(|s| s.info.finished_at);
                    t.push_str(match again {
                        true => " · working again",
                        false if done.is_some_and(|d| d > *at) || self.asked_since(a, *at) => {
                            " · went on"
                        }
                        false => " · not picked up yet",
                    });
                }
                (t, false)
            }
        }
    }

    /// Whether the session of `a` asked something else after `at`.
    fn asked_since(&self, a: &Answered, at: u64) -> bool {
        let st = &self.assistant;
        let listed = st.overview.iter().flat_map(|ov| ov.items());
        let mut all = listed.chain(st.answered.iter().map(|a| &*a.item));
        all.any(|i| i.session_id == a.item.session_id && i.id != a.item.id && i.created_at > at)
    }
}

/// Whether the server can say what became of `r`: an item's answer is recorded with the item,
/// further words are not.
fn reason_is_checked(r: Option<&Returned>) -> bool {
    r.is_some_and(|r| !r.more)
}
