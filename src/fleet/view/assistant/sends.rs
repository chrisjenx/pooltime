//! The owner's answers on their way: held for a few seconds so a wrong one can be taken back,
//! then sent, then confirmed by the server, or back with their words and why. An answer is in
//! exactly one of these places, and only the server's own answer makes it "sent".

use std::time::{Duration, Instant};

use super::reply::Reply;
use super::{clock, item_label, AItem, App, State, ViewMode, AGREE_AFTER};
use crate::fleet::view::app::Action;
use crate::fleet::view::model::{move_under_way, state_group, Group};

/// How long an answer given on a project's page waits before it goes: `u` takes it back.
pub(super) const HOLD: Duration = Duration::from_secs(5);

/// The words of an answer, with the answers at their questions they are made from and what
/// sending the ticked ones does ([`Reply::asks`]). Kept with the words wherever they go, so words
/// that come back are at their questions, and ask again before they go again.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Words {
    pub text: String,
    pub reply: Reply,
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
    /// The answer that was sent before these further words: its line is back when they are
    /// taken back.
    pub before: Option<Box<Answered>>,
    /// These words had come back before: taken back again, they are where they were.
    pub returned: Option<Box<Returned>>,
}

/// Words that a machine has and could not wake their session for: they go when that next starts, so
/// they are never sent again from here. A note is on its own: it goes only when its session was seen
/// to run on that machine, when a copy of its words was delivered, or when the owner clears it.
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
    /// The number of the snapshot there was then ([`App::set_snapshot`]): what that says of the
    /// session is older than this.
    pub seen: u64,
    /// The notes whose words were copied into it.
    pub copies: Vec<u64>,
}

impl Note {
    /// Where it is queued.
    pub fn on(&self) -> String {
        let on = self.machine.as_deref().unwrap_or("its machine");
        format!("queued on {on}")
    }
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

/// The reason of an answer the server did not confirm in time.
pub const UNCONFIRMED: &str = "not confirmed: no answer from the fleet server";
/// The reason of an answer to an item that has one.
pub const ALREADY: &str = "already answered";

/// `the session has moved on` with the session's name in it.
fn name_it(reason: &str, item: &AItem) -> String {
    match reason.strip_prefix("the session ") {
        Some(rest) if !item.name.is_empty() => format!("{} {rest}", item.name),
        _ => reason.to_owned(),
    }
}

/// What a note says once its session is gone from the machine that has it.
const NOT_THERE: &str = "but the session is no longer there";

impl State {
    /// The notes of item `id`, oldest first.
    pub(super) fn notes_of(&self, id: i64) -> impl Iterator<Item = &Note> {
        self.notes.iter().filter(move |n| n.item.id == id)
    }

    pub(super) fn noted(&self, id: i64) -> bool {
        self.notes_of(id).next().is_some()
    }

    /// Whether item `id` was answered here.
    pub(super) fn taken(&self, id: i64) -> bool {
        self.answer_of(id).is_some() || self.noted(id)
    }

    /// Whether the words of note `note` are in a draft, or in one that is on its way or came back.
    pub(super) fn copied(&self, note: u64) -> bool {
        let sent = (self.answered.iter()).filter(|a| !a.way.there());
        let all = (self.replies.values())
            .chain(sent.map(|a| &a.words.reply))
            .chain(self.returned.values().map(|r| &r.words.reply));
        all.into_iter().any(|r| r.copies().contains(&note))
            || self.notes.iter().any(|n| n.copies.contains(&note))
    }

    /// The notes `ids`, and those that were copied into them.
    pub(super) fn with_copies(&self, mut ids: Vec<u64>) -> Vec<u64> {
        let mut at = 0;
        while let Some(id) = ids.get(at).copied() {
            at += 1;
            let of = self.notes.iter().filter(|n| n.id == id);
            let more: Vec<u64> = of.flat_map(|n| n.copies.clone()).collect();
            ids.extend(more);
        }
        ids
    }

    /// The words of the notes `ids` were delivered, and so were the copies in them.
    fn drop_notes(&mut self, ids: Vec<u64>) {
        let ids = self.with_copies(ids);
        self.notes.retain(|n| !ids.contains(&n.id));
    }

    /// The answer to item `id`, when the owner gave one that is held, on its way or sent.
    pub(super) fn answer_of(&self, id: i64) -> Option<&Answered> {
        self.answered.iter().find(|a| a.item.id == id)
    }

    /// Item `id` as the lists have it now.
    pub(super) fn listed(&self, id: i64) -> Option<&AItem> {
        let ov = self.overview.as_ref()?;
        ov.needs_you
            .iter()
            .chain(&ov.to_check)
            .chain(&ov.handled)
            .find(|i| i.id == id)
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

    /// The answers to send now: each held one that is due, after a last look at its item. One
    /// whose item is no longer open goes back with its words instead. Called on every turn of
    /// the view's loop.
    pub fn assistant_tick(&mut self, now: Instant) -> Vec<Action> {
        self.notes_seen();
        let mut out: Vec<Action> = std::mem::take(&mut self.assistant.settle)
            .into_iter()
            .map(|(id, text)| Action::AssistantSettle { id, text })
            .collect();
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
            let machine = s.map(|s| s.machine.clone());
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
            out.push(if asks {
                Action::AssistantAsk(id)
            } else if more {
                Action::AssistantSay {
                    id,
                    session_id,
                    text,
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
            // Session text: nothing in it may reach the terminal as a control.
            l.chars().filter(|c| !c.is_control()).collect::<String>()
        };
        // As they are now, where they were taken up again.
        let up = |id: &i64| (st.replies.get(id)).filter(|r| r.answers() > 0);
        (st.returned.iter())
            .map(|(id, r)| {
                let why = (!r.unconfirmed).then_some(r.reason.as_str());
                let text = up(id).map_or_else(|| r.words.text.clone(), Reply::text);
                line(&r.item, &text, why)
            })
            .chain((st.replies.iter()).filter_map(|(id, r)| {
                let own = r.has_typed() && !st.returned.contains_key(id);
                let kept = r.kept().iter().filter_map(|g| g.typed()).map(str::to_owned);
                let text: Vec<String> = own.then(|| r.text()).into_iter().chain(kept).collect();
                let why = Some("you had not sent it");
                (!text.is_empty()).then(|| line(&r.item, &text.join(" "), why))
            }))
            .chain(
                (st.starts.iter())
                    .filter(|(_, i)| !i.text.trim().is_empty())
                    .map(|((_, project), i)| {
                        let words = super::one_line(&i.text);
                        let l = format!("pooltime: not started in {project}: \"{words}\".");
                        l.chars().filter(|c| !c.is_control()).collect()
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
                let l = match self.note_lost(n) {
                    true => {
                        format!("pooltime: not sent to {name}: \"{words}\" ({on}, {NOT_THERE}).")
                    }
                    false => format!(
                        "pooltime: {on} for {name}: \"{words}\". It goes when that session next \
                         starts."
                    ),
                };
                l.chars().filter(|c| !c.is_control()).collect()
            }))
            .chain(st.asks_unsent())
            .collect()
    }

    /// The server has the answer to item `id`.
    pub fn assistant_sent(&mut self, id: i64, now: Instant) {
        let (at, asked) = (self.wall_ms(), self.assistant.asked);
        let st = &mut self.assistant;
        // The line shows on the page it was given on; elsewhere the footer says it.
        let shown = self.mode == ViewMode::Assistant && st.page_has(id) && !st.card_open();
        let mut name = None;
        if let Some(a) = st.answered.iter_mut().find(|a| a.item.id == id) {
            a.way = Way::Sent { at, asked };
            a.before = None;
            a.returned = None;
            // What was copied into it is with the session now.
            let copies = a.words.reply.copies();
            name = Some(a.item.name.clone());
            if !a.more {
                let key = (a.item.profile.clone(), a.item.project.clone());
                st.tally.entry(key).or_insert((0, at)).0 += 1;
            }
            st.drop_notes(copies);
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
        let seen = self.snaps;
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
            copies: a.words.reply.copies(),
            item: a.item,
            text: a.words.text,
            machine: a.machine,
            at,
            seen,
        };
        let said = format!("{}: {}", item_label(&note.item), note.on());
        st.notes.push(note);
        if self.mode != ViewMode::Assistant || !self.assistant.writing() {
            let text = format!("{said}, which could not wake it: goes when it next starts");
            self.set_status(text, false, now);
        }
    }

    /// Forget the notes whose session was seen to run where they are: its machine has sent them.
    fn notes_seen(&mut self) {
        let (sessions, snaps) = (&self.snap.sessions, self.snaps);
        // One the view didn't know the machine of is where the session is next seen.
        for n in (self.assistant.notes.iter_mut()).filter(|n| n.machine.is_none()) {
            let s = (sessions.iter()).find(|s| s.info.session_id == n.item.session_id);
            n.machine = s.map(|s| s.machine.clone());
        }
        let gone = self.assistant.notes.iter().filter(|n| {
            let s = (sessions.iter()).find(|s| s.info.session_id == n.item.session_id);
            let runs = s.is_some_and(|s| {
                let i = &s.info;
                n.machine.as_ref() == Some(&s.machine)
                    && s.offline_since.is_none()
                    && (i.status.is_some() || state_group(i) == Group::Working)
            });
            runs && snaps > n.seen
        });
        let gone = gone.map(|n| n.id).collect();
        self.assistant.drop_notes(gone);
    }

    /// Whether the machine that has `n` no longer has its session: it can't go from there. (One the
    /// view never saw may be there all the same.)
    pub(super) fn note_lost(&self, n: &Note) -> bool {
        let s = self.assistant_session_of(&n.item);
        (n.machine.as_ref()).is_some_and(|on| s.is_none_or(|s| s.machine != *on))
    }

    /// What `n` says after its words, and whether it is lost. `short`: on a narrow line.
    pub(super) fn note_tail(&self, n: &Note, short: bool) -> (String, bool) {
        let lost = self.note_lost(n);
        let mut t = n.on();
        if lost {
            t.push_str(&format!(", {NOT_THERE}"));
        } else if !short {
            t.push_str(" · goes when it next starts");
        }
        if self.assistant.copied(n.id) {
            t.push_str(" · copied");
        }
        (t, lost)
    }

    /// The notes under the cursor that are lost.
    pub(super) fn lost_here(&self) -> Vec<&Note> {
        let id = self.assistant.here();
        let all = id.into_iter().flat_map(|id| self.assistant.notes_of(id));
        all.filter(|n| self.note_lost(n)).collect()
    }

    /// Whether `space` copies one of those.
    pub(super) fn lost_to_copy(&self) -> bool {
        (self.lost_here().iter()).any(|n| !self.assistant.copied(n.id))
    }

    /// Copy the lost notes under the cursor into what is being written there, before what there is.
    pub(super) fn copy_lost(&mut self) {
        let st = &self.assistant;
        let new = self.lost_here().into_iter().filter(|n| !st.copied(n.id));
        let (ids, words): (Vec<u64>, Vec<String>) = new.map(|n| (n.id, n.text.clone())).unzip();
        if !ids.is_empty() {
            self.assistant.write_before(words, ids);
            self.say_edited();
        }
    }

    /// `x`: clear the oldest lost note under the cursor. Its words are said once more.
    pub(super) fn clear_lost(&mut self, now: Instant) {
        let Some((id, text)) = (self.lost_here().first()).map(|n| (n.id, n.text.clone())) else {
            return;
        };
        self.assistant.notes.retain(|n| n.id != id);
        self.page_sync(now);
        let text = format!("cleared: \"{}\"", super::one_line(&text));
        self.set_status(text, false, now);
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
            self.assistant.give_back(id, reason, force, unconfirmed);
        } else if let Some(item) = self.assistant.listed(id).cloned() {
            self.assistant.returned.insert(
                id,
                Returned {
                    reason: name_it(&reason, &item),
                    words: Words {
                        text: text.to_owned(),
                        reply: Reply::own(item.clone(), text),
                    },
                    item: Box::new(item),
                    force,
                    unconfirmed,
                    more: false,
                    cant_say: false,
                },
            );
        }
        // Whether it did arrive (a lost answer, or one that was sent twice).
        if settle && reason_is_checked(self.assistant.returned.get(&id)) {
            self.assistant.settle.push((id, text.to_owned()));
        }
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
        // What is ticked for a decision that closed is done with; the owner's own words never are.
        st.replies.retain(|id, r| {
            let here = profile.as_ref().is_none_or(|p| *p == r.item.profile);
            if *id < 0 || !here || listed.contains(id) {
                return true;
            }
            r.drop_picks();
            r.has_words()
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
                let left = due
                    .saturating_duration_since(now)
                    .as_millis()
                    .div_ceil(1000);
                (format!("sends in {left}s"), true)
            }
            Way::Sending => ("sending…".into(), false),
            Way::Sent { at, .. } => {
                let mut t = format!("sent {}", clock(*at));
                if !short {
                    let again = self.assistant_session_of(&a.item).is_some_and(|s| {
                        super::super::model::state_group(&s.info)
                            == super::super::model::Group::Working
                    });
                    t.push_str(if again {
                        " · working again"
                    } else {
                        " · not picked up yet"
                    });
                }
                (t, false)
            }
        }
    }
}

/// Whether the server can say what became of `r`: an item's answer is recorded with the item,
/// further words are not.
fn reason_is_checked(r: Option<&Returned>) -> bool {
    r.is_some_and(|r| !r.more)
}
