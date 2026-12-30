//! The reply in the peek box belongs to the session it was begun for. When the cursor goes to another
//! one it is put away, and it is there again once the cursor is back.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde::{Deserialize, Serialize};

use super::app::{edit_op, is_newline, referenced, within, App};
use super::images::Images;
use super::input::Input;
use crate::fleet::proto::Snapshot;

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
}

/// A reply for the version that takes this one's place.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Kept {
    pub text: String,
    /// What ctrl+y brings back.
    pub cut: String,
    pub images: Images,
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
        if let Some(its) = r.away.remove(from) {
            r.away.insert(to, its);
        }
    }

    /// Every reply that was begun, by its session, for the version that takes this one's place.
    pub(super) fn replies_kept(&self) -> HashMap<String, Kept> {
        let kept = |i: &Input, images: &Images| Kept {
            text: i.text.clone(),
            cut: i.killed().to_owned(),
            images: images.clone(),
        };
        let away = self.replies.away.iter();
        let mut all: HashMap<_, _> = away.map(|(id, (i, m))| (id.clone(), kept(i, m))).collect();
        if let Some(of) = self.replies.of.as_ref().filter(|_| self.reply_worth()) {
            all.insert(of.clone(), kept(&self.reply, &self.reply_images));
        }
        all
    }

    pub(super) fn replies_restore(&mut self, kept: HashMap<String, Kept>) {
        let input = |text: &str, cut| {
            let mut i = Input::after(cut);
            i.set(text);
            i
        };
        let all = kept.into_iter();
        let all = all.map(|(id, k)| (id, (input(&k.text, k.cut), k.images)));
        self.replies.away = all.collect();
    }
}
