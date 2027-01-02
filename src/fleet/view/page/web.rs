//! What is answered on a question's page in the browser ([`ask_page`]), as the list's page shows it: its row
//! has the answer from the moment that Send is pressed. And the other way round, what was answered here, for
//! the page in the browser.
//!
//! [`ask_page`]: super::super::ask_page

use std::time::Instant;

use pooltime_plugin::Question;
use tokio::sync::watch;

use super::super::app::App;
use super::super::ask_page::Waiting;
use super::super::model::plain;
use super::rows::Builder;
use super::{Asks, Go, Held, HeldState, Key, Reply, Send};
use crate::fleet::list::state::State;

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
            if a.key.session().is_some() && self.lists.given.insert(a.key.clone(), None).is_none() {
                self.lists.web.insert(a.id, a.key);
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
        if let Some(key) = self.lists.web.remove(&a.id) {
            self.lists.given.remove(&key);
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
        // It may go by another key by now.
        let given = self.lists.web.remove(&a.id);
        let Some((list, key)) = self
            .held_web(&a.id)
            .map(|h| (h.list.clone(), h.key.clone()))
        else {
            let key = given.unwrap_or(a.key);
            if key.session().is_some() {
                self.lists.give(key.clone(), a.reply.as_ref(), now);
                let asks = (a.reply.as_ref()).map(|r| Asks::new(&r.session, a.questions, true));
                self.lists.answered(&key, asks.as_ref(), now);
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

    /// What stands under "Needs you" on the assistant's page that is open, in its order, with the list of that
    /// page: where a page in the browser goes on to.
    pub(in crate::fleet::view) fn waiting_here(&self) -> Option<(String, Vec<Waiting>)> {
        let p = self.lists.page.as_ref()?;
        let read = p.read.as_ref()?;
        let open = |k: &Key| self.waits(k) && self.held(k).is_none();
        let mut all = Vec::new();
        for r in p.rows.iter().filter(|r| open(&r.key)) {
            // One whose machine is away can't be answered before that is back.
            let away = matches!(self.shut_now(&r.key), Some(super::Shut::Offline(_)));
            // Not a board's: its row is the session's, whatever it asks, so its next question would not be told
            // from the one just answered.
            let of = p.in_browser(&r.key);
            all.push(Waiting {
                key: Some(r.key.clone()),
                of: of.filter(|_| !away),
                title: r.title.clone(),
            });
        }
        let only = |title: String| Waiting {
            key: None,
            of: None,
            title,
        };
        for n in p.changes.iter().filter(|n| open(&Key::Change(**n))) {
            let title = read.whole.changes.get(n).map(|c| plain(&c.why));
            all.extend(title.map(only));
        }
        let mut b = Builder::new(self, p, read, (100, 100, 50), Instant::now(), {
            let since = crate::util::now_ms().saturating_sub(read.at);
            read.now.saturating_add(since)
        });
        b.counts();
        let over = |n: &u64| p.is_settled(*n) || b.only_stays(*n);
        for n in b.at_state(State::Pass).into_iter().filter(|n| !over(n)) {
            let title = read.whole.requests.get(&n).map(|r| plain(&r.title));
            all.extend(title.map(only));
        }
        match b.at_state(State::Close).iter().filter(|n| !over(n)).count() {
            0 => {}
            1 => all.push(only("A finished request to close".into())),
            n => all.push(only(format!("{n} finished requests to close"))),
        }
        Some((p.list.clone(), all))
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
        let given = told.filter(|(key, (own, _))| *own && l.given.contains_key(*key));
        let told = given.map(|(key, (_, said))| Here {
            list: None,
            key: key.clone(),
            said: said.clone(),
            arrived: true,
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
