//! What the owner does on the page: the keys, the wheel and clicks, and the line that says what
//! `enter` does now.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEventKind};

use super::super::allow::Choice;
use super::super::app::{
    edit_op, image_file, is_newline, put_image, referenced, within, Action, App,
};
use super::super::input::Input;
use super::super::model::plain;
use super::super::ui::input_room;
use super::levels::SAYS;
use super::rows::{first_of_more, Builder, NoTurn};
use super::{
    asked, attach, data, pictures, Asks, Behind, Digit, Do, Fold, HeldState, Key, Open, Page,
    Pictures, Read, Said, Spot, Stroke, Unsent, TOO_SOON,
};
use crate::fleet::list::levels::{Area, Level};
use crate::fleet::list::state::State;
use crate::fleet::list::{Answer, Running, MAX_TEXT};
use crate::fleet::prompt::MAX_WORDS;
use crate::util::now_ms;
use std::path::PathBuf;

/// Within this long a second Esc clears what is typed.
const ESC_TWICE: Duration = Duration::from_millis(1500);

/// Where what is typed goes.
#[derive(Clone, Debug, PartialEq)]
pub enum Typing {
    Field,
    Own(Key),
    Tell(u64),
    /// How to decide in an area.
    Rule(Area),
    /// What may be spent.
    Limit,
    Find,
}

/// Whether `text` is only a number: it was meant for a choice, not as words.
pub(super) fn only_a_number(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_digit() || " .,)".contains(c))
}

impl Page {
    /// How many choices question `key` has before the owner's own words.
    pub(super) fn options(&self, key: &Key) -> Option<usize> {
        match key {
            Key::Asked(n) => Some(self.read.as_ref()?.whole.questions.get(n)?.options.len()),
            Key::Dialog(..) | Key::Need(..) | Key::Session(_) => {
                Some(self.asks(key).filter(|a| a.whole())?.options())
            }
            Key::Change(_) => Some(SAYS.len()),
            Key::Prompt(..) => Some(1),
        }
    }

    /// Whether question `key` takes several choices.
    fn several(&self, key: &Key) -> bool {
        self.asks(key).is_some_and(|a| a.ticks().is_some())
    }

    /// What of question `key` that takes several is chosen now: `1, 2 and your words`.
    fn chosen(&self, key: &Key) -> Option<String> {
        let ticks = self.asks(key)?.ticks()?.iter().copied();
        let own = self.words.own.get(key);
        let words = own.is_some_and(|i| !i.text.trim().is_empty());
        Some(asked::numbers(ticks, words)).filter(|t| !t.is_empty())
    }

    pub fn typing(&self) -> Typing {
        if self.find.is_some() {
            return Typing::Find;
        }
        match &self.at {
            Spot::Choice(k, n) if self.options(k).is_some_and(|all| *n == all + 1) => {
                Typing::Own(k.clone())
            }
            Spot::Tell(n) => Typing::Tell(*n),
            Spot::HowTo(a) => Typing::Rule(*a),
            Spot::Level(Area::Money, Level::All) => Typing::Limit,
            _ => Typing::Field,
        }
    }

    /// Whether words stand in the field, so that `enter` sends them.
    pub fn writes(&self) -> bool {
        !self.words.field.is_empty() && self.typing() == Typing::Field
    }

    fn input(&mut self) -> &mut Input {
        match self.typing() {
            Typing::Field => &mut self.words.field,
            Typing::Own(k) => self.words.own.entry(k).or_default(),
            Typing::Tell(n) => self.words.tell.entry(n).or_default(),
            Typing::Rule(a) => self.words.rules.entry(a).or_default(),
            Typing::Limit => &mut self.words.limit,
            Typing::Find => self.find.as_mut().expect("it is what is typed in"),
        }
    }

    pub fn typed(&self) -> Option<&Input> {
        let input = match self.typing() {
            Typing::Field => Some(&self.words.field),
            Typing::Own(k) => self.words.own.get(&k),
            Typing::Tell(n) => self.words.tell.get(&n),
            Typing::Rule(a) => self.words.rules.get(&a),
            Typing::Limit => Some(&self.words.limit),
            Typing::Find => self.find.as_ref(),
        };
        input.filter(|i| !i.is_empty())
    }

    /// What the keys do now, the most important first; `short`: in fewer words.
    pub fn keys_say(&self, app: &App, short: bool) -> Vec<String> {
        let say = |long: &str, brief: &str| if short { brief } else { long }.to_owned();
        let chat = say("tab for the chat", "tab: chat");
        let line = "ctrl+j for a new line".to_owned();
        if self.read.is_none() {
            return vec![say("enter to try again", "enter: again")];
        }
        let typed = self.typed().is_some();
        // A dialog's answers go together.
        let later = |k: &Key, or: String| match self.asks(k).is_some_and(Asks::more) {
            true => say("sent after the last question", "then the next"),
            false => or,
        };
        if let Some((it, _)) = &self.sure {
            let label = it.picked.and_then(|n| {
                let o = &it.shown["options"][n.checked_sub(1)?]["label"];
                o.as_str().map(plain)
            });
            let what = label.or_else(|| it.words.as_deref().map(plain));
            let what = what.unwrap_or_default();
            let cut = |most| super::super::model::truncate(&what, most);
            let key = if it.clicked { "click" } else { "enter" };
            return vec![match short {
                true => format!("can't be undone: {key} once more to send it"),
                false => format!("can't be undone: {key} once more to answer “{}”", cut(60)),
            }];
        }
        match self.typing() {
            Typing::Find => return vec!["↑↓ to choose, enter to open".into()],
            Typing::Own(Key::Prompt(_, id)) => {
                let says = app.ask_says(&id).into_iter();
                return says.chain([if typed { line } else { chat }]).collect();
            }
            Typing::Own(k) if self.chosen(&k).is_some() => {
                let all = self.chosen(&k).unwrap_or_default();
                return vec![format!("enter to answer: {all}"), later(&k, line)];
            }
            Typing::Own(k) if typed => {
                let to = self
                    .rows
                    .iter()
                    .find(|r| r.key == k)
                    .map(|r| r.who.as_str());
                let to = to
                    .filter(|w| !w.is_empty() && !short)
                    .map(|w| format!(" {w}"));
                let to = to.unwrap_or_default();
                return vec![format!("enter to answer{to} with this"), later(&k, line)];
            }
            Typing::Own(_) => return vec!["type your answer, then enter".into(), chat],
            Typing::Tell(n) if self.lacks(n) => {
                return match typed {
                    true => vec!["enter to tell the assistant what is missing".into(), line],
                    false => vec![
                        say(
                            "type what is missing, then enter: the assistant goes on with it",
                            "type what is missing, then enter",
                        ),
                        chat,
                    ],
                }
            }
            Typing::Tell(_) if typed => return vec!["enter to tell the assistant".into(), line],
            Typing::Tell(_) => return vec![say("type, then enter", "type, then enter"), chat],
            Typing::Rule(_) if typed => return vec!["enter to make it a rule".into()],
            Typing::Rule(_) => return vec!["type a rule, then enter".into(), chat],
            Typing::Limit if typed => return vec!["enter to set it".into()],
            Typing::Limit => return vec!["type the limit, then enter".into(), chat],
            Typing::Field if typed => {
                let tell = say("enter to tell the assistant", "enter: tell it");
                return vec![tell, line];
            }
            Typing::Field => {}
        }
        let opens = self
            .leads_to(app)
            .map(|(_, name)| format!("→ opens the session {name}"));
        let with = |first: Vec<String>| {
            let opens = opens.clone().filter(|_| !short);
            first
                .into_iter()
                .filter(|w| !w.is_empty())
                .chain(opens)
                .chain([chat.clone()])
                .collect()
        };
        let choose = |k: &Key| {
            let n = self.options(k).unwrap_or(0) + 1;
            match n {
                _ if self.options(k).is_none() => String::new(),
                n if self.several(k) && n > 1 => format!("1–{} to tick", n - 1),
                1 if short => "1, enter: answer".to_owned(),
                1 => "1, then enter, to answer".to_owned(),
                n if short => format!("1–{n}, enter: answer"),
                n => format!("1–{n}, then enter, to answer"),
            }
        };
        // Without the yes while there is none.
        let answers = |n: &u64| match self.scripts.no_yes.get() {
            Some(_) => say("2–4, then enter, to answer", "2–4, enter: answer"),
            None => choose(&Key::Change(*n)),
        };
        match &self.at {
            Spot::Pictures(Key::Session(_)) => {
                with(vec!["enter to answer it in your browser".into()])
            }
            Spot::Pictures(k) => with(vec![
                say("enter to see the pictures", "enter: pictures"),
                choose(k),
            ]),
            Spot::Copy(k) => with(vec![say("enter to copy it", "enter: copy"), choose(k)]),
            Spot::All(k) => with(vec![
                say("enter to show all of it", "enter: show all"),
                choose(k),
            ]),
            Spot::Choice(Key::Prompt(_, id), _) => with(app.ask_says(id)),
            Spot::Question(Key::Prompt(_, id))
                if self.open_question().is_some() && !self.folded(app) =>
            {
                match app.ask_says(id) {
                    says if says.is_empty() => with(Vec::new()),
                    says => with(says),
                }
            }
            Spot::Step(..) => vec!["enter to change this answer".into(), chat],
            Spot::Choice(k, _) if self.several(k) => match self.chosen(k) {
                Some(all) => vec![
                    format!("enter to answer: {all}"),
                    later(k, say("space to tick or untick", "space: tick")),
                ],
                None => with(vec!["enter to tick it".into()]),
            },
            Spot::Choice(k, n) => {
                let label = match k {
                    Key::Change(c) => app.says(*c, *n),
                    Key::Asked(q) => {
                        let q = app.question(*q);
                        q.and_then(|q| Some(plain(&q.options.get(n - 1)?.label)))
                    }
                    _ => self.asks(k).and_then(|a| a.label(*n)).map(|l| plain(&l)),
                };
                let label = label.unwrap_or_default();
                let label = super::super::model::truncate(&label, if short { 24 } else { 40 });
                let first = match k {
                    Key::Need(..) => format!("enter sends: {label}"),
                    _ => format!("enter to answer: {label}"),
                };
                match later(k, String::new()) {
                    // That it goes to the session, and the way there, matters more than the chat.
                    _ if matches!(k, Key::Need(..)) => match opens.filter(|_| !short) {
                        Some(opens) => vec![first, opens],
                        None => vec![first, chat],
                    },
                    l if l.is_empty() => with(vec![first]),
                    l => vec![first, l],
                }
            }
            Spot::Question(k) if self.open_question() == Some(k) => match self.options(k) {
                Some(n) => with(vec![match n {
                    0 => "1 or ↓ to answer in your own words".to_owned(),
                    _ if self.several(k) => format!("{}, then enter", choose(k)),
                    _ => match k {
                        Key::Change(n) => answers(n),
                        k => choose(k),
                    },
                }]),
                None => match opens {
                    Some(o) => vec![o, chat],
                    None => vec![chat],
                },
            },
            Spot::Script(n) | Spot::New(n) => {
                let to_read = matches!(self.at, Spot::Script(_));
                let first = if to_read {
                    "enter to read it"
                } else {
                    "enter to see what is new"
                };
                with(vec![first.into(), answers(n)])
            }
            Spot::Wrote(n) => {
                let who = match self.unfolded.contains(&Fold::Wrote) {
                    true => "enter closes it",
                    false => "enter to see who",
                };
                with(vec![who.into(), answers(n)])
            }
            Spot::Way(s) => {
                let step = self.behind.as_ref().and_then(|b| b.step.as_ref());
                let says = match step == Some(s) {
                    true => "↓ for what you can do",
                    false => "enter to see what you can do",
                };
                vec![says.into(), chat]
            }
            Spot::Steps => vec![
                say(
                    "to change these steps, tell the assistant",
                    "to change them, tell it",
                ),
                chat,
            ],
            Spot::ReadWay(_) => vec!["enter to read it".into(), chat],
            Spot::EndWay(_) => vec!["enter to take it back".into(), chat],
            Spot::Question(k) if app.said_yes(k) => vec!["↓ enter to take it back".into(), chat],
            Spot::Question(k @ Key::Change(_))
                if app.waits(k) && self.open_question() != Some(k) =>
            {
                vec![
                    say("→ or enter to see what would change", "→ or enter: see it"),
                    chat,
                ]
            }
            Spot::Read(..) => vec!["↓ for the rest of it".into(), chat],
            Spot::Back(_) => vec!["enter to take it back".into(), chat],
            Spot::Level(a, l) => {
                let read = self.read.as_ref();
                let n = read.and_then(|r| r.offered.get(a)).map_or(0, Vec::len);
                let is = read.is_some_and(|r| r.whole.level(*a) == *l);
                // There a number is the limit.
                let moves = match a {
                    Area::Money => "↑↓ move".to_owned(),
                    _ => format!("↑↓ or 1–{n} move"),
                };
                match (is, self.what_now(*a, *l)) {
                    (true, _) => vec![moves, "enter sets the one at ❯".into()],
                    (false, Some(t)) if !short => {
                        vec![format!("enter sets it: from now on {t}")]
                    }
                    (false, _) => vec![format!("enter sets it to “{}”", l.name())],
                }
            }
            Spot::Area(a) => {
                let open = self.behind.as_ref().is_some_and(|b| b.area == Some(*a));
                let offered = self.read.as_ref().and_then(|r| r.offered.get(a));
                let n = match offered.map_or(0, Vec::len) {
                    2 => "two",
                    _ => "three",
                };
                match (open, short) {
                    (true, _) => vec!["↓ for its levels".into(), "enter closes it".into(), chat],
                    (false, true) => {
                        vec![format!("↑↓ · enter: an area's {n} levels"), chat]
                    }
                    (false, false) => vec![
                        "↑↓ to choose".into(),
                        format!("enter on an area shows its {n} levels"),
                        "opt+↑↓ next part".into(),
                        chat,
                    ],
                }
            }
            Spot::Assistant => vec![
                say(
                    "enter opens the assistant's settings and sessions",
                    "enter opens it",
                ),
                say("opt+↑ the part before", "opt+↑ part before"),
                chat,
            ],
            Spot::Turn => {
                let paused =
                    (self.read.as_ref()).is_some_and(|r| r.whole.about.running == Running::Paused);
                let says = match paused {
                    true => say(
                        "enter to let it go on or turn it off: it says first what that does",
                        "enter: let it go on, turn it off",
                    ),
                    false => say(
                        "enter to pause it or turn it off: it says first what that does",
                        "enter: pause it, turn it off",
                    ),
                };
                vec![says, chat]
            }
            Spot::Fold(f) if self.behind.is_some() => {
                let says = match self.unfolded.contains(f) {
                    true => "enter closes it",
                    false => "enter opens it",
                };
                vec![says.into(), say("opt+↑↓ next part", "opt+↑↓ part"), chat]
            }
            Spot::Session(id) => {
                let name = self.read.as_ref().and_then(|r| {
                    let s = data::session(app, id)?;
                    Some(r.short(&s.info.name))
                });
                let name = name.unwrap_or_default();
                vec![
                    say(
                        &format!("→ or enter opens the session {name}"),
                        "→ or enter opens it",
                    ),
                    say("opt+↑ the part before", "opt+↑ part before"),
                    chat,
                ]
            }
            Spot::EndRule(_) => vec!["enter to remove it".into(), chat],
            Spot::Undo(_) => vec![
                say("enter to see what that takes", "enter: what it takes"),
                chat,
            ],
            Spot::UndoYes(n) if self.undoing == Some(*n) => vec!["enter to undo it".into()],
            Spot::UndoYes(_) => vec!["enter to say no".into(), chat],
            Spot::UndoNo(_) => vec!["1 to undo it, enter to keep it".into()],
            Spot::Again(..) => vec!["enter to be asked again".into(), chat],
            Spot::Question(k) if !app.waits(k) => {
                let open = self.open_question().filter(|o| *o != k);
                let who = match k {
                    Key::Asked(_) | Key::Change(_) => "the assistant".to_owned(),
                    _ => "its session".to_owned(),
                };
                match (app.can_change(k), open) {
                    (true, Some(_)) => vec![
                        say(
                            &format!("enter on your answer changes it, until {who} has read it"),
                            "enter changes it, until it is read",
                        ),
                        say("↓ the next question", "↓ next"),
                        chat,
                    ],
                    (true, None) => vec![
                        say(
                            &format!("enter changes your answer, until {who} has read it"),
                            "enter changes it, until it is read",
                        ),
                        chat,
                    ],
                    // It is done: what can be pressed is of the one that is open.
                    (false, Some(Key::Change(n))) => vec![answers(n), chat],
                    (false, Some(o)) => vec![choose(o), chat],
                    (false, None) => vec!["↑↓ to choose".into(), chat],
                }
            }
            Spot::Message(n) => {
                let label = match self.whole.contains(n) {
                    true => "enter to fold it",
                    false => "enter to show all of it",
                };
                vec![label.into(), chat]
            }
            // Its row has left.
            Spot::Request(_) if self.index().is_none() => vec!["↑↓ to choose".into(), chat],
            Spot::Request(n) if self.words.fine.contains_key(n) => self.undo_says(app, *n, short),
            Spot::Request(n)
                if self.open == Some(Open::Request(*n)) && !self.can_press(app, *n) =>
            {
                let opens = opens.clone();
                vec![
                    "↓ for what you can do".into(),
                    say("opt+↑↓ next part", "opt+↑↓ part"),
                    chat,
                ]
                .into_iter()
                .chain(opens.filter(|_| !short && !self.has_deed_for(app, *n)))
                .collect()
            }
            Spot::Request(n) if self.can_press(app, *n) => self.press_says(app, *n, short),
            Spot::Request(_) => {
                let part = say("opt+↑↓ next part", "opt+↑↓ part");
                vec!["→ or enter opens it".into(), part, chat]
            }
            Spot::On(..) => vec!["enter to open the session".into(), chat],
            Spot::Link(..) => vec!["enter to open it in your browser".into(), chat],
            Spot::Drop(_) => vec![
                say("enter to see what that does", "enter: what that does"),
                chat,
            ],
            Spot::DropYes(_) => vec!["enter to drop it".into()],
            Spot::DropNo(_) => vec!["enter to keep it".into()],
            Spot::Fine(_) => vec![say("enter: it is fine", "enter: it is fine"), chat],
            Spot::Missing(_) => vec!["enter to say what is missing".into(), chat],
            Spot::Nowhere | Spot::Approve | Spot::Wrong => vec!["↑↓ to choose".into(), chat],
            Spot::Decision(n) if self.open == Some(Open::Decision(*n)) => {
                let says = match self.announced(*n) {
                    true => "1, then enter, to say no",
                    false => "↓ for what you can do",
                };
                vec![says.into(), chat]
            }
            Spot::Question(_) => vec!["→ or enter opens it".into(), chat],
            Spot::Fold(f) => {
                let says = match self.unfolded.contains(f) {
                    true => "enter closes it",
                    false => "enter shows them",
                };
                vec![says.into(), say("opt+↑↓ next part", "opt+↑↓ part"), chat]
            }
            Spot::Tell(_) | Spot::Decision(_) | Spot::Rule(_) | Spot::HowTo(_) => {
                vec!["↑↓ to choose, enter to open".into(), chat]
            }
        }
    }

    /// What `esc` does now, and the same in fewer words.
    pub fn esc_says(&self) -> (String, String) {
        let (long, short) = self.back_says();
        match self.typed() {
            None => (long, short),
            // In text `←` moves the cursor.
            Some(_) => (
                long.trim_start_matches("← or ").to_owned(),
                short.trim_start_matches("← ").to_owned(),
            ),
        }
    }

    fn back_says(&self) -> (String, String) {
        let say = |long: &str, short: &str| (long.to_owned(), short.to_owned());
        let typed = self.typed().is_some();
        match self.typing() {
            Typing::Find => return say("esc ends finding", "esc ends"),
            Typing::Tell(n) if !typed && self.missing == Some(n) => {
                return say("← or esc closes it", "esc closes it")
            }
            Typing::Own(_) | Typing::Tell(_) | Typing::Rule(_) | Typing::Limit if typed => {
                return say("esc keeps it for later", "esc keeps it")
            }
            _ => {}
        }
        match &self.open {
            _ if self.sure.is_some() => say("esc: don't send it", "esc: don't"),
            _ if self.dropping.is_some() => say("esc keeps it", "esc keeps it"),
            _ if self.undoing.is_some() => say("esc keeps it", "esc keeps it"),
            _ if typed && self.esc.is_some() => say("esc again to clear", "esc: clear"),
            _ if typed => say("esc twice clears what you typed", "esc twice: clear"),
            Some(Open::Question(Key::Change(_))) => {
                say("← or esc: fold it, then leave", "esc folds it")
            }
            Some(Open::Question(_)) => say("← or esc: fold it, then leave", "esc folds it"),
            Some(Open::Request(_)) => say("← or esc closes it", "esc closes it"),
            Some(Open::Levels(a)) if self.sets(*a) => say("← or esc closes it", "esc closes"),
            Some(Open::Levels(a)) if matches!(self.at, Spot::Level(..)) => (
                format!("esc changes nothing: {}", self.stays(*a)),
                "esc changes nothing".into(),
            ),
            // The cursor is in something else by now.
            Some(Open::Levels(a)) if !self.in_open_area(*a) => {
                say(&format!("← or esc closes {}", a.name()), "esc closes")
            }
            Some(Open::Decision(_) | Open::Levels(_) | Open::Rule(_)) => {
                say("← or esc closes it", "esc closes")
            }
            None => match &self.behind {
                Some(Behind { step: Some(s), .. }) => match &self.at {
                    Spot::Way(at) | Spot::ReadWay(at) | Spot::EndWay(at) if at == s => {
                        say("← or esc closes it", "esc closes")
                    }
                    _ => say(&format!("← or esc closes “{}”", plain(s)), "esc closes"),
                },
                Some(_) => {
                    let title = self.read.as_ref().map(Read::title).unwrap_or_default();
                    let of = match title.to_lowercase().contains("assistant") {
                        true => title,
                        false => format!("{title} assistant"),
                    };
                    (format!("← or esc: back to {of}"), "← esc: back".into())
                }
                None => say("← or esc: back to your sessions", "← esc: sessions"),
            },
        }
    }

    /// Whether the cursor is on a question or request that `→` opens first. What they answered or closed
    /// is none: `enter` takes that back.
    pub(super) fn folded(&self, app: &App) -> bool {
        let open = match &self.at {
            Spot::Question(k) if app.waits(k) => Open::Question(k.clone()),
            Spot::Request(n) if !self.words.fine.contains_key(n) => {
                let read = self.read.as_ref();
                let parent = read.and_then(|r| r.whole.requests.get(n)?.parent);
                Open::Request(parent.unwrap_or(*n))
            }
            _ => return false,
        };
        // What was found is none of it open.
        self.find.is_some() || self.open != Some(open)
    }

    /// Whether the open request `n` has a line that leads to the session `→` opens.
    fn has_deed_for(&self, app: &App, n: u64) -> bool {
        let (Some((id, _)), Some(read)) = (self.leads_to(app), &self.read) else {
            return false;
        };
        let who = read.whole.requests.get(&n).map(|r| &r.who);
        who.into_iter()
            .flatten()
            .any(|w| data::session(app, &w.id).is_some_and(|s| s.info.session_id == id))
    }

    fn in_open_area(&self, a: Area) -> bool {
        match &self.at {
            Spot::Area(x) | Spot::HowTo(x) | Spot::Level(x, _) => *x == a,
            Spot::Fold(Fold::More(x)) => *x == a,
            Spot::Decision(_) | Spot::Undo(_) | Spot::Again(..) => true,
            _ => false,
        }
    }

    /// Where the cursor is among what it can stand on.
    fn index(&self) -> Option<usize> {
        let spots = self.view.spots.borrow();
        spots.iter().position(|(s, _)| *s == self.at)
    }

    /// Move the cursor by `by` places.
    pub(super) fn step(&mut self, by: isize) {
        let to = {
            let spots = self.view.spots.borrow();
            let Some(last) = spots.len().checked_sub(1) else {
                return;
            };
            let at = spots.iter().position(|(s, _)| *s == self.at);
            let to = match at {
                Some(at) => at.saturating_add_signed(by).min(last),
                None if self.at == Spot::Nowhere => 0,
                // Its row is gone: what stands there now.
                None => self.view.index.get().min(last),
            };
            spots[to].0.clone()
        };
        self.go(to);
    }

    pub(super) fn go(&mut self, to: Spot) {
        self.view.loose.set(false);
        self.at = to;
    }

    pub(super) fn wheel(&mut self, down: bool) {
        let v = &self.view;
        v.loose.set(true);
        let top = v.top.get().saturating_add_signed(if down { 3 } else { -3 });
        let moved = top as isize - v.top.get() as isize;
        v.top.set(top);
        if let Some((_, y)) = v.anchor.borrow_mut().as_mut() {
            *y -= moved;
        }
    }

    /// To where the next group begins, or the one before; from inside a group, back goes to its own
    /// start first. At the ends it stays, as the session list's does.
    pub(super) fn jump(&mut self, down: bool) {
        let Some(at) = self.index() else {
            // On nothing, or its row is gone: to where a step goes.
            return self.step(0);
        };
        let to = {
            let spots = self.view.spots.borrow();
            let mut starts = (0..spots.len()).filter(|i| spots[*i].1);
            let to = match down {
                true => starts.find(|i| *i > at),
                false => starts.rfind(|i| *i < at),
            };
            to.map(|i| spots[i].0.clone())
        };
        match to {
            Some(to) => {
                self.go(to);
                self.view.jumped.set(true);
            }
            // The wheel may have moved the page away from it.
            None => self.view.loose.set(false),
        }
    }

    /// A typed character. A number goes to that choice; typing on makes it text again.
    fn type_char(&mut self, c: char) {
        self.words.failed = None;
        // After the number of their own words, what follows is those words.
        let own = matches!(self.typing(), Typing::Own(_)) && !c.is_whitespace();
        let mut before = String::new();
        let mut ticked = Vec::new();
        if own {
            self.digit_over(false);
        } else if c.is_ascii_digit() && self.digit.is_some() && self.choice(c).is_some() {
            // Another choice; in a question that takes several, one more.
            let d = self.digit.take().expect("it is there");
            (before, ticked) = (d.typed, d.ticked);
            self.at = d.was;
        } else {
            let digits = self.digit_over(true);
            digits.chars().for_each(|d| self.input().insert(d));
        }
        let empty = self.typed().is_none();
        let words = matches!(
            self.typing(),
            Typing::Find | Typing::Tell(_) | Typing::Rule(_) | Typing::Limit
        );
        let to = (empty && !words).then(|| self.choice(c)).flatten();
        match to {
            Some(to) => {
                let was = self.at.clone();
                if let Spot::Choice(k, n) = &to {
                    if self.tick(k, *n) {
                        ticked.push(*n);
                    }
                }
                self.go(to);
                before.push(c);
                self.digit = Some(Digit {
                    typed: before,
                    was,
                    ticked,
                });
            }
            None => {
                self.view.loose.set(false);
                self.input().insert(c);
            }
        }
    }

    /// Tick choice `n` of question `key`, or take its tick away. Whether it is one to tick.
    fn tick(&mut self, key: &Key, n: usize) -> bool {
        let can = self.several(key) && self.options(key).is_some_and(|all| n <= all);
        if can {
            self.asks_mut(key).expect("it takes several").tick(n);
        }
        can
    }

    /// The choice that the number `c` is.
    pub(super) fn choice(&self, c: char) -> Option<Spot> {
        let n = c.to_digit(10)? as usize;
        if let Some(r) = self.dropping {
            return match n {
                1 => Some(Spot::DropYes(r)),
                2 => Some(Spot::DropNo(r)),
                _ => None,
            };
        }
        if let Some(r) = self.undoing {
            return match n {
                1 => Some(Spot::UndoYes(r)),
                2 => Some(Spot::UndoNo(r)),
                _ => None,
            };
        }
        match self.open {
            Some(Open::Levels(_)) => return self.nth_level(n),
            Some(Open::Decision(d)) if n == 1 && self.announced(d) => {
                return Some(Spot::UndoYes(d))
            }
            _ => {}
        }
        // No number answers a prompt.
        let key = self
            .open_question()
            .filter(|k| !matches!(k, Key::Prompt(..)))?;
        let all = self.options(key)? + 1;
        (1..=all).contains(&n).then(|| Spot::Choice(key.clone(), n))
    }

    /// Space on a choice of a question that takes several ticks it. Whether it was that.
    fn space(&mut self) -> bool {
        let Spot::Choice(k, n) = self.at.clone() else {
            return false;
        };
        let ticks = self.find.is_none() && self.tick(&k, n);
        if ticks {
            self.digit = None;
        }
        ticks
    }

    /// Only one step at a time leads to an Allow.
    fn not_on_allow(&mut self) {
        if let Spot::Choice(k @ Key::Prompt(..), 1) = &self.at {
            self.at = Spot::Question(k.clone());
        }
    }

    /// Finding ends where it began.
    pub(super) fn found_nothing(&mut self) {
        self.find = None;
        self.view
            .trail
            .replace(std::mem::take(&mut self.found_trail));
        let from = std::mem::replace(&mut self.found_from, Spot::Nowhere);
        // What it was in may be over, or closed.
        self.at = self.still(from);
    }

    pub(super) fn toggle(&mut self, f: Fold) {
        if !self.unfolded.remove(&f) {
            self.unfolded.insert(f);
            self.view.unfolds.set(true);
            self.view.loose.set(false);
        }
    }
}

impl App {
    pub(super) fn page(&mut self) -> &mut Page {
        self.lists.page.as_mut().expect("a page is open")
    }

    /// Whether the owner can still change their answer to question `key`.
    pub(super) fn can_change(&self, key: &Key) -> bool {
        match (self.held(key), key) {
            // One that may be there already can't be taken back.
            (Some(h), _) => {
                matches!(h.state, HeldState::New | HeldState::Waiting) && h.tried.is_none()
            }
            (None, Key::Asked(n)) => self.question(*n).is_some_and(|q| {
                let last = |a: &Answer| super::is_for_good(q, a.picked);
                q.taken_at.is_none() && q.answer.as_ref().is_some_and(|a| !last(a))
            }),
            (None, _) => false,
        }
    }

    pub(in crate::fleet::view) fn page_paste(&mut self, text: &str, now: Instant) {
        if self.reads_script() {
            return;
        }
        if self.page().setting_up().is_some() {
            return self.setup_paste(text);
        }
        if let Some(path) = image_file(text) {
            let typing = self.page().typing();
            if matches!(typing, Typing::Field | Typing::Tell(_) | Typing::Own(_)) {
                return self.page_image(path, now);
            }
        }
        self.prompt_before();
        self.page_pasting(now);
        let p = self.page();
        p.input().paste(text, false);
        if p.find.is_some() {
            p.at = Spot::Nowhere;
        }
        self.prompt_follow();
    }

    /// A picture was pasted or dropped, or Ctrl+V read one: it goes into words for the assistant.
    pub(in crate::fleet::view) fn page_image(&mut self, path: PathBuf, now: Instant) {
        if self.reads_script() || self.page().setting_up().is_some() {
            self.page().note("a picture can't go in here", now);
            return;
        }
        let why = match self.page().typing() {
            Typing::Field | Typing::Tell(_) => None,
            Typing::Own(Key::Prompt(..)) => Some("only words can go with a Deny"),
            Typing::Own(Key::Change(_)) => Some("a picture can't go in this answer"),
            Typing::Own(_) => {
                Some("no picture in this answer yet: ctrl+p answers in the browser, with pictures")
            }
            Typing::Find | Typing::Rule(_) | Typing::Limit => Some("a picture can't go in here"),
        };
        if let Some(why) = why {
            self.page().note(why, now);
            return;
        }
        self.prompt_before();
        self.page_pasting(now);
        let p = self.page();
        let about = match p.typing() {
            Typing::Tell(n) => Some(n),
            _ => None,
        };
        let images = p.words.pictures.entry(about).or_default();
        let input = match about {
            Some(n) => p.words.tell.entry(n).or_default(),
            None => &mut p.words.field,
        };
        put_image(input, images, path);
        self.prompt_follow();
    }

    /// Before something pasted goes where the owner types.
    fn page_pasting(&mut self, now: Instant) {
        self.typed_beside(now);
        let p = self.page();
        (p.sure, p.entered, p.arrow) = (None, None, None);
        let own = matches!(p.typing(), Typing::Own(_));
        let digits = p.digit_over(!own);
        digits.chars().for_each(|d| p.input().insert(d));
        p.words.failed = None;
        p.view.loose.set(false);
    }

    /// Something is typed. With an open prompt it goes into the field, but on Deny, and takes a picked
    /// Allow away: words for somebody must never end in a yes.
    fn typed_beside(&mut self, now: Instant) {
        let Some((s, id)) = self.page_prompt() else {
            return;
        };
        let key = Key::Prompt(s, id.clone());
        let p = self.page();
        if p.picks(&key) == Some(Choice::Deny) || p.find.is_some() {
            return;
        }
        if p.picks(&key).is_some() {
            p.at = Spot::Question(key);
        }
        self.ask_typed(&id, now);
    }

    pub(in crate::fleet::view) fn page_mouse(
        &mut self,
        kind: MouseEventKind,
        at: Option<Spot>,
        now: Instant,
    ) -> Action {
        if matches!(kind, MouseEventKind::Down(_)) {
            self.page().back = None;
        }
        if self.reads_script() {
            self.reader_mouse(kind);
            return Action::None;
        }
        if self.page().setting_up().is_some() {
            return self.setup_mouse(kind, at, now);
        }
        self.prompt_before();
        self.page().keyed = Some(now);
        let action = self.page_mouse_at(kind, at, now);
        self.ask_sync();
        self.prompt_follow();
        action
    }

    fn page_mouse_at(&mut self, kind: MouseEventKind, at: Option<Spot>, now: Instant) -> Action {
        use crossterm::event::MouseButton;
        match kind {
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                self.page().wheel(kind == MouseEventKind::ScrollDown);
                Action::None
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let Some(spot) = at else {
                    return Action::None;
                };
                let p = self.page();
                (p.stroke, p.began, p.arrow) = (Stroke::Click, None, None);

                if p.at != spot {
                    p.sure = None;
                }
                if within(p.left, now, TOO_SOON) {
                    p.note("not done: the rows moved, click again", now);
                    return Action::None;
                }
                p.digit = None;
                // What is chosen already isn't sent by a click that takes a tick away.
                if let Spot::Choice(k, n) = &spot {
                    if p.tick(k, *n) {
                        p.go(spot);
                        return Action::None;
                    }
                }
                p.go(spot.clone());
                if matches!(spot, Spot::Level(..)) {
                    // `enter` sets it: one click is soon done, and it may go up at once.
                    return Action::None;
                }
                if let Spot::Choice(Key::Prompt(_, id), 1) = &spot {
                    // Said again by the prompt itself: all of it was on the screen, and for a while.
                    return self.prompt_press(&id.clone(), Choice::Allow, true, now);
                }
                match p.typing() {
                    // A click there is to write, not to send.
                    Typing::Own(_) | Typing::Tell(_) | Typing::Rule(_) | Typing::Limit => {
                        Action::None
                    }
                    _ => self.page_do(now),
                }
            }
            _ => Action::None,
        }
    }

    pub(in crate::fleet::view) fn page_key(&mut self, key: KeyEvent, now: Instant) -> Action {
        if self.reads_script() {
            return self.reader_key(key, now);
        }
        if self.page().setting_up().is_some() {
            return self.setup_key(key, now);
        }
        self.prompt_before();
        self.page().keyed = Some(now);
        let wrote = !self.page().words.field.is_empty();
        let action = self.page_key_in(key, now);
        if let Some(p) = &mut self.lists.page {
            if wrote && p.words.field.is_empty() {
                p.off_a_press();
            }
            p.missing_left();
        }
        if self.on_page() && key.code != KeyCode::Enter {
            self.ask_keyed();
        }
        self.ask_sync();
        self.prompt_follow();
        action
    }

    /// `↓` or `↑` inside the open prompt; whether it was one.
    fn prompt_step(&mut self, down: bool) -> bool {
        let Some((s, id)) = self.page_prompt() else {
            return false;
        };
        let key = Key::Prompt(s, id.clone());
        let p = self.page();
        let inside = matches!(&p.at, Spot::Question(k) | Spot::Choice(k, _) if *k == key);
        if !inside || p.find.is_some() {
            return false;
        }
        let Some(mut pick) = self.ask_step(&id, down) else {
            return false;
        };
        let p = self.page();
        if pick == Some(Choice::Allow) && !p.words.field.is_empty() {
            // `enter` sends what is in the field.
            pick = down.then_some(Choice::Deny);
        }
        p.view.loose.set(false);
        p.at = match pick {
            None => Spot::Question(key),
            Some(Choice::Allow) => Spot::Choice(key, 1),
            Some(Choice::Deny) => Spot::Choice(key, 2),
        };
        true
    }

    /// Answer the open prompt. There is no way back, so it goes at once, and only once it was read.
    fn prompt_press(&mut self, id: &str, c: Choice, clicked: bool, now: Instant) -> Action {
        let soon = within(self.page().came_up, now, TOO_SOON);
        self.prompt_follow();
        let sent = match soon {
            true => None,
            false => self.ask_press(id, c, clicked, now),
        };
        let Some(action) = sent else {
            if self.status_now(now).is_none() {
                self.page().note("not sent: enter again", now);
            }
            return Action::None;
        };
        let Action::Prompt(answer, _) = &action else {
            return action;
        };
        let key = Key::Prompt(answer.session.clone(), answer.id.clone());
        let text = match (c, &answer.words) {
            (Choice::Allow, _) => "Allow once".to_owned(),
            (Choice::Deny, None) => "Deny".to_owned(),
            (Choice::Deny, Some(w)) => format!("Deny: {}", plain(w)),
        };
        let p = self.page();
        p.words.own.remove(&key);
        p.words.failed = None;
        let list = p.list.clone();
        let sent = super::Pressed { list, text };
        self.lists.prompts.insert(answer.id.clone(), sent);
        self.close_answered(&key, true, now);
        action
    }

    fn page_key_in(&mut self, key: KeyEvent, now: Instant) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let width = self.page().view.size.get().0;
        let p = self.page();
        let began = p.began.take();
        if key.code != KeyCode::Enter || is_newline(key) {
            // After another key the next `enter` is none that is held down.
            p.entered = None;
        }
        if key.code != KeyCode::Right {
            p.arrow = None;
        }
        // A second `enter` is one only right after the first.
        let unsure = p.sure.take();
        if key.code == KeyCode::Char('c') && ctrl {
            return match p.typed().is_some() {
                true => {
                    p.input().clear();
                    Action::None
                }
                false => self.interrupt(now),
            };
        }
        p.note = None;
        if ctrl && key.code == KeyCode::Char('v') {
            return Action::PasteImage;
        }
        match key.code {
            KeyCode::Enter if !is_newline(key) => p.sure = unsure,
            KeyCode::Esc | KeyCode::Left if unsure.is_some() => return Action::None,
            _ => {}
        }
        let finding = p.find.as_ref().map(|f| f.text.clone());
        let twice = within(p.esc.take(), now, ESC_TWICE);
        if is_newline(key) {
            p.input().insert('\n');
            return Action::None;
        }
        if key.code == KeyCode::Enter && p.typed().is_some() && p.input().continue_line() {
            return Action::None;
        }
        let typed = p.typed().is_some();
        match key.code {
            KeyCode::Char('f') if ctrl => {
                p.digit = None;
                match p.find.is_some() {
                    true => p.found_nothing(),
                    false => {
                        p.leave_behind();
                        p.find = Some(Input::default());
                        p.found_from = std::mem::replace(&mut p.at, Spot::Nowhere);
                        p.found_trail = p.view.trail.take();
                    }
                }
            }
            KeyCode::Char('x') if ctrl => match p.behind.is_some() {
                // There it is the box that its first line opens.
                true => self.page_turn(now),
                false => {
                    p.digit = None;
                    p.open_itself();
                }
            },
            KeyCode::Char('p') if ctrl => {
                let key = p.open_question().cloned();
                let of = key.as_ref().and_then(|k| p.in_browser(k));
                let of = of.or_else(|| self.on_board(&key?));
                let p = self.page();
                match of {
                    Some(of) => {
                        p.note("opening it in your browser…", now);
                        return Action::Answer(of);
                    }
                    None => p.note("open a question first: then it opens in your browser", now),
                }
            }
            KeyCode::Char('v') if ctrl => {
                p.note(
                    "for a picture, answer in your browser (ctrl+p), or use the chat (tab)",
                    now,
                );
            }
            KeyCode::Backspace if p.digit.is_some() => {
                // The number is taken back, and what it chose with it.
                p.digit_over(true);
            }
            KeyCode::Up | KeyCode::Down if ctrl || alt => {
                p.digit = None;
                p.jump(key.code == KeyCode::Down);
                p.not_on_allow();
            }
            KeyCode::Up | KeyCode::Down => {
                p.digit = None;
                let down = key.code == KeyCode::Down;
                let room = match p.typing() {
                    Typing::Field | Typing::Find => input_room(width),
                    _ => usize::from(width).saturating_sub(8),
                };
                let in_text = typed && {
                    let input = p.input();
                    if down {
                        input.down(room)
                    } else {
                        input.up(room)
                    }
                };
                if !in_text && !self.prompt_step(down) {
                    self.page().step(if down { 1 } else { -1 });
                }
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                p.digit = None;
                let down = key.code == KeyCode::PageDown;
                let at = p.at.clone();
                if let Spot::Question(Key::Prompt(_, id)) = &at {
                    if self.ask_turn(id, down) {
                        return Action::None;
                    }
                }
                let p = self.page();
                let rows = usize::from(p.view.size.get().1).saturating_sub(8).max(1) as isize;
                p.step(if key.code == KeyCode::PageDown {
                    rows
                } else {
                    -rows
                });
                p.not_on_allow();
            }
            KeyCode::Tab => return self.page_tab(now),
            KeyCode::Esc => return self.page_esc(twice, now),
            KeyCode::Left if !typed && !ctrl && !alt => return self.page_esc(twice, now),
            KeyCode::Enter => return self.page_enter(now),
            KeyCode::Right if !typed => return self.page_right(now),
            KeyCode::Char(c) if !ctrl && !alt => {
                let began = began.filter(|_| !typed);
                if began.clone().is_some_and(|b| p.began_to_say(b, c, now)) {
                    return Action::None;
                }
                if c == ' ' && !typed && self.page().space() {
                    return Action::None;
                }
                if let Some(action) = (!typed).then(|| self.press_digit(c, now)).flatten() {
                    return action;
                }
                if !typed && self.page().was_for_another(c, now) {
                    return Action::None;
                }
                self.typed_beside(now);
                self.page().type_char(c);
            }
            _ => {
                if let Some(op) = edit_op(key) {
                    p.digit = None;
                    op(p.input());
                }
            }
        }
        let p = self.page();
        if p.find.is_some() && p.find.as_ref().map(|f| &f.text) != finding.as_ref() {
            // Other rows: the cursor is on none of them yet.
            p.at = Spot::Nowhere;
        }
        Action::None
    }

    /// The chat. What is typed stays in the field.
    fn page_tab(&mut self, now: Instant) -> Action {
        let p = self.page();
        p.digit = None;
        let read = self.page_read();
        match read
            .and_then(|r| data::assistant(self, r))
            .map(|s| s.info.session_id.clone())
        {
            Some(id) => attach(self, &id, now),
            None => {
                self.page().note("the assistant's session isn't there", now);
                Action::None
            }
        }
    }

    fn page_esc(&mut self, twice: bool, now: Instant) -> Action {
        let p = self.page();
        p.digit = None;
        p.words.failed = None;
        if p.find.is_some() {
            p.found_nothing();
            return Action::None;
        }
        if let Typing::Own(key) = p.typing() {
            if p.typed().is_some() {
                p.at = Spot::Question(key);
                return Action::None;
            }
        }
        if let Typing::Tell(n) = p.typing() {
            if p.typed().is_some() || p.missing == Some(n) {
                p.missing = None;
                (p.at, p.follow) = (Spot::Request(n), true);
                return Action::None;
            }
        }
        match p.typing() {
            Typing::Rule(a) if p.typed().is_some() => {
                p.at = Spot::Area(a);
                return Action::None;
            }
            _ => {}
        }
        if let Some(n) = p.undoing.take() {
            p.at = Spot::Undo(n);
            return Action::None;
        }
        if let Some(n) = p.dropping.take() {
            p.at = Spot::Drop(n);
            return Action::None;
        }
        if p.writes() {
            match twice {
                true => p.words.field.clear(),
                false => p.esc = Some(now),
            }
            return Action::None;
        }
        match p.open.take() {
            Some(Open::Question(k)) => p.at = Spot::Question(k),
            Some(Open::Request(n)) => {
                (p.at, p.follow) = (Spot::Request(n), true);
            }
            Some(Open::Decision(n)) => {
                p.at = Spot::Decision(n);
                p.in_area();
            }
            Some(Open::Levels(_)) => p.fold_area(matches!(p.at, Spot::Level(..)), now),
            Some(Open::Rule(n)) => {
                p.at = Spot::Rule(n);
                p.in_area();
            }
            None => match p.behind.as_mut().map(|b| b.step.take()) {
                Some(Some(step)) => p.at = Spot::Way(step),
                Some(None) => {
                    p.leave_behind();
                    self.page_sync();
                }
                None => self.leave_page(),
            },
        }
        Action::None
    }

    /// After each frame: a cursor whose row isn't on the page any more goes on to one that is, so that `enter`
    /// never does what the screen doesn't show. Whether it went. A question's row leaves by its own rule
    /// ([`Page::step`]).
    pub(in crate::fleet::view) fn land(&mut self, now: Instant) -> bool {
        let Some(p) = &mut self.lists.page else {
            return false;
        };
        let follow = std::mem::take(&mut p.follow);
        let asks = matches!(p.at, Spot::Question(_));
        let other = p.find.is_some() || p.scripts.reader.is_some() || p.setting_up().is_some();
        if p.at == Spot::Nowhere || asks || other || p.read.is_none() {
            return false;
        }
        let spots = p.view.spots.borrow();
        let there = |s: &Spot| spots.iter().any(|(x, _)| x == s);
        if spots.is_empty() || there(&p.at) {
            return false;
        }
        // Of what is still there, it stays in that.
        let read = match &p.at {
            // Another window has other pieces of it: they read on where they were.
            Spot::Read(k, n) => (0..*n).rev().map(|m| Spot::Read(k.clone(), m)).find(there),
            _ => None,
        };
        let own = read.or_else(|| p.at.row().filter(|s| there(s)));
        let next = own.or_else(|| p.view.trail.borrow().iter().find(|s| there(s)).cloned());
        let first = || (spots.iter().map(|(s, _)| s)).find(|s| s.is_row()).cloned();
        let to = next.or_else(first).unwrap_or(Spot::Nowhere);
        drop(spots);
        let became = match p.at {
            Spot::Request(n) if follow => self.became(n, now),
            _ => None,
        };
        let p = self.page();
        let became = became.filter(|s| p.view.spots.borrow().iter().any(|(x, _)| x == s));
        let to = became.unwrap_or(to);
        if !follow && to.row().as_ref().unwrap_or(&to) != p.at.row().as_ref().unwrap_or(&p.at) {
            p.landed = Some(now);
        }
        let was = p.on_request();
        p.at = to;
        if p.on_request() != was {
            // A `1` from just now was for the row that left.
            p.other = Some(now);
        }
        true
    }

    /// Was it `→` that opened the page, it goes into no session while it is held down.
    pub(in crate::fleet::view) fn arrow_opened_page(&mut self, now: Instant) {
        if let Some(p) = &mut self.lists.page {
            p.arrow = Some((now, false));
        }
    }

    /// `→` opens what is folded under the cursor, and goes into its session once that is open.
    fn page_right(&mut self, now: Instant) -> Action {
        let p = self.lists.page.as_ref().expect("a page is open");
        if within(p.arrow.map(|(at, _)| at), now, super::HELD_DOWN) {
            // The one that opened it, held down.
            self.page().arrow = Some((now, false));
            return Action::None;
        }
        if !p.folded(self) {
            let to = p.leads_to(self);
            return to.map_or(Action::None, |(id, _)| self.attach_there(&id, now));
        }
        let at = p.at.clone();
        let p = self.page();
        (p.digit, p.arrow) = (None, Some((now, false)));
        match at {
            Spot::Question(key) => self.enter_question(key, now),
            Spot::Request(n) => {
                self.enter_request(n);
                self.page().follow = true;
            }
            _ => {}
        }
        Action::None
    }

    /// Open the session that the cursor leads to, but not with a key that was for a row that just went.
    fn attach_there(&mut self, id: &str, now: Instant) -> Action {
        let p = self.page();
        if within(p.landed, now, TOO_SOON) {
            p.note("not opened: what was there is gone, press again", now);
            return Action::None;
        }
        attach(self, id, now)
    }

    /// What stands for request `n` where it has no row of its own: its question, or what is finished.
    fn became(&self, n: u64, now: Instant) -> Option<Spot> {
        let p = self.lists.page.as_ref()?;
        let read = p.read.as_ref()?;
        let asks = data::states(self, read, now_ms()).remove(&n)?.asks;
        let question = (p.rows.iter()).find(|r| asks.contains(&data::called(&r.key)));
        if let Some(r) = question {
            return Some(Spot::Question(r.key.clone()));
        }
        let mut builder = Builder::new(self, p, read, (0, 0, 0), now, now_ms());
        builder.counts();
        let finished = builder.finished_since().contains(&n);
        finished.then_some(Spot::Fold(Fold::Finished))
    }

    fn page_enter(&mut self, now: Instant) -> Action {
        let p = self.page();
        p.digit = None;
        let last = p.entered.replace(now);
        let again = within(last, now, super::HELD_DOWN);
        p.stroke = match within(last, now, super::REPEATS) {
            true => Stroke::Repeat,
            false => Stroke::Enter,
        };
        if p.stroke == Stroke::Repeat {
            if let Spot::Question(k) = p.at.clone() {
                if self.not_sent_after_all(&k, now) {
                    return Action::None;
                }
            }
        }
        // What the same `enter` just did isn't undone by it.
        let p = self.lists.page.as_ref().expect("a page is open");
        let done = match &p.at {
            Spot::Question(k) => !self.waits(k),
            Spot::Request(n) => p.words.fine.contains_key(n),
            _ => false,
        };
        let held_down = p.stroke == Stroke::Repeat;
        if done && (held_down || again && !p.writes()) {
            return Action::None;
        }
        let p = self.page();
        if p.read.is_none() {
            (p.trouble, p.unread) = (None, None);
            self.lists.again = None;
            self.lists_changed();
            return Action::None;
        }
        if p.find.is_none() {
            if let Some(done) = self.enter_written(now) {
                return done;
            }
        }
        let p = self.page();
        let text = p.typed().map(|i| i.text.trim().to_owned());
        let Some(text) = text.filter(|_| p.typing() != Typing::Find) else {
            return self.page_do(now);
        };
        if text.is_empty() {
            return Action::None;
        }
        if only_a_number(&text) {
            p.note(
                "not sent: a number alone says too little. Add a word to it",
                now,
            );
            return Action::None;
        }
        if text.len() > MAX_TEXT {
            p.note("not sent: that is too long for one message", now);
            return Action::None;
        }
        let about = match p.typing() {
            Typing::Own(Key::Prompt(_, id)) => {
                if text.chars().count() > MAX_WORDS {
                    p.note("not sent: that is too long to go with a Deny", now);
                    return Action::None;
                }
                return self.prompt_press(&id, Choice::Deny, false, now);
            }
            Typing::Own(key) => {
                if let Key::Change(n) = key {
                    self.answer_change(n, None, Some(text), now);
                    return Action::None;
                }
                if within(p.came_up, now, TOO_SOON) {
                    p.note("not sent: enter again", now);
                    return Action::None;
                }
                if !self.dialog_ready(&key, now) {
                    return Action::None;
                }
                if matches!(key, Key::Asked(n) if !self.is_sure(n, None, Some(&text), now)) {
                    return Action::None;
                }
                let p = self.page();
                p.input().clear();
                match key {
                    Key::Asked(n) => self.answer(n, None, Some(text), now),
                    key => {
                        let ticks = p.asks(&key).and_then(|a| a.ticks());
                        let given = asked::Given {
                            picked: ticks.into_iter().flatten().copied().collect(),
                            words: Some(text),
                        };
                        self.answer_dialog(&key, given, now);
                    }
                }
                return Action::None;
            }
            Typing::Tell(n) => Some(n),
            _ if within(p.moved, now, TOO_SOON) => {
                p.note("not sent: enter again", now);
                return Action::None;
            }
            _ => None,
        };
        // Pictures go into the assistant's folder: without its session the words stay.
        let images = p.words.pictures.get(&about).cloned().unwrap_or_default();
        let images = referenced(&text, images);
        let list = p.list.clone();
        let read = self.page_read().filter(|_| !images.is_empty());
        let to = read.and_then(|r| data::assistant(self, r));
        let to = to.map(|s| s.info.session_id.clone());
        let p = self.page();
        if to.is_none() && !images.is_empty() {
            let why = "Not sent: the assistant's session isn't there to take a picture.";
            p.words.failed = Some(why.into());
            return Action::None;
        }
        p.words.failed = None;
        p.input().clear();
        p.words.pictures.remove(&about);
        // The next `enter` is not to allow what was behind those words.
        p.not_on_allow();
        let missing = about.is_some_and(|n| p.lacks(n));
        let mut stood = None;
        if let Some(n) = about {
            p.at = Spot::Request(n);
            if missing {
                // It is not among the finished any more.
                (p.missing, p.open) = (None, None);
                stood = p.words.lacks.remove(&n);
            }
        }
        // Words that may have arrived go under the id they had: they are kept once.
        let retry = &mut p.words.retry;
        let same = |u: &Unsent| {
            let had = u.pictures.as_ref().map_or(&[][..], |w| &w.images);
            u.text == text && u.about == about && had == images
        };
        let again = retry.iter().position(same).map(|i| retry.remove(i));
        let pictures = to.map(|to| Pictures {
            images,
            wrote: None,
            to,
        });
        let (send_id, pictures) = match (again, pictures) {
            (Some(u), Some(new)) => match u.pictures {
                // Their paths are in the folder of the session that it was then.
                Some(was) if was.wrote.is_some() && was.to != new.to => {
                    (crate::util::random_hex(16), Some(new))
                }
                Some(was) => {
                    let wrote = was.wrote;
                    (u.send_id, Some(Pictures { wrote, ..new }))
                }
                None => (u.send_id, Some(new)),
            },
            (Some(u), None) => (u.send_id, None),
            (None, new) => (crate::util::random_hex(16), new),
        };
        p.words.said.push(Said {
            send_id: send_id.clone(),
            text: text.clone(),
            about,
            missing,
            stood,
            kept: None,
            pictures: pictures.clone(),
        });
        Action::Page(Do::Say {
            list,
            text,
            send_id,
            about,
            missing,
            pictures,
        })
    }

    /// The box that pauses the assistant or turns it off.
    fn page_turn(&mut self, now: Instant) {
        let list = self.page().list.clone();
        if !self.ask_to_turn_list(&list, now) {
            let text = match self.page_read().map_or(NoTurn::NotHere, NoTurn::of) {
                NoTurn::Off => "it is off already",
                NoTurn::OldServer => "to pause it here, the fleet server has to be updated first",
                NoTurn::NotHere => {
                    "it was not set up here: to stop it, stop its session in your session list"
                }
            };
            self.page().note(text, now);
        }
    }

    /// What `enter` does where the cursor is.
    fn page_do(&mut self, now: Instant) -> Action {
        let at = self.page().at.clone();
        match at.clone() {
            Spot::Nowhere => self.page().step(0),
            Spot::Steps => {}
            Spot::Question(key) => self.enter_question(key, now),
            Spot::Pictures(Key::Asked(n)) => return self.see(n, now),
            Spot::Pictures(key @ (Key::Dialog(..) | Key::Need(..))) => {
                return self.see_waiting(&key, now)
            }
            Spot::Pictures(key @ Key::Session(_)) => {
                let of = self.on_board(&key);
                self.page().note("opening it in your browser…", now);
                return of.map_or(Action::None, Action::Answer);
            }
            Spot::All(key) => {
                let p = self.page();
                p.all.insert(key.clone());
                p.at = Spot::Question(key);
            }
            Spot::Copy(Key::Asked(n)) => {
                let Some(run) = self.question(n).and_then(|q| q.run.clone()) else {
                    return Action::None;
                };
                return Action::Page(Do::Copy(n, run.text));
            }
            Spot::Step(key, i) => self.dialog_step(&key, i, now),
            Spot::Choice(Key::Prompt(_, id), n) => {
                let c = if n == 1 { Choice::Allow } else { Choice::Deny };
                return self.prompt_press(&id, c, false, now);
            }
            Spot::Choice(key @ (Key::Dialog(..) | Key::Need(..)), n) => {
                let p = self.page();
                let own = p.typing() != Typing::Field;
                let ticks = p.asks(&key).and_then(|a| a.ticks()).cloned();
                let words = p.words.own.get(&key).map(|i| i.text.trim().to_owned());
                let words = words.filter(|w| !w.is_empty());
                let given = match ticks {
                    // Their own words, and none are there yet.
                    None if own => return Action::None,
                    None => asked::Given {
                        picked: vec![n],
                        words: None,
                    },
                    Some(t) if t.is_empty() && words.is_none() => {
                        p.tick(&key, n);
                        return Action::None;
                    }
                    Some(t) => asked::Given {
                        picked: t.into_iter().collect(),
                        words,
                    },
                };
                if within(p.came_up, now, TOO_SOON) {
                    p.note("not sent: enter again", now);
                    return Action::None;
                }
                if !self.dialog_ready(&key, now) {
                    return Action::None;
                }
                if given.words.is_some() {
                    self.page().words.own.remove(&key);
                }
                self.answer_dialog(&key, given, now);
            }
            Spot::Choice(Key::Asked(n), picked) => {
                let p = self.page();
                if p.typing() != Typing::Field {
                    // Their own words, and none are there yet.
                    return Action::None;
                }
                if within(p.came_up, now, TOO_SOON) {
                    p.note("not sent: enter again", now);
                    return Action::None;
                }
                if self.is_sure(n, Some(picked), None, now) {
                    self.answer(n, Some(picked), None, now);
                }
            }
            Spot::Choice(Key::Change(n), picked) if picked <= SAYS.len() => {
                self.answer_change(n, Some(picked), None, now);
            }
            Spot::Pictures(_) | Spot::Copy(_) | Spot::Choice(..) | Spot::Read(..) => {}
            Spot::Script(_)
            | Spot::Wrote(_)
            | Spot::New(_)
            | Spot::Way(_)
            | Spot::ReadWay(_)
            | Spot::EndWay(_) => return self.do_script(at, now),
            Spot::Back(_)
            | Spot::Decision(_)
            | Spot::Undo(_)
            | Spot::UndoYes(_)
            | Spot::UndoNo(_)
            | Spot::Again(..)
            | Spot::Assistant
            | Spot::Area(_)
            | Spot::Level(..)
            | Spot::HowTo(_)
            | Spot::Rule(_)
            | Spot::EndRule(_) => return self.do_levels(at, now),
            Spot::Turn => self.page_turn(now),
            Spot::Message(n) => self.enter_message(n),
            Spot::Fold(Fold::Others) => {
                let p = self.lists.page.as_ref().expect("a page is open");
                let open = p.open_question();
                let mut others = p.rows.iter().map(|r| &r.key).filter(|k| Some(*k) != open);
                let first = others.find(|k| self.waits(k)).cloned();
                let p = self.page();
                p.toggle(Fold::Others);
                // Its row is gone: the first of them stands there now.
                if let Some(k) = first {
                    p.at = Spot::Question(k);
                }
            }
            Spot::Fold(Fold::Sessions) => {
                let first = (self.lists.page.as_ref())
                    .zip(self.page_read())
                    .and_then(|(p, r)| {
                        Builder::new(self, p, r, (0, 0, 0), now, r.now).first_session()
                    });
                let p = self.page();
                p.toggle(Fold::Sessions);
                // Its row gives way to them.
                p.at = first.unwrap_or(Spot::Nowhere);
            }
            Spot::Fold(Fold::More(a)) => {
                // Its row gives way to them.
                let read = self.page_read();
                let first = read.and_then(|r| first_of_more(r, a));
                let p = self.page();
                p.toggle(Fold::More(a));
                p.at = first.map_or(Spot::Area(a), Spot::Decision);
            }
            Spot::Fold(f) => self.page().toggle(f),
            Spot::Request(n) => {
                // What was found is opened.
                let finds = self.page().find.is_some();
                match (!finds).then(|| self.press_back(n, now)).flatten() {
                    Some(action) => return action,
                    None => {
                        self.enter_request(n);
                        self.page().follow = true;
                    }
                }
            }
            Spot::Fine(n) => return self.press_fine(n, now),
            Spot::Missing(n) => self.say_missing(n, now),
            Spot::Tell(_) | Spot::Approve | Spot::Wrong => {}
            Spot::On(_, id) | Spot::Session(id) => return self.attach_there(&id, now),
            Spot::Link(n, i) => {
                let r = self.page_read().and_then(|r| r.whole.requests.get(&n));
                let link = r.and_then(|r| r.links.get(i)).cloned();
                return match link.filter(|l| super::super::ui::safe_url(l)) {
                    Some(url) => Action::OpenUrl(url),
                    None => {
                        self.page().note("that link can't be opened from here", now);
                        Action::None
                    }
                };
            }
            Spot::Drop(n) => {
                let p = self.page();
                p.dropping = Some(n);
                p.came_up = Some(now);
                p.at = Spot::DropNo(n);
                p.view.loose.set(false);
            }
            Spot::DropYes(n) => {
                let p = self.page();
                if p.dropping != Some(n) {
                    // Nothing on the screen asked it.
                    p.at = Spot::Drop(n);
                    return Action::None;
                }
                if within(p.came_up, now, TOO_SOON) {
                    p.note("not dropped: enter again", now);
                    return Action::None;
                }
                (p.dropping, p.open) = (None, None);
                (p.at, p.follow) = (Spot::Request(n), true);
                let list = p.list.clone();
                return Action::Page(Do::Drop { list, request: n });
            }
            Spot::DropNo(n) => {
                let p = self.page();
                p.dropping = None;
                p.at = Spot::Drop(n);
            }
        }
        Action::None
    }

    fn enter_question(&mut self, key: Key, now: Instant) {
        if self.page().find.take().is_some() && !self.waits(&key) {
            return;
        }
        if self.page().open_question() == Some(&key) {
            return;
        }
        if self.waits(&key) {
            self.open_question(key, now);
            return;
        }
        if self.said_yes(&key) {
            return;
        }
        if !self.can_change(&key) {
            let answered = |n: u64| self.question(n).is_some_and(|q| q.answer.is_some());
            let its = matches!(key, Key::Asked(n) if answered(n) || self.held(&key).is_some());
            if its {
                let text = match self.held(&key) {
                    Some(h) if h.tried.is_some() => "it may be there already, and is tried again",
                    Some(_) => "it is on its way: enter again",
                    None => "the assistant has your answer: write below what is different",
                };
                self.page().note(text, now);
            }
            return;
        }
        // Back to what it was: nothing goes until it is answered again.
        if !self.web_taken_back(&key) {
            return self.page().note("it is on its way by now", now);
        }
        let list = self.page().list.clone();
        let held = &mut self.lists.held;
        let i = held.iter().position(|h| h.key == key && h.list == list);
        if let (Some(i), Key::Dialog(..) | Key::Need(..)) = (i, &key) {
            let h = held.remove(i);
            self.dialog_back(h);
        } else if let Some(words) = i.map(|i| held.remove(i)).and_then(|h| h.words.or(h.draft)) {
            self.page()
                .words
                .own
                .entry(key.clone())
                .or_default()
                .set(&words);
        }
        self.open_question(key, now);
    }

    fn enter_message(&mut self, n: u64) {
        let p = self.page();
        if !p.whole.remove(&n) {
            p.whole.insert(n);
        }
    }

    /// Open request `n`, or close it. What it is folded in unfolds.
    fn enter_request(&mut self, n: u64) {
        let Some(read) = self
            .page_read()
            .filter(|r| r.whole.requests.contains_key(&n))
        else {
            return;
        };
        let top = read.whole.requests[&n].parent.unwrap_or(n);
        let stood = data::states(self, read, now_ms());
        let queued = (stood.get(&top)).is_some_and(|s| s.state == Some(State::Queued));
        let p = self.page();
        let found = p.find.take().is_some();
        if p.open == Some(Open::Request(top)) && !found {
            p.open = None;
            return;
        }
        p.unfolded.extend(queued.then_some(Fold::Queued));
        p.open = Some(Open::Request(top));
        p.dropping = None;
        p.view.loose.set(false);
        p.at = Spot::Request(top);
    }

    /// What opens the questions on its own board in the browser, where that is what the session of `key` waits
    /// with.
    pub(super) fn on_board(&self, key: &Key) -> Option<super::super::ask_page::Of> {
        let Key::Session(id) = key else {
            return None;
        };
        let s = data::session(self, id).filter(|s| s.offline_since.is_none())?;
        let asks = super::super::model::board_asks(&s.info) > 0 && !self.asks_itself(s);
        asks.then(|| super::super::ask_page::Of::Board {
            session: s.info.session_id.clone(),
            id: None,
        })
    }

    /// The question `key`, which waits, with what belongs to it, in the browser: it can be answered there.
    fn see_waiting(&mut self, key: &Key, now: Instant) -> Action {
        let p = self.page();
        p.note("opening it in your browser…", now);
        p.in_browser(key).map_or(Action::None, Action::Answer)
    }

    /// The pictures of question `n`, in the browser.
    fn see(&mut self, n: u64, now: Instant) -> Action {
        let key = Key::Asked(n);
        if self.waits(&key) {
            return self.see_waiting(&key, now);
        }
        let Some((q, read)) = self.question(n).zip(self.page_read()) else {
            return Action::None;
        };
        let own = read.whole.about.assistant.as_deref();
        let capabilities = &self.snap.server_capabilities;
        let copies = capabilities
            .iter()
            .any(|c| c == crate::fleet::proto::server_capability::QUESTION_PICTURES);
        let list = self.lists.page.as_ref().map(|p| p.list.clone());
        let one = |(at, p): (usize, &crate::fleet::list::Picture)| {
            let s = p
                .session
                .as_deref()
                .or(own)
                .and_then(|id| data::session(self, id));
            pictures::Picture {
                from: s.map(|s| (s.machine.clone(), s.info.session_id.clone())),
                path: p.path.clone(),
                caption: p.caption.clone(),
                copy: list.clone().filter(|_| copies).map(|l| (l, n, at + 1)),
            }
        };
        let all: Vec<_> = q.pictures.iter().enumerate().map(one).collect();
        let show = pictures::Show {
            title: q.text.clone(),
            text: q.detail.clone(),
            pictures: all,
            files: Vec::new(),
            message: String::new(),
        };
        let nowhere = |p: &pictures::Picture| p.from.is_none() && p.copy.is_none();
        if show.pictures.iter().all(nowhere) {
            self.page()
                .note("the session that has the pictures is gone", now);
            return Action::None;
        }
        self.page().note("opening them in your browser…", now);
        Action::Page(Do::Pictures(show))
    }
}
