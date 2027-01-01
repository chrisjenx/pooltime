//! The reply in the peek box belongs to the session it was begun for. When the cursor goes to another
//! one it is put away, and it is there again once the cursor is back.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde::{Deserialize, Serialize};

use super::app::{edit_op, is_newline, referenced, within, Action, App, Status};
use super::images::{self, Images};
use super::input::Input;
use crate::fleet::proto::{FleetSession, Snapshot};

/// Without a key for this long the owner has seen that the box closed on the reply being typed.
const PAUSE: Duration = Duration::from_secs(2);

/// The replies that were begun, but for the one in [`App::reply`].
#[derive(Default)]
pub(super) struct Replies {
    /// The session that [`App::reply`] is for.
    of: Option<String>,
    away: HashMap<String, (Input, Images)>,
    /// The session whose reply line is on the screen: a prompt that comes up doesn't take that away
    /// while something is typed there.
    pub(super) up: Option<String>,
    /// What ctrl+y brings back in [`App::reply`], when that came along from another session's, with
    /// the images it names.
    carried: (String, Images),
    /// What was taken away last in any of them, with the images it names: that comes along.
    cut: (String, Images),
    /// The session whose reply was being typed when the list moved the cursor away, and when a key
    /// for it came last: the rest of the words still goes there.
    rest: Option<(String, Instant)>,
    /// The job (machine, profile, id) of each session that has one here, as it was listed last.
    jobs: HashMap<String, (String, Option<String>, String)>,
    /// Those on their way, the oldest first.
    sent: Vec<Sent>,
    /// What came back of each session's, and stands in its reply until that is sent or taken away.
    back: HashMap<String, Back>,
    /// How many were sent.
    count: u64,
    /// What the peek box showed last.
    pub(super) drawn: RefCell<Option<Shown>>,
    /// The plan that was there when each session's reply was begun.
    begun: HashMap<String, String>,
}

/// A session in the peek box, and the plan of it that could be read there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Shown {
    pub session: String,
    pub plan: Option<String>,
}

/// A reply on its way.
struct Sent {
    n: u64,
    session: String,
    name: String,
    text: String,
    images: Images,
    /// The plan it was for.
    plan: Option<String>,
}

/// A reply that was not delivered.
struct Back {
    /// The last one's, of several.
    n: u64,
    /// How its session's reply began when it was put back.
    text: String,
    why: Status,
}

/// What came of a reply.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Ended {
    /// The session has it, or its machine will give it to the session. With what is to be said.
    Arrived(String, bool),
    /// It was not delivered, or nobody knows, and why.
    Back(String),
}

/// A reply for the version that takes this one's place.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Kept {
    pub text: String,
    /// What ctrl+y brings back.
    pub cut: String,
    pub images: Images,
    /// Why it was not delivered; empty for one that was only begun.
    pub why: String,
    /// The plan that was there when it was begun.
    pub plan: Option<String>,
}

impl Replies {
    fn begins(&mut self, on: Shown) {
        match on.plan {
            Some(plan) => self.begun.insert(on.session, plan),
            None => self.begun.remove(&on.session),
        };
    }
}

impl App {
    /// Make [`App::reply`] the one of the session under the cursor.
    pub(super) fn reply_follow(&mut self) {
        let on = self.selected_session().map(|s| s.info.session_id.clone());
        let Some(on) = on.filter(|on| self.replies.of.as_ref() != Some(on)) else {
            return;
        };
        if let Some(before) = self.replies.of.replace(on.clone()) {
            let own = self.reply_worth();
            let reply = std::mem::take(&mut self.reply);
            let images = std::mem::take(&mut self.reply_images);
            let killed = reply.killed();
            let cut = (killed.to_owned(), referenced(killed, images.clone()));
            if !killed.is_empty() && cut != self.replies.carried {
                self.replies.cut = cut;
            }
            if own {
                self.replies.away.insert(before, (reply, images));
            }
        }
        if let Some(its) = self.replies.away.remove(&on) {
            (self.reply, self.reply_images) = its;
            self.replies.carried = Default::default();
        } else if self.reply.is_empty() && self.reply.killed().is_empty() {
            // To a session that has nothing of its own, what ctrl+y brings back comes along.
            self.replies.carried = self.replies.cut.clone();
            let (killed, images) = self.replies.cut.clone();
            (self.reply, self.reply_images) = (Input::after(killed), images);
        }
    }

    /// The sessions that something is typed for.
    pub(super) fn replies_begun(&self) -> Vec<&str> {
        let away = self.replies.away.iter();
        let away = away.filter(|(_, (i, _))| !i.is_empty()).map(|(id, _)| id);
        let on = self.replies.of.iter().filter(|_| !self.reply.is_empty());
        away.chain(on).map(String::as_str).collect()
    }

    /// Whether [`App::reply`] has anything of its session's own.
    fn reply_worth(&self) -> bool {
        let killed = self.reply.killed();
        let (text, images) = &self.replies.carried;
        let carried = || killed == text && referenced(killed, self.reply_images.clone()) == *images;
        !self.reply.is_empty() || (!killed.is_empty() && !carried())
    }

    /// [`Self::reply_follow`] after something else than the owner's own move may have put the cursor on
    /// another session. The box closes on a reply being typed, and the rest of the words still goes to
    /// that reply ([`Self::reply_rest`]), not to the session that is there now.
    pub(super) fn reply_left(&mut self, now: Instant) {
        let on = self.selected_session().map(|s| &s.info.session_id);
        let moved = on != self.replies.of.as_ref();
        let typing = self.replies.up.is_some() && !self.reply.is_empty();
        let was = self.replies.of.clone().filter(|_| moved && typing);
        self.reply_follow();
        if let Some(was) = was {
            self.peek = false;
            self.replies.up = None;
            self.replies.rest = Some((was, now));
            let why = "the list changed: the reply you began is kept with its session";
            self.set_status(why, true, now);
        }
    }

    /// The reply that the words being typed belong to, though its box was closed.
    pub(super) fn reply_of_rest(&mut self, now: Instant) -> Option<(&mut Input, &mut Images)> {
        let (id, at) = self.replies.rest.as_mut()?;
        if !within(Some(*at), now, PAUSE) {
            self.replies.rest = None;
            return None;
        }
        *at = now;
        if self.replies.of.as_ref() == Some(id) {
            return Some((&mut self.reply, &mut self.reply_images));
        }
        let its = self.replies.away.entry(id.clone()).or_default();
        Some((&mut its.0, &mut its.1))
    }

    /// Whether typed words still go to a reply whose box was closed.
    pub(super) fn reply_rest_on(&self) -> bool {
        self.replies.rest.is_some()
    }

    /// The owner went on to something else.
    pub(super) fn reply_rest_over(&mut self) {
        self.replies.rest = None;
    }

    /// Whether `key` was one of the words for a reply whose box was closed just now. `Enter` and `Esc`
    /// were for that box as well, and do nothing.
    pub(super) fn reply_rest(&mut self, key: KeyEvent, now: Instant) -> bool {
        let Some((input, _)) = self.reply_of_rest(now) else {
            return false;
        };
        let other = KeyModifiers::CONTROL | KeyModifiers::ALT;
        let plain = !key.modifiers.intersects(other);
        match (key.code, edit_op(key)) {
            _ if is_newline(key) => input.insert('\n'),
            (_, Some(op)) => op(input),
            (KeyCode::Char(c), _) if plain => input.insert(c),
            (KeyCode::Enter | KeyCode::Tab | KeyCode::Esc, _) if plain => {}
            // An image to paste, which goes there too ([`App::add_image`]).
            (KeyCode::Char('v'), _) if key.modifiers == KeyModifiers::CONTROL => return false,
            // On in the list.
            _ => {
                self.reply_rest_over();
                return false;
            }
        }
        true
    }

    /// [`Self::reply_rest`] for pasted text.
    pub(super) fn reply_rest_paste(&mut self, text: &str, now: Instant) {
        if let Some((input, _)) = self.reply_of_rest(now) {
            input.paste(text, false);
        }
    }

    /// `next` comes in the place of the list: a session that has another id there keeps its reply, also
    /// when it was out of the list meanwhile.
    pub(super) fn reply_ids(&mut self, next: &Snapshot) {
        let all = || next.sessions.iter().chain(&next.offline_sessions);
        // What was only taken away goes with its session.
        self.replies.away.retain(|id, (input, _)| {
            let mut listed = self.snap.sessions.iter().chain(all());
            !input.is_empty() || listed.any(|s| s.info.session_id == *id)
        });
        let ids = self.replies.away.keys().chain(&self.replies.of);
        let ids = ids.chain(self.replies.sent.iter().map(|s| &s.session));
        let ids: Vec<String> = ids.cloned().collect();
        let r = &mut self.replies;
        r.jobs.retain(|id, _| ids.contains(id));
        for id in ids {
            let was = self.snap.sessions.iter();
            let was = was.filter(|s| s.info.session_id == id && !s.info.job_id.is_empty());
            for s in was {
                let job = (
                    s.machine.clone(),
                    s.info.profile.clone(),
                    s.info.job_id.clone(),
                );
                self.replies.jobs.insert(id.clone(), job);
            }
            if all().any(|s| s.info.session_id == id) {
                continue;
            }
            let Some((machine, profile, job)) = self.replies.jobs.get(&id) else {
                continue;
            };
            let is = all().find(|s| {
                s.machine == *machine && s.info.profile == *profile && s.info.job_id == *job
            });
            if let Some(s) = is {
                self.reply_id(&id, s.info.session_id.clone());
            }
        }
    }

    /// The session `from` is listed as `to` now.
    pub(super) fn reply_id(&mut self, from: &str, to: String) {
        let r = &mut self.replies;
        for s in r.sent.iter_mut().filter(|s| s.session == from) {
            s.session.clone_from(&to);
        }
        // One that has a reply of its own keeps that.
        if r.of.as_ref() == Some(&to) || r.away.get(&to).is_some_and(|(i, _)| !i.is_empty()) {
            return;
        }
        let rest = r.rest.as_mut().map(|(id, _)| id);
        for id in [r.of.as_mut(), r.up.as_mut(), rest].into_iter().flatten() {
            if id == from {
                id.clone_from(&to);
            }
        }
        if let Some(its) = r.begun.remove(from) {
            r.begun.insert(to.clone(), its);
        }
        if let Some(its) = r.back.remove(from) {
            r.back.insert(to.clone(), its);
        }
        if let Some(its) = r.away.remove(from) {
            r.away.insert(to, its);
        }
    }

    /// Every reply that was begun, by its session, for the version that takes this one's place.
    pub(super) fn replies_kept(&self) -> HashMap<String, Kept> {
        let kept = |id: &str, i: &Input, images: &Images| Kept {
            text: i.text.clone(),
            cut: i.killed().to_owned(),
            images: images.clone(),
            why: (self.replies.back.get(id)).map_or_else(String::new, |b| b.why.text.clone()),
            plan: self.replies.begun.get(id).cloned(),
        };
        let away = self.replies.away.iter();
        let away = away.map(|(id, (i, m))| (id.clone(), kept(id, i, m)));
        let mut all: HashMap<_, _> = away.collect();
        if let Some(of) = self.replies.of.as_ref().filter(|_| self.reply_worth()) {
            all.insert(of.clone(), kept(of, &self.reply, &self.reply_images));
        }
        all
    }

    pub(super) fn replies_restore(&mut self, kept: HashMap<String, Kept>) {
        let input = |text: &str, cut| {
            let mut i = Input::after(cut);
            i.set(text);
            i
        };
        let failed = kept.iter().filter(|(_, k)| !k.why.is_empty());
        let failed = failed.map(|(id, k)| {
            let back = Back {
                n: 0,
                text: k.text.clone(),
                why: said(k.why.clone(), Instant::now()),
            };
            (id.clone(), back)
        });
        self.replies.back = failed.collect();
        let begun = kept.iter();
        let begun = begun.filter_map(|(id, k)| Some((id.clone(), k.plan.clone()?)));
        self.replies.begun = begun.collect();
        let all = kept.into_iter();
        let all = all.map(|(id, k)| (id, (input(&k.text, k.cut), k.images)));
        self.replies.away = all.collect();
    }

    /// The plan of `s` that the open reply is for, if any. `Err`: why it isn't sent, for the owner to look
    /// again: a yes to one plan must not go to another one that came up meanwhile, nor to one that
    /// was not on the screen, and none of them is a message.
    pub(super) fn reply_plan(&mut self, s: &FleetSession) -> Result<Option<String>, String> {
        let now = Shown {
            session: s.info.session_id.clone(),
            plan: s.info.plan.as_ref().map(|p| p.id.clone()),
        };
        let name = &s.info.name;
        if now.plan.is_some() && *self.replies.drawn.borrow() != Some(now.clone()) {
            return Err(format!(
                "not sent: the plan of {name} isn't on the screen; open the session to answer it"
            ));
        }
        if self.replies.begun.get(&now.session) == now.plan.as_ref() {
            return Ok(now.plan);
        }
        let why = match now.plan {
            Some(_) => {
                format!("not sent: {name} shows another plan than before; enter again to answer it")
            }
            None => format!(
                "not sent: that plan of {name} is over; enter again to send it as a message"
            ),
        };
        self.replies.begins(now);
        Err(why)
    }

    /// After a key or a paste: with a reply that was `empty` before, one is begun.
    pub(super) fn reply_begins(&mut self, empty: bool) {
        let drawn = self.replies.drawn.borrow().clone();
        // Not when the cursor went to a session that has one.
        let its = drawn.filter(|d| self.replies.of.as_ref() == Some(&d.session));
        if let (Some(d), true) = (its, empty && !self.reply.is_empty()) {
            self.replies.begins(d);
        }
    }

    /// `text` goes to `s` now. The number to say with what became of it ([`Self::reply_ended`]).
    pub(super) fn reply_sent(&mut self, s: &FleetSession, text: &str, images: &Images) -> u64 {
        let r = &mut self.replies;
        r.count += 1;
        r.sent.push(Sent {
            n: r.count,
            session: s.info.session_id.clone(),
            name: s.info.name.clone(),
            text: text.to_owned(),
            images: images.clone(),
            plan: r.begun.get(&s.info.session_id).cloned(),
        });
        r.count
    }

    /// Whether one is on its way.
    pub(super) fn reply_going(&self) -> bool {
        !self.replies.sent.is_empty()
    }

    /// What became of the reply `n`. One that was not delivered stands in its session's reply again,
    /// before what was typed there since.
    pub(super) fn reply_ended(&mut self, n: u64, ended: Ended, now: Instant) {
        let sent = &mut self.replies.sent;
        let sent = (sent.iter().position(|s| s.n == n)).map(|at| sent.remove(at));
        let (why, sent) = match (ended, sent) {
            (Ended::Arrived(said, error), _) => return self.set_status(said, error, now),
            (Ended::Back(why), None) => return self.set_status(why, true, now),
            (Ended::Back(why), Some(sent)) => (format!("{why} · your reply is kept"), sent),
        };
        let r = &mut self.replies;
        // Its words are for that one, whatever was begun there since.
        r.begins(Shown {
            session: sent.session.clone(),
            plan: sent.plan,
        });
        let (input, images) = match r.of.as_ref() == Some(&sent.session) {
            true => (&mut self.reply, &mut self.reply_images),
            false => {
                let its = r.away.entry(sent.session.clone()).or_default();
                (&mut its.0, &mut its.1)
            }
        };
        if input.is_empty() {
            // Ctrl+Y may bring those back too.
            *images = referenced(input.killed(), std::mem::take(images));
        }
        let (text, its) = images::after(sent.text, sent.images, images);
        images.extend(its);
        // Of several that come back, the one that was sent first stays first.
        let before = r.back.remove(&sent.session);
        let before = before.filter(|b| input.text.starts_with(&b.text));
        let (at, n, text_back) = match before {
            None => (0, n, text.clone()),
            Some(b) if b.n < n => (b.text.len(), n, format!("{}\n{text}", b.text)),
            Some(b) => (0, b.n, format!("{text}\n{}", b.text)),
        };
        input.put_line(at, &text);
        let back = Back {
            n,
            text: text_back,
            why: said(why.clone(), now),
        };
        r.back.insert(sent.session, back);
        self.set_status(why, true, now);
    }

    /// `action` can't be done, and why.
    pub(super) fn refused(&mut self, action: Action, why: String, now: Instant) {
        match action {
            Action::Reply(s, text, images, _) => {
                let n = self.reply_sent(&s, &text, &images);
                self.reply_ended(n, Ended::Back(why), now);
            }
            // They are still there.
            Action::Remove(all) => {
                let ids: Vec<_> = all.into_iter().map(|s| s.info.session_id).collect();
                self.change_refused(&ids, why, now);
            }
            _ => self.set_status(why, true, now),
        }
    }

    /// Why the reply in the open box was not delivered.
    pub(super) fn reply_back(&self) -> Option<&Status> {
        let on = self.replies.of.as_ref()?;
        let open = self.peek && self.ask.is_none() && !self.reply.is_empty();
        self.replies.back.get(on).filter(|_| open).map(|b| &b.why)
    }

    /// After a key: a reply that was sent or taken away has nothing more to say.
    pub(super) fn reply_done(&mut self) {
        let r = &mut self.replies;
        r.back.retain(|id, _| match r.of.as_ref() == Some(id) {
            true => !self.reply.is_empty(),
            false => r.away.get(id).is_some_and(|(i, _)| !i.is_empty()),
        });
    }

    /// A line for each reply that was sent and not delivered as far as anyone knows, for when the view
    /// is quit: with its words, which are nowhere else then.
    pub(super) fn replies_unsent(&self) -> Vec<String> {
        // Nothing in it may reach the terminal as a control.
        let plain = |l: String| -> String {
            let shown = |c: &char| *c == '\n' || !c.is_control();
            l.chars().filter(shown).collect()
        };
        let kept = self.replies_kept();
        let back = kept.values().filter(|k| !k.why.is_empty());
        let back = back.map(|k| {
            let why = k.why.trim_end_matches(" · your reply is kept");
            format!("pooltime: {why}. You wrote: {}", k.text)
        });
        let going = self.replies.sent.iter().map(|s| {
            let Sent { name, text, .. } = s;
            format!("pooltime: no word yet whether {name} has your reply. You wrote: {text}")
        });
        back.chain(going).map(plain).collect()
    }
}

fn said(text: String, at: Instant) -> Status {
    let error = true;
    Status {
        text,
        error,
        good: false,
        at,
    }
}
