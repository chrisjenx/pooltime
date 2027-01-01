//! Setting up a project's assistant (#658): it reads, proposes one [`Page`], and works once its owner said
//! yes to just that page. Until then it decides, files and starts nothing, whatever it says.
//!
//! What it may propose is capped here ([`highest`]), so that nothing it read can talk its way to more. The
//! owner sets any level on the page, to the words they were shown.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::levels::{seen, Area, Level, Moved, Mover, NewStage};
use super::work::{note, refuse, some, Done, New, MAX_LINE, MAX_TITLE};
use super::{LeftOut, Message, Running, Source, Stage, Who, Whole};

/// What it found that it can put on the list, and sessions that it can name.
const MAX_FOUND: usize = 5;
const MAX_SEEN: usize = 20;
/// Sessions it started that are remembered.
const MAX_STARTED: usize = 500;

/// How an assistant came to be, for a list that was set up.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Setup {
    /// When the session that reads was asked for, in Unix milliseconds.
    pub started_at: u64,
    /// The list was made for it: turned off before a yes, it goes too.
    pub made: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<Page>,
    /// What it has looked at so far.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub looked: Option<Looked>,
    /// When the owner last said that something on the page is wrong; over with the next page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wrong_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approved: Option<Approved>,
    /// Its session is to be let work and told why: not done yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goes_on: Option<GoesOn>,
    /// Its session was let work, or may have been, and its machine hasn't said since that it is held.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub let_work: bool,
    /// It was turned off, and the sessions it started aren't given to the owner yet.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub frees: bool,
    /// The sessions it started, by the ids they keep.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub started: Vec<String>,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// What there was when it looked, for its owner to see while it reads.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Looked {
    pub at: u64,
    /// GitHub answered: then so many issues and pull requests are open.
    pub github: bool,
    pub issues: u64,
    pub pulls: u64,
    /// The sessions of the project, without its own.
    pub sessions: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoesOn {
    Approved,
    Resumed,
}

/// The owner's yes to a page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Approved {
    pub at: u64,
    /// The view it was pressed in.
    pub view: String,
    /// SHA-256 of the page as it was shown, and of the levels they changed on it.
    pub digest: String,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// What it proposes. As with a [change](super::levels::What) it takes no field that it doesn't know: a yes
/// would go to something that nobody was shown.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub at: u64,
    /// By what it knows how work gets done there.
    pub how: String,
    pub stages: Vec<Stage>,
    pub levels: BTreeMap<Area, Pick>,
    /// Out of how much it chose what it found.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub from: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub found: Vec<Found>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<Seen>,
}

/// The level it proposes for an area.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pick {
    pub level: Level,
    /// What the owner did that it follows from.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
    /// A higher one that it would suggest, which the owner sets themselves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggests: Option<Level>,
}

/// Something open that it would put on the list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Found {
    pub title: String,
    pub words: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

/// A session of the owner's, and whether the assistant watches it or leaves it alone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Seen {
    pub id: String,
    pub name: String,
    pub watch: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
}

/// A page as the assistant proposes it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NewPage {
    pub how: String,
    pub stages: Vec<NewStage>,
    pub levels: Vec<NewPick>,
    pub from: String,
    pub found: Vec<NewFound>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewPick {
    pub area: Area,
    pub level: Level,
    #[serde(default)]
    pub why: String,
    #[serde(default)]
    pub suggests: Option<Level>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewFound {
    pub title: String,
    pub words: String,
    #[serde(default)]
    pub link: Option<String>,
}

/// A level the owner set on the page, and what it lets the assistant do as they were shown it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chosen {
    pub area: Area,
    pub level: Level,
    pub does: String,
}

/// The highest level that an assistant may propose for `area` by itself.
fn highest(area: Area) -> Level {
    match area {
        Area::Merge | Area::Look | Area::Cleanup => Level::Some,
        Area::Release | Area::Start | Area::Money | Area::Irreversible => Level::Ask,
    }
}

/// Whether a stage's name reads as one name, and as what it is: an arrow in it would make it look like
/// several, a quote like the page's own words, and other signs may show nothing at all.
pub fn is_a_name(name: &str) -> bool {
    // Letters by Unicode that show nothing.
    let empty = |c: char| matches!(c, '\u{115f}' | '\u{1160}' | '\u{3164}' | '\u{ffa0}');
    let fine = |c: char| c.is_alphanumeric() && !empty(c) || " ()-/.,&+#'’".contains(c);
    // A word in two alphabets passes for one that it isn't.
    let mixed = |w: &str| {
        let other = |c: char| matches!(c, '\u{370}'..='\u{52f}' | '\u{1d00}'..='\u{1dbf}');
        w.contains(other) && w.contains(|c: char| c.is_ascii_alphabetic())
    };
    name.chars().all(fine) && name.contains(char::is_alphanumeric) && !name.split(' ').any(mixed)
}

/// Whether a kind of request is only that: it stands in brackets behind a stage's name, where the page
/// says who passes it.
pub fn is_a_kind(kind: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == ' ' || c == '-';
    is_a_name(kind) && kind.chars().all(word) && !names_the_owner(kind)
}

/// Whether `text` has a word for the owner in it.
pub fn names_the_owner(text: &str) -> bool {
    let text = text.to_lowercase();
    let mut words = text.split(|c: char| !c.is_alphanumeric());
    words.any(|w| w.starts_with("you") || w.starts_with("owner"))
}

impl Setup {
    /// The page that waits for the owner's yes.
    pub fn open_page(&self) -> Option<&Page> {
        let page = self.page.as_ref()?;
        let waits = self.approved.is_none() && self.wrong_at.is_none();
        waits.then_some(page)
    }
}

impl Whole {
    /// Whether it is being set up: it has only been let read so far.
    pub fn is_set_up_now(&self) -> bool {
        self.about.running == Running::SettingUp && self.about.setup.is_some()
    }

    /// The sessions that are the assistant's: those it started, and those on its requests.
    pub fn its_sessions(&self) -> HashSet<String> {
        let started = self.about.setup.iter().flat_map(|s| &s.started);
        let on = self.requests.values().flat_map(|r| &r.who).map(|w| &w.id);
        started.chain(on).cloned().collect()
    }

    /// The assistant started session `id`.
    pub fn note_started(&mut self, id: &str) {
        let Some(s) = &mut self.about.setup else {
            return;
        };
        if !s.started.iter().any(|x| x == id) {
            s.started.push(id.to_owned());
            let over = s.started.len().saturating_sub(MAX_STARTED);
            s.started.drain(..over);
        }
    }

    /// Set up an assistant for this list, from the start. What an earlier one was let do is kept.
    pub fn begin_setup(&mut self, made: bool, now: u64) {
        self.about.assistant = None;
        self.about.running = Running::SettingUp;
        self.about.setup = Some(Setup {
            started_at: now,
            made,
            ..Setup::default()
        });
    }

    /// Propose the page, in place of one before. `sessions` are of this project, by the ids they keep.
    pub fn propose_page(&mut self, new: NewPage, sessions: Vec<Seen>, now: u64) -> Done {
        if !self.is_set_up_now() {
            return refuse("nobody sets you up now: propose changes with list_propose");
        }
        if self.said_of_the_page().any(|m| m.read_at.is_none()) {
            return refuse("your user said something about the page: call list_show first");
        }
        let mut levels = BTreeMap::new();
        for p in &new.levels {
            let name = p.area.id();
            if p.level > highest(p.area) || p.area.does(p.level).is_none() {
                return refuse(format!(
                    "{name} starts at {} at most, whatever you saw: only your user sets it higher. Say \
                     what you would suggest with `suggests`, but never for money",
                    highest(p.area).id()
                ));
            }
            let why = match some(&p.why) {
                Some(w) => seen("`why`", w, MAX_LINE)?,
                None if p.level > Level::Ask && p.area != Area::Cleanup => {
                    return refuse(format!(
                        "say in `why` what your user did that {name} at {} follows from; else it is ask",
                        p.level.id()
                    ))
                }
                None => String::new(),
            };
            let offered = |s: &Level| p.area.does(*s).is_some() && *s > p.level;
            if p.suggests
                .is_some_and(|s| p.area == Area::Money || !offered(&s))
            {
                return refuse(format!("that can't be suggested for {name}"));
            }
            let pick = Pick {
                level: p.level,
                why,
                suggests: p.suggests,
            };
            if levels.insert(p.area, pick).is_some() {
                return refuse(format!("{name} is there twice"));
            }
        }
        if new.found.len() > MAX_FOUND || sessions.len() > MAX_SEEN {
            return refuse(format!(
                "at most {MAX_FOUND} things found, those that matter most, and {MAX_SEEN} sessions"
            ));
        }
        let found = |f: &NewFound| {
            let link = match f.link.as_deref().and_then(some) {
                Some(l) if !l.starts_with("https://") => {
                    return refuse("a link is a whole one: https://…");
                }
                Some(l) => Some(seen("a link", l, 300)?),
                None => None,
            };
            Ok(Found {
                title: seen("a title", &f.title, MAX_TITLE)?,
                words: seen("`words`", &f.words, MAX_LINE)?,
                link,
            })
        };
        for s in &new.stages {
            let odd = s.kinds.iter().find(|k| !is_a_kind(k));
            if let Some(name) = odd.or(Some(&s.name).filter(|n| !is_a_name(n))) {
                return refuse(format!(
                    "a stage's name and its kinds are a word or two, in letters and digits: {name:?} isn't"
                ));
            }
        }
        let page = Page {
            at: now,
            how: seen("`how`", &new.how, MAX_LINE)?,
            stages: self.new_stages(&new.stages)?,
            levels,
            from: match some(&new.from) {
                Some(f) => seen("`from`", f, MAX_LINE)?,
                None => String::new(),
            },
            found: new.found.iter().map(found).collect::<Done<_>>()?,
            sessions,
        };
        for m in self.messages.values_mut().filter(|m| of_the_page(m)) {
            m.sorted_at = Some(now);
            m.left_out = vec![LeftOut {
                quote: m.text.clone(),
                why: "about the set-up page, which was changed for it".into(),
                more: Map::new(),
            }];
        }
        let s = self.about.setup.as_mut().expect("it is being set up");
        s.page = Some(page);
        s.wrong_at = None;
        Ok(())
    }

    /// What the owner said about the page that isn't dealt with.
    pub fn said_of_the_page(&self) -> impl Iterator<Item = &Message> {
        self.messages.values().filter(|m| of_the_page(m))
    }

    /// The assistant is shown what they said.
    pub fn show_said(&mut self, now: u64) {
        for m in self.messages.values_mut().filter(|m| of_the_page(m)) {
            m.read_at.get_or_insert(now);
        }
    }

    /// The owner says that something on the page is wrong. Sent twice, it is there once.
    pub fn page_is_wrong(&mut self, text: &str, key: String, now: u64) -> Done<bool> {
        let text = note("what is wrong", text)?;
        if let Some(m) = (self.messages.values()).find(|m| m.key.as_ref() == Some(&key)) {
            return match m.text == text {
                true => Ok(false),
                false => refuse("something else was said with that send_id: take a new one"),
            };
        }
        let Some(s) = self
            .about
            .setup
            .as_mut()
            .filter(|s| s.open_page().is_some())
        else {
            return refuse("this page was approved or replaced meanwhile");
        };
        s.wrong_at = Some(now);
        let mut more = Map::new();
        more.insert(OF_PAGE.into(), json!(true));
        self.hear(Message {
            text,
            at: now,
            source: Source::Pressed,
            key: Some(key),
            session: None,
            session_name: None,
            to: None,
            change: None,
            asked: None,
            picked: false,
            pictures: 0,
            about: None,
            seen_at: None,
            sorted_at: None,
            read_at: None,
            left_out: Vec::new(),
            more,
        });
        Ok(true)
    }

    /// The page that waits for the owner, as a view shows it: a yes is to just this. An area that the
    /// owner set before (a list that is set up again) stays as it is.
    pub fn page(&self) -> Option<Value> {
        let p = self.about.setup.as_ref()?.open_page()?;
        let level = |a: Area| {
            let pick = p.levels.get(&a).filter(|_| self.moved(a).is_none());
            let level = self.page_level(p, a);
            let mut v = json!({
                "area": a, "name": a.name(), "level": level, "does": a.does(level),
                "why": pick.map(|k| k.why.as_str()).unwrap_or_default(),
                "kept": self.moved(a).is_some(),
            });
            if let Some(s) = pick.and_then(|k| k.suggests) {
                v["suggests"] = json!({ "level": s, "does": a.does(s) });
            }
            v
        };
        Some(json!({
            "how": p.how,
            "stages": p.stages,
            "levels": Area::ALL.map(level),
            "from": p.from,
            "found": p.found,
            "sessions": p.sessions,
        }))
    }

    fn page_level(&self, p: &Page, a: Area) -> Level {
        match (self.moved(a), p.levels.get(&a)) {
            (None, Some(pick)) => pick.level,
            _ => self.level(a),
        }
    }

    /// The owner says yes to the page, in view `view`, with the levels they changed on it. The caller has
    /// seen to it that they were shown just [`Whole::page`]. Only here does the assistant get to work.
    pub fn approve_page(&mut self, chosen: &[Chosen], view: &str, now: u64) -> Done {
        let (Some(shown), true) = (self.page(), self.is_set_up_now()) else {
            return refuse("this page was approved or replaced meanwhile");
        };
        let setup = self.about.setup.as_ref().expect("it has a page");
        let page = setup.page.clone().expect("it has a page");
        let mut levels: BTreeMap<Area, Level> =
            Area::ALL.map(|a| (a, self.page_level(&page, a))).into();
        for c in chosen {
            if c.area.does(c.level) != Some(c.does.as_str()) {
                return refuse(format!(
                    "{} doesn't do what you were shown: look at it again",
                    c.area.name()
                ));
            }
            // It takes a limit, and what was spent before.
            if c.area == Area::Money && c.level > self.level(Area::Money) {
                return refuse("set a limit for spending money once the assistant is on");
            }
            levels.insert(c.area, c.level);
        }
        self.set_stages(page.stages)?;
        self.settle_stale(now);
        for (area, to) in levels {
            if to == self.level(area) {
                continue;
            }
            self.move_level(Moved {
                area,
                from: self.level(area),
                to,
                at: now,
                by: Mover::Owner,
                why: String::new(),
                limit: None,
                change: None,
                decision: None,
                question: None,
                more: Map::new(),
            });
        }
        for f in page.found {
            let linked = |l: &String| {
                let mut open = self.requests.values().filter(|r| r.closed_at.is_none());
                open.any(|r| r.links.contains(l))
            };
            if f.link.as_ref().is_some_and(linked) {
                continue;
            }
            let new = New {
                title: f.title,
                words: f.words,
                links: f.link.into_iter().collect(),
                ..New::default()
            };
            self.add(new, None, Some("found when it was set up"), now)?;
        }
        let all = json!([shown, chosen]).to_string();
        self.about.running = Running::On;
        let s = self.about.setup.as_mut().expect("it has a page");
        s.approved = Some(Approved {
            at: now,
            view: view.to_owned(),
            digest: crate::release::sha256_hex(all.as_bytes()),
            more: Map::new(),
        });
        s.goes_on = Some(GoesOn::Approved);
        s.let_work = true;
        Ok(())
    }

    /// The owner starts an assistant for a list that was taken over, whose stages and levels they decided
    /// there, so that it needs no page. `digest` is of the levels that they were shown. Else it is as one
    /// that was approved.
    pub fn start_on_taken(&mut self, view: &str, digest: String, now: u64) -> Done {
        if !self.is_set_up_now() {
            return refuse("it was turned off meanwhile");
        }
        self.about.running = Running::On;
        let s = self.about.setup.as_mut().expect("it is being set up");
        s.page = None;
        s.approved = Some(Approved {
            at: now,
            view: view.to_owned(),
            digest,
            more: Map::new(),
        });
        s.goes_on = Some(GoesOn::Approved);
        s.let_work = true;
        Ok(())
    }

    /// The owner pauses the assistant, lets it go on or turns it off. One that was set up works only after
    /// their yes to its page.
    pub fn turn(&mut self, to: Running) -> Done {
        let is = self.about.running;
        let Some(s) = self.about.setup.as_mut().filter(|_| is != to) else {
            self.about.running = to;
            return Ok(());
        };
        match (is, to) {
            (_, Running::SettingUp) | (Running::Off, _) => {
                return refuse("it has to be set up again: start that anew")
            }
            (Running::SettingUp, _) => {
                return refuse("it is being set up: say yes to its page, or turn it off")
            }
            (_, Running::On) => {
                s.goes_on = Some(GoesOn::Resumed);
                s.let_work = true;
            }
            (_, Running::Paused | Running::Off) => s.goes_on = None,
        }
        s.frees = to == Running::Off;
        self.about.running = to;
        Ok(())
    }
}

/// Marks a message that is about the page.
const OF_PAGE: &str = "of_page";

fn of_the_page(m: &Message) -> bool {
    m.sorted_at.is_none() && m.more.get(OF_PAGE) == Some(&Value::Bool(true))
}

/// The ids of `sessions` as the page names them.
pub fn seen_sessions(sessions: Vec<(Who, bool, String)>) -> Done<Vec<Seen>> {
    let mut out: Vec<Seen> = Vec::new();
    for (who, watch, why) in sessions {
        if out.iter().any(|s| s.id == who.id) {
            return refuse(format!("{:?} is there twice", who.name));
        }
        let why = match some(&why) {
            Some(w) => seen("`why`", w, MAX_LINE)?,
            None => String::new(),
        };
        // Any session names itself.
        let hidden = |c: char| c.is_control() || crate::fleet::proto::hides(c);
        let mut name: String = who.name.chars().filter(|c| !hidden(*c)).collect();
        if name.chars().count() > MAX_TITLE {
            name = name.chars().take(MAX_TITLE - 1).chain(['…']).collect();
        }
        out.push(Seen {
            id: who.id,
            name,
            watch,
            why,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
