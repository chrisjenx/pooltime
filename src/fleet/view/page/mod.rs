//! The page of an assistant's list (#660): what waits for the owner's answer, what they asked for and
//! how far it is, over the whole window, with a field to tell or ask the assistant something. It opens
//! in the place of the assistant's own session, which is the chat behind Tab.
//!
//! Nothing on it opens, closes or moves by itself. `rows` makes its lines from the list
//! ([`crate::fleet::list`]) and the fleet's sessions, `keys` is what the owner does, `draw` puts it on
//! the screen, `asked` has what other sessions wait for. The list is the fleet server's; the page says
//! only what that has, or what is on its way there.

mod asked;
mod back;
mod chat;
mod data;
mod draw;
mod keys;
mod levels;
pub(super) mod links;
mod message;
mod need;
mod pictures;
mod press;
mod rows;
mod said;
mod script;
mod setup;
#[cfg(test)]
pub(super) mod tests;
mod web;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use super::allow::Choice;
use super::app::{within, Action, App};
use super::images::Images;
use super::input::Input;
use super::model::RowId;
use crate::fleet::list::levels::{Area, Level};
use crate::fleet::list::state::State;
use crate::fleet::list::{Question, Running};
use crate::fleet::proto::{server_capability, FleetSession};
use crate::fleet::retry;

pub(super) use asked::{came, title_of, Came, Given};
pub use asked::{tried_again, Asks, Reply};
pub(super) use chat::Chat;
pub use data::{heads, Head, NotRead, Read, Waits};
pub(super) use draw::{layout, paint, Layout};
pub(super) use need::{asks as need_asks, guards, is_cut, label, Last, Lost, Need, Shut, Way};
pub(super) use pictures::{kind as picture_kind, open as open_pictures};
pub use press::Ask as PressAsk;
pub(super) use said::{compose, NotSent, Pictures, Queue};
pub use setup::Ask as SetupAsk;
pub(super) use web::{FromWeb, Here};

/// How often the lists are asked for while one is open, and while none is.
const EVERY: Duration = Duration::from_millis(1500);
const SELDOM: Duration = Duration::from_secs(30);
/// And while one is being set up, whose row says how far that is.
const WATCHED: Duration = Duration::from_secs(5);
/// How long an answer to a question takes at the most before another may be asked for.
const GIVE_UP: Duration = Duration::from_secs(40);
/// An `enter` within this long of the last one is that, held down: most keyboards begin to repeat a key
/// sooner.
const HELD_DOWN: Duration = Duration::from_millis(700);
/// Two of them closer than this are one that is held down, which repeats. So long an answer that can't be
/// undone waits before it goes: a slow keyboard's first repeat looks like a second press until the next one.
const REPEATS: Duration = Duration::from_millis(500);
/// How long a question's row says that whoever asked has the answer, before it leaves.
const LEAVES: Duration = Duration::from_secs(5);
/// How long until one that couldn't be handed over is tried again.
pub(super) const AGAIN: Duration = Duration::from_secs(5);
/// An `enter` this soon after a question came up was meant for what was there before.
const TOO_SOON: Duration = Duration::from_millis(1500);
/// How long the bottom line says something of its own.
const SAID_FOR: Duration = Duration::from_secs(4);

/// What the page asks of the fleet server, or of this computer.
#[derive(Clone, Debug, PartialEq)]
pub enum Do {
    Say {
        list: String,
        text: String,
        send_id: String,
        about: Option<u64>,
        /// What they say is missing there, of something finished.
        missing: bool,
        pictures: Option<Pictures>,
    },
    Drop {
        list: String,
        request: u64,
    },
    /// What the owner sets about how much the assistant decides: `what` of the list, and what is said
    /// before the reason when it is refused.
    Set {
        list: String,
        what: String,
        body: serde_json::Value,
        not: &'static str,
    },
    Pictures(pictures::Show),
    Copy(u64, String),
    /// A request is fine, or is that no more.
    Press(PressAsk),
    /// What the owner says to the page of a set-up.
    Setup {
        list: String,
        ask: SetupAsk,
    },
}

/// A question on the page: one on the list, or what a session waits for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Asked(u64),
    /// No question: a change of what the assistant decides, which it proposes. It has no [`Row`].
    Change(u64),
    /// A session's question dialog, by the session's id and its own.
    Dialog(String, String),
    /// A session's permission prompt, by both ids too.
    Prompt(String, String),
    /// What a session waits for that no dialog asks, by the session's id.
    Need(String, Need),
    /// Something of a session's that only the session itself can be told.
    Session(String),
}

impl Key {
    /// The session that waits.
    pub fn session(&self) -> Option<&str> {
        match self {
            Key::Asked(_) | Key::Change(_) => None,
            Key::Dialog(s, _) | Key::Prompt(s, _) | Key::Need(s, _) | Key::Session(s) => Some(s),
        }
    }
}

/// What is one line until it is opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fold {
    /// The questions beside the open one, in a small window.
    Others,
    /// What is finished since they were here.
    Finished,
    /// What the assistant decided without them.
    Decided,
    /// More of what it decided in an area.
    More(Area),
    /// What isn't to be suggested again.
    Never,
    /// The owner's rules.
    Rules,
    /// Who wrote a script that wants a yes.
    Wrote,
    /// The requests that nobody has begun.
    Queued,
    /// What a set-up found.
    Found,
    Sessions,
    /// Those of the project that aren't the assistant's.
    Beside,
}

/// Something the cursor can stand on.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Spot {
    /// Nothing on the page can be chosen.
    Nowhere,
    Question(Key),
    Pictures(Key),
    /// All of a long question.
    All(Key),
    Copy(Key),
    /// A choice, from 1. The one after the last is the owner's own words. Under a prompt: Allow, and
    /// Deny with the words for it.
    Choice(Key, usize),
    /// Another question of the same dialog, from 0, that has its answer.
    Step(Key, usize),
    Message(u64),
    Fold(Fold),
    Request(u64),
    /// Tell the assistant something about a request.
    Tell(u64),
    On(u64, String),
    Link(u64, usize),
    Drop(u64),
    DropYes(u64),
    DropNo(u64),
    /// Of a finished request: it is fine, and something is missing.
    Fine(u64),
    Missing(u64),
    Session(String),
    /// More of a change that is longer than the window, from 1.
    Read(Key, usize),
    /// Take back the change that they said yes to.
    Back(u64),
    /// What the assistant decided, undoing it, and being asked again in an area.
    Decision(u64),
    Undo(u64),
    UndoYes(u64),
    UndoNo(u64),
    Again(u64, Area),
    /// Of a change about a script: all of the script, who wrote it, and what took its place.
    Script(u64),
    Wrote(u64),
    New(u64),
    /// The way to the assistant's own page.
    Assistant,
    /// How work gets done here, and a step of it with a script: to read or to take back.
    Steps,
    Way(String),
    ReadWay(String),
    EndWay(String),
    /// An area of what it may decide, and one of its levels. The one for money takes a limit, typed there.
    Area(Area),
    Level(Area, Level),
    /// Tell the assistant how to decide in an area.
    HowTo(Area),
    Rule(u64),
    EndRule(u64),
    /// The answers to the page of a set-up: yes, and what is wrong with it.
    Approve,
    Wrong,
    /// The way to pause the assistant, let it go on or turn it off.
    Turn,
}

impl Spot {
    /// The row that a line in something open belongs to.
    fn row(&self) -> Option<Spot> {
        use Spot::*;
        Some(match self {
            Back(n) => Question(Key::Change(*n)),
            On(n, _) | Link(n, _) | Tell(n) | Drop(n) | DropYes(n) | DropNo(n) => Request(*n),
            Fine(n) | Missing(n) => Request(*n),
            Undo(n) | UndoYes(n) | UndoNo(n) | Again(n, _) => Decision(*n),
            ReadWay(s) | EndWay(s) => Way(s.clone()),
            EndRule(n) => Rule(*n),
            Level(a, _) | HowTo(a) => Area(*a),
            _ => match draw::open_of(self)? {
                Open::Question(k) => Question(k),
                _ => return None,
            },
        })
    }

    /// Whether it is the row of something, on which `enter` only opens, folds or leads on.
    fn is_row(&self) -> bool {
        use Spot::*;
        matches!(
            self,
            Question(_)
                | Request(_)
                | Fold(_)
                | Decision(_)
                | Message(_)
                | Session(_)
                | Assistant
                | Area(_)
                | Rule(_)
                | Way(_)
                | Steps
                | Turn
        )
    }
}

/// The one thing that is open.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Open {
    Question(Key),
    Request(u64),
    Decision(u64),
    Levels(Area),
    Rule(u64),
}

/// The assistant's own page, in the place of its list.
#[derive(Debug)]
struct Behind {
    /// The area that is open there, and the step.
    area: Option<Area>,
    step: Option<String>,
    /// What was open on the list, where the cursor was, and how far it was scrolled.
    open: Option<Open>,
    at: Spot,
    top: usize,
    trail: Vec<Spot>,
}

/// An answer that the assistant doesn't have yet.
#[derive(Debug)]
struct Held {
    list: String,
    key: Key,
    picked: Option<usize>,
    words: Option<String>,
    /// What they had begun to write there before they picked a choice instead.
    draft: Option<String>,
    /// What the owner had before them.
    shown: serde_json::Value,
    /// The answer to a dialog, and what it goes back to when it is changed.
    reply: Option<Reply>,
    asks: Option<Asks>,
    /// Since when it may have arrived: another answer can't take its place then.
    tried: Option<Instant>,
    due: Instant,
    state: HeldState,
    /// To the task that sends it, while a session is open.
    go: Option<watch::Sender<Go>>,
    /// The id of one from a page in the browser, which sends it.
    web: Option<String>,
}

/// What an answer that is on its way by itself is to do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Go {
    /// Nobody looks: once it is due, try until it is there.
    Alone,
    /// The view is back, and tries again by itself.
    Back,
    /// Not wait any longer.
    Now,
    /// Not at all: it is held by the view again.
    Stop,
}

#[derive(Debug, PartialEq)]
enum HeldState {
    /// It goes with the next turn of the view.
    New,
    Sending,
    /// It couldn't be handed over, and is tried again.
    Waiting,
    /// The server has it: in the list of this `rev`.
    Sent(u64),
}

/// An answer that wants a second `enter`: to which question, as it was shown, and what.
#[derive(Clone, Debug, PartialEq)]
struct Unsure {
    question: u64,
    shown: serde_json::Value,
    picked: Option<usize>,
    words: Option<String>,
    /// A click that only brings the window to the front is no second `enter`, nor the other way round.
    clicked: bool,
}

/// What was last pressed to do something.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Stroke {
    #[default]
    Enter,
    /// An `enter` that is held down.
    Repeat,
    Click,
}

/// An answer on its way.
#[derive(Clone, Debug)]
pub struct Send {
    pub list: String,
    pub key: Key,
    pub picked: Option<usize>,
    pub words: Option<String>,
    pub shown: serde_json::Value,
    /// The answer to a session's dialog, which goes to that.
    pub reply: Option<Reply>,
    /// Since when it may have arrived.
    pub tried: Option<Instant>,
    /// Until then it is held still.
    pub due: Instant,
    pub go: watch::Receiver<Go>,
}

/// Words for the assistant that aren't on the list yet.
#[derive(Debug)]
struct Said {
    send_id: String,
    text: String,
    about: Option<u64>,
    /// What is missing there ([`Do::Say`]).
    missing: bool,
    /// The group that request stood in then.
    stood: Option<State>,
    /// The server has it: in the list of this `rev`.
    kept: Option<u64>,
    pictures: Option<Pictures>,
}

/// Words that didn't arrive, under the id they had.
#[derive(Debug)]
struct Unsent {
    text: String,
    about: Option<u64>,
    send_id: String,
    pictures: Option<Pictures>,
}

/// What is asked of the server.
#[derive(Debug, PartialEq)]
pub enum Want {
    Heads,
    List(String),
}

/// That the owner left a list's page, and what they had seen.
#[derive(Clone, Debug, PartialEq)]
pub struct Left {
    pub list: String,
    pub at: u64,
    pub seen: Vec<u64>,
}

/// The assistants' lists, and the page of one.
#[derive(Default)]
pub struct Lists {
    heads: Vec<Head>,
    /// They were read once.
    known: bool,
    /// When something was last asked for, and whether the answer is still to come.
    asked: Option<Instant>,
    flying: bool,
    held: Vec<Held>,
    page: Option<Page>,
    /// What is written on the pages that are not open.
    words: HashMap<String, Words>,
    /// Until then nothing is asked for: the last answer was none.
    again: Option<Instant>,
    left: Option<Left>,
    /// What is over for the owner, as long as the fleet's list still has it, or until then.
    given: HashMap<Key, Option<Instant>>,
    /// The sessions that were answered here just now.
    just: HashMap<String, (Instant, Option<String>)>,
    /// The answers to prompts on their way, by the prompt's id.
    prompts: HashMap<String, Pressed>,
    /// The answers on their way from the browser, by their ids, whose dialogs are among `given` only for them.
    web: HashMap<String, Key>,
}

/// An answer to a permission prompt on its way.
#[derive(Debug)]
struct Pressed {
    list: String,
    /// What was pressed, and the words with it.
    text: String,
}

/// A number that chose something: what was typed, where the cursor was, and what it ticked.
#[derive(Clone, Debug, PartialEq)]
struct Digit {
    typed: String,
    was: Spot,
    ticked: Vec<usize>,
}

/// What the owner writes on a list's page and has sent: it stays when the page is left.
#[derive(Default)]
struct Words {
    field: Input,
    own: HashMap<Key, Input>,
    /// What was read of what sessions ask, with what was picked in each.
    asks: HashMap<Key, Asks>,
    tell: HashMap<u64, Input>,
    /// Rules for an area, and the most that may be spent.
    rules: HashMap<Area, Input>,
    limit: Input,
    /// What they changed and wrote on the page of a set-up.
    setup: setup::Draft,
    /// The requests that were said to be fine here ([`press`]).
    fine: BTreeMap<u64, press::Fine>,
    /// The requests of which what is written in `tell` is missing, each with the group it stood in then.
    lacks: HashMap<u64, State>,
    said: Vec<Said>,
    /// Words that didn't arrive: they may be there after all.
    retry: Vec<Unsent>,
    /// The pictures whose tags stand in `field` (`None`) and in `tell`.
    pictures: HashMap<Option<u64>, Images>,
    /// Why something was not taken.
    failed: Option<String>,
}

/// A page that is open.
struct Page {
    list: String,
    read: Option<Read>,
    /// Why the list could not be read, last.
    trouble: Option<String>,
    /// The `rev` of it that this pooltime can't read.
    unread: Option<u64>,
    /// When it was opened, and when the owner had left it before, by the server's clock.
    opened: u64,
    since: u64,
    at: Spot,
    open: Option<Open>,
    unfolded: HashSet<Fold>,
    /// Answers that are shown whole.
    whole: HashSet<u64>,
    /// Questions that are.
    all: HashSet<Key>,
    words: Words,
    find: Option<Input>,
    /// Where the cursor was before finding.
    found_from: Spot,
    /// A number that chose something, and where the cursor was: typing on makes it text.
    digit: Option<Digit>,
    came_up: Option<Instant>,
    /// When words came into the field by themselves.
    moved: Option<Instant>,
    /// When the cursor went to another row by itself, as its own was gone ([`App::land`]).
    landed: Option<Instant>,
    /// The questions on the page in their order: one that ended without the owner stays until the page
    /// is left, one that they answered leaves by itself ([`App::answers_leave`]).
    rows: Vec<Row>,
    /// Since when the page shows that nothing is left to do for one.
    leaving: HashMap<Key, Instant>,
    /// The open question that has its answer from elsewhere since the last list, until that is dealt with.
    elsewhere: Option<Key>,
    /// When rows last left: a click may have been meant for what stood there before.
    left: Option<Instant>,
    /// The changes that waited while it was open: one that is over stays too.
    changes: Vec<u64>,
    scripts: script::Scripts,
    /// The assistant's own page is shown in its place.
    behind: Option<Behind>,
    /// The level that the open levels were shown from.
    level_was: Level,
    /// The level that they set, until the list says that it is so.
    setting: BTreeMap<Area, levels::Setting>,
    /// The decision that they are asked about whether to undo it.
    undoing: Option<u64>,
    /// How reading what sessions ask goes, where that isn't read yet.
    reading: HashMap<Key, asked::Reading>,
    /// What each that was read asks, in a line.
    titles: HashMap<Key, String>,
    /// What became of the dialogs and prompts answered here: whether it is the owner's answer, and it.
    told: HashMap<Key, (bool, String)>,
    /// What was copied last, and when.
    copied: Option<(Key, String)>,
    note: Option<(String, Instant)>,
    esc: Option<Instant>,
    /// They closed the request that the cursor is on: it goes to what stands for that ([`App::land`]).
    follow: bool,
    /// The rows around the cursor as finding began.
    found_trail: Vec<Spot>,
    /// They had this page open before.
    was_here: bool,
    /// When they last did something here.
    keyed: Option<Instant>,
    dropping: Option<u64>,
    /// The request of which they say what is missing.
    missing: Option<u64>,
    /// An answer that can't be undone, with the question as it was shown: `enter` once more sends it.
    sure: Option<(Unsure, Instant)>,
    /// Whether that it asks for it was on the screen.
    sure_shown: bool,
    stroke: Stroke,
    /// `1` or `2` was the last key: it may begin what they want to say.
    began: Option<press::Began>,
    /// When what a press on the request under the cursor does became something else.
    other: Option<Instant>,
    /// When the last `enter` came.
    entered: Option<Instant>,
    /// When the last `→` came that opened something, or that one held down; from when that is on the
    /// screen, and whether it is.
    arrow: Option<(Instant, bool)>,
    /// The last `←`, as long as the next one may be the same held down.
    back: Option<back::Back>,
    /// The requests on it, with their state, when the cursor came among them: none changes its place
    /// meanwhile.
    pinned: RefCell<Option<Vec<(u64, State)>>>,
    /// How it goes with the page of a set-up, while that is what is shown.
    setup: setup::State,
    /// The assistant's own page opens once the list is there.
    to_itself: bool,
    view: View,
    /// The paths that were found in its texts.
    paths: RefCell<links::Cache>,
}

/// A question that has, or had, a row.
#[derive(Clone, Debug)]
struct Row {
    key: Key,
    title: String,
    /// The session's name, or none for the assistant's own.
    who: String,
    at: Option<u64>,
}

/// Where the page was scrolled to when it was last drawn.
#[derive(Default)]
struct View {
    top: Cell<usize>,
    /// The cursor's place then, and how far below the top of the window its row was.
    anchor: RefCell<Option<(Spot, isize)>>,
    /// The wheel moved the page away from the cursor.
    loose: Cell<bool>,
    size: Cell<(u16, u16)>,
    /// The cursor jumped to another group: that comes to the middle, as in the session list.
    jumped: Cell<bool>,
    /// The spots in their order, and whether a group begins with it.
    spots: RefCell<Vec<(Spot, bool)>>,
    /// Which of them the cursor was on last.
    index: Cell<usize>,
    /// The rows after that one then, and the ones before it, the nearest first: where the cursor goes when its
    /// own row is gone.
    trail: RefCell<Vec<Spot>>,
    /// The sorted messages that were in view.
    seen: RefCell<BTreeSet<u64>>,
    /// Which rows of the open change were in view, of how many at which width, and whether all were.
    read: RefCell<((u16, usize), BTreeSet<usize>)>,
    read_all: Cell<bool>,
    /// The open change, with all that a yes is to, as it was last drawn.
    drawn: RefCell<Option<(u64, serde_json::Value)>>,
    /// A row of it had no room for all that it says.
    cut: Cell<bool>,
    /// Something was unfolded: as much of it comes into view as has room.
    unfolds: Cell<bool>,
}

impl Page {
    fn new(list: String) -> Page {
        Page {
            list,
            read: None,
            trouble: None,
            unread: None,
            opened: 0,
            since: 0,
            at: Spot::Nowhere,
            open: None,
            unfolded: HashSet::new(),
            whole: HashSet::new(),
            all: HashSet::new(),
            words: Words::default(),
            find: None,
            found_from: Spot::Nowhere,
            digit: None,
            came_up: None,
            moved: None,
            landed: None,
            rows: Vec::new(),
            leaving: HashMap::new(),
            elsewhere: None,
            left: None,
            changes: Vec::new(),
            scripts: script::Scripts::default(),
            behind: None,
            level_was: Level::Ask,
            setting: BTreeMap::new(),
            undoing: None,
            reading: HashMap::new(),
            titles: HashMap::new(),
            told: HashMap::new(),
            copied: None,
            note: None,
            esc: None,
            follow: false,
            found_trail: Vec::new(),
            was_here: false,
            keyed: None,
            dropping: None,
            missing: None,
            sure: None,
            sure_shown: false,
            stroke: Stroke::default(),
            began: None,
            other: None,
            entered: None,
            arrow: None,
            back: None,
            pinned: RefCell::default(),
            setup: setup::State::default(),
            to_itself: false,
            view: View::default(),
            paths: RefCell::default(),
        }
    }

    fn open_question(&self) -> Option<&Key> {
        match &self.open {
            Some(Open::Question(k)) => Some(k),
            _ => None,
        }
    }

    /// The open question is over: only its row is left, with the cursor on it if that was in it.
    fn close_question(&mut self) {
        let Some(key) = self.open_question().cloned() else {
            return;
        };
        if draw::open_of(&self.at) == self.open {
            self.at = Spot::Question(key);
            self.digit = None;
        }
        self.open = None;
        self.sure = None;
    }

    fn asks(&self, key: &Key) -> Option<&Asks> {
        self.words.asks.get(key)
    }

    /// What the cursor picks under the prompt `key`.
    fn picks(&self, key: &Key) -> Option<Choice> {
        match &self.at {
            Spot::Choice(k, 1) if k == key => Some(Choice::Allow),
            Spot::Choice(k, _) if k == key => Some(Choice::Deny),
            _ => None,
        }
    }

    /// The number that was typed last was a choice after all, or, with `back`, text: then the cursor
    /// goes back, and what it ticked too. What was typed.
    fn digit_over(&mut self, back: bool) -> String {
        let Some(d) = self.digit.take().filter(|_| back) else {
            return String::new();
        };
        let key = self.open_question().cloned();
        if let Some(a) = key.and_then(|k| self.asks_mut(&k)) {
            d.ticked.iter().for_each(|n| a.tick(*n));
        }
        self.at = d.was;
        d.typed
    }

    /// The dialog that went by `was` is `key`, with all that was begun in it.
    fn goes_by(&mut self, was: &Key, key: &Key) {
        let of = |s: &mut Spot| match s {
            Spot::Question(k)
            | Spot::Pictures(k)
            | Spot::All(k)
            | Spot::Copy(k)
            | Spot::Choice(k, _)
            | Spot::Step(k, _)
                if k == was =>
            {
                *k = key.clone();
            }
            _ => {}
        };
        of(&mut self.at);
        of(&mut self.found_from);
        if let Some((open, at)) = self.behind_mut() {
            of(at);
            if *open == Some(Open::Question(was.clone())) {
                *open = Some(Open::Question(key.clone()));
            }
        }
        if let Some(d) = &mut self.digit {
            of(&mut d.was);
        }
        if self.open_question() == Some(was) {
            self.open = Some(Open::Question(key.clone()));
        }
        if self.all.remove(was) {
            self.all.insert(key.clone());
        }
        for r in self.rows.iter_mut().filter(|r| r.key == *was) {
            r.key = key.clone();
        }
        self.words.goes_by(was, key);
    }

    fn asks_mut(&mut self, key: &Key) -> Option<&mut Asks> {
        self.words.asks.get_mut(key)
    }

    /// What opens the question `key` in the browser, to answer it there. A permission prompt never does.
    fn in_browser(&self, key: &Key) -> Option<super::ask_page::Of> {
        use super::ask_page::Of;
        match key {
            Key::Asked(n) => Some(Of::List {
                list: self.list.clone(),
                n: *n,
            }),
            Key::Dialog(session, dialog) => Some(Of::Dialog {
                session: session.clone(),
                dialog: dialog.clone(),
                of: None,
            }),
            Key::Need(session, need) => Some(Of::Need {
                session: session.clone(),
                need: need.clone(),
            }),
            Key::Prompt(..) | Key::Session(_) | Key::Change(_) => None,
        }
    }

    fn note(&mut self, text: impl Into<String>, now: Instant) {
        self.note = Some((text.into(), now));
    }
}

impl App {
    /// The list of the page that is open.
    pub(in crate::fleet::view) fn page_list(&self) -> Option<String> {
        self.lists.page.as_ref().map(|p| p.list.clone())
    }

    /// Whether the page of a list is what the view shows.
    pub fn on_page(&self) -> bool {
        self.lists.page.is_some()
    }

    /// Nothing of the page's is open or on its way.
    pub(super) fn page_settled(&self) -> bool {
        let l = &self.lists;
        let open = |k: &Key| self.still_listed(k);
        let words = l.words.values().any(|w| !w.none(open));
        l.page.is_none() && l.held.is_empty() && l.left.is_none() && !words
    }

    /// The list whose assistant `s` is.
    pub(super) fn list_of(&self, s: &FleetSession) -> Option<&Head> {
        self.lists.heads.iter().find(|h| {
            let its = h.assistant.as_deref().is_some_and(|a| s.info.is(a));
            its && s.info.profile.as_deref() == Some(h.profile.as_str())
        })
    }

    pub(super) fn heads(&self) -> &[Head] {
        &self.lists.heads
    }

    /// Whether it is known which lists there are.
    pub(super) fn lists_known(&self) -> bool {
        self.lists.known
    }

    /// Open the page of `s`'s list, if it is an assistant with one. Whether it did.
    pub(super) fn open_page(&mut self, s: &FleetSession) -> bool {
        let Some(id) = self.list_of(s).map(|h| h.id.clone()) else {
            return false;
        };
        self.open_list(id);
        true
    }

    /// List `id` was given up: its session's row goes, and its page if that is open.
    pub(super) fn list_is_gone(&mut self, id: &str, now: Instant) {
        if self.lists.page.as_ref().is_some_and(|p| p.list == id) {
            self.leave_page();
            self.lists.left = None;
        }
        self.lists.words.remove(id);
        let its = |s: &&FleetSession| self.list_of(s).is_some_and(|h| h.id == id);
        let row = self.snap.sessions.iter().find(its);
        if let Some(row) = row.map(|s| s.info.session_id.clone()) {
            self.pending.removed.insert(row, now);
        }
        self.lists.heads.retain(|h| h.id != id);
        self.lists_changed();
        self.fix_selection();
    }

    /// The assistant of list `id` is `to` now, as the server said. Off, its page goes too.
    pub(super) fn is_turned(&mut self, id: &str, to: Running) {
        if to == Running::Off && self.lists.page.as_ref().is_some_and(|p| p.list == id) {
            self.leave_page();
        }
        for h in self.lists.heads.iter_mut().filter(|h| h.id == id) {
            h.running = to;
        }
        self.fix_selection();
    }

    /// Open the assistant's own page of list `id`.
    pub(super) fn open_decides(&mut self, id: String) {
        if !self.lists.page.as_ref().is_some_and(|p| p.list == id) {
            self.open_list(id);
        }
        let p = self.page();
        match p.read {
            None => p.to_itself = true,
            Some(_) => p.open_itself(),
        }
    }

    /// Open the page of list `id`.
    pub(super) fn open_list(&mut self, id: String) {
        let mut page = Page::new(id);
        page.words = self.lists.words.remove(&page.list).unwrap_or_default();
        self.lists.page = Some(page);
        self.lists.again = None;
        self.lists.asked = None;
        self.peek = false;
        self.help = false;
        self.ask_sync();
    }

    /// Leave the page for the session list, with the cursor on the assistant.
    fn leave_page(&mut self) {
        let Some(page) = self.lists.page.take() else {
            return;
        };
        let mut words = page.words;
        // Only its page waits for the list to say so itself.
        words.said.retain(|s| s.kept.is_none());
        words.fine.retain(|_, f| f.pending());
        self.lists.words.insert(page.list.clone(), words);
        self.lists
            .held
            .retain(|h| !matches!(h.state, HeldState::Sent(_)));
        let seen = page.view.seen.take().into_iter().collect();
        if let Some(read) = &page.read {
            self.lists.left = Some(Left {
                list: page.list,
                at: read.now,
                seen,
            });
            if let Some(a) = &read.whole.about.assistant {
                let row = self.snap.sessions.iter().find(|s| s.info.is(a));
                if let Some(id) = row.map(|s| s.info.session_id.clone()) {
                    self.select(&RowId::Session(id));
                }
            }
        }
    }

    /// That the page was left, once; with `quit` also when it still is open.
    pub(super) fn page_left(&mut self, quit: bool) -> Option<Left> {
        if quit {
            self.leave_page();
        }
        self.lists.left.take()
    }

    /// What to ask the server for now.
    pub(super) fn lists_wanted(&mut self, now: Instant) -> Option<Want> {
        let keeps = |c: &String| c == server_capability::LISTS;
        if !self.snap.server_capabilities.iter().any(keeps) {
            return None;
        }
        if self.lists.flying && within(self.lists.asked, now, GIVE_UP) {
            return None;
        }
        if within(self.lists.again, now, EVERY) {
            return None;
        }
        let watches = self.start_watches();
        let l = &mut self.lists;
        // What waits for them is on its row, and comes only with this.
        let told = |h: &Head| matches!(h.running, Running::SettingUp | Running::On);
        let every = match l.page {
            Some(_) => EVERY,
            None if watches || l.heads.iter().any(told) => WATCHED,
            None => SELDOM,
        };
        let want = match &l.page {
            Some(p) => {
                let known = l.heads.iter().find(|h| h.id == p.list);
                let new = match (&p.read, known) {
                    (_, Some(h)) if p.unread == Some(h.rev) => false,
                    (None, None) => p.trouble.is_none(),
                    (None, Some(_)) => true,
                    (Some(r), h) => {
                        // A head without one says nothing of how its requests stand.
                        let stands = |h: &Head| h.mark.is_some() && h.mark != r.mark;
                        let other = |h: &Head| h.rev > r.rev || (h.rev == r.rev && stands(h));
                        h.is_some_and(other) || p.setup_asks(now)
                    }
                };
                new.then(|| Want::List(p.list.clone()))
            }
            None => None,
        };
        let want = match want {
            Some(w) => w,
            None if within(l.asked, now, every) => return None,
            None => Want::Heads,
        };
        (l.asked, l.flying) = (Some(now), true);
        Some(want)
    }

    /// Ask again at once: something was sent.
    pub(super) fn lists_changed(&mut self) {
        self.lists.asked = None;
    }

    pub(super) fn lists_came(&mut self, got: Result<Vec<Head>, String>, now: Instant) {
        self.lists.flying = false;
        match got {
            Ok(heads) => {
                let first = !std::mem::replace(&mut self.lists.known, true);
                if first || self.lists.heads != heads {
                    self.lists.heads = heads;
                    self.fix_selection();
                    self.start_follow();
                    self.turn_follow(now);
                }
                if let Some(p) = &mut self.lists.page {
                    match self.lists.heads.iter().find(|h| h.id == p.list) {
                        None => p.trouble = Some("This list is not there any more.".into()),
                        // What is newer than what is shown has to be read first.
                        Some(h) if p.read.as_ref().is_some_and(|r| r.rev >= h.rev) => {
                            p.trouble = None;
                        }
                        Some(_) => {}
                    }
                }
            }
            Err(why) => {
                self.lists.again = Some(now);
                if let Some(p) = &mut self.lists.page {
                    p.trouble = Some(why);
                }
            }
        }
    }

    pub(super) fn list_came(&mut self, id: &str, got: Result<Read, NotRead>, now: Instant) {
        let before = self.offered();
        self.list_read(id, got, now);
        let after = self.offered();
        if let (Some(p), true) = (&mut self.lists.page, after != before) {
            // A number from just now was for what stood there.
            p.other = Some(now);
        }
    }

    fn list_read(&mut self, id: &str, got: Result<Read, NotRead>, now: Instant) {
        self.lists.flying = false;
        let Some(p) = self.lists.page.as_mut().filter(|p| p.list == id) else {
            return;
        };
        match got {
            Err(NotRead { why, rev }) => {
                p.trouble = Some(why);
                self.lists.again = Some(now);
                // One that can't be read is not asked for again and again.
                p.unread = rev;
            }
            // Two answers can pass each other.
            Ok(read) if p.read.as_ref().is_some_and(|r| r.rev > read.rev) => {}
            Ok(read) => {
                // What came is as new as what the heads say, or newer: it isn't read for that again.
                let heads = self.lists.heads.iter_mut();
                for h in heads.filter(|h| h.id == id && h.rev <= read.rev) {
                    h.mark.clone_from(&read.mark);
                }
                let first = p.read.is_none();
                if first {
                    p.opened = read.now;
                    p.since = read.whole.about.left_at.unwrap_or(read.made_at);
                    p.was_here = read.whole.about.left_at.is_some();
                }
                (p.trouble, p.unread) = (None, None);
                let there = |s: &Said| s.kept.is_some_and(|rev| rev <= read.rev);
                p.words.said.retain(|s| !there(s));
                let keys = read
                    .whole
                    .messages
                    .values()
                    .filter_map(|m| m.key.as_deref());
                p.words.arrived(keys);
                p.words.set_as_written(&read);
                let has = |h: &Held| matches!(h.state, HeldState::Sent(rev) if rev <= read.rev);
                self.lists.held.retain(|h| h.list != id || !has(h));
                // Answered elsewhere while it stands open here: that is no answer opened to change it.
                let behind = p.behind.as_ref().and_then(|b| b.open.as_ref());
                if let (Some(Open::Question(Key::Asked(n))), Some(was)) =
                    (behind.or(p.open.as_ref()), &p.read)
                {
                    let q = |r: &Read, is: fn(&Question) -> bool| {
                        r.whole.questions.get(n).is_some_and(is)
                    };
                    if q(was, Question::open) && q(&read, Question::unread) {
                        p.elsewhere = Some(Key::Asked(*n));
                    }
                }
                let was = p.read.replace(read);
                let begins = self.setup_came(was.as_ref(), now);
                self.page_sync();
                if begins {
                    // A question that opens is not to be hidden behind it.
                    self.page().leave_behind();
                    self.page_begin(now);
                }
                let p = self.lists.page.as_mut().expect("it is open");
                // One that is being set up has no such page yet.
                if std::mem::take(&mut p.to_itself) && p.setting_up().is_none() {
                    p.open_itself();
                }
                p.is_set(now);
                // What was asked about one that is over by now isn't asked any more.
                let over = |n: u64| {
                    let all = p.read.as_ref().map(|r| &r.whole.requests);
                    all.and_then(|a| a.get(&n))
                        .is_none_or(|r| r.closed_at.is_some())
                };
                if p.dropping.is_some_and(over) {
                    p.dropping = None;
                    // Only from there: they may be writing somewhere else by now.
                    if let Spot::Drop(n) | Spot::DropYes(n) | Spot::DropNo(n) = p.at {
                        (p.digit, p.at) = (None, Spot::Request(n));
                    }
                }
            }
        }
    }

    /// The fleet or the list changed: questions that are new get a row, below the others.
    pub(super) fn page_sync(&mut self) {
        self.dialogs_renamed();
        self.needs_renamed();
        let Some(p) = &self.lists.page else {
            return;
        };
        let Some(read) = &p.read else {
            return;
        };
        let now = data::questions(self, read);
        let p = self.lists.page.as_mut().expect("it is open");
        // What a session waits for may be known only after it waits: that is the same row.
        let become_of = |r: &Row| match &r.key {
            Key::Session(id) if !now.iter().any(|q| q.key == r.key) => {
                let mut its = now.iter().filter(|q| q.key.session() == Some(id));
                its.next().map(|q| q.key.clone())
            }
            _ => None,
        };
        let known: Vec<(usize, Key)> = (p.rows.iter().enumerate())
            .filter_map(|(i, r)| Some((i, become_of(r)?)))
            .filter(|(_, k)| !p.rows.iter().any(|r| r.key == *k))
            .collect();
        for (i, key) in known {
            let was = std::mem::replace(&mut p.rows[i].key, key.clone());
            if p.open_question() == Some(&was) {
                p.open = Some(Open::Question(key.clone()));
                p.came_up = Some(Instant::now());
            }
            if let Some((open, at)) = p.behind_mut() {
                if *open == Some(Open::Question(was.clone())) {
                    *open = Some(Open::Question(key.clone()));
                }
                if *at == Spot::Question(was.clone()) {
                    *at = Spot::Question(key.clone());
                }
            }
            if p.at == Spot::Question(was) {
                p.at = Spot::Question(key);
            }
        }
        self.dialogs_sync();
        self.changes_sync();
        let p = self.lists.page.as_mut().expect("it is open");
        for q in now {
            match p.rows.iter_mut().find(|r| r.key == q.key) {
                Some(r) => *r = q,
                None => p.rows.push(q),
            }
        }
        let Some(p) = &self.lists.page else {
            return;
        };
        // The question of a script that has ended isn't over while its flag is up.
        let paused = |k: &Key| {
            let flag = matches!(k, Key::Need(_, Need::Flag(_))) && !self.lists.is_given(k);
            let s = k.session().and_then(|id| data::session(self, id));
            let ended = s.is_some_and(|s| s.info.needs_you.as_ref().is_some_and(|f| f.ended));
            flag && ended && self.still_listed(k)
        };
        let over =
            |k: &Key| !self.can_change(k) && self.held(k).is_none() && !self.waits(k) && !paused(k);
        // One that was answered elsewhere, or that nobody needs any more, says so in its row.
        let closes = p.open_question();
        let closes = closes.filter(|k| over(k) || p.elsewhere.as_ref() == Some(k));
        let closes = closes.cloned();
        // What the owner was writing there goes on in the field.
        let mut kept: Vec<Key> = (p.words.own.iter())
            .filter(|(_, i)| !i.is_empty())
            .map(|(k, _)| k.clone())
            .collect();
        for r in &p.rows {
            let wrote = p.asks(&r.key).is_some_and(|a| !a.written(false).is_empty());
            if wrote && !kept.contains(&r.key) {
                kept.push(r.key.clone());
            }
        }
        // Those whose row went with the page they were on.
        let gone = |k: &&Key| !p.rows.iter().any(|r| r.key == **k) && !self.still_listed(k);
        let gone: Vec<Key> = p.words.asks.keys().filter(gone).cloned().collect();
        // Of another question only once that is in nobody's way.
        let quiet = p.words.field.is_empty() && (p.open_question().is_none() || closes.is_some());
        let now = |k: &Key| closes.as_ref() == Some(k) || p.elsewhere.as_ref() == Some(k);
        let goes = |k: &Key| now(k) || (over(k) && quiet);
        let mut lost: Vec<Key> = kept.into_iter().filter(goes).collect();
        lost.sort_by_key(|k| p.rows.iter().position(|r| r.key == *k));
        let p = self.lists.page.as_mut().expect("it is open");
        let mut left = Vec::new();
        for key in gone {
            let own = p.words.own.remove(&key).map(|i| i.text);
            left.push(all_of(p.words.asks.remove(&key), own));
        }
        if closes.is_some() {
            p.close_question();
        }
        if let Some(key) = p.elsewhere.take().map(Open::Question) {
            // It doesn't come back open from behind the assistant's own page.
            if let Some(b) = p.behind.as_mut().filter(|b| b.open.as_ref() == Some(&key)) {
                b.open = None;
            }
        }
        for key in lost.iter().rev() {
            let own = p.words.own.remove(key).map(|i| i.text);
            left.push(all_of(p.words.asks.remove(key), own));
        }
        left.retain(|t| !t.is_empty());
        for text in &left {
            put_back(&mut p.words.field, text);
            p.words.field.end();
        }
        if !left.is_empty() {
            // An `enter` that was meant for the question is not to send it as something else.
            p.moved = Some(Instant::now());
            let text = "That question is over: what you wrote is in the field.";
            p.words.failed = Some(match p.words.failed.take() {
                Some(why) => format!("{why} {text}"),
                None => text.into(),
            });
        }
        // The open prompt may be another one now, or none.
        self.ask_sync();
        self.prompt_follow();
    }

    /// The questions that the owner has dealt with leave the page, each after its row said so for a while.
    pub(super) fn answers_leave(&mut self, now: Instant) {
        if let Some(p) = &mut self.lists.page {
            p.setting.retain(|_, s| s.flies(now));
        }
        let Some(p) = &self.lists.page else {
            return;
        };
        // Other rows are shown in their place.
        if p.find.is_some() || p.behind.is_some() {
            return;
        }
        let over = p.rows.iter().filter(|r| self.dealt_with(p, r));
        let over: HashSet<Key> = over.map(|r| r.key.clone()).collect();
        let p = self.lists.page.as_mut().expect("it is open");
        p.leaving.retain(|k, _| over.contains(k));
        for k in over {
            p.leaving.entry(k).or_insert(now);
        }
        let goes = |since: &Instant| now.saturating_duration_since(*since) >= LEAVES;
        let gone = p.leaving.iter().filter(|(_, since)| goes(since));
        let gone: HashSet<Key> = gone.map(|(k, _)| k.clone()).collect();
        if gone.is_empty() {
            return;
        }
        p.rows.retain(|r| !gone.contains(&r.key));
        p.leaving.retain(|k, _| !gone.contains(k));
        // A cursor that was on one goes on from what stands there now ([`Page::step`]).
        p.left = Some(now);
    }

    /// Whether nothing is left to do for the owner about `r`, nor to know: whoever asked has their answer.
    fn dealt_with(&self, p: &Page, r: &Row) -> bool {
        let Some(read) = &p.read else {
            return false;
        };
        let wrote = p.words.own.get(&r.key).is_some_and(|i| !i.is_empty())
            || p.asks(&r.key).is_some_and(|a| !a.written(false).is_empty());
        let open = p.open_question() == Some(&r.key);
        if wrote || open || self.waits(&r.key) || self.held(&r.key).is_some() {
            return false;
        }
        let session = match &r.key {
            Key::Asked(n) => return read.whole.questions.get(n).is_some_and(|q| q.taken()),
            Key::Change(_) => return false,
            Key::Prompt(_, id) if self.lists.prompts.contains_key(id) => return false,
            Key::Session(s) | Key::Dialog(s, _) | Key::Prompt(s, _) | Key::Need(s, _) => s,
        };
        if let Some((own, _)) = p.told.get(&r.key) {
            return *own && !self.unread_there(&r.key);
        }
        // It goes on, so somebody answered it there. Of one that ended or is away that isn't known.
        let there = data::session(self, session).is_some_and(|s| s.offline_since.is_none());
        there && data::alive(self, session) && read.closed_in(r).is_none()
    }

    /// The first thing that can be done stands open, or under the cursor.
    fn page_begin(&mut self, now: Instant) {
        if !self.open_next(None, now) {
            // The cursor stands on what may change, which opens only by a press, else on the first
            // request, else on the first row there is.
            let p = self.lists.page.as_ref().expect("it is open");
            let (width, height) = p.view.size.get();
            let area = ratatui::layout::Rect::new(0, 0, width, height.max(1000));
            let at = layout(self, area, now, crate::util::now_ms()).and_then(|l| {
                let is = |s: &&Spot| matches!(s, Spot::Request(_));
                let all: Vec<Spot> = l.spots.into_iter().flatten().collect();
                let change = |s: &&Spot| matches!(s, Spot::Question(Key::Change(_)));
                let first = all.iter().find(change).or(all.iter().find(is));
                first.or(all.first()).cloned()
            });
            let p = self.lists.page.as_mut().expect("it is open");
            p.view.size.set((width, height));
            p.view.top.set(0);
            p.view.anchor.replace(None);
            p.at = at.unwrap_or(Spot::Nowhere);
        }
    }

    /// Open the next question that waits, after the row of `after`, else the first. Whether there is one.
    fn open_next(&mut self, after: Option<&Key>, now: Instant) -> bool {
        let Some(p) = &self.lists.page else {
            return false;
        };
        let at = after.and_then(|k| p.rows.iter().position(|r| r.key == *k));
        let from = at.map_or(0, |i| i + 1);
        let order = p.rows[from..].iter().chain(&p.rows[..from]);
        let away = |k: &Key| matches!(self.shut_now(k), Some(Shut::Offline(_)));
        let mut waits = order.filter(|r| self.waits(&r.key) && !away(&r.key));
        let next = waits.next().map(|r| r.key.clone());
        let Some(key) = next else {
            return false;
        };
        self.open_question(key, now);
        true
    }

    fn open_question(&mut self, key: Key, now: Instant) {
        let first = self.first_of(&key);
        let Some(p) = &mut self.lists.page else {
            return;
        };
        if let Key::Change(n) = &key {
            p.scripts.was_opened(*n);
        }
        p.unfolded.remove(&Fold::Wrote);
        // What its session wrote may be another thing by now.
        if let (Key::Need(..), Some(a)) = (&key, p.words.asks.get_mut(&key)) {
            a.was_opened();
        }
        p.at = first;
        p.open = Some(Open::Question(key));
        p.came_up = Some(now);
        p.digit = None;
        (p.dropping, p.undoing) = (None, None);
        p.view.loose.set(false);
        p.view.read.replace(Default::default());
        p.view.read_all.set(false);
        p.view.drawn.replace(None);
        p.scripts.no_yes.set(None);
        self.ask_sync();
        self.dialogs_sync();
        let p = self.lists.page.as_mut().expect("it is open");
        // A question that is too long for the window begins at the way to all of it.
        let (width, height) = p.view.size.get();
        let area = ratatui::layout::Rect::new(0, 0, width, height);
        let long = layout(self, area, now, crate::util::now_ms()).is_some_and(|l| {
            let all = |s: &Option<Spot>| matches!(s, Some(Spot::All(_)));
            l.spots.iter().any(all)
        });
        let p = self.lists.page.as_mut().expect("it is open");
        if let (true, Spot::Question(k)) = (long && height > 0, &p.at) {
            p.at = Spot::All(k.clone());
        }
        if let (Some(script::NoYes::Unseen), Spot::Question(Key::Change(n))) =
            (p.scripts.no_yes.get(), &p.at)
        {
            p.at = Spot::Script(*n);
        }
    }

    /// Where the cursor stands in question `key` when it opens: on something that answers nothing.
    fn first_of(&self, key: &Key) -> Spot {
        let q = match key {
            Key::Asked(n) => self.question(*n),
            _ => None,
        };
        match q {
            Some(q) if !q.pictures.is_empty() => Spot::Pictures(key.clone()),
            Some(q) if q.run.is_some() => Spot::Copy(key.clone()),
            _ => Spot::Question(key.clone()),
        }
    }

    fn page_read(&self) -> Option<&Read> {
        self.lists.page.as_ref()?.read.as_ref()
    }

    fn question(&self, n: u64) -> Option<&Question> {
        self.page_read()?.whole.questions.get(&n)
    }

    fn held(&self, key: &Key) -> Option<&Held> {
        let list = &self.lists.page.as_ref()?.list;
        let mut its = self.lists.held.iter();
        its.find(|h| h.key == *key && h.list == *list)
    }

    /// Whether question `key` waits for the owner.
    fn waits(&self, key: &Key) -> bool {
        match key {
            Key::Asked(n) => {
                self.question(*n).is_some_and(|q| q.open()) && self.held(key).is_none()
            }
            // One that another took the place of waits as that.
            Key::Change(n) => {
                let open = self.change(*n).is_some_and(|c| c.open());
                let next = || self.page_read().and_then(|r| script::successor(r, *n));
                (open || next().is_some()) && self.held(key).is_none()
            }
            _ => self.session_waits(key),
        }
    }

    /// Send the answer to question `n`; the next one opens.
    fn answer(&mut self, n: u64, picked: Option<usize>, words: Option<String>, now: Instant) {
        let Some(q) = self.question(n) else {
            return;
        };
        let shown = q.asks();
        let settles = is_for_good(q, picked);
        let p = self.lists.page.as_ref().expect("it is open");
        if p.open_question() != Some(&Key::Asked(n)) {
            return;
        }
        let clicked = p.stroke == Stroke::Click;
        self.hold(Key::Asked(n), shown, picked, words, now);
        if let Some(h) = self.lists.held.last_mut().filter(|_| settles && !clicked) {
            h.due = now + REPEATS;
        }
        self.close_answered(&Key::Asked(n), true, now);
    }

    /// Whether an answer to question `n` goes with this `enter`: what can't be undone takes a second one.
    fn is_sure(
        &mut self,
        n: u64,
        picked: Option<usize>,
        words: Option<&str>,
        now: Instant,
    ) -> bool {
        let Some(q) = self.question(n).filter(|q| is_for_good(q, picked)) else {
            return true;
        };
        let it = Unsure {
            question: n,
            shown: q.asks(),
            picked,
            words: words.map(str::to_owned),
            clicked: self
                .lists
                .page
                .as_ref()
                .is_some_and(|p| p.stroke == Stroke::Click),
        };
        let p = self.page();
        let was = p.sure.take().filter(|(was, _)| *was == it);
        let asked = match was {
            // Held down it asks anew each time, and too soon after the first it asks on.
            Some((_, at)) if p.stroke != Stroke::Repeat => at,
            _ => now,
        };
        let sure = now.saturating_duration_since(asked) >= HELD_DOWN;
        p.sure = (!sure).then_some((it, asked));
        sure
    }

    /// What the page shows is on the screen: a second `enter`, `→` or `←` counts only from then on.
    pub(super) fn page_shown(&mut self, now: Instant) {
        if let Some(p) = &mut self.lists.page {
            let shown = std::mem::replace(&mut p.sure_shown, p.sure.is_some());
            if let Some((_, at)) = p.sure.as_mut().filter(|_| !shown) {
                *at = now;
            }
            if let Some(arrow @ (_, false)) = &mut p.arrow {
                *arrow = (now, true);
            }
            if let Some(back) = &mut p.back {
                back.on_screen(now);
            }
        }
    }

    /// The `enter` that sent an answer for good to `key` is held down: it was no second one. The question
    /// asks again.
    fn not_sent_after_all(&mut self, key: &Key, now: Instant) -> bool {
        let Some(list) = self.lists.page.as_ref().map(|p| p.list.clone()) else {
            return false;
        };
        let its = |h: &Held| h.key == *key && h.list == list;
        let waits = |h: &Held| h.state == HeldState::New && h.due > now;
        let Some(i) = (self.lists.held.iter()).position(|h| its(h) && waits(h)) else {
            return false;
        };
        let h = self.lists.held.remove(i);
        let Key::Asked(question) = h.key else {
            return false;
        };
        let last = h.shown["options"].as_array().map_or(0, Vec::len) + 1;
        let p = self.page();
        p.open = Some(Open::Question(key.clone()));
        p.at = Spot::Choice(key.clone(), h.picked.unwrap_or(last));
        if let Some(text) = h.words.as_ref().or(h.draft.as_ref()) {
            put_back(p.words.own.entry(key.clone()).or_default(), text);
        }
        let it = Unsure {
            question,
            shown: h.shown,
            picked: h.picked,
            words: h.words,
            clicked: false,
        };
        p.sure = Some((it, now));
        true
    }

    /// Keep an answer to `key`, which was `shown`, until it is there.
    fn hold(
        &mut self,
        key: Key,
        shown: serde_json::Value,
        picked: Option<usize>,
        words: Option<String>,
        now: Instant,
    ) {
        let p = self.lists.page.as_mut().expect("it is open");
        self.lists.held.retain(|h| h.key != key || h.list != p.list);
        let draft = p.words.own.remove(&key).filter(|i| !i.is_empty());
        self.lists.held.push(Held {
            list: p.list.clone(),
            key,
            picked,
            words,
            draft: draft.map(|i| i.text),
            shown,
            reply: None,
            asks: None,
            tried: None,
            due: now,
            state: HeldState::New,
            go: None,
            web: None,
        });
    }

    /// Question `key` has its answer: it folds, and with `next` the one after it opens. The cursor stays on
    /// the answer: what is pressed next is not for a question that came up just now.
    fn close_answered(&mut self, key: &Key, next: bool, now: Instant) {
        let p = self.lists.page.as_mut().expect("it is open");
        p.open = None;
        p.at = Spot::Question(key.clone());
        if next {
            self.open_next(Some(key), now);
            self.page().at = Spot::Question(key.clone());
        }
        self.ask_sync();
    }

    /// The answers that are to go now. With `all` also those that couldn't be handed over, each once it is
    /// tried again: a session is open, and nobody looks at the page meanwhile. With `at_once` right now:
    /// the view ends.
    pub(super) fn answers_due(&mut self, now: Instant, all: bool, at_once: bool) -> Vec<Send> {
        let mut out = Vec::new();
        for h in self.lists.held.iter_mut().filter(|h| h.web.is_none()) {
            // One that went by itself while a session was open.
            if let Some(go) = h.go.take() {
                let (tell, back) = match at_once {
                    true => (Go::Now, false),
                    false if h.due > now => (Go::Stop, true),
                    false => (Go::Back, false),
                };
                let _ = go.send(tell);
                if back && h.state == HeldState::Sending {
                    h.state = HeldState::Waiting;
                }
            }
            let ready = matches!(h.state, HeldState::New | HeldState::Waiting);
            if !ready || !(all || h.due <= now) {
                continue;
            }
            h.state = HeldState::Sending;
            let alone = all && !at_once;
            let (tell, go) = watch::channel(if alone { Go::Alone } else { Go::Back });
            h.go = alone.then_some(tell);
            out.push(Send {
                list: h.list.clone(),
                key: h.key.clone(),
                picked: h.picked,
                words: h.words.clone(),
                shown: h.shown.clone(),
                reply: h.reply.clone(),
                tried: h.tried,
                due: if at_once { now } else { h.due },
                go,
            });
        }
        out
    }

    /// What came of an answer: the list's `rev` with it.
    pub(super) fn answer_sent(&mut self, s: &Send, got: anyhow::Result<u64>, now: Instant) {
        if s.reply.is_some() {
            return self.dialog_sent(s, got, now);
        }
        self.lists_changed();
        let its = |h: &Held| h.list == s.list && h.key == s.key;
        let Some(i) = self.lists.held.iter().position(its) else {
            return;
        };
        let why = match &got {
            // The page has it already: this one was sent twice.
            Ok(rev) if self.page_has(&s.list, *rev) => {
                self.lists.held.remove(i);
                return;
            }
            Ok(rev) => {
                self.lists.held[i].go = None;
                self.lists.held[i].state = HeldState::Sent(*rev);
                // Nobody waits for the list to say so where its page isn't open.
                if self.lists.page.as_ref().is_none_or(|p| p.list != s.list) {
                    self.lists.held.remove(i);
                }
                return;
            }
            Err(e) => match not_taken(e) {
                Some(why) => why,
                None => {
                    let h = &mut self.lists.held[i];
                    (h.state, h.due, h.go) = (HeldState::Waiting, now + AGAIN, None);
                    // A change that may hold already can't be taken back unseen.
                    h.tried = s.tried;
                    return;
                }
            },
        };
        // It is open again, and what the owner wrote is still there.
        let h = self.lists.held.remove(i);
        let read = refused_as_read(&got);
        let text = match h.is_yes() {
            _ if read => "It has read your answer already: say below what is different.".into(),
            true => format!("Not approved: {why}."),
            false => format!("Your answer was not taken: {why}."),
        };
        if h.is_yes() {
            self.yes_refused(&s.list, &s.key, &h.shown);
        }
        let words = self.words_of(&s.list);
        match h.words.or(h.draft) {
            // Nothing takes them there any more.
            Some(w) if read => put_back(&mut words.field, &w),
            Some(w) => put_back(words.own.entry(h.key).or_default(), &w),
            None => {}
        }
        words.failed = Some(text.clone());
        if self.lists.page.as_ref().is_none_or(|p| p.list != s.list) {
            self.set_status(text, true, now);
        }
        self.page_sync();
    }

    /// Whether the page of `list` is open and shows it as of `rev`, or later.
    fn page_has(&self, list: &str, rev: u64) -> bool {
        let page = self.lists.page.as_ref().filter(|p| p.list == list);
        page.and_then(|p| p.read.as_ref())
            .is_some_and(|r| r.rev >= rev)
    }

    /// What is written on the page of `list`, open or not.
    fn words_of(&mut self, list: &str) -> &mut Words {
        match &mut self.lists.page {
            Some(p) if p.list == list => &mut p.words,
            _ => self.lists.words.entry(list.to_owned()).or_default(),
        }
    }

    /// The answers that the server did not confirm, for the end of the view.
    pub(super) fn answers_unsent(&self) -> Vec<String> {
        // A page in the browser says it of its own.
        let gone = |h: &&Held| !matches!(h.state, HeldState::Sent(_)) && h.web.is_none();
        let mut out = Vec::new();
        match self.lists.held.iter().filter(gone).count() {
            0 => {}
            1 => out
                .push("An answer on your assistant's list may not have arrived: look at it again."),
            _ => out.push(
                "Some answers on your assistant's list may not have arrived: look at them again.",
            ),
        }
        let open = self.lists.page.iter().map(|p| &p.words);
        let mut all = self.lists.words.values().chain(open);
        if all.any(|w| w.said.iter().any(|s| s.kept.is_none()) || w.unsent()) {
            out.push("What you told your assistant may not have arrived: look at its list again.");
        }
        let open = self.lists.page.iter().map(|p| &p.words);
        let mut all = self.lists.words.values().chain(open);
        if all.any(|w| w.fine.values().any(press::Fine::pending)) {
            out.push("A request you said is fine, or took that back of, may not have changed: look at it again.");
        }
        out.into_iter().map(str::to_owned).collect()
    }

    /// What came of words for the assistant.
    pub(super) fn said_sent(
        &mut self,
        list: &str,
        send_id: &str,
        got: anyhow::Result<u64>,
        now: Instant,
    ) {
        self.lists_changed();
        let open = self.lists.page.as_ref().is_some_and(|p| p.list == list);
        let has = matches!(got, Ok(rev) if self.page_has(list, rev));
        let words = self.words_of(list);
        let Some(i) = words.said.iter().position(|s| s.send_id == send_id) else {
            return;
        };
        let why = match got {
            Ok(rev) if open && !has => {
                words.said[i].kept = Some(rev);
                return;
            }
            Ok(_) => {
                words.said.remove(i);
                return;
            }
            Err(e) => match (e.downcast_ref::<NotSent>(), retry::refused(&e)) {
                (Some(n), _) => n.0.clone(),
                (None, Some(r)) => r.message.clone(),
                (None, None) => "the fleet server doesn't answer".into(),
            },
        };
        let mut s = words.said.remove(i);
        // Back to where it was typed, before anything typed there since.
        let input = match s.about {
            Some(r) => words.tell.entry(r).or_default(),
            None => &mut words.field,
        };
        if let Some(with) = &mut s.pictures {
            let there = words.pictures.entry(s.about).or_default();
            if input.is_empty() {
                there.clear();
            }
            // Those pasted since have numbers of their own.
            let images = std::mem::take(&mut with.images);
            let (text, images) = super::images::after(s.text, images, there);
            there.extend(images.iter().cloned());
            (s.text, with.images) = (text, images);
        }
        put_back(input, &s.text);
        words.lacks.extend(s.about.zip(s.stood));
        words.retry.push(Unsent {
            text: s.text,
            about: s.about,
            send_id: s.send_id,
            pictures: s.pictures,
        });
        let title = self.page_read().and_then(|r| {
            let r = r.whole.requests.get(&s.about?)?;
            Some(super::model::plain(&r.title))
        });
        let mut text = format!("Not sent: {why}.");
        if let Some(p) = self.lists.page.as_mut().filter(|_| open) {
            p.missing = p.missing.or(s.about.filter(|_| s.missing));
            // The cursor goes back with it, unless it is elsewhere by now.
            if let Some(n) = s.about.filter(|n| p.at == Spot::Request(*n)) {
                p.missing = s.missing.then_some(n).or(p.missing);
                if p.open == Some(Open::Request(n)) || s.missing {
                    p.at = Spot::Tell(n);
                }
            }
            let here = match s.about {
                Some(n) => p.at == Spot::Tell(n),
                None => p.typing() == keys::Typing::Field,
            };
            text += &match (here, title) {
                (true, _) => " Enter tries again.".to_owned(),
                (false, Some(t)) => format!(" It is still there under {t}."),
                (false, None) => " It is back in the field.".to_owned(),
            };
        }
        self.words_of(list).failed = Some(text);
        if !open {
            let text =
                format!("Your assistant didn't get what you wrote: {why}. It is on its list");
            self.set_status(text, true, now);
        }
    }

    /// Those words went with their pictures as `text`: sent again, they go as that.
    pub(super) fn said_wrote(&mut self, list: &str, send_id: &str, text: String) {
        let said = &mut self.words_of(list).said;
        let its = said.iter_mut().find(|s| s.send_id == send_id);
        if let Some(with) = its.and_then(|s| s.pictures.as_mut()) {
            with.wrote = Some(text);
        }
    }

    /// The command of question `n` was copied, or at least handed to the terminal to copy, at `at` by
    /// this computer's clock.
    pub(super) fn page_copied(&mut self, n: u64, sure: bool, at: u64) {
        if let Some(p) = &mut self.lists.page {
            let what = if sure {
                "copied"
            } else {
                "handed to your terminal"
            };
            p.copied = Some((Key::Asked(n), format!("{what} {}", data::clock(at, None))));
        }
    }

    /// Something that they set was not taken; `area`: whose level it was.
    pub(super) fn not_set(&mut self, area: Option<Area>, why: String, now: Instant) {
        if let (Some(a), Some(p)) = (area, &mut self.lists.page) {
            p.setting.remove(&a);
        }
        self.page_told(Some(why), now);
    }

    /// What came of something else that was asked for: nothing is said of what went well.
    pub(super) fn page_told(&mut self, why: Option<String>, now: Instant) {
        self.lists_changed();
        match (why, &mut self.lists.page) {
            (Some(why), Some(p)) => {
                p.words.failed = Some(why);
            }
            (Some(why), None) => self.set_status(why, true, now),
            (None, _) => {}
        }
    }
}

/// Whether the answer `picked` to `q` lets something happen that can't be undone: a choice that is known not
/// to be the yes lets nothing happen.
fn is_for_good(q: &Question, picked: Option<usize>) -> bool {
    q.for_good && (picked.is_none() || q.yes.is_none() || q.yes == picked)
}

/// Whether the server took it no more because the assistant has read what was there.
pub(super) fn refused_as_read<T>(got: &anyhow::Result<T>) -> bool {
    let code = |e| retry::refused(e)?.code.as_deref();
    got.as_ref().err().and_then(code) == Some("read")
}

/// Why the server refused an answer, if it did: trying again changes nothing.
pub(super) fn not_taken(e: &anyhow::Error) -> Option<String> {
    let r = retry::refused(e)?;
    let refused = r.status.is_client_error() && r.status.as_u16() != 429;
    refused.then(|| r.message.clone())
}

impl Words {
    /// See [`Page::goes_by`].
    fn goes_by(&mut self, was: &Key, key: &Key) {
        if let Some(own) = self.own.remove(was) {
            self.own.insert(key.clone(), own);
        }
        if let Some(asks) = self.asks.remove(was) {
            self.asks.insert(key.clone(), asks);
        }
    }

    /// Nothing is written there, nor on its way.
    fn none(&self, open: impl Fn(&Key) -> bool) -> bool {
        let rules = self.rules.values().chain([&self.limit]);
        let mut all = self.own.values().chain(self.tell.values()).chain(rules);
        // What was only picked in a dialog that is over is of no use any more.
        let kept = |(key, a): (&Key, &Asks)| match open(key) {
            true => a.begun_any(),
            false => !a.written(false).is_empty(),
        };
        let picked = self.asks.iter().any(kept);
        let setup = self.setup.is_empty();
        self.field.is_empty()
            && self.said.is_empty()
            && self.fine.is_empty()
            && setup
            && !picked
            && all.all(Input::is_empty)
    }

    /// The list has `messages`: what was thought lost and is among them did arrive.
    fn arrived<'a>(&mut self, messages: impl Iterator<Item = &'a str> + Clone) {
        let there = |id: &str| messages.clone().any(|key| key.ends_with(&format!(":{id}")));
        for unsent in std::mem::take(&mut self.retry) {
            if !there(&unsent.send_id) {
                self.retry.push(unsent);
                continue;
            }
            let input = match unsent.about {
                Some(n) => self.tell.get_mut(&n),
                None => Some(&mut self.field),
            };
            if let Some(i) = input.filter(|i| i.text == unsent.text) {
                *i = Input::default();
                self.failed = None;
            }
        }
    }

    /// Whether something that didn't arrive still stands where it was typed.
    fn unsent(&self) -> bool {
        self.retry.iter().any(|unsent| {
            let input = match unsent.about {
                Some(n) => self.tell.get(&n),
                None => Some(&self.field),
            };
            input.is_some_and(|i| i.text.contains(unsent.text.as_str()))
        })
    }
}

/// All that was written in a dialog, with `own` what stands in its open question.
fn all_of(asks: Option<Asks>, own: Option<String>) -> String {
    let own = own.filter(|t| !t.is_empty());
    let mut all = asks.map_or(Vec::new(), |a| a.written(own.is_some()));
    all.extend(own);
    all.join("\n")
}

/// Put `text` into `input`, before what was typed there since.
fn put_back(input: &mut Input, text: &str) {
    match input.is_empty() {
        true => input.set(text),
        false => input.put_line(0, text),
    }
}

/// What `read` and the fleet's sessions have for the owner to answer, by its keys.
fn questions_of(app: &App, read: &Read) -> Vec<Key> {
    let all = data::questions(app, read);
    all.into_iter().map(|r| r.key).collect()
}

/// The session that is opened from the page, or why it can't be.
fn attach(app: &mut App, id: &str, now: Instant) -> Action {
    let s = data::session(app, id).cloned();
    let why = match s {
        Some(s) if s.offline_since.is_some() => app.offline_words(&s.machine),
        Some(s) if s.info.moving.is_some() => format!("{} is moving: try again", s.info.name),
        Some(s) => return Action::Attach(s),
        None => "that session is gone".into(),
    };
    if let Some(p) = &mut app.lists.page {
        p.note(why, now);
    }
    Action::None
}
