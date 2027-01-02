//! The owner's press on what is finished: "fine, close it", or "fine, go on" where more comes after their
//! step. It goes at once, and its row says so for a while, in which `enter` takes it back.

use std::time::{Duration, Instant};

use serde_json::Value;

use super::super::app::{within, Action, App};
use super::super::model::plain;
use super::keys::Typing;
use super::rows::work::live_since;
use super::{data, Do, Open, Page, Read, Spot, AGAIN, HELD_DOWN, TOO_SOON};
use crate::fleet::list::state::{State, Stood};
use crate::fleet::list::work::number;
use crate::fleet::list::Group;

/// How long a row says that it was closed just now; and the most while the cursor is on it: after that
/// the assistant may have been told, and then it can't be taken back.
const SHOWN: Duration = Duration::from_secs(8);
const MOST: Duration = Duration::from_secs(60);
/// What is typed this soon after `1` goes on with it: then it was no press.
const TYPES_ON: Duration = Duration::from_secs(1);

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
    /// On its way, and not known to be there.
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
    /// Since when it was live then: by that its row has its place in the group.
    pub since: Option<u64>,
    /// What comes after their step.
    then: Option<String>,
    /// What the press was to, for the way back.
    to: u64,
    /// What they had before them.
    shown: Value,
    at: Instant,
    is: Is,
    /// Once it is there it is to be taken back.
    undo: bool,
    /// When it is tried again, where the server didn't answer.
    due: Option<Instant>,
    tried: bool,
}

impl Fine {
    /// What its row says: the word for what was done, and the rest.
    pub fn says(&self, now: Instant) -> (&'static str, String) {
        let done = match self.state {
            State::Close => "closed",
            _ => "you said fine",
        };
        let just = match within(Some(self.at), now, MOST) {
            true => " just now",
            false => "",
        };
        let again = match self.tried {
            true => " The fleet server doesn't answer: it is tried again",
            false => "",
        };
        match (self.is, &self.then) {
            _ if self.goes_back() => ("", format!("taking it back…{again}")),
            (Is::Going, _) if self.state == State::Close => ("", format!("closing…{again}")),
            (Is::Going, _) => ("", format!("on its way…{again}")),
            (_, Some(then)) => (done, format!("{just} · then: {then}")),
            (_, None) => (done, just.into()),
        }
    }
}

/// Numbers typed on a request, which were presses or may become words.
#[derive(Clone, Debug)]
pub(super) struct Began {
    digits: String,
    n: u64,
    at: Instant,
    /// The first one said that it is fine.
    pressed: bool,
}

impl Fine {
    /// Whether the server has yet to be asked, or to answer.
    pub(super) fn pending(&self) -> bool {
        match self.is {
            Is::Going | Is::Back(None) => true,
            Is::There(_) => self.undo,
            Is::Back(Some(_)) => false,
        }
    }

    fn goes_back(&self) -> bool {
        self.undo || matches!(self.is, Is::Back(_))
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
    /// Whether what is written of request `n` is what it lacks.
    pub(super) fn lacks(&self, n: u64) -> bool {
        self.missing == Some(n) || self.words.lacks.contains_key(&n)
    }

    /// The group in which the row of request `n` stays while they write under it what is missing.
    pub(super) fn stays_in(&self, n: u64) -> Option<State> {
        let open = self.missing == Some(n);
        self.words.lacks.get(&n).copied().filter(|_| open)
    }

    /// A number typed just after the row under the cursor became another one is no answer to the question
    /// that is open.
    pub(super) fn was_for_another(&mut self, c: char, now: Instant) -> bool {
        let here = super::draw::open_of(&self.at);
        let inside = here.is_some() && here == self.open;
        let free = self.find.is_none() && self.behind.is_none() && self.typing() == Typing::Field;
        let soon = within(self.other, now, TOO_SOON);
        if !soon || inside || !free || self.choice(c).is_none() {
            return false;
        }
        self.note("not chosen: a row changed just now, press again", now);
        self.began = Some(Began {
            digits: c.into(),
            n: 0,
            at: now,
            pressed: false,
        });
        true
    }

    /// `c` typed right after numbers that were taken for presses on a request. Where that was how words
    /// begin, what they did is undone, and all of it stands in the field. Whether `c` was for this.
    pub(super) fn began_to_say(&mut self, mut b: Began, c: char, now: Instant) -> bool {
        let asks = self.at == Spot::Tell(b.n) && self.missing == Some(b.n);
        let soon = within(Some(b.at), now, TYPES_ON);
        // What is missing doesn't begin so.
        let after = " .:)".contains(c);
        if !soon && !(asks && after) || !asks && self.typing() != Typing::Field {
            return false;
        }
        if b.digits.ends_with(c) {
            // Held down, or `11 orders`: what comes next says it.
            // Where the first one did nothing, this is the second try, unless it is held down.
            let nothing = !asks && !self.is_settled(b.n);
            let again = nothing && b.digits.len() < 3 && !within(Some(b.at), now, HELD_DOWN);
            if nothing && !again {
                self.note("not done: wait a moment, then press again", now);
            }
            if !again {
                b.digits.push(c);
                b.at = now;
            }
            self.began = Some(b);
            return !again;
        }
        if b.digits.len() > 3 || asks && !after && !c.is_ascii_digit() {
            return false;
        }
        if let Some(f) = self.words.fine.get_mut(&b.n).filter(|_| b.pressed) {
            f.undo = true;
        }
        if asks {
            self.missing = None;
            self.at = Spot::Request(b.n);
        }
        (self.note, self.words.failed) = (None, None);
        for d in b.digits.chars().chain([c]) {
            self.words.field.insert(d);
        }
        true
    }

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
            false => say("→ or enter opens it", "→ or enter: open"),
        };
        vec![
            format!("{fine}{more}"),
            say("2 something is missing", "2 something missing"),
            opens,
            say("opt+↑↓ next part", "opt+↑↓ part"),
            say("tab for the chat", "tab: chat"),
        ]
    }

    /// Whether they dealt with the finished request `n` here, which the list may not say yet: it is fine, or
    /// they said what is missing.
    pub(super) fn is_settled(&self, n: u64) -> bool {
        let mut said = self.words.said.iter();
        self.words.fine.contains_key(&n) || said.any(|s| s.missing && s.about == Some(n))
    }

    pub(super) fn can_press(&self, app: &App, n: u64) -> bool {
        app.offers(n).is_some()
    }

    /// The bottom line on a row that they said is fine.
    pub(super) fn undo_says(&self, app: &App, n: u64, short: bool) -> Vec<String> {
        let say = |long: &str, brief: &str| if short { brief } else { long }.to_owned();
        let back = match self.words.fine.get(&n).is_some_and(Fine::goes_back) {
            true => "it is being taken back".to_owned(),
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

    /// An empty line for what is missing goes once the cursor is elsewhere.
    pub(super) fn missing_left(&mut self) {
        let (tell, open) = (&self.words.tell, self.missing);
        let wrote = |n: &u64| tell.get(n).is_some_and(|i| !i.is_empty());
        self.words.lacks.retain(|n, _| open == Some(*n) || wrote(n));
        let Some(n) = open else {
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

impl Fine {
    /// What is to be asked of the server now about request `n` of `list`.
    fn ask(&mut self, list: &str, n: u64, now: Instant) -> Option<Ask> {
        match self.is {
            Is::There(_) if self.undo => self.is = Is::Back(None),
            Is::Going | Is::Back(None) if self.due.is_some_and(|due| due <= now) => {}
            _ => return None,
        }
        self.due = None;
        let list = list.to_owned();
        Some(match self.is {
            Is::Back(_) => Ask::Back {
                list,
                n,
                to: self.to,
            },
            _ => Ask::Fine {
                list,
                n,
                shown: self.shown.clone(),
            },
        })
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

    /// What a press does where the cursor is.
    pub(super) fn offered(&self) -> Option<(u64, Value)> {
        let n = self.lists.page.as_ref()?.on_request()?;
        self.offers(n)?;
        let read = self.page_read()?;
        let press = data::states(self, read, read.now).remove(&n)?.press?;
        Some((n, press))
    }

    /// `1` or `2` on a request that only wants their yes. `None`: the key is not for that.
    pub(super) fn press_digit(&mut self, c: char, now: Instant) -> Option<Action> {
        let p = self.page();
        let before = p.began.take();
        if p.find.is_some() || p.behind.is_some() || p.dropping.is_some() || p.digit.is_some() {
            return None;
        }
        let n = p.on_request()?;
        if !matches!(c, '1' | '2') {
            return None;
        }
        let mut digits = before
            .filter(|b| b.n == n)
            .map_or(String::new(), |b| b.digits);
        digits.push(c);
        let began = |pressed| Began {
            digits,
            n,
            at: now,
            pressed,
        };
        if p.is_settled(n) {
            p.began = Some(began(false));
            return Some(Action::None);
        }
        let state = data::states(self, self.page_read()?, self.page_read()?.now)
            .remove(&n)?
            .state;
        if !matches!(state, Some(State::Close | State::Pass)) {
            return None;
        }
        let did = match c {
            '1' => self.press_fine(n, now),
            _ => {
                self.say_missing(n, now);
                Action::None
            }
        };
        self.page().began = Some(began(did != Action::None));
        Some(did)
    }

    /// Request `n` is fine.
    pub(super) fn press_fine(&mut self, n: u64, now: Instant) -> Action {
        let Some(read) = self.page_read() else {
            return Action::None;
        };
        let by_server = data::stands_by_server(read);
        let stood = data::states(self, read, read.now).remove(&n);
        let then = (stood.as_ref())
            .and_then(|s| offer(read, n, s))
            .and_then(|o| o.then);
        let pressed = stood.and_then(|s| {
            let since = live_since(&s);
            Some((s.press?, s.state?, since))
        });
        let p = self.page();
        let Some((press, state, since)) = pressed.filter(|_| by_server) else {
            p.note(
                match by_server {
                    true => "not yet: the assistant reads first what you said last",
                    false => "closing needs a newer fleet server: say below that it is fine",
                },
                now,
            );
            return Action::None;
        };
        if within(p.other, now, TOO_SOON) {
            p.note("not done: it changed just now, press again", now);
            return Action::None;
        }
        p.words.failed = None;
        let to = of(&press["items"][0]).unwrap_or(n);
        let fine = Fine {
            state,
            since,
            then,
            to,
            shown: press.clone(),
            at: now,
            is: Is::Going,
            undo: false,
            due: None,
            tried: false,
        };
        p.words.fine.insert(n, fine);
        (p.open, p.missing) = (None, None);
        // Also where it was scrolled out of sight.
        p.go(Spot::Request(n));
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
        let other = within(p.other, now, TOO_SOON);
        let f = p.words.fine.get_mut(&n)?;
        if other {
            // It was for the row that left.
            p.note("not taken back: the rows moved, enter again", now);
            return Some(Action::None);
        }
        if !f.undo && within(Some(f.at), now, TOO_SOON) {
            // Questions are answered with a number and `enter`.
            p.note("it is taken as your yes: enter again takes it back", now);
            return Some(Action::None);
        }
        f.undo = true;
        // One that isn't there yet is taken back once it is.
        let ask = f.ask(&p.list, n, now);
        Some(ask.map_or(Action::None, |a| Action::Page(Do::Press(a))))
    }

    /// What is to be asked of the server now: what it didn't answer to, and to take back what has arrived.
    /// Also of pages that were left.
    pub(in crate::fleet::view) fn presses_due(&mut self, now: Instant) -> Vec<Ask> {
        let open = self.lists.page.iter_mut();
        let open = open.map(|p| (p.list.as_str(), &mut p.words));
        let left = self.lists.words.iter_mut().map(|(l, w)| (l.as_str(), w));
        let all = open.chain(left).flat_map(|(list, w)| {
            let its = w.fine.iter_mut();
            its.filter_map(move |(n, f)| f.ask(list, *n, now))
        });
        all.collect()
    }

    /// Ask what is missing at request `n`: what they write goes to the assistant as that.
    pub(super) fn say_missing(&mut self, n: u64, now: Instant) {
        let Some(read) = self.page_read() else {
            return;
        };
        let by_server = data::stands_by_server(read);
        let stood = data::states(self, read, read.now).remove(&n);
        let stood = stood.and_then(|s| s.state).unwrap_or(State::Close);
        let p = self.page();
        if !by_server {
            let text = "this needs a newer fleet server: say below what is missing";
            return p.note(text, now);
        }
        if within(p.other, now, TOO_SOON) {
            return p.note("not done: it changed just now, press again", now);
        }
        p.missing = Some(n);
        p.words.lacks.entry(n).or_insert(stood);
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
        let why = got.as_ref().err().map(super::not_taken);
        let (Ask::Fine { list, n, .. } | Ask::Back { list, n, .. }) = ask;
        let open = self.lists.page.as_mut().filter(|p| p.list == *list);
        let shows = open.is_some();
        let mut words = match open {
            Some(p) => Some(&mut p.words),
            None => self.lists.words.get_mut(list),
        };
        let mut fine = words.as_mut().and_then(|w| w.fine.get_mut(n));
        let text = match (ask, why) {
            (_, None) => None,
            // It may have arrived: it is asked again until the server says so.
            (_, Some(None)) => match &mut fine {
                Some(f) => {
                    (f.due, f.tried) = (Some(now + AGAIN), true);
                    return;
                }
                None => Some(
                    "What you said of a request may not have arrived: look at it again.".into(),
                ),
            },
            (Ask::Fine { shown, .. }, Some(Some(why))) => Some(match shown["closes"].as_bool() {
                Some(false) => format!("Your yes was not taken: {why}."),
                _ => format!("It is not closed: {why}."),
            }),
            (Ask::Back { .. }, Some(_)) if read => Some(
                "The assistant was told already that it is fine: say below what is different."
                    .into(),
            ),
            // The first try did it.
            (Ask::Back { .. }, Some(_)) if fine.as_ref().is_some_and(|f| f.tried) => None,
            (Ask::Back { .. }, Some(Some(why))) => Some(format!("Not taken back: {why}.")),
        };
        if let Some(f) = fine {
            match (ask, &got) {
                (Ask::Fine { .. }, Ok(rev)) => f.is = Is::There(*rev),
                (Ask::Fine { .. }, Err(_)) => {}
                (Ask::Back { .. }, Ok(rev)) => f.is = Is::Back(Some(*rev)),
                (Ask::Back { .. }, Err(_)) if text.is_none() => f.is = Is::Back(Some(0)),
                (Ask::Back { .. }, Err(_)) => (f.is, f.undo) = (Is::There(0), false),
            }
            (f.due, f.tried) = (None, false);
        }
        if let Some(w) = words {
            if let (Ask::Fine { .. }, Err(_)) = (ask, &got) {
                w.fine.remove(n);
            }
            if !shows {
                // Nobody sees its row.
                w.fine.retain(|_, f| f.pending());
            } else if text.is_some() {
                w.failed.clone_from(&text);
            }
        }
        if let Some(text) = text.filter(|_| !shows) {
            self.set_status(text, true, now);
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
        let all: Vec<(u64, bool)> = p.words.fine.iter().map(|(n, f)| (*n, back(f))).collect();
        p.words.fine.retain(|n, f| match f.is {
            Is::Going | Is::Back(None) => true,
            Is::Back(Some(back)) => rev < back,
            Is::There(at) => {
                let shown = if here == Some(*n) { MOST } else { SHOWN };
                rev < at || within(Some(f.at), now, shown)
            }
        });
        // One that was taken back stays where it is.
        let left = |(n, back): &(u64, bool)| !back && !p.words.fine.contains_key(n);
        if all.iter().any(left) {
            p.left = Some(now);
        }
    }
}
