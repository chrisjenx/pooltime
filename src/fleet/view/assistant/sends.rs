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
    /// The machine `on` has it and could not wake the session: it goes when that next starts, so it
    /// is never sent again from here.
    Queued {
        on: String,
        /// The number of the snapshot there was then ([`App::set_snapshot`]): what that says of
        /// the session is older than this.
        seen: u64,
    },
}

impl Way {
    /// Whether it is with the session's machine: what follows is more words.
    pub fn there(&self) -> bool {
        matches!(self, Way::Sent { .. } | Way::Queued { .. })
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
    /// The answer that was sent before these further words: its line is back when they are
    /// taken back.
    pub before: Option<Box<Answered>>,
    /// These words had come back before: taken back again, they are where they were.
    pub returned: Option<Box<Returned>>,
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

/// Where words are queued for a session the view does not know the machine of.
const ITS_MACHINE: &str = "its machine";

/// What a queued answer says once its session is gone from the machine that has it.
fn lost_says(way: &Way) -> String {
    let on = match way {
        Way::Queued { on, .. } => on,
        _ => ITS_MACHINE,
    };
    format!("queued on {on}, but the session is no longer there")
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

impl State {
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
        self.queued_seen();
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
            .chain(st.answered.iter().filter_map(|a| {
                let Way::Queued { on, .. } = &a.way else {
                    return None;
                };
                let words = super::one_line(&a.words.text);
                let name = match a.item.name.as_str() {
                    "" => "a session",
                    name => name,
                };
                let l = match self.queued_lost(a) {
                    true => format!(
                        "pooltime: not sent to {name}: \"{words}\" ({}).",
                        lost_says(&a.way)
                    ),
                    false => format!(
                        "pooltime: queued on {on} for {name}: \"{words}\". It goes when that \
                         session next starts."
                    ),
                };
                Some(l.chars().filter(|c| !c.is_control()).collect())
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

    /// The machine has the answer to item `id` and could not wake its session.
    pub fn assistant_queued(&mut self, id: i64, now: Instant) {
        let a = self.assistant.answer_of(id);
        let Some(item) = a.map(|a| a.item.clone()) else {
            return;
        };
        let machine = self.assistant_session_of(&item).map(|s| s.machine.clone());
        let on = machine.unwrap_or_else(|| ITS_MACHINE.to_owned());
        let seen = self.snaps;
        let said = format!("{}: queued on {on}", item_label(&item));
        let st = &mut self.assistant;
        if let Some(a) = st.answered.iter_mut().find(|a| a.item.id == id) {
            // Words that are queued there already go with these.
            if let Some(b) = a.before.take() {
                if matches!(b.way, Way::Queued { .. }) {
                    a.words.text = format!("{}\n{}", b.words.text, a.words.text);
                }
            }
            a.way = Way::Queued { on, seen };
            a.before = None;
            a.returned = None;
        }
        if self.mode != ViewMode::Assistant || !self.assistant.writing() {
            let text = format!("{said}, which could not wake it: goes when it next starts");
            self.set_status(text, false, now);
        }
    }

    /// Forget the queued answers whose session runs where they are: its machine has sent them.
    fn queued_seen(&mut self) {
        let (sessions, snaps) = (&self.snap.sessions, self.snaps);
        self.assistant.answered.retain(|a| {
            let Way::Queued { on, seen } = &a.way else {
                return true;
            };
            let s = (sessions.iter()).find(|s| s.info.session_id == a.item.session_id);
            let runs = s.is_some_and(|s| {
                let i = &s.info;
                (s.machine == *on || on == ITS_MACHINE)
                    && s.offline_since.is_none()
                    && (i.status.is_some() || state_group(i) == Group::Working)
            });
            !(runs && snaps > *seen)
        });
    }

    /// Whether `a` is queued on a machine that no longer has its session: it can't go from there.
    pub(super) fn queued_lost(&self, a: &Answered) -> bool {
        let Way::Queued { on, .. } = &a.way else {
            return false;
        };
        let s = self.assistant_session_of(&a.item);
        // One the view never saw may be there all the same.
        on != ITS_MACHINE && s.is_none_or(|s| s.machine != *on)
    }

    /// The answer under the cursor where it is such a one.
    pub(super) fn lost_here(&self) -> Option<i64> {
        let st = &self.assistant;
        let id = st.here().or(match st.page.as_ref()?.cursor.as_ref()? {
            super::Sel::Item(id) => Some(*id),
            _ => None,
        })?;
        let a = st.answer_of(id)?;
        self.queued_lost(a).then_some(id)
    }

    /// Take the lost answer `id` off its row: its words are the owner's to send again.
    pub(super) fn lost_take_up(&mut self, id: i64, now: Instant) {
        let st = &mut self.assistant;
        let Some(n) = st.answered.iter().position(|a| a.item.id == id) else {
            return;
        };
        let a = st.answered.remove(n);
        let reason = lost_says(&a.way);
        // More that was written since goes on after them.
        let more = st.replies.remove(&id).filter(Reply::has_typed);
        let text = [Some(a.words.text), more.map(|r| r.text())];
        let text = text.into_iter().flatten().collect::<Vec<_>>().join("\n");
        // As the owner's own: the question they may have answered is closed.
        let reply = Reply::own((*a.item).clone(), &text);
        st.returned.insert(
            id,
            Returned {
                item: a.item,
                words: Words { text, reply },
                reason,
                force: false,
                unconfirmed: false,
                more: true,
                cant_say: false,
            },
        );
        self.take_up(id, now);
    }

    /// Clear the lost answer `id`. Its words are said once more.
    pub(super) fn lost_clear(&mut self, id: i64, now: Instant) {
        let st = &mut self.assistant;
        let Some(n) = st.answered.iter().position(|a| a.item.id == id) else {
            return;
        };
        let a = st.answered.remove(n);
        let text = format!("cleared: \"{}\"", super::one_line(&a.words.text));
        self.page_sync(now);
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
            Way::Queued { .. } if self.queued_lost(a) => (lost_says(&a.way), false),
            Way::Queued { on, .. } => (format!("queued on {on} · goes when it next starts"), false),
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
