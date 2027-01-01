//! What is answered on a question's page in the browser ([`ask_page`]), as the list's page shows it: its row
//! has the answer from the moment that Send is pressed. And the other way round, what was answered here, for
//! the page in the browser.
//!
//! [`ask_page`]: super::super::ask_page

use std::time::Instant;

use pooltime_plugin::Question;
use tokio::sync::watch;

use super::super::app::App;
use super::{Asks, Go, Held, HeldState, Key, Reply, Send};

/// An answer from a page in the browser.
#[derive(Clone, Debug)]
pub struct FromWeb {
    /// Another one for each answer.
    pub id: String,
    /// The list that the question is on; `None` for a session's dialog.
    pub list: Option<String>,
    pub key: Key,
    pub picked: Option<usize>,
    pub words: Option<String>,
    /// The answer to a dialog, and its questions.
    pub reply: Option<Reply>,
    pub questions: Vec<Question>,
}

/// An answer that was given here.
#[derive(Clone, Debug, PartialEq)]
pub struct Here {
    /// The list of a question that is on one.
    pub list: Option<String>,
    pub key: Key,
    pub said: String,
    /// Whoever asked has it.
    pub arrived: bool,
}

impl Here {
    /// Whether it is to question `key`, of `list` where it is on one.
    pub fn is(&self, list: Option<&str>, key: &Key) -> bool {
        self.key == *key && self.list.as_deref() == list
    }
}

impl App {
    /// An answer is on its way from a page in the browser: no other is taken here meanwhile.
    pub(in crate::fleet::view) fn web_goes(&mut self, a: FromWeb) {
        let open = self.lists.page.as_ref().map(|p| p.list.clone());
        let Some(list) = a.list.or(open) else {
            // No page is open: one that opens now is not to ask for it.
            if let Key::Dialog(_, id) = a.key {
                if self.lists.given.insert(id) {
                    self.lists.web.insert(a.id);
                }
            }
            return;
        };
        // One that was given here at the same moment goes its own way.
        if (self.lists.held.iter()).any(|h| h.key == a.key && h.list == list) {
            return;
        }
        let asks = (a.reply.as_ref()).map(|r| Asks::new(&r.session, a.questions, true));
        self.lists.held.push(Held {
            list: list.clone(),
            key: a.key.clone(),
            picked: a.picked,
            words: a.words,
            draft: None,
            shown: serde_json::Value::Null,
            reply: a.reply,
            asks,
            tried: None,
            for_good: false,
            due: Instant::now(),
            state: HeldState::Sending,
            go: None,
            web: Some(a.id),
        });
        if let Some(p) = self.lists.page.as_mut().filter(|p| p.list == list) {
            // It closes, and what was being written there goes on in the field.
            p.elsewhere = Some(a.key);
        }
        self.page_sync();
    }

    fn held_web(&mut self, id: &str) -> Option<&mut Held> {
        let mut all = self.lists.held.iter_mut();
        all.find(|h| h.web.as_deref() == Some(id))
    }

    /// It can't be handed over now, and is tried again; with `back` it can still be taken back.
    pub(in crate::fleet::view) fn web_waits(&mut self, id: &str, back: bool) {
        if let Some(h) = self.held_web(id) {
            h.state = HeldState::Waiting;
            h.tried = (!back).then(|| h.tried.unwrap_or_else(Instant::now));
        }
    }

    /// It is tried again now.
    pub(in crate::fleet::view) fn web_again(&mut self, id: &str) {
        if let Some(h) = self.held_web(id) {
            h.state = HeldState::Sending;
        }
    }

    /// The owner takes back here what they answered to `key` in the browser. `false`: it goes just now.
    pub(super) fn web_taken_back(&mut self, key: &Key) -> bool {
        let Some(id) = self.held(key).and_then(|h| h.web.clone()) else {
            return true;
        };
        if self.pages.as_ref().is_some_and(|p| !p.take_back(&id)) {
            return false;
        }
        // Its pictures are only in the browser.
        if let Some(words) = self.held_web(&id).and_then(|h| h.words.as_mut()) {
            *words = without_pictures(words);
        }
        true
    }

    /// It was not taken: the question waits again.
    pub(in crate::fleet::view) fn web_back(&mut self, a: &FromWeb) {
        let its = |h: &Held| h.web.as_ref() == Some(&a.id);
        self.lists.held.retain(|h| !its(h));
        if let (true, Key::Dialog(_, id)) = (self.lists.web.remove(&a.id), &a.key) {
            self.lists.given.remove(id);
        }
        self.page_sync();
    }

    /// `who` has the answer, in the list of this `rev` for a question on one. `None`: it was to something
    /// that no list's page has.
    pub(in crate::fleet::view) fn web_arrived(
        &mut self,
        who: &str,
        a: Option<FromWeb>,
        rev: u64,
        now: Instant,
    ) {
        if self.lists.page.is_none() || a.is_none() {
            self.set_done(
                format!("{} has your answer", super::super::model::plain(who)),
                now,
            );
        }
        let Some(a) = a else {
            return;
        };
        self.lists.web.remove(&a.id);
        let Some((list, key)) = self
            .held_web(&a.id)
            .map(|h| (h.list.clone(), h.key.clone()))
        else {
            if let Key::Dialog(_, id) = &a.key {
                self.lists.given.insert(id.clone());
                let asks = (a.reply.as_ref()).map(|r| Asks::new(&r.session, a.questions, true));
                self.lists.answered(&a.key, asks.as_ref(), now);
            }
            return self.lists_changed();
        };
        let sent = Send {
            list,
            key,
            picked: a.picked,
            words: a.words,
            shown: serde_json::Value::Null,
            reply: a.reply,
            tried: None,
            due: now,
            go: watch::channel(Go::Back).1,
        };
        self.answer_sent(&sent, Ok(rev), now);
    }

    /// What was answered here and the fleet may not have yet.
    pub(in crate::fleet::view) fn answered_here(&self) -> Vec<Here> {
        let l = &self.lists;
        let held = l.held.iter().filter(|h| h.web.is_none()).map(|h| {
            let option = |p: usize| h.shown["options"][p - 1]["label"].as_str();
            let picked = h.picked.and_then(option).map(str::to_owned);
            let said = h.reply.as_ref().map(|r| r.text.clone());
            Here {
                list: matches!(h.key, Key::Asked(_)).then(|| h.list.clone()),
                key: h.key.clone(),
                said: said.or(picked).or(h.words.clone()).unwrap_or_default(),
                arrived: matches!(h.state, HeldState::Sent(_)),
            }
        });
        let told = l.page.iter().flat_map(|p| &p.told);
        let told = told.filter_map(|(key, (own, said))| {
            let given = matches!(key, Key::Dialog(_, id) if l.given.contains(id));
            (*own && given).then(|| Here {
                list: None,
                key: key.clone(),
                said: said.clone(),
                arrived: true,
            })
        });
        held.chain(told).collect()
    }
}

/// An answer's words without what stands there for a picture that no machine has yet.
fn without_pictures(words: &str) -> String {
    let tag = |l: &str| {
        let n = l.strip_prefix("[Image #").and_then(|l| l.strip_suffix(']'));
        n.is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
    };
    let kept: Vec<&str> = words.lines().filter(|l| !tag(l)).collect();
    kept.join("\n")
}
