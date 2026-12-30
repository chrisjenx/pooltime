//! The reply in the peek box belongs to the session it was begun for. When the cursor goes to another
//! one it is put away, and it is there again once the cursor is back.

use std::collections::HashMap;
use std::time::Instant;

use super::app::{referenced, App};
use super::images::Images;
use super::input::Input;
use crate::fleet::proto::Snapshot;

/// The replies that were begun, but for the one in [`App::reply`].
#[derive(Default)]
pub(super) struct Replies {
    /// The session that [`App::reply`] is for.
    of: Option<String>,
    away: HashMap<String, (Input, Images)>,
    /// The session whose reply line is on the screen: a prompt that comes up doesn't take that away
    /// while something is typed there.
    pub(super) up: Option<String>,
}

impl App {
    /// Make [`App::reply`] the one of the session under the cursor. Whether one that was begun was put
    /// away for that.
    pub(super) fn reply_follow(&mut self) -> bool {
        let on = self.selected_session().map(|s| s.info.session_id.clone());
        let Some(on) = on.filter(|on| self.replies.of.as_ref() != Some(on)) else {
            return false;
        };
        let before = self.replies.of.replace(on.clone());
        let begun = before.filter(|_| !self.reply.is_empty());
        let put_away = begun.is_some();
        if let Some(before) = begun {
            // What ctrl+y brings back goes along, with the images it names.
            let next = Input::after(self.reply.killed().to_owned());
            let reply = std::mem::replace(&mut self.reply, next);
            let images = std::mem::take(&mut self.reply_images);
            self.reply_images = referenced(self.reply.killed(), images.clone());
            self.replies.away.insert(before, (reply, images));
        }
        if let Some(its) = self.replies.away.remove(&on) {
            (self.reply, self.reply_images) = its;
        }
        put_away
    }

    /// [`Self::reply_follow`] after the list, not the owner, may have moved the cursor: the box closes
    /// on a reply being typed, so that the rest of it doesn't go to the session that is there now.
    pub(super) fn reply_left(&mut self, now: Instant) {
        let typing = self.peek && self.replies.up.is_some();
        if self.reply_follow() && typing {
            self.peek = false;
            self.replies.up = None;
            let why = "the list changed: the reply you began is kept with its session";
            self.set_status(why, true, now);
        }
    }

    /// `next` comes in the place of the list: a session that has another id there keeps its reply.
    pub(super) fn reply_ids(&mut self, next: &Snapshot) {
        let all = || next.sessions.iter().chain(&next.offline_sessions);
        let mut moved = Vec::new();
        for id in self.replies.away.keys().chain(&self.replies.of) {
            if all().any(|s| s.info.session_id == *id) {
                continue;
            }
            let was = self.snap.sessions.iter().find(|s| s.info.session_id == *id);
            let Some(was) = was.filter(|s| !s.info.job_id.is_empty()) else {
                continue;
            };
            let is = all().find(|s| {
                s.machine == was.machine
                    && s.info.profile == was.info.profile
                    && s.info.job_id == was.info.job_id
            });
            moved.extend(is.map(|s| (id.clone(), s.info.session_id.clone())));
        }
        for (from, to) in moved {
            self.reply_id(&from, to);
        }
    }

    /// The session `from` is listed as `to` now.
    pub(super) fn reply_id(&mut self, from: &str, to: String) {
        let r = &mut self.replies;
        for id in [&mut r.of, &mut r.up].into_iter().flatten() {
            if id == from {
                id.clone_from(&to);
            }
        }
        if let Some(its) = r.away.remove(from) {
            r.away.insert(to, its);
        }
    }

    /// Every reply that was begun, by its session, for the version that takes this one's place.
    pub(super) fn replies_kept(&self) -> HashMap<String, (String, Images)> {
        let kept = |i: &Input, images: &Images| (i.text.clone(), images.clone());
        let away = self.replies.away.iter();
        let mut all: HashMap<_, _> = away.map(|(id, (i, m))| (id.clone(), kept(i, m))).collect();
        if let Some(of) = self.replies.of.as_ref().filter(|_| !self.reply.is_empty()) {
            all.insert(of.clone(), kept(&self.reply, &self.reply_images));
        }
        all
    }

    pub(super) fn replies_restore(&mut self, kept: HashMap<String, (String, Images)>) {
        let input = |text: String| {
            let mut i = Input::default();
            i.set(&text);
            i
        };
        let kept = kept.into_iter();
        self.replies.away = kept.map(|(id, (t, m))| (id, (input(t), m))).collect();
    }
}
