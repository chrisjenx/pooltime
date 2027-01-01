//! The owner's press on what is finished: "fine, close it", or "fine, go on" where more comes after their
//! step. It goes at once, and its row says so for a while, in which `enter` takes it back.

use std::time::{Duration, Instant};

use serde_json::Value;

use super::super::app::{within, Action, App};
use super::super::model::plain;
use super::{data, Do, Open, Page, Read, Spot, TOO_SOON};
use crate::fleet::list::state::{State, Stood};
use crate::fleet::list::work::number;
use crate::fleet::list::Group;
use crate::fleet::retry;

/// How long a row says that it was closed just now; and the most while the cursor is on it: after that
/// the assistant may have been told, and then it can't be taken back.
const SHOWN: Duration = Duration::from_secs(8);
const MOST: Duration = Duration::from_secs(60);

/// What the server is asked for.
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    /// Request `n` is fine, as it was `shown`.
    Fine { list: String, n: u64, shown: Value },
    /// It is not: what was said of `to`, itself or a part of it, is taken back.
    Back { list: String, n: u64, to: u64 },
}

impl Ask {
    /// The path after the list's, and what goes with it.
    pub fn call(&self) -> (&str, String, Value) {
        match self {
            Ask::Fine { list, n, shown } => {
                let body = serde_json::json!({ "shown": shown });
                (list, format!("requests/R{n}/close"), body)
            }
            Ask::Back { list, to, .. } => (
                list,
                format!("requests/R{to}/reopen"),
                serde_json::json!({}),
            ),
        }
    }
}

/// How it is with a press.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Is {
    Going,
    /// The server has it: in the list of this `rev`.
    There(u64),
    /// It is being taken back; with the `rev` once it was.
    Back(Option<u64>),
}

/// A request that was said to be fine here.
#[derive(Clone, Debug)]
pub(super) struct Fine {
    /// The group in which its row stays meanwhile.
    pub state: State,
    /// What the press was to, for the way back.
    to: u64,
    at: Instant,
    is: Is,
}

impl Fine {
    /// What its row says: the word for what was done, and the rest.
    pub fn says(&self, now: Instant) -> (&'static str, &'static str) {
        let done = match self.state {
            State::Close => "closed",
            _ => "passed",
        };
        match self.is {
            Is::Back(_) => ("", "taking it back…"),
            _ if within(Some(self.at), now, MOST) => (done, " just now"),
            _ => (done, ""),
        }
    }
}

/// What a press on a request does.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Offer {
    pub closes: bool,
    /// How many of its parts are closed with it.
    pub parts: usize,
    /// The part that the press is to, where it isn't to the whole.
    pub part: Option<String>,
    /// What comes after their step.
    pub then: Option<String>,
}

/// What a press on request `n` of `read` does, which stands so. `None`: there is none.
pub(super) fn offer(read: &Read, n: u64, s: &Stood) -> Option<Offer> {
    let press = s.press.as_ref()?;
    let closes = match s.state? {
        State::Close => true,
        State::Pass => false,
        _ => return None,
    };
    let items = press["items"].as_array();
    let others = items.into_iter().flatten().filter(|i| of(i) != Some(n));
    let parts = others.clone().count();
    let part = others.clone().next().filter(|_| !closes);
    let on = part.and_then(of).unwrap_or(n);
    let part = part.and_then(|i| i["title"].as_str()).map(plain);
    let then = next(read, on).filter(|_| !closes);
    Some(Offer {
        closes,
        parts: if closes { parts } else { 0 },
        part,
        then,
    })
}

/// What comes in request `n` after the first step of theirs that hasn't passed.
pub(super) fn next(read: &Read, n: u64) -> Option<String> {
    let r = read.whole.requests.get(&n)?;
    let mut later = read.whole.stages_of(n).into_iter();
    later.find(|x| x.group == Group::Yours && !r.passed.contains_key(&x.name))?;
    later.next().map(|x| plain(&x.name))
}

impl Offer {
    /// What the press says.
    pub fn label(&self) -> String {
        match (self.closes, &self.then) {
            (true, _) => "Fine, close it".into(),
            (false, Some(then)) => format!("Fine, go on to {then}"),
            (false, None) => "Fine, go on".into(),
        }
    }

    /// What it is to, where that is more or less than the request.
    pub fn more(&self) -> String {
        match (self.parts, &self.part) {
            (0, None) => String::new(),
            (0, Some(part)) => format!("only its part {part}"),
            (1, _) => "with its part".into(),
            (n, _) => format!("with its {n} parts"),
        }
    }
}

/// The request that an item of a press is about.
fn of(item: &Value) -> Option<u64> {
    number('R', item["request"].as_str()?).ok()
}

impl Page {
    /// The bottom line on a row that only wants their yes.
    pub(super) fn press_says(&self, app: &App, n: u64, short: bool) -> Vec<String> {
        let say = |long: &str, brief: &str| if short { brief } else { long }.to_owned();
        let Some(o) = app.offers(n) else {
            return Vec::new();
        };
        let more = match o.more() {
            more if more.is_empty() || short => String::new(),
            more => format!(", {more}"),
        };
        let fine = match (o.closes, short) {
            (true, _) => "1 fine, close it".to_owned(),
            (false, true) => "1 fine, go on".to_owned(),
            (false, false) => format!("1 {}", o.label().replacen("Fine", "fine", 1)),
        };
        let opens = match self.open == Some(Open::Request(n)) {
            true => say("↓ for what else you can do", "↓ more"),
            false => say("enter opens it", "enter: open"),
        };
        vec![
            format!("{fine}{more}"),
            say("2 something is missing", "2 not yet"),
            opens,
            say("opt+↑↓ next part", "opt+↑↓ part"),
            say("tab for the chat", "tab: chat"),
        ]
    }

    /// Whether they dealt with the finished request `n` here, which the list may not say yet: it is fine, or
    /// they said what is missing.
    pub(super) fn is_settled(&self, n: u64) -> bool {
        let mut said = self.words.said.iter();
        self.fine.contains_key(&n) || said.any(|s| s.missing && s.about == Some(n))
    }

    pub(super) fn can_press(&self, app: &App, n: u64) -> bool {
        app.offers(n).is_some()
    }

    /// The bottom line on a row that they said is fine.
    pub(super) fn back_says(&self, app: &App, n: u64, short: bool) -> Vec<String> {
        let say = |long: &str, brief: &str| if short { brief } else { long }.to_owned();
        let back = match self.fine.get(&n).map(|f| f.is) {
            Some(Is::Back(_)) => "it is being taken back".to_owned(),
            _ => "enter takes it back".to_owned(),
        };
        // The keys are of the next row, and this one says so.
        let next = self
            .below()
            .filter(|n| app.offers(*n).is_some_and(|o| o.closes));
        let next = next.map(|_| {
            let all = "↓ the next one: 1 fine, close it · 2 something is missing";
            say(all, "↓ the next one")
        });
        let chat = say("tab for the chat", "tab: chat");
        [Some(back), next, Some(chat)]
            .into_iter()
            .flatten()
            .collect()
    }

    /// The request in the row under the cursor's.
    fn below(&self) -> Option<u64> {
        let spots = self.view.spots.borrow();
        let at = spots.iter().position(|(s, _)| *s == self.at)?;
        match spots.get(at + 1)?.0 {
            Spot::Request(n) => Some(n),
            _ => None,
        }
    }

    /// Request `n` goes to where it belongs now, though the cursor is among the rows.
    pub(super) fn unpin(&mut self, n: u64) {
        if let Some(all) = self.pinned.get_mut() {
            all.retain(|(m, _)| *m != n);
        }
    }

    /// An empty line for what is missing goes once the cursor is elsewhere.
    pub(super) fn missing_left(&mut self) {
        let Some(n) = self.missing else {
            return;
        };
        let wrote = self.words.tell.get(&n).is_some_and(|i| !i.is_empty());
        if self.at != Spot::Tell(n) && !wrote {
            self.missing = None;
        }
    }

    /// The request that the cursor is on or in, but not while they write about it.
    pub(super) fn on_request(&self) -> Option<u64> {
        match self.at {
            Spot::Request(n) | Spot::On(n, _) | Spot::Link(n, _) | Spot::Drop(n) => Some(n),
            Spot::Fine(n) | Spot::Missing(n) => Some(n),
            _ => None,
        }
    }
}

impl App {
    /// What a press on request `n` does now.
    pub(super) fn offers(&self, n: u64) -> Option<Offer> {
        let (p, read) = (self.lists.page.as_ref()?, self.page_read()?);
        if p.is_settled(n) || !data::stands_by_server(read) {
            return None;
        }
        offer(read, n, data::states(self, read, read.now).get(&n)?)
    }

    /// `1` or `2` on a request that only wants their yes. `None`: the key is not for that.
    pub(super) fn press_digit(&mut self, c: char, now: Instant) -> Option<Action> {
        let p = self.page();
        if p.find.is_some() || p.behind.is_some() || p.dropping.is_some() || p.digit.is_some() {
            return None;
        }
        let n = p.on_request()?;
        if p.is_settled(n) && matches!(c, '1' | '2') {
            return Some(Action::None);
        }
        let state = data::states(self, self.page_read()?, self.page_read()?.now)
            .remove(&n)?
            .state;
        if !matches!(state, Some(State::Close | State::Pass)) {
            return None;
        }
        match c {
            '1' => Some(self.press_fine(n, now)),
            '2' => {
                self.say_missing(n);
                Some(Action::None)
            }
            _ => None,
        }
    }

    /// Request `n` is fine.
    pub(super) fn press_fine(&mut self, n: u64, now: Instant) -> Action {
        let Some(read) = self.page_read() else {
            return Action::None;
        };
        let by_server = data::stands_by_server(read);
        let stood = data::states(self, read, read.now).remove(&n);
        let pressed = stood.and_then(|s| Some((s.press?, s.state?)));
        let p = self.page();
        let Some((press, state)) = pressed.filter(|_| by_server) else {
            p.note(
                match by_server {
                    true => "not yet: the assistant reads first what you said last",
                    false => "closing needs a newer fleet server: say below that it is fine",
                },
                now,
            );
            return Action::None;
        };
        if within(p.left, now, TOO_SOON) {
            p.note("not done: the rows moved, press again", now);
            return Action::None;
        }
        p.words.failed = None;
        let to = of(&press["items"][0]).unwrap_or(n);
        let fine = Fine {
            state,
            to,
            at: now,
            is: Is::Going,
        };
        p.fine.insert(n, fine);
        (p.open, p.missing) = (None, None);
        p.at = Spot::Request(n);
        let list = p.list.clone();
        Action::Page(Do::Press(Ask::Fine {
            list,
            n,
            shown: press,
        }))
    }

    /// It is not fine after all. `None`: nothing was said of it here.
    pub(super) fn press_back(&mut self, n: u64, now: Instant) -> Option<Action> {
        let p = self.page();
        let f = p.fine.get_mut(&n)?;
        let Is::There(_) = f.is else {
            if f.is == Is::Going {
                p.note("it is on its way: enter again", now);
            }
            return Some(Action::None);
        };
        f.is = Is::Back(None);
        let to = f.to;
        let list = p.list.clone();
        Some(Action::Page(Do::Press(Ask::Back { list, n, to })))
    }

    /// Ask what is missing at request `n`: what they write goes to the assistant as that.
    pub(super) fn say_missing(&mut self, n: u64) {
        let p = self.page();
        p.missing = Some(n);
        p.go(Spot::Tell(n));
    }

    /// What came of it.
    pub(in crate::fleet::view) fn pressed(
        &mut self,
        ask: &Ask,
        got: anyhow::Result<u64>,
        now: Instant,
    ) {
        self.lists_changed();
        let read = super::refused_as_read(&got);
        let why = got.as_ref().err().map(|e| match retry::refused(e) {
            Some(r) => r.message.clone(),
            None => "the fleet server doesn't answer".into(),
        });
        let (Ask::Fine { list, n, .. } | Ask::Back { list, n, .. }) = ask;
        let text = match (ask, why) {
            (_, None) => None,
            (Ask::Fine { shown, .. }, Some(why)) => Some(match shown["closes"].as_bool() {
                Some(false) => format!("Your yes was not taken: {why}."),
                _ => format!("It is not closed: {why}."),
            }),
            (Ask::Back { .. }, Some(_)) if read => Some(
                "The assistant was told already that it is fine: say below what is different."
                    .into(),
            ),
            (Ask::Back { .. }, Some(why)) => Some(format!("Not taken back: {why}.")),
        };
        let Some(p) = self.lists.page.as_mut().filter(|p| p.list == *list) else {
            if let Some(text) = text {
                self.set_status(text, true, now);
            }
            return;
        };
        match (ask, &got) {
            (Ask::Fine { .. }, Err(_)) => {
                p.fine.remove(n);
            }
            (Ask::Fine { .. }, Ok(rev)) => {
                if let Some(f) = p.fine.get_mut(n) {
                    f.is = Is::There(*rev);
                }
            }
            (Ask::Back { .. }, Err(_)) => {
                if let Some(f) = p.fine.get_mut(n) {
                    f.is = Is::There(0);
                }
            }
            (Ask::Back { .. }, Ok(rev)) => {
                if let Some(f) = p.fine.get_mut(n) {
                    f.is = Is::Back(Some(*rev));
                }
            }
        }
        if text.is_some() {
            p.words.failed = text;
        }
    }

    /// What was said to be fine leaves its place once the list has it and its row said so for a while.
    pub(in crate::fleet::view) fn fine_leaves(&mut self, now: Instant) {
        let Some(p) = &mut self.lists.page else {
            return;
        };
        let rev = p.read.as_ref().map_or(0, |r| r.rev);
        let here = p.on_request();
        let back = |f: &Fine| matches!(f.is, Is::Back(_));
        let all: Vec<(u64, bool)> = p.fine.iter().map(|(n, f)| (*n, back(f))).collect();
        p.fine.retain(|n, f| match f.is {
            Is::Going | Is::Back(None) => true,
            Is::Back(Some(back)) => rev < back,
            Is::There(at) => {
                let shown = if here == Some(*n) { MOST } else { SHOWN };
                rev < at || within(Some(f.at), now, shown)
            }
        });
        for (n, back) in all {
            if !p.fine.contains_key(&n) {
                p.unpin(n);
                // One that was taken back stays where it is.
                p.left = if back { p.left } else { Some(now) };
            }
        }
    }
}
