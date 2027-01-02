//! The way to an assistant (#658): its row on top of the session list, and the screens that a first-time
//! user goes through before it reads: what it is and where it runs, another repository or machine, and
//! whether to stop it, and then the box that pauses it or turns it off ([`turn`]). What is missing for it is looked up before anything is pressed, and said there.
//!
//! Nothing starts, is trusted, made or dropped but by an `enter` on a choice that says so, and none counts
//! right after the screen changed.

mod draw;
mod io;
#[cfg(test)]
mod tests;
mod turn;

use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use serde_json::{json, Value};

use super::app::{edit_op, within, Action, App};
use super::input::Input;
use super::model::{created, plain};
use super::page::Head;
use crate::fleet::list::Running;
use crate::fleet::proto::{server_capability, valid_github_project, FleetSession};

pub(super) use draw::{layout, paint, row, Layout};
pub(super) use io::{ask, here, Came, Do, Here};

/// An `enter` this soon after the screen changed was meant for what was there before.
const TOO_SOON: Duration = Duration::from_millis(1500);
/// How often it is looked again whether a machine is there by now.
const AGAIN: Duration = Duration::from_secs(5);
/// How long a start whose answer was lost may still show up in the lists.
const LOST_FOR: Duration = Duration::from_secs(6 * 60);
const SAID_FOR: Duration = Duration::from_secs(4);

/// Something that is missing, in the fleet server's words.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Missing {
    what: String,
    stops: bool,
    says: String,
    todo: Option<String>,
}

/// What a start would do, as the fleet server looked it up.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Checked {
    profile: Option<String>,
    machine: Option<String>,
    says: String,
    /// What becomes of it while the machine they work at sleeps, where it runs there.
    asleep: Option<String>,
    missing: Vec<Missing>,
    /// What a start does first on the machine: it goes with the yes just as it came.
    prepare: Option<Value>,
    machines: Vec<(String, String)>,
    /// How much is open on the list of an assistant that was turned off.
    before: Option<u64>,
}

/// `v` as it can stand on the screen: nothing in it can change how the rest reads.
fn shown(v: &str) -> String {
    plain(&v.replace(crate::fleet::proto::hides, " "))
}

impl Checked {
    fn of(v: &Value) -> Checked {
        let mut is = Checked::read(v);
        // A yes to what this version can't show would be a yes to something unseen.
        if !is.shows_all() && is.stop().is_none() {
            is.missing.push(Missing {
                what: "newer".into(),
                stops: true,
                says: "A start would do something that this pooltime can't show you.".into(),
                todo: Some("Update this one: pooltime update".into()),
            });
        }
        is
    }

    /// Whether the screen says all that a start would do first.
    fn shows_all(&self) -> bool {
        let Some(p) = &self.prepare else {
            return self.has("trust").is_none();
        };
        let known = |(k, v): (&String, &Value)| match k.as_str() {
            "trust" => v.is_null() || v.is_string(),
            "plugin" => v.is_boolean(),
            _ => false,
        };
        let trust = match (p["trust"].as_str(), self.has("trust")) {
            (Some(folder), Some(m)) => m.says.contains(&format!("the folder {folder} ")),
            (None, None) => true,
            _ => false,
        };
        let plugin = (p["plugin"] == true) == self.has("plugin").is_some();
        p.as_object().is_some_and(|p| p.iter().all(known)) && trust && plugin
    }

    fn read(v: &Value) -> Checked {
        let text = |v: &Value| v.as_str().map(shown);
        let each = |k: &str| v[k].as_array().cloned().unwrap_or_default();
        let missing = |m: &Value| Missing {
            what: text(&m["what"]).unwrap_or_default(),
            // What this version can't tell stops too.
            stops: m["stops"].as_bool().unwrap_or(true),
            says: text(&m["says"]).unwrap_or_default(),
            todo: text(&m["todo"]),
        };
        let machine = |m: &Value| Some((text(&m["name"])?, text(&m["says"]).unwrap_or_default()));
        Checked {
            profile: text(&v["profile"]),
            machine: text(&v["machine"]),
            says: text(&v["says"]).unwrap_or_default(),
            asleep: text(&v["asleep"]),
            missing: each("missing").iter().map(missing).collect(),
            prepare: v.get("prepare").filter(|p| p.is_object()).cloned(),
            machines: each("machines").iter().filter_map(machine).collect(),
            before: v["before"]["open"].as_u64(),
        }
    }

    fn has(&self, what: &str) -> Option<&Missing> {
        self.missing.iter().find(|m| m.what == what)
    }

    fn stop(&self) -> Option<&Missing> {
        self.missing.iter().find(|m| m.stops)
    }

    /// A machine may come while they look on.
    fn may_come(&self) -> bool {
        self.machine.is_none()
    }
}

/// What can be chosen on a screen.
#[derive(Clone, Debug, PartialEq)]
enum Choice {
    /// Start; for one that was turned off, whether its list is kept.
    Begin(Option<bool>),
    Look,
    Publish,
    OtherRepo,
    OtherMachine,
    Repo(String),
    Machine(String),
    Keep,
    Stop,
    /// Pause one that was approved, let it go on or turn it off.
    Turn(Running),
    SetUp,
}

/// A row that can be chosen: what it says, and more in grey.
#[derive(Clone, Debug, PartialEq)]
struct Row {
    choice: Choice,
    says: String,
    note: String,
    /// When they last worked there.
    at: Option<u64>,
}

fn row_of(choice: Choice, says: impl Into<String>, note: impl Into<String>) -> Row {
    let (says, note) = (says.into(), note.into());
    Row {
        choice,
        says,
        note,
        at: None,
    }
}

/// An assistant that is being set up, which they are asked whether to stop.
#[derive(Clone, Debug)]
struct Stopping {
    list: String,
    title: String,
    reads: bool,
}

#[derive(Debug)]
enum Show {
    /// What it is, and where it would run.
    About(Here),
    /// Which repository.
    Repos,
    Machines,
    Stop(Stopping),
    Turn(turn::Turning),
}

/// The screen that is open.
#[derive(Debug)]
struct Screen {
    show: Show,
    at: usize,
    /// What the choice under the cursor says.
    on: Option<String>,
    came_up: Instant,
    /// What is typed to find a repository.
    find: Input,
    /// The machine that they chose.
    machine: Option<String>,
    checked: Option<Checked>,
    /// Why that isn't known, or why it didn't start.
    trouble: Option<String>,
    /// That `trouble` is of a start, or of something else they pressed.
    failed: bool,
    /// When it was last looked up; none: now.
    looked: Option<Instant>,
    /// The folder was looked at, with who is signed in to GitHub.
    known: bool,
    /// The number of the look that is on its way.
    flying: Option<u64>,
    /// What they pressed that is on its way, and since when.
    going: Option<Instant>,
    note: Option<(String, Instant)>,
    /// Their yes covers something that had no room on the screen.
    cut: Cell<bool>,
    /// The screen before this one.
    back: Option<Box<Screen>>,
}

/// A start on its way.
#[derive(Clone, Debug)]
struct Begun {
    project: String,
    machine: String,
    since: Instant,
    gets: bool,
    /// Its answer was lost: the lists say whether it is there.
    lost: Option<Instant>,
}

/// The screens, and what is on its way.
#[derive(Default)]
pub(super) struct Start {
    /// The folder that the view was started in.
    pub here: Here,
    /// The row isn't wanted on the list.
    pub hidden: bool,
    /// `pooltime assistant`: open it once the lists are known.
    pub open_first: bool,
    screen: Option<Screen>,
    begun: Vec<Begun>,
    /// The folders whose repository is being made on GitHub, and since when.
    making: HashMap<PathBuf, Instant>,
    /// Why one didn't start, by its repository, until it is tried again.
    failed: HashMap<String, String>,
    out: Vec<Do>,
    next: u64,
}

impl Screen {
    fn new(show: Show, now: Instant) -> Screen {
        Screen {
            show,
            at: 0,
            on: None,
            came_up: now,
            find: Input::default(),
            machine: None,
            checked: None,
            trouble: None,
            failed: false,
            looked: None,
            known: false,
            flying: None,
            going: None,
            note: None,
            cut: Cell::new(false),
            back: None,
        }
    }

    fn project(&self) -> Option<&str> {
        match &self.show {
            Show::About(Here::Repo(p)) => Some(p),
            _ => None,
        }
    }

    /// Something else stands there: nothing that was on its way to the one before counts.
    fn anew(&mut self, now: Instant) {
        (self.at, self.came_up, self.note) = (0, now, None);
    }

    fn look_again(&mut self) {
        (self.looked, self.trouble, self.failed) = (None, None, false);
        // What is still to come is of what was there before.
        self.flying = None;
    }
}

/// The name of `owner/repo`.
fn short(project: &str) -> &str {
    project.rsplit('/').next().unwrap_or(project)
}

/// What was typed or pasted, as `owner/repo` on GitHub.
fn typed_project(text: &str) -> Option<String> {
    let text = text.trim();
    let of_link = crate::fleet::claude::prs::parse_remote(text);
    let p = of_link.unwrap_or_else(|| text.to_ascii_lowercase());
    valid_github_project(&p).then_some(p)
}

impl App {
    pub(super) fn on_start(&self) -> bool {
        self.start.screen.is_some()
    }

    /// Nothing of it is open or on its way.
    pub(super) fn start_settled(&self) -> bool {
        let s = &self.start;
        s.screen.is_none()
            && s.begun.is_empty()
            && s.making.is_empty()
            && s.out.is_empty()
            && !s.open_first
    }

    pub(super) fn can_check(&self) -> bool {
        let can = |c: &String| c == server_capability::ASSISTANT_CHECK;
        self.snap.server_capabilities.iter().any(can)
    }

    /// Whether the list has the row that sets one up.
    pub(super) fn offers_set_up(&self) -> bool {
        let shown = !self.start.hidden && self.filter().is_empty();
        shown && self.can_check() && self.lists_known()
    }

    /// The list of `project`'s assistant, but for one that was turned off.
    fn has_one(&self, project: &str) -> Option<&Head> {
        let of = self.profile.id();
        let its = |h: &&Head| {
            h.project.eq_ignore_ascii_case(project)
                && h.running != Running::Off
                && of.is_none_or(|p| p == h.profile)
        };
        self.heads().iter().find(its)
    }

    /// The folder's repository had one that was turned off, whose list is kept.
    fn had_one(&self) -> bool {
        let of = self.profile.id();
        self.start.here.project().is_some_and(|p| {
            self.heads().iter().any(|h| {
                h.running == Running::Off
                    && h.project.eq_ignore_ascii_case(p)
                    && of.is_none_or(|p| p == h.profile)
            })
        })
    }

    /// The folder's repository, if it has no assistant yet.
    fn wants_one(&self) -> Option<&Here> {
        match &self.start.here {
            Here::None => None,
            here if here.project().is_some_and(|p| self.has_one(p).is_some()) => None,
            here => Some(here),
        }
    }

    /// `enter` on the row.
    pub(super) fn open_start(&mut self, now: Instant) {
        let begun = self.start.begun.first();
        let screen = match (begun, self.wants_one()) {
            (Some(b), _) => self.about(Here::Repo(b.project.clone()), now),
            (None, Some(here)) => self.about(here.clone(), now),
            (None, None) => Screen::new(Show::Repos, now),
        };
        self.show(screen);
    }

    /// The screen of `here`, as far as that is: a start of it may be on its way, or have failed.
    fn about(&self, here: Here, now: Instant) -> Screen {
        let making = here.dir().and_then(|d| self.start.making.get(&d).copied());
        let mut s = Screen::new(Show::About(here), now);
        s.going = making;
        let Some(p) = s.project().map(str::to_owned) else {
            return s;
        };
        s.going = self.begun(&p).map(|b| b.since);
        if let Some(why) = self.start.failed.get(&p) {
            (s.trouble, s.failed) = (Some(format!("It didn't start: {why}.")), true);
        }
        s
    }

    /// The folder's repository is being made on GitHub.
    fn making_here(&self) -> bool {
        let dir = self.start.here.dir();
        dir.is_some_and(|d| self.start.making.contains_key(&d))
    }

    /// The last start for the folder's repository failed.
    fn failed_here(&self) -> bool {
        matches!(&self.start.here, Here::Repo(p) if self.start.failed.contains_key(p))
    }

    /// The start of `project` that is on its way.
    fn begun(&self, project: &str) -> Option<&Begun> {
        self.start.begun.iter().find(|b| b.project == project)
    }

    /// `pooltime assistant`: the page of the folder's assistant, or the way to one.
    pub(super) fn start_first(&mut self, now: Instant) {
        let known = self.lists_known() || (self.connected && !self.can_check());
        if !self.start.open_first || !known || self.on_page() {
            return;
        }
        self.start.open_first = false;
        let its = self.start.here.project().and_then(|p| self.has_one(p));
        let its = its.map(|h| h.id.clone());
        match its {
            Some(id) => self.open_list(id),
            None => self.open_start(now),
        }
    }

    fn show(&mut self, screen: Screen) {
        (self.peek, self.help) = (false, false);
        self.start.screen = Some(screen);
        self.start_hold();
        self.ask_sync();
    }

    /// Remember which repository the cursor is on: others may come before it.
    fn start_hold(&mut self) {
        let Some(s) = &self.start.screen else {
            return;
        };
        let on = self.choices(s).into_iter().nth(s.at).map(|r| r.says);
        if let Some(s) = &mut self.start.screen {
            s.on = on;
        }
    }

    /// The fleet's sessions or lists are others: the cursor stays on its repository.
    pub(super) fn start_follow(&mut self) {
        let Some(s) = self.start.screen.as_ref() else {
            return;
        };
        if !matches!(s.show, Show::Repos) {
            return;
        }
        let all = self.choices(s);
        let at = all.iter().position(|r| Some(&r.says) == s.on.as_ref());
        let at = at.unwrap_or(s.at.min(all.len().saturating_sub(1)));
        if let Some(s) = &mut self.start.screen {
            s.at = at;
        }
        self.start_hold();
    }

    /// `screen` over the one that is open.
    fn show_over(&mut self, mut screen: Screen) {
        screen.back = self.start.screen.take().map(Box::new);
        self.show(screen);
    }

    /// Back to the screen before, or off.
    fn close_start(&mut self, now: Instant) {
        let back = self.start.screen.take().and_then(|s| s.back);
        self.start.screen = back.map(|b| *b);
        if let Some(s) = &mut self.start.screen {
            s.came_up = now;
        }
        self.start_follow();
    }

    pub(super) fn hide_set_up(&mut self, now: Instant) {
        self.start.hidden = true;
        self.fix_selection();
        let text = "Hidden. To set up an assistant, run pooltime assistant in the repository.";
        self.set_status(text, false, now);
    }

    /// ctrl+x on an assistant that isn't approved: whether it asks.
    pub(super) fn ask_to_stop(&mut self, s: &FleetSession, now: Instant) -> bool {
        let id = self.list_of(s).map(|h| h.id.clone());
        id.is_some_and(|id| self.ask_to_stop_list(&id, now))
    }

    pub(super) fn ask_to_stop_list(&mut self, list: &str, now: Instant) -> bool {
        // An older server would stop also one that was approved meanwhile.
        if !self.can_check() {
            return false;
        }
        let head = self.heads().iter().find(|h| h.id == list);
        let set_up = |h: &&Head| h.running == Running::SettingUp && h.setup.is_some();
        let Some(h) = head.filter(set_up) else {
            return false;
        };
        let stopping = Stopping {
            list: h.id.clone(),
            title: h.title.clone(),
            reads: h.setup.as_ref().is_some_and(|s| s.is == "reading"),
        };
        self.show(Screen::new(Show::Stop(stopping), now));
        true
    }

    /// The repositories they worked in, the latest first, then the others that a machine has.
    fn repos(&self) -> Vec<Row> {
        let mut all: Vec<(String, Option<u64>)> = Vec::new();
        let here = match &self.start.here {
            Here::Repo(p) => Some((p.to_ascii_lowercase(), None)),
            _ => None,
        };
        let sessions = self.snap.sessions.iter();
        let of_session = sessions.filter(|s| !s.info.project.is_empty()).map(|s| {
            let active = s.info.activity.as_ref().and_then(|a| a.since);
            let at = active.max(s.info.finished_at).max(created(&s.info));
            (s.info.project.to_ascii_lowercase(), at)
        });
        let machines = self.snap.machines.iter().flat_map(|m| &m.repos);
        let of_machine = machines.filter_map(|r| Some((r.project.as_ref()?.to_lowercase(), None)));
        for (p, at) in of_session.chain(of_machine).chain(here) {
            if !valid_github_project(&p) {
                continue;
            }
            match all.iter_mut().find(|(is, _)| *is == p) {
                Some((_, was)) => *was = at.max(*was),
                None => all.push((p, at)),
            }
        }
        all.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        // Those that have one come last: there is nothing to set up.
        all.sort_by_key(|(p, _)| self.has_one(p).is_some());
        let row = |(p, at): (String, Option<u64>)| {
            let has = self.has_one(&p).is_some();
            let note = if has { "has one" } else { "" };
            Row {
                at: at.filter(|_| !has),
                ..row_of(Choice::Repo(p.clone()), p, note)
            }
        };
        all.into_iter().map(row).collect()
    }

    /// What can be chosen on the screen that is open.
    fn choices(&self, s: &Screen) -> Vec<Row> {
        match &s.show {
            Show::Repos => {
                let find = s.find.text.trim().to_lowercase();
                let mut all = self.repos();
                let typed = typed_project(&find);
                let find = typed.as_ref().unwrap_or(&find);
                all.retain(|r| r.says.contains(find));
                if let Some(p) = typed.filter(|p| !all.iter().any(|r| r.says == *p)) {
                    all.push(row_of(Choice::Repo(p.clone()), p, "from GitHub"));
                }
                all
            }
            Show::Machines => {
                let its = s.back.as_ref().and_then(|b| b.checked.as_ref());
                let all = its.map(|c| c.machines.clone()).unwrap_or_default();
                let row = |(name, says): (String, String)| {
                    row_of(Choice::Machine(name.clone()), name, says)
                };
                all.into_iter().map(row).collect()
            }
            Show::Stop(what) => {
                let (keep, stop) = match what.reads {
                    true => ("Keep reading", "Stop reading"),
                    false => ("Keep it", "Stop setting it up"),
                };
                vec![
                    row_of(Choice::Keep, keep, ""),
                    row_of(Choice::Stop, stop, ""),
                ]
            }
            Show::Turn(what) => turn::rows(what),
            Show::About(_) if s.going.is_some() => Vec::new(),
            Show::About(here) => self.about_choices(s, here),
        }
    }

    fn about_choices(&self, s: &Screen, here: &Here) -> Vec<Row> {
        let other = || row_of(Choice::OtherRepo, "Another repository…", "");
        let again = || row_of(Choice::Look, "Look again", "");
        match here {
            Here::Repo(_) if !self.can_check() => return vec![again()],
            Here::Repo(_) => {}
            Here::None => return vec![other()],
            Here::Elsewhere { .. } => return vec![other()],
            Here::Unpushed { .. } => return vec![again(), other()],
            Here::Only { login: None, .. } | Here::Only { commits: false, .. } => {
                return vec![again(), other()]
            }
            Here::Only { .. } => {
                let note = "it looks again and goes on";
                let make = here.would_be().map(|repo| {
                    let make = format!("Make a private repository on GitHub: {repo}");
                    row_of(Choice::Publish, make, "")
                });
                let own = row_of(Choice::Look, "I'll add one myself", note);
                return make.into_iter().chain([own, other()]).collect();
            }
        }
        if s.trouble.is_some() && s.checked.is_none() && s.looked.is_some() && s.flying.is_none() {
            return vec![again(), other()];
        }
        let Some(c) = &s.checked else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if c.stop().is_some() {
            out.push(again());
        } else {
            if c.has("github").is_some() {
                out.push(again());
            }
            // Each says all that it does.
            let says = |what: &str| {
                let trust = c.has("trust").map_or("", |_| "trust the folder and ");
                let without = c.has("github").map_or("", |_| " without GitHub");
                let all = format!("{trust}{what}{without}");
                let mut c = all.chars();
                let first = c.next().into_iter().flat_map(char::to_uppercase);
                first.chain(c).collect::<String>()
            };
            let start = if s.failed {
                "try again"
            } else {
                "start reading"
            };
            match c.before {
                None => out.push(row_of(Choice::Begin(None), says(start), "")),
                Some(_) => {
                    let keep = Choice::Begin(Some(true));
                    out.push(row_of(keep, says("go on with that list"), ""));
                    let fresh = Choice::Begin(Some(false));
                    out.push(row_of(fresh, says("start with an empty list"), ""));
                }
            }
        }
        out.push(other());
        if c.machines.len() > 1 {
            out.push(row_of(Choice::OtherMachine, "Another machine…", ""));
        }
        out
    }

    fn start_choose(&mut self, now: Instant) -> Option<()> {
        let s = self.start.screen.as_ref()?;
        let row = self.choices(s).into_iter().nth(s.at)?;
        let soon = within(Some(s.came_up), now, TOO_SOON);
        let (cut, checked, project) = (s.cut.get(), s.checked.clone(), s.project());
        let project = project.map(str::to_owned);
        let counts = match row.choice {
            Choice::Begin(_) => Some("not started"),
            Choice::Publish => Some("nothing was made"),
            Choice::Stop => Some("not stopped"),
            _ => None,
        };
        let has = match &row.choice {
            Choice::Repo(p) => self.has_one(p).map(|h| h.id.clone()),
            _ => None,
        };
        let s = self.start.screen.as_mut()?;
        if let Some(not) = counts {
            let why = match (soon, cut) {
                (true, _) => "enter again",
                (_, true) => "it takes a larger window to read all of it",
                _ => "",
            };
            if !why.is_empty() {
                s.note = Some((format!("{not}: {why}"), now));
                return None;
            }
        }
        match row.choice {
            Choice::Look => {
                s.look_again();
                s.anew(now);
                // Somebody else may be signed in to GitHub by now.
                if let Show::About(Here::Only { login, .. }) = &mut s.show {
                    (*login, s.known) = (None, false);
                }
                // So that they see that it does.
                s.checked = None;
                s.note = Some(("looking again…".into(), now));
            }
            Choice::OtherRepo => self.show_over(Screen::new(Show::Repos, now)),
            Choice::OtherMachine => self.show_over(Screen::new(Show::Machines, now)),
            Choice::Keep => self.close_start(now),
            Choice::Turn(to) => self.turn(to, now),
            Choice::SetUp => self.open_set_up(),
            Choice::Repo(p) => {
                // `esc` goes back to the repositories.
                s.back = None;
                match has {
                    Some(id) => {
                        self.start.screen = None;
                        self.open_list(id);
                    }
                    None => {
                        let screen = self.about(Here::Repo(p), now);
                        self.show_over(screen);
                    }
                }
            }
            Choice::Machine(m) => {
                self.close_start(now);
                let s = self.start.screen.as_mut()?;
                s.machine = Some(m);
                s.checked = None;
                s.look_again();
                s.anew(now);
            }
            Choice::Publish => {
                let Show::About(here) = &s.show else {
                    return None;
                };
                let (dir, repo) = (here.dir()?, here.would_be()?);
                s.going = Some(now);
                s.trouble = None;
                self.start.making.insert(dir.clone(), now);
                self.start.out.push(Do::Publish { dir, repo });
            }
            Choice::Stop => {
                let Show::Stop(what) = &s.show else {
                    return None;
                };
                let list = what.list.clone();
                s.going = Some(now);
                s.trouble = None;
                self.start.out.push(Do::Stop { list });
            }
            Choice::Begin(keep) => {
                let (c, project) = (checked?, project?);
                let mut body = json!({
                    "profile": c.profile?, "project": project, "machine": c.machine.clone()?,
                });
                if let Some(p) = c.prepare {
                    body["prepare"] = p;
                }
                if let Some(keep) = keep {
                    body["keep"] = json!(keep);
                }
                (s.going, s.trouble, s.failed) = (Some(now), None, false);
                self.start.failed.remove(&project);
                self.start.begun.push(Begun {
                    project: project.clone(),
                    machine: c.machine?,
                    since: now,
                    gets: c.says.contains("first"),
                    lost: None,
                });
                self.start.out.push(Do::Begin { project, body });
            }
        }
        None
    }

    pub(super) fn start_key(&mut self, key: KeyEvent, now: Instant) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let plain = !ctrl && !key.modifiers.contains(KeyModifiers::ALT);
        if key.code == KeyCode::Char('c') && ctrl {
            return self.interrupt(now);
        }
        let Some(s) = &self.start.screen else {
            return Action::None;
        };
        let n = self.choices(s).len();
        let finds = matches!(s.show, Show::Repos);
        let s = self.start.screen.as_mut().expect("it is open");
        s.note = None;
        match key.code {
            KeyCode::Esc if finds && !s.find.is_empty() => {
                s.find.clear();
                s.at = 0;
            }
            KeyCode::Esc => self.close_start(now),
            KeyCode::Left if plain && (!finds || s.find.is_empty()) => self.close_start(now),
            _ if s.going.is_some() => {}
            KeyCode::Up => s.at = s.at.saturating_sub(1),
            KeyCode::Down => s.at = (s.at + 1).min(n.saturating_sub(1)),
            KeyCode::Enter => {
                self.start_choose(now);
            }
            KeyCode::Char(c) if finds && plain => {
                s.find.insert(c);
                s.at = 0;
            }
            _ if finds => {
                if let Some(op) = edit_op(key) {
                    op(&mut s.find);
                    s.at = 0;
                }
            }
            // Only what stands there numbered.
            KeyCode::Char(c) if plain && !matches!(s.show, Show::Turn(_)) => {
                let to = c.to_digit(10).and_then(|d| (d as usize).checked_sub(1));
                s.at = to.filter(|to| *to < n).unwrap_or(s.at);
            }
            _ => {}
        }
        self.start_hold();
        Action::None
    }

    pub(super) fn start_paste(&mut self, text: &str) {
        if let Some(s) = &mut self.start.screen {
            if matches!(s.show, Show::Repos) {
                s.find.paste(text, true);
                s.at = 0;
            }
        }
        self.start_hold();
    }

    /// A click chooses nothing by itself: it is soon done.
    pub(super) fn start_mouse(&mut self, kind: MouseEventKind, at: Option<usize>) {
        let Some(s) = &self.start.screen else {
            return;
        };
        let n = self.choices(s).len();
        let s = self.start.screen.as_mut().expect("it is open");
        match kind {
            MouseEventKind::ScrollDown => s.at = (s.at + 1).min(n.saturating_sub(1)),
            MouseEventKind::ScrollUp => s.at = s.at.saturating_sub(1),
            MouseEventKind::Down(MouseButton::Left) => s.at = at.unwrap_or(s.at),
            _ => {}
        }
        self.start_hold();
    }

    /// What is to be done now: what they pressed, and looking.
    pub(super) fn start_wanted(&mut self, now: Instant) -> Option<Do> {
        self.start_first(now);
        self.start_lost(now);
        if !self.start.out.is_empty() {
            return Some(self.start.out.remove(0));
        }
        let (can, profile) = (self.can_check(), self.profile.id().map(str::to_owned));
        let n = self.start.next;
        let s = self.start.screen.as_mut()?;
        if s.flying.is_some() || s.going.is_some() {
            return None;
        }
        let want = match &s.show {
            Show::About(Here::Repo(p)) if can => {
                let comes = s.checked.as_ref().is_some_and(Checked::may_come);
                if s.looked.is_some() && !(comes && !within(s.looked, now, AGAIN)) {
                    return None;
                }
                Do::Check {
                    n,
                    project: p.clone(),
                    profile,
                    machine: s.machine.clone(),
                }
            }
            Show::About(here) if !within(s.looked, now, AGAIN) => Do::Look {
                n,
                dir: here.dir()?,
                login: here.login(),
            },
            _ => return None,
        };
        (s.looked, s.flying) = (Some(now), Some(n));
        self.start.next += 1;
        Some(want)
    }

    /// A start whose answer was lost: the lists say whether it is there.
    fn start_lost(&mut self, now: Instant) {
        let lost = self.start.begun.iter().find(|b| {
            b.lost.is_some()
                && (self.has_one(&b.project).is_some() || !within(b.lost, now, LOST_FOR))
        });
        let Some(b) = lost.cloned() else {
            return;
        };
        if let Some(id) = self.has_one(&b.project).map(|h| h.id.clone()) {
            return self.start_is(&b, id, now);
        }
        let why = "the fleet server didn't say whether it did. Look again in a while";
        self.start_failed_to(&b.project, why.into(), now);
    }

    /// Whether the lists are to be asked for often: something on the way changes them.
    pub(super) fn start_watches(&self) -> bool {
        !self.start.begun.is_empty()
    }

    /// It was started, as list `id`.
    fn start_is(&mut self, b: &Begun, id: String, now: Instant) {
        self.start.begun.retain(|x| x.project != b.project);
        self.lists_changed();
        let looks = |s: &Screen| s.going.is_some() && s.project() == Some(&b.project);
        if self.start.screen.as_ref().is_some_and(looks) {
            self.start.screen = None;
            self.open_list(id);
        } else {
            let text = format!("The assistant for {} is reading.", short(&b.project));
            self.set_status(text, false, now);
        }
    }

    fn start_failed_to(&mut self, project: &str, why: String, now: Instant) {
        self.start.begun.retain(|b| b.project != project);
        let why = why.trim_end_matches('.').to_owned();
        self.start.failed.insert(project.to_owned(), why.clone());
        match &mut self.start.screen {
            Some(s) if s.going.is_some() && s.project() == Some(project) => {
                s.going = None;
                // What is missing may have changed: it is looked up before the next try.
                s.look_again();
                (s.trouble, s.failed) = (Some(format!("It didn't start: {why}.")), true);
                s.anew(now);
            }
            _ => {
                let text = format!("The assistant for {} didn't start: {why}", short(project));
                self.set_status(text, true, now);
            }
        }
    }

    pub(super) fn start_came(&mut self, came: Came, now: Instant) {
        match came {
            Came::Begun { project, got } => {
                let Some(b) = self.begun(&project).cloned() else {
                    return;
                };
                match got {
                    Ok(id) => self.start_is(&b, id, now),
                    Err(Some(why)) => self.start_failed_to(&project, why, now),
                    Err(None) => {
                        for b in self.start.begun.iter_mut().filter(|b| b.project == project) {
                            b.lost = Some(now);
                        }
                        self.lists_changed();
                    }
                }
            }
            Came::Stopped { list, got } => {
                let its = |s: &&mut Screen| matches!(&s.show, Show::Stop(w) if w.list == list);
                let open = self.start.screen.as_mut().filter(its);
                match (got, open) {
                    (Err(why), Some(s)) => {
                        s.going = None;
                        s.trouble = Some(format!("Not stopped: {why}."));
                        s.anew(now);
                    }
                    (Err(why), None) => self.set_status(format!("Not stopped: {why}"), true, now),
                    (Ok(gone), open) => {
                        if open.is_some() {
                            self.start.screen = None;
                        }
                        self.list_is_gone(&list, now);
                        let text = match gone {
                            true => "Stopped: nothing is left of it.",
                            false => "Stopped. The list that it had before is kept.",
                        };
                        self.set_status(text, false, now);
                    }
                }
            }
            Came::Turned { list, to, got } => self.turned(&list, to, got, now),
            Came::Published { dir, why } => {
                self.start.making.remove(&dir);
                let its = |s: &&mut Screen| match &s.show {
                    Show::About(h) => h.dir().as_ref() == Some(&dir),
                    _ => false,
                };
                let Some(s) = self.start.screen.as_mut().filter(its) else {
                    if let Some(why) = why {
                        self.set_status(
                            format!("Making a repository on GitHub didn't work: {why}"),
                            true,
                            now,
                        );
                    }
                    return;
                };
                s.going = None;
                s.look_again();
                s.trouble = why.map(|w| format!("That didn't work: {w}."));
                s.failed = s.trouble.is_some();
                s.anew(now);
            }
            Came::Looked { n, got } => {
                let was = self.start.here.dir();
                if was.is_some() && was == got.dir() || matches!(got, Here::Repo(_)) {
                    self.start.here = got.clone();
                }
                let Some(s) = self.looked(n) else {
                    return;
                };
                s.known = true;
                let was = std::mem::replace(&mut s.show, Show::About(got));
                let same = match (&was, &s.show) {
                    (Show::About(a), Show::About(b)) => a == b,
                    _ => false,
                };
                if !same {
                    if s.project().is_some() {
                        s.look_again();
                    }
                    s.anew(now);
                }
            }
            Came::Checked { n, got } => {
                let Some(s) = self.looked(n) else {
                    return;
                };
                let is = match got {
                    Ok(v) => Checked::of(&v),
                    Err(why) => {
                        // What was known before may not be so any more.
                        s.checked = None;
                        // Why it didn't start tells more.
                        if !s.failed {
                            s.trouble = Some(format!("{}.", why.trim_end_matches('.')));
                        }
                        s.anew(now);
                        return;
                    }
                };
                // The one that they chose can't: any other will do, and they are told.
                let other = s.machine.take_if(|m| is.machine.as_ref() != Some(m));
                if s.checked.as_ref() != Some(&is) {
                    s.checked = Some(is);
                    s.anew(now);
                }
                if let Some(m) = other {
                    s.note = Some((format!("{m} can't run it now"), now));
                }
            }
        }
    }

    /// The screen that look `n` was for, wherever it stands by now.
    fn looked(&mut self, n: u64) -> Option<&mut Screen> {
        let mut s = self.start.screen.as_mut()?;
        loop {
            if s.flying == Some(n) {
                s.flying = None;
                return Some(s);
            }
            s = s.back.as_deref_mut()?;
        }
    }
}
