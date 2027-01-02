//! View state and key handling. Pure: the event loop turns the returned `Action`s into I/O.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};

use super::input::Input;
use super::model::{
    command_suggestions, entries, file_suggestions, mention_suggestions, move_landed, move_phase,
    move_under_way, needs_owner, pick_repo, session_repo, step_words, word_at, Entry, Filter,
    Group, GroupKey, Head, MovePhase, NewSession, ProfileFilter, RowId, Suggestion, Targets,
    ViewMode,
};
use super::relay::End;
use crate::fleet::list::Running;
use crate::fleet::proto::{
    capability, placement_rule, server_capability, Automated, FleetSession, MachineLocation,
    Placement, SessionInfo, SessionState, Snapshot, StartOn,
};
use crate::fleet::server::placement::{
    choose, default_target, parse_target, Candidate, PlacementError, Request, Target, Weights, Work,
};
use crate::fleet::server::registry::named;
use crate::util::now_ms;

const STATUS_SHOWN: Duration = Duration::from_secs(6);
/// How long a session of an offline machine is waited for before the view gives up opening it.
pub const WAIT_OPEN_FOR: Duration = Duration::from_secs(10 * 60);
/// A move first seen this soon after leaving its session closed it: the view waits to reopen it
/// on its new machine.
pub const LEFT_INTO_MOVE: Duration = Duration::from_secs(10);
/// How long a moving session waited for may drop out of the list before the wait gives up.
const MOVE_UNLISTED_FOR: Duration = Duration::from_secs(30);
/// How long a first ctrl+x (or Esc on typed text) waits for the second.
const CONFIRM_WINDOW: Duration = Duration::from_millis(1500);
const QUIT_AGAIN: &str = "Press Ctrl-C again to exit";
/// How long a new session to open waits to be listed when its answer did not carry its row
/// (an older agent or server).
const ATTACH_WAIT: Duration = Duration::from_secs(30);
/// How long a change the server has not confirmed yet overrides the snapshots.
pub(super) const GRACE: Duration = Duration::from_secs(5);
/// How long a removed session stays hidden while the fleet catches up.
const REMOVE_GRACE: Duration = Duration::from_secs(20);
/// How long the cursor goes back to a session that briefly dropped out of the list.
const DISPLACED_FOR: Duration = Duration::from_secs(60);
/// A terminal reply (XTVERSION, colour query) swallowed key by key ends at its terminator, or
/// after this long or this many keys.
const REPLY_MAX_AGE: Duration = Duration::from_secs(1);
const REPLY_MAX_KEYS: usize = 256;
/// How many sessions leaving goes back through, after as many clicks on links to sessions.
const TRAIL_MAX: usize = 10;
/// The id prefix of the rows new sessions show under until the fleet lists them; each row adds
/// its dispatch's `client_ref`.
pub const STARTING_ID: &str = "\u{2}starting";

/// Said of a key for the session under the cursor while the list shows none.
const NONE_PICKED: &str = "no session is picked while you type a task: esc esc clears it";

/// Whether `id` is a starting row's.
pub fn is_starting(id: &str) -> bool {
    id.starts_with(STARTING_ID)
}
/// How long that row waits for the fleet to list the session, once it is said to have started.
const STARTING_MAX: Duration = Duration::from_secs(90);
/// How far another machine's clock may be behind this one's, for a new session's `created_at`.
const CLOCK_SKEW_MS: u64 = 5 * 60 * 1000;
const EXIT_COMMANDS: [&str; 2] = ["/exit", "/quit"];
/// How long an `@` word in the reply stays unchanged before its files are asked for, so a
/// typing burst asks once.
const FILES_WAIT: Duration = Duration::from_millis(120);
/// File answers kept (by session and query) before they are all dropped.
const FILES_KEPT: usize = 64;
/// File completions offered at most.
const FILES_SHOWN: usize = 50;

/// A string reply from the terminal that crossterm surfaced as keys: `ESC P` (DCS) and `ESC ]`
/// (OSC) arrive as Alt+`P` / Alt+`]`, the body as plain characters, and the `ESC \` terminator
/// as Alt+`\\` (OSC may end with BEL, Ctrl+G, instead).
struct Swallow {
    since: Instant,
    keys: usize,
}

fn starts_reply(key: &KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::ALT)
        && !key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char('P' | ']'))
}

fn ends_reply(key: &KeyEvent) -> bool {
    match key.code {
        KeyCode::Char('\\') => key.modifiers.contains(KeyModifiers::ALT),
        KeyCode::Char('g') => key.modifiers.contains(KeyModifiers::CONTROL),
        _ => false,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    None,
    /// Open a question in the browser, to answer it there.
    Answer(super::ask_page::Of),
    Quit,
    Attach(FleetSession),
    Dispatch {
        repo: String,
        subdir: Option<String>,
        name: String,
        prompt: String,
        machine: Option<String>,
        attach: bool,
        /// Pasted images the prompt refers to (`[Image #id]`), by id.
        images: Vec<(u32, PathBuf)>,
        /// This start's id, which the new session's row carries back ([`App::started`]).
        client_ref: String,
        /// The Claude Code profile to start it in; `None` is the machine's default.
        profile: Option<String>,
    },
    Stop(FleetSession),
    Remove(Vec<FleetSession>),
    Pin(FleetSession, bool),
    /// Restart it on its machine's installed Claude Code.
    Respawn(FleetSession),
    Rename(FleetSession, String),
    /// Tag the session automated (`true`) or untag it.
    Automated(FleetSession, bool),
    /// New `stateOrder` stamps, one per session.
    Reorder(Vec<(FleetSession, u64)>),
    /// Move a pinned session to this place among the pins.
    MovePin(FleetSession, u32),
    /// Allow or deny a permission prompt of the session so named.
    Prompt(super::allow::Answer, String),
    /// The text and the pasted images it refers to.
    Reply(FleetSession, String, Vec<(u32, PathBuf)>, Option<String>),
    /// Something done on the page of an assistant's list.
    Page(super::page::Do),
    /// Ctrl+V: read an image from the clipboard into what is being typed ([`App::add_image`]).
    PasteImage,
    /// A clicked PR number: open it in the browser.
    OpenUrl(String),
    /// Move a session to `to`: a machine, `@remote` or `@local` (ctrl+g).
    Move {
        session: FleetSession,
        to: String,
    },
    /// Give up a session's move before it is committed.
    AbortMove {
        session: FleetSession,
        move_id: String,
    },
}

/// The ctrl+g picker: where a session can move to, or the abort of its move.
#[derive(Clone, Debug, PartialEq)]
pub struct MovePick {
    pub session_id: String,
    pub choices: Vec<MoveChoice>,
    pub index: usize,
}

/// The ctrl+o picker: where new sessions go. It holds the row it is on by what it sets, so a
/// machine coming or going while it is open doesn't move it.
#[derive(Clone, Debug, PartialEq)]
pub struct PlacePick {
    /// As [`App::place`].
    pub on: Option<String>,
    /// The session whose peek box was open: it opens again, with its half-typed reply, once
    /// this closes, while that session is still the selected one.
    peek: Option<String>,
}

/// Where the next new session goes ([`App::destination`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Destination {
    /// What is sent: a machine, `@remote` or `@local`; `None` leaves it to the fleet's default.
    pub sent: Option<String>,
    /// How it is said: a machine, `@remote` or `@local`; `None` is any machine.
    pub place: Option<String>,
    /// The machine the server would most likely pick, when `place` doesn't name one.
    pub likely: Option<String>,
    /// Why it goes there, in brackets.
    pub note: Option<String>,
    /// It isn't where the owner would expect: said before Enter.
    pub warning: Option<String>,
    /// From an `@word` in the typed text.
    pub mention: bool,
}

/// One line of the [`MovePick`] or the [`PlacePick`]: what it says and does.
#[derive(Clone, Debug, PartialEq)]
pub struct MoveChoice {
    pub label: String,
    /// Where it would land and how loaded that is (the placement summary), or why not.
    pub detail: String,
    /// The target sent (`mini-1`, `@remote`), or `None` for the abort (in the ctrl+o picker, for
    /// the fleet's default).
    pub to: Option<String>,
}

/// What is under the mouse pointer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pointer {
    /// A list row: a session or a group header.
    Row(RowId),
    /// A PR number, with its link.
    Link(String),
    /// A choice under a permission prompt.
    Ask(super::allow::Choice),
    /// A row of an assistant's list.
    Page(super::page::Spot),
    /// A file's path on that page, with its link and what of the list its row is.
    PageLink(Option<super::page::Spot>, String),
    /// A choice on the way to an assistant's start, from 0.
    Start(usize),
    Nothing,
}

#[derive(Clone, Debug)]
pub struct Status {
    pub text: String,
    pub error: bool,
    /// What they pressed is done.
    pub good: bool,
    pub(super) at: Instant,
}

/// [`App::wait_to_open`]'s and [`App::wait_for_move`]'s wait.
struct WaitOpen {
    id: String,
    machine: String,
    name: String,
    since: Instant,
    /// What the status line shows while waiting.
    status: Status,
    /// Waiting for the session's move to land (not for its machine to come back): no time limit
    /// while it is under way.
    moving: bool,
    /// When a snapshot last listed the session.
    seen: Instant,
}

/// A new session the fleet does not list yet.
struct Starting {
    /// The placeholder row, id [`STARTING_ID`] + `client_ref`.
    row: FleetSession,
    /// The dispatch's own id: a listed session carrying it is this one.
    client_ref: String,
    since: Instant,
    /// Machine and job, once the agent has answered.
    job: Option<(String, String)>,
    /// The session's id, once the agent has answered.
    session_id: Option<String>,
    /// The session's row from the answer (newer agents and servers): enough to open it before
    /// it is listed.
    real: Option<FleetSession>,
    /// Open it as soon as it can be (→ was pressed on its row).
    open: bool,
    /// The sessions listed when it was started: none of them is it.
    listed_before: HashSet<String>,
    /// What was typed, put back in the input when the start fails.
    draft: Draft,
}

/// A prompt as typed: its text and the pasted images its `[Image #id]` tags refer to.
type Draft = (String, Vec<(u32, PathBuf)>);

impl Starting {
    fn is(&self, s: &FleetSession) -> bool {
        s.info.client_ref.as_deref() == Some(self.client_ref.as_str())
            || self.session_id.as_deref() == Some(s.info.session_id.as_str())
            || self
                .job
                .as_ref()
                .is_some_and(|(m, j)| *m == s.machine && *j == s.info.job_id)
    }

    /// Whether `s`, which no start claims by ref, session or job, is most likely this one's
    /// session. The agent's jobs-folder watcher reports a new session while `claude --bg` is
    /// still running, before the agent knows its job id and so without the ref; until the
    /// answer says which session it is, a session new since the start, on its machine and
    /// under the name it was started with, is taken for it. Once answered, only an exact match
    /// counts.
    fn likely(&self, s: &FleetSession) -> bool {
        self.job.is_none()
            && self.session_id.is_none()
            && s.info.client_ref.is_none()
            && (self.row.machine.is_empty() || self.row.machine == s.machine)
            && s.info.name == crate::fleet::claude::actions::dispatch_name(&self.row.info.name)
            && !self.listed_before.contains(&s.info.session_id)
            && s.info.created_at.is_none_or(|c| {
                c.saturating_add(CLOCK_SKEW_MS) >= self.row.info.created_at.unwrap_or(0)
            })
    }
}

/// What a new session's placeholder row shows ([`App::show_starting`]).
struct Placeholder {
    name: String,
    repo: String,
    machine: Option<String>,
    profile: Option<String>,
}

/// What the fleet answered for a started session ([`App::started`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Started {
    pub machine: String,
    pub job_id: String,
    pub session_id: Option<String>,
    /// Its row, when the answer carried one.
    pub row: Option<FleetSession>,
    /// Open it now (Opt+Enter).
    pub attach: bool,
}

/// A new session (machine, job) waited for until a snapshot lists it or `ATTACH_WAIT` ends.
#[derive(Clone)]
struct Awaited {
    machine: String,
    job: String,
    since: Instant,
    /// Its row from the dispatch's answer: open that rather than wait for a snapshot.
    row: Option<FleetSession>,
}

impl Awaited {
    fn listed<'a>(&'a self, snap: &'a Snapshot) -> Option<&'a FleetSession> {
        snap.sessions
            .iter()
            .find(|s| {
                !is_starting(&s.info.session_id)
                    && s.machine == self.machine
                    && s.info.job_id == self.job
            })
            .or(self.row.as_ref())
    }

    fn expired(&self, now: Instant) -> bool {
        now.duration_since(self.since) > ATTACH_WAIT
    }
}

/// Add the image at `path` to what is typed in `input`, whose images are `images`.
pub(super) fn put_image(input: &mut Input, images: &mut Vec<(u32, PathBuf)>, path: PathBuf) {
    if input.is_empty() {
        images.clear();
    }
    let id = images.iter().map(|(id, _)| *id).max().unwrap_or(0) + 1;
    images.push((id, path));
    for c in format!("[Image #{id}] ").chars() {
        input.insert(c);
    }
}

/// The edit that `key` is, but for a character typed.
pub(super) fn edit_op(key: KeyEvent) -> Option<fn(&mut Input)> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let word = ctrl || alt;
    Some(match key.code {
        KeyCode::Char('w') if ctrl => Input::delete_word_back,
        KeyCode::Char('u') if ctrl => Input::delete_to_start,
        KeyCode::Char('k') if ctrl => Input::delete_to_end,
        KeyCode::Char('y') if ctrl => Input::yank,
        KeyCode::Char('a') if ctrl => Input::home,
        KeyCode::Char('e') if ctrl => Input::end,
        KeyCode::Char('b') if alt => Input::word_left,
        KeyCode::Char('f') if alt => Input::word_right,
        KeyCode::Left if word => Input::word_left,
        KeyCode::Right if word => Input::word_right,
        KeyCode::Left => Input::left,
        KeyCode::Right => Input::right,
        KeyCode::Home => Input::home,
        KeyCode::End => Input::end,
        KeyCode::Backspace if word => Input::delete_word_back,
        KeyCode::Backspace => Input::backspace,
        KeyCode::Delete => Input::delete,
        _ => return None,
    })
}

/// Whether `at` was less than `window` before `now`.
pub(super) fn within(at: Option<Instant>, now: Instant, window: Duration) -> bool {
    at.is_some_and(|at| now.duration_since(at) < window)
}

/// Keep each wanted value on its session while the snapshot differs and `GRACE` lasts; drop it
/// once the snapshot agrees, the session is gone or the grace is over.
fn keep_pending<T: Clone, V: PartialEq + From<T>>(
    pending: &mut HashMap<String, (T, Instant)>,
    all: &mut [FleetSession],
    now: Instant,
    field: fn(&mut SessionInfo) -> &mut V,
) {
    pending.retain(|id, (want, at)| {
        let Some(s) = all.iter_mut().find(|s| s.info.session_id == *id) else {
            return false;
        };
        let (want, have) = (V::from(want.clone()), field(&mut s.info));
        if *have == want || !within(Some(*at), now, GRACE) {
            return false;
        }
        *have = want;
        true
    });
}

/// `@` file completions for the reply: the machines' answers by (session, query), what was asked,
/// and the `@` word typed last with when it was typed.
#[derive(Default)]
struct FileLookups {
    answers: HashMap<(String, String), Vec<String>>,
    asked: HashSet<(String, String)>,
    typed: Option<((String, String), Instant)>,
}

/// Changes shown before the fleet reports them, each until a snapshot agrees or `GRACE` ends.
#[derive(Default)]
pub(super) struct Pending {
    pins: HashMap<String, (bool, Instant)>,
    /// The tag wanted, and the one it replaces (put back when the fleet refuses).
    automated: HashMap<String, (Option<Automated>, Instant)>,
    untagged: HashMap<String, Option<Automated>>,
    names: HashMap<String, (String, Instant)>,
    /// The name each of those replaces (put back when the fleet refuses).
    renamed: HashMap<String, String>,
    orders: HashMap<String, (u64, Instant)>,
    pin_orders: HashMap<String, (u32, Instant)>,
    stopped: HashMap<String, Instant>,
    pub(super) removed: HashMap<String, Instant>,
}

impl Pending {
    /// Nothing is shown that the fleet may not have yet.
    fn settled(&self, now: Instant) -> bool {
        fn old<T>(all: &HashMap<String, (T, Instant)>, now: Instant) -> bool {
            all.values().all(|(_, at)| !within(Some(*at), now, GRACE))
        }
        let over = |all: &HashMap<String, Instant>, grace| {
            all.values().all(|at| !within(Some(*at), now, grace))
        };
        old(&self.pins, now)
            && old(&self.automated, now)
            && old(&self.names, now)
            && old(&self.orders, now)
            && old(&self.pin_orders, now)
            && over(&self.stopped, GRACE)
            && over(&self.removed, REMOVE_GRACE)
    }
}

pub struct App {
    pub snap: Snapshot,
    pub connected: bool,
    /// The fleet server's latest list is one that this version can't read.
    pub(super) unreadable: bool,
    /// The cursor: a session or a group header.
    pub selected: Option<RowId>,
    pub input: Input,
    pub finding: bool,
    pub filter_text: Input,
    pub peek: bool,
    /// The permission prompt in the peek box's place ([`super::allow`]).
    pub ask: Option<super::allow::Ask>,
    /// The prompts that wait, in the order they came up here, and those of them that are over.
    pub(super) ask_known: Vec<String>,
    /// The folders each session was seen to work in ([`super::allow::place`]).
    pub(super) ask_places: HashMap<String, HashSet<String>>,
    pub(super) ask_done: HashSet<String>,
    /// How many answers went out to a prompt, of those that nobody knows the fate of.
    pub(super) ask_out: HashMap<String, usize>,
    /// The prompts an answer is on its way to.
    pub(super) ask_flying: HashSet<String>,
    /// The boxes that were left with one on its way, by their prompt.
    pub(super) ask_left: HashMap<String, super::allow::Ask>,
    /// Since when what a prompt asks is being fetched.
    pub(super) ask_fetch: Option<Instant>,
    /// The reply typed in the peek box, of the session under the cursor ([`super::replies`]).
    pub reply: Input,
    pub(super) replies: super::replies::Replies,
    /// The dialogs that an answer was begun for.
    pub(super) begun: super::begun::Told,
    /// The list row under the mouse pointer.
    pub hover: Option<RowId>,
    /// Images pasted into the new-session prompt and into the reply, by id.
    input_images: Vec<(u32, PathBuf)>,
    pub(super) reply_images: Vec<(u32, PathBuf)>,
    /// The session being renamed, and the name so far. Snapshots never touch it: what is typed
    /// stays, even when the session renames itself meanwhile.
    pub renaming: Option<(String, Input)>,
    /// The ctrl+g picker, while open.
    pub move_pick: Option<MovePick>,
    pub place_pick: Option<PlacePick>,
    /// The name the rename started from: Enter on it unchanged renames nothing.
    rename_from: String,
    pub help: bool,
    pub mode: ViewMode,
    /// What sessions told their owner, and what of it was seen here.
    pub news: super::news::Board,
    /// The news the list has on screen.
    pub reading: super::news::Reading,
    pub collapsed: HashSet<GroupKey>,
    pub status: Option<Status>,
    pub tick: u64,
    /// Rows a page key moves; the event loop sets it from the list height.
    pub page: usize,
    /// The machines screen's first line shown, and how far it can go (set by the event loop).
    pub machines_scroll: usize,
    pub machines_overflow: usize,
    /// The terminal's width, which the prompt and reply wrap at; the event loop sets it.
    pub width: u16,
    /// The installed pooltime, once it is newer than this one.
    pub(super) newer: Option<super::upgrade::Newer>,
    /// The header's pool line, once the pool answered.
    pub pool: Option<super::pool::Pool>,
    /// Claude Code's version on this machine, until the snapshot reports one.
    pub local_cc: Option<String>,
    /// The input was just cleared with Esc Esc (ctrl+y brings it back).
    pub cleared: bool,
    /// A session being opened (name, machine), shown while it starts.
    pub opening: Option<(String, String)>,
    /// The link server for remote sessions' files ([`super::links::serve`]); none when it could
    /// not start.
    pub links: Option<super::links::Links>,
    /// The pages in the browser on which questions are answered.
    pub pages: Option<super::ask_page::Pages>,
    /// Where new sessions go (ctrl+o): a machine, `@remote` or `@local`; `None` is the fleet's
    /// default. Kept between runs; the header shows it beside the default.
    pub place: Option<String>,
    /// The GitHub project (and folder in it) the view was started in: where new sessions go
    /// when the prompt names no repo.
    pub here: Option<(String, Option<String>)>,
    /// Which Claude Code profile's sessions are shown, and where new sessions start (`p`).
    pub profile: ProfileFilter,
    /// The highlighted completion under the prompt.
    pub sugg_index: usize,
    /// The word whose completions Esc dismissed (they come back once it changes).
    sugg_dismissed: Option<String>,
    /// Position of the cursor in the list, to pick a neighbour when its row disappears.
    sel_index: usize,
    /// When the cursor's session dropped out of the list and the cursor moved to another row
    /// by itself: (the session, the row it moved to, when). If the session comes back while
    /// the cursor still sits there, it goes back, so a key like Ctrl+X never lands on a row the
    /// person did not pick.
    displaced: Option<(RowId, RowId, Instant)>,
    /// The job of the cursor's session (machine, profile, job id) in the snapshot before the
    /// latest: when the session's id leaves the list and the same job turns up under another id (an older agent changes a resumed
    /// session's id when it wakes up), the cursor follows it.
    selected_job: Option<SelectedJob>,
    pub(super) pending: Pending,
    /// The assistants' lists, and the page of the one that is open ([`super::page`]).
    pub(super) lists: super::page::Lists,
    /// The way to an assistant's start ([`super::start`]).
    pub(super) start: super::start::Start,
    /// The flags the owner dismissed, until the fleet lists them no more ([`super::flags`]).
    pub(super) dismissals: Vec<super::flags::Dismissal>,
    /// The dismissals the server has not answered, or refused.
    pub(super) dismissing: Vec<super::flags::Dismissing>,
    /// This machine's name in the fleet, from its own agent config: never taken from a report.
    pub(super) agent_machine: Option<String>,
    armed: Option<(Vec<String>, Instant)>,
    esc_armed: Option<Instant>,
    /// When a ctrl+c on an empty prompt asked for a second one to quit.
    quit_armed: Option<Instant>,
    pending_attach: Option<Awaited>,
    /// A session opened while its machine was offline: opened once a snapshot lists it live
    /// again, unless Esc, opening something else, or [`WAIT_OPEN_FOR`] stops the wait. Its
    /// status shows meanwhile.
    waiting_open: Option<WaitOpen>,
    /// The session to open next: a clicked link's, or the one gone back to.
    linked: Option<Linked>,
    /// The sessions that links were clicked in on the way to the one being opened, oldest first:
    /// leaving it goes back to the last. Set only by [`App::open_linked`].
    pub(super) trail: Vec<String>,
    /// The session an attach just ended on, and when: a move first seen soon after closed it.
    left: Option<(String, Instant)>,
    /// New sessions shown (and selectable) before the fleet lists them.
    starting: Vec<Starting>,
    /// Sessions a start took by name ([`Starting::likely`]), so no later start takes them too.
    taken_by_name: HashMap<String, Instant>,
    /// Random per view run, in every `client_ref` it sends.
    ref_prefix: String,
    next_ref: u64,
    /// A new session (machine, job) to select once a snapshot lists it.
    pending_select: Option<Awaited>,
    swallow: Option<Swallow>,
    files: FileLookups,
}

/// See [`App::linked`].
#[derive(Debug, PartialEq)]
struct Linked {
    id: String,
    trail: Vec<String>,
    /// By a click, not on the way back.
    clicked: bool,
}

/// The cursor's session as of the snapshot before the latest ([`App::same_job`]).
#[derive(Debug)]
struct SelectedJob {
    session_id: String,
    machine: String,
    profile: Option<String>,
    job_id: String,
}

impl App {
    pub fn new(agent_machine: Option<String>) -> App {
        App {
            snap: Snapshot::default(),
            connected: false,
            unreadable: false,
            selected: None,
            input: Input::default(),
            finding: false,
            filter_text: Input::default(),
            peek: false,
            ask: None,
            ask_known: Vec::new(),
            ask_places: HashMap::new(),
            ask_done: HashSet::new(),
            ask_out: HashMap::new(),
            ask_flying: HashSet::new(),
            ask_left: HashMap::new(),
            ask_fetch: None,
            reply: Input::default(),
            replies: Default::default(),
            begun: Default::default(),
            hover: None,
            input_images: Vec::new(),
            reply_images: Vec::new(),
            renaming: None,
            move_pick: None,
            place_pick: None,
            rename_from: String::new(),
            help: false,
            mode: ViewMode::default(),
            news: Default::default(),
            reading: Default::default(),
            collapsed: HashSet::from([GroupKey::State(super::model::Group::Automated)]),
            status: None,
            tick: 0,
            page: 10,
            machines_scroll: 0,
            machines_overflow: 0,
            width: 80,
            newer: None,
            pool: None,
            local_cc: None,
            cleared: false,
            opening: None,
            links: None,
            pages: None,
            place: None,
            here: None,
            profile: ProfileFilter::All,
            sugg_index: 0,
            sugg_dismissed: None,
            sel_index: 0,
            displaced: None,
            selected_job: None,
            pending: Pending::default(),
            lists: Default::default(),
            start: Default::default(),
            dismissals: Vec::new(),
            dismissing: Vec::new(),
            agent_machine,
            armed: None,
            esc_armed: None,
            quit_armed: None,
            pending_attach: None,
            waiting_open: None,
            linked: None,
            trail: Vec::new(),
            left: None,
            starting: Vec::new(),
            taken_by_name: HashMap::new(),
            ref_prefix: format!("v{:08x}", rand::random::<u32>()),
            next_ref: 1,
            pending_select: None,
            swallow: None,
            files: FileLookups::default(),
        }
    }

    /// The owner is at the list with nothing typed, open, said or waited for: the view can start
    /// itself again without them losing anything ([`super::upgrade`]).
    pub(super) fn settled(&self, now: Instant) -> bool {
        let on_list = matches!(self.mode, ViewMode::State | ViewMode::Folder);
        // A reply that was begun goes over ([`Self::kept`]) once its box is closed.
        let typing = !self.input.is_empty() || self.finding || self.renaming.is_some();
        let open = self.peek || self.help || self.move_pick.is_some() || self.place_pick.is_some();
        let asked = !self.armed(now).is_empty()
            || self.esc_armed(now)
            || within(self.quit_armed, now, CONFIRM_WINDOW)
            || self.status_now(now).is_some();
        let opening = self.pending_attach.is_some()
            || self.pending_select.is_some()
            || self.waiting_open.is_some()
            || self.linked.is_some()
            || !self.starting.is_empty()
            || self.reply_going()
            || within(self.left.as_ref().map(|(_, at)| *at), now, LEFT_INTO_MOVE);
        // Without a connection the sessions stay listed, which they would not after a restart. A
        // server upgraded too may send lists that only the new version reads.
        let listed = self.connected || self.unreadable;
        // What was seen is told to the server first, unless that may be too new to take it.
        let told = self.unreadable || self.news.all_told();
        let in_browser = self.links.as_ref().is_some_and(|l| l.in_use(now));
        listed
            && self.ask_told()
            && told
            && !in_browser
            && self.pages.as_ref().is_none_or(|p| p.settled(now))
            && on_list
            && !(typing || open || asked || opening)
            && self.pending.settled(now)
            && self.flags_settled(now)
            && self.page_settled()
            && self.start_settled()
    }

    /// What [`Self::restore`] takes.
    pub(super) fn kept(&self) -> super::upgrade::Kept {
        super::upgrade::Kept {
            selected: self.selected.clone(),
            index: self.sel_index,
            mode: self.mode,
            folded: self.collapsed.iter().cloned().collect(),
            find: self.filter_text.text.clone(),
            profile: Some(self.profile.clone()),
            cut: (
                self.input.killed().to_owned(),
                self.reply.killed().to_owned(),
            ),
            images: (self.input_images.clone(), self.reply_images.clone()),
            cleared: self.cleared,
            places: self.ask_places.clone(),
            replies: self.replies_kept(),
        }
    }

    /// Go on from where the view that this one took the place of was.
    pub(super) fn restore(&mut self, k: super::upgrade::Kept) {
        self.selected = k.selected;
        self.sel_index = k.index;
        self.mode = k.mode;
        self.collapsed = k.folded.into_iter().collect();
        self.filter_text.set(&k.find);
        if let Some(p) = k.profile {
            self.profile = p;
        }
        self.input = Input::after(k.cut.0);
        self.reply = Input::after(k.cut.1);
        (self.input_images, self.reply_images) = k.images;
        self.cleared = k.cleared;
        self.ask_places = k.places;
        self.replies_restore(k.replies);
    }

    /// The machine this view runs on: the name in this machine's own agent config. A reported
    /// host is not trusted for this, since sessions here open by running the reported Claude
    /// Code command locally; without an agent config every machine is opened over ssh.
    pub fn local_machine(&self) -> Option<&str> {
        self.agent_machine.as_deref()
    }

    /// [`super::model::offline_words`] of `machine` as the snapshot has it.
    pub fn offline_words(&self, machine: &str) -> String {
        super::model::offline_words(machine, &self.snap, self.local_machine())
    }

    /// Where the files `s` names link to: `file://` on this machine, else the view's link
    /// server ([`super::links`]); none when that could not start.
    pub fn link_target(&self, s: &FleetSession) -> Option<super::links::Target> {
        if self.local_machine() == Some(s.machine.as_str()) {
            return Some(super::links::Target::local(&s.info.cwd));
        }
        self.links
            .as_ref()?
            .target(&s.machine, &s.info.session_id, &s.info.cwd)
    }

    /// Claude Code's version here: the local machine's report (for the filter's profile when
    /// it reports one), else what `claude --version` said.
    pub fn cc_version(&self) -> Option<&str> {
        let local = self.local_machine();
        let m = self
            .snap
            .machines
            .iter()
            .find(|m| Some(m.name.as_str()) == local);
        let profile = self.profile.id().and_then(|id| {
            m?.profiles
                .iter()
                .find(|p| p.id == id)
                .and_then(|p| p.claude_version.as_deref())
        });
        profile
            .or(m.and_then(|m| m.cc_version.as_deref()))
            .or(self.local_cc.as_deref())
    }

    pub fn filter(&self) -> Filter {
        Filter {
            profile: self.profile.clone(),
            ..Filter::parse(&self.filter_text.text)
        }
    }

    /// Every profile the fleet knows (from its machines and its sessions) as (id, label), by
    /// label; the filter's own profile too, even before the fleet lists it.
    pub fn profiles(&self) -> Vec<(String, String)> {
        let mut seen: Vec<(String, String)> = Vec::new();
        let mut add = |id: &str, label: Option<&str>| {
            if id.is_empty() {
                return;
            }
            let label = label.map(str::trim).filter(|l| !l.is_empty());
            match seen.iter_mut().find(|(i, _)| i == id) {
                Some((_, l)) if l.is_empty() => *l = label.unwrap_or_default().to_owned(),
                Some(_) => {}
                None => seen.push((id.to_owned(), label.unwrap_or_default().to_owned())),
            }
        };
        for p in self.snap.machines.iter().flat_map(|m| &m.profiles) {
            add(&p.id, Some(&p.label));
        }
        for s in &self.snap.sessions {
            if let Some(id) = &s.info.profile {
                add(id, s.info.profile_label.as_deref());
            }
        }
        if let Some(id) = self.profile.id() {
            add(id, None);
        }
        for (id, label) in &mut seen {
            if label.is_empty() {
                *label =
                    crate::fleet::agent::profiles::ProfileSet::label_for(id, &Default::default());
            }
        }
        seen.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        seen
    }

    /// The display name of profile `id` ("Work").
    pub fn profile_label(&self, id: &str) -> String {
        self.profiles()
            .into_iter()
            .find(|(i, _)| i == id)
            .map(|(_, l)| l)
            .unwrap_or_else(|| id.to_owned())
    }

    /// `opt+p`: all profiles → each profile → all profiles.
    pub(super) fn cycle_profile(&mut self) {
        let all = self.profiles();
        let next = match self.profile.id() {
            None => all.first().map(|(id, _)| id.clone()),
            Some(cur) => all
                .iter()
                .position(|(id, _)| id == cur)
                .and_then(|i| all.get(i + 1))
                .map(|(id, _)| id.clone()),
        };
        self.profile = next.map_or(ProfileFilter::All, ProfileFilter::Only);
        self.fix_selection();
    }

    /// Whether the header shows the pool line: always for all profiles; for one, when some
    /// machine reports it pooled, or when none reports it at all (unknown, as before profiles).
    pub fn pool_shown(&self) -> bool {
        let Some(id) = self.profile.id() else {
            return true;
        };
        let mut reported = self
            .snap
            .machines
            .iter()
            .flat_map(|m| &m.profiles)
            .filter(|p| p.id == id)
            .peekable();
        reported.peek().is_none() || reported.any(|p| p.pooled)
    }

    /// The fleet server forwards a dispatch's profile. Without it a profile is never sent: an
    /// older server would drop it and start the session in the default profile.
    pub fn server_profiles(&self) -> bool {
        self.snap
            .server_capabilities
            .iter()
            .any(|c| c == server_capability::PROFILES)
    }

    /// The profile a new session on `machine` (`None`: placed by the server) starts in: the
    /// filter's, only when the server forwards it and the machine (or, placed by the server,
    /// some online machine) takes a profile. `None` is the machine's default.
    fn dispatch_profile(&self, machine: Option<&str>) -> Option<String> {
        let id = self
            .profile
            .id()
            .filter(|_| self.server_profiles())?
            .to_owned();
        let takes = |m: &&crate::fleet::proto::MachineInfo| {
            m.capabilities.iter().any(|c| c == capability::PROFILES)
        };
        let ok = match machine {
            Some(name) => self
                .snap
                .machines
                .iter()
                .filter(|m| m.name == name)
                .any(|m| takes(&m)),
            None => self
                .snap
                .machines
                .iter()
                .filter(|m| m.online)
                .any(|m| takes(&m)),
        };
        ok.then_some(id)
    }

    pub fn entries(&self) -> Vec<Entry> {
        self.entries_with(&self.collapsed)
    }

    fn entries_with(&self, collapsed: &HashSet<GroupKey>) -> Vec<Entry> {
        let hidden: HashSet<String> = self.pending.removed.keys().cloned().collect();
        // One that was turned off is a session as any other.
        let assists = |s: &FleetSession| self.list_of(s).is_some_and(|h| h.running != Running::Off);
        let (filter, mode) = (self.filter(), self.mode);
        let mut all = entries(&self.snap, &filter, mode, collapsed, &hidden, assists);
        let key = GroupKey::State(Group::Assistants);
        // Folded, the group says how many wait.
        if matches!(all.first(), Some(Entry::Header(h)) if h.key == key && h.collapsed) {
            let open = entries(&self.snap, &filter, mode, &HashSet::new(), &hidden, assists);
            let its = open.iter().skip(1);
            let its = its.take_while(|e| !matches!(e, Entry::Header(_)));
            let waits = its.filter(|e| match e {
                Entry::Session(i) => self.assistant_waits(&self.snap.sessions[*i]),
                _ => false,
            });
            let n = waits.count();
            if let (Entry::Header(h), 1..) = (&mut all[0], n) {
                h.inside = format!("{n} waiting");
            }
        }
        // Those that wait for their owner come first.
        if matches!(all.first(), Some(Entry::Header(h)) if h.key == key) {
            let end = all[1..].iter().position(|e| matches!(e, Entry::Header(_)));
            let end = end.map_or(all.len(), |i| i + 1);
            all[1..end].sort_by_key(|e| match e {
                Entry::Session(i) => !self.assistant_waits(&self.snap.sessions[*i]),
                _ => true,
            });
        }
        if !self.offers_set_up() {
            return all;
        }
        let its = |e: &Entry| matches!(e, Entry::Header(h) if h.key == key);
        if !all.first().is_some_and(its) {
            let head = Head {
                collapsed: collapsed.contains(&key),
                title: Group::Assistants.title().into(),
                key,
                count: 0,
                inside: String::new(),
                removable: false,
            };
            all.insert(0, Entry::Header(head));
        }
        if matches!(&all[0], Entry::Header(h) if !h.collapsed) {
            let rest = all[1..].iter().position(|e| matches!(e, Entry::Header(_)));
            all.insert(rest.map_or(all.len(), |i| i + 1), Entry::SetUp);
        }
        all
    }

    /// Whether the assistant `s` waits for its owner, by what its row says. One that is paused waits for
    /// nothing but to go on, and with its machine offline only what of its list is open can be done.
    pub(super) fn assistant_waits(&self, s: &FleetSession) -> bool {
        let Some(h) = self.list_of(s).filter(|h| h.running != Running::Paused) else {
            return false;
        };
        match s.offline_since {
            Some(_) => h.waits() && !h.is_ready(),
            None => h.waits() || needs_owner(&s.info),
        }
    }

    /// Every list row the cursor can rest on (headers too), with the section it belongs to.
    /// (`entries` puts a header before every session, so each has a section.)
    fn items(&self) -> Vec<(RowId, GroupKey)> {
        let mut section = None;
        self.entries()
            .into_iter()
            .filter_map(|e| match e {
                Entry::Header(h) => {
                    section = Some(h.key.clone());
                    Some((RowId::Header(h.key.clone()), h.key))
                }
                Entry::Session(i) => Some((
                    RowId::session(&self.snap.sessions[i].info.session_id),
                    section.clone()?,
                )),
                Entry::SetUp => Some((RowId::SetUp, section.clone()?)),
            })
            .collect()
    }

    pub(super) fn session_ids(&self) -> Vec<String> {
        self.items()
            .into_iter()
            .filter_map(|(id, _)| match id {
                RowId::Session(id) => Some(id),
                RowId::Header(_) | RowId::SetUp => None,
            })
            .collect()
    }

    pub fn selected_session(&self) -> Option<&FleetSession> {
        let id = self.selected.as_ref()?.session_id()?;
        self.snap.sessions.iter().find(|s| s.info.session_id == id)
    }

    /// The question that the session under the cursor asks, or the first on its board, in the browser.
    fn in_browser(&mut self, now: Instant) -> Action {
        use super::ask_page::Of;
        let its = self.selected_session().and_then(|s| {
            let session = s.info.session_id.clone();
            let dialog = s.info.dialog_hook.clone().or(s.info.dialog.clone());
            let asks = s.info.board.as_ref().is_some_and(|b| b.waiting > 0);
            match dialog {
                Some(dialog) => Some(Of::Dialog {
                    session,
                    dialog,
                    of: None,
                }),
                None => asks.then_some(Of::Board { session, id: None }),
            }
        });
        match its {
            Some(of) => {
                self.set_status("opening it in your browser…", false, now);
                Action::Answer(of)
            }
            None => {
                self.set_status("it asks nothing that opens in the browser", false, now);
                Action::None
            }
        }
    }

    /// What was sent on a page in the browser and may not have arrived, for the end of the view.
    pub(super) fn pages_unsent(&self) -> Vec<String> {
        let going = self
            .pages
            .as_ref()
            .is_some_and(super::ask_page::Pages::going);
        let text =
            "An answer you gave in the browser may not have arrived: look at its question again.";
        going.then(|| text.to_owned()).into_iter().collect()
    }

    /// The group header under the cursor.
    pub fn selected_head(&self) -> Option<Head> {
        let key = self.selected.as_ref()?.group()?;
        self.entries().into_iter().find_map(|e| match e {
            Entry::Header(h) if h.key == *key => Some(h),
            _ => None,
        })
    }

    /// Lists came, of which the view may get only the newest: `gone` left a machine (machine, session
    /// id), so their links have their grace from now, as those of every machine listed until now.
    pub(super) fn sessions_passed(&self, gone: &[super::newest::Left], now: Instant) {
        let Some(links) = &self.links else {
            return;
        };
        for m in &self.snap.machines {
            links.left(&m.name, "", now);
        }
        for (machine, id) in gone {
            links.left(machine, id, now);
        }
    }

    pub fn set_snapshot(&mut self, snap: Snapshot) {
        // The cursor's job, from the snapshot it was picked in.
        self.selected_job = self
            .selected_session()
            .filter(|s| !s.info.job_id.is_empty())
            .map(|s| SelectedJob {
                session_id: s.info.session_id.clone(),
                machine: s.machine.clone(),
                profile: s.info.profile.clone(),
                job_id: s.info.job_id.clone(),
            });
        self.reply_ids(&snap);
        self.snap = snap;
        // Sessions of offline machines are listed with the rest, under Offline: their rows keep
        // `offline_since`, which every action checks.
        let offline = std::mem::take(&mut self.snap.offline_sessions);
        self.snap.sessions.extend(offline);
        self.news.mark(&mut self.snap.sessions);
        if let Some(links) = &self.links {
            links.keep(
                self.snap
                    .sessions
                    .iter()
                    .map(|s| (s.machine.as_str(), s.info.session_id.as_str())),
                self.snap.machines.iter().map(|m| m.name.as_str()),
                Instant::now(),
            );
        }
        self.keep_starting(Instant::now());
        self.flags_seen(Instant::now());
        // The names to go back to are those the fleet has now.
        for s in &self.snap.sessions {
            if let Some(had) = self.pending.renamed.get_mut(&s.info.session_id) {
                had.clone_from(&s.info.name);
            }
        }
        self.apply_pending(Instant::now());
        self.select_pending(Instant::now());
        self.fix_selection();
        self.reply_left(Instant::now());
        self.ask_saw_places();
        self.ask_sync();
        self.page_sync();
        self.start_follow();
    }

    /// The owner pressed a key at the list: the news that was up whole for long enough is seen.
    pub fn news_key(&mut self, now: Instant) {
        for up in self.reading.key(now) {
            match up.whole {
                true => self.news.see(&up.id, up.at, now),
                false => self.news.pass(&up.id, up.at),
            }
        }
        self.news.mark(&mut self.snap.sessions);
    }

    /// Keep unconfirmed changes on screen until a snapshot agrees or the grace runs out.
    fn apply_pending(&mut self, now: Instant) {
        fn info<'a>(all: &'a mut [FleetSession], id: &str) -> Option<&'a mut SessionInfo> {
            all.iter_mut()
                .find(|s| s.info.session_id == id)
                .map(|s| &mut s.info)
        }
        let all = &mut self.snap.sessions;
        let p = &mut self.pending;
        keep_pending(&mut p.pins, all, now, |i| &mut i.pinned);
        keep_pending(&mut p.automated, all, now, |i| &mut i.automated);
        p.untagged.retain(|id, _| p.automated.contains_key(id));
        keep_pending(&mut p.names, all, now, |i| &mut i.name);
        p.renamed.retain(|id, _| p.names.contains_key(id));
        keep_pending(&mut p.orders, all, now, |i| &mut i.order);
        keep_pending(&mut p.pin_orders, all, now, |i| &mut i.pin_order);
        p.stopped.retain(|id, at| match info(all, id) {
            Some(i) if i.status.is_some() && within(Some(*at), now, GRACE) => {
                i.status = None;
                true
            }
            _ => false,
        });
        p.removed
            .retain(|id, at| info(all, id).is_some() && within(Some(*at), now, REMOVE_GRACE));
    }

    /// Keep the cursor on its row; if the row is gone, take the one now at its old position
    /// (the previous one when it was last). With no cursor yet, start on the first session.
    pub(super) fn fix_selection(&mut self) {
        if self.mode == ViewMode::Machines {
            // No session rows: keep the cursor for coming back.
            return;
        }
        let items = self.items();
        if let Some((gone, moved_to, at)) = self.displaced.take() {
            let still_there = self.selected.as_ref() == Some(&moved_to);
            if still_there && at.elapsed() < DISPLACED_FOR {
                match items.iter().position(|(id, _)| *id == gone) {
                    Some(i) => {
                        self.set_cursor(&items, i);
                        return self.fix_selection();
                    }
                    None => self.displaced = Some((gone, moved_to, at)),
                }
            }
        }
        if self.cursor_pos(&items).is_none() {
            if let Some(i) = self.same_job(&items) {
                self.set_cursor(&items, i);
                return self.fix_selection();
            }
        }
        let found = self.cursor_pos(&items);
        let was_session = self.selected.as_ref().is_some_and(RowId::is_session);
        let before = self.selected.clone();
        let idx = match (found, self.selected.is_some()) {
            (Some(i), _) => Some(i),
            (None, true) if items.is_empty() => None,
            (None, true) => {
                // A gone session's place goes to the nearest session, not a group header.
                let at = self.sel_index.min(items.len() - 1);
                let is_session = |i: &usize| items[*i].0.is_session();
                let near = (at..items.len())
                    .find(is_session)
                    .or_else(|| (0..at).rev().find(is_session));
                Some(if was_session { near.unwrap_or(at) } else { at })
            }
            (None, false) => items
                .iter()
                .position(|(id, _)| id.is_session())
                .or_else(|| items.iter().position(|(id, _)| !id.is_header()))
                .or((!items.is_empty()).then_some(0)),
        };
        match idx {
            Some(i) => self.set_cursor(&items, i),
            None => self.selected = None,
        }
        if found.is_none() && was_session {
            if let (Some(gone), Some(now_on)) = (before, self.selected.clone()) {
                if gone != now_on {
                    self.displaced = Some((gone, now_on, Instant::now()));
                }
            }
        }
        self.peek &= self.ask_in() || self.selected_session().is_some();
        let renamed = self.renaming.as_ref().map(|(id, _)| id.as_str());
        if renamed != self.selected.as_ref().and_then(RowId::session_id) {
            self.renaming = None;
        }
    }

    /// Where the session the cursor's gone session became is in `items`: the same job on the
    /// same machine and profile, listed under another id.
    /// Only while the cursor is still on that session and its id is out of the fleet's list
    /// (not just filtered out), and never onto a session being removed.
    fn same_job(&self, items: &[(RowId, GroupKey)]) -> Option<usize> {
        let job = self.selected_job.as_ref()?;
        let gone = self.selected.as_ref()?.session_id()?;
        if gone != job.session_id || self.snap.sessions.iter().any(|s| s.info.session_id == gone) {
            return None;
        }
        let now = self.snap.sessions.iter().find(|s| {
            s.info.session_id != gone
                && !self.pending.removed.contains_key(&s.info.session_id)
                && s.machine == job.machine
                && s.info.profile == job.profile
                && s.info.job_id == job.job_id
        })?;
        items
            .iter()
            .position(|(id, _)| id.session_id() == Some(now.info.session_id.as_str()))
    }

    /// Where the cursor's row is in `items` (from [`Self::items`]).
    fn cursor_pos(&self, items: &[(RowId, GroupKey)]) -> Option<usize> {
        let sel = self.selected.as_ref()?;
        items.iter().position(|(id, _)| id == sel)
    }

    /// Put the cursor on row `i` of `items`.
    fn set_cursor(&mut self, items: &[(RowId, GroupKey)], i: usize) {
        self.selected = Some(items[i].0.clone());
        self.sel_index = i;
    }

    /// Put the cursor on a row by id (when it is listed).
    pub fn select(&mut self, id: &RowId) {
        let items = self.items();
        if let Some(i) = items.iter().position(|(x, _)| x == id) {
            self.set_cursor(&items, i);
        }
    }

    /// Put the cursor on `s`. Whether the list shows it.
    fn select_shown(&mut self, s: &FleetSession) -> bool {
        let id = RowId::Session(s.info.session_id.clone());
        self.select(&id);
        self.mode != ViewMode::Machines && self.selected.as_ref() == Some(&id)
    }

    pub fn set_status(&mut self, text: impl Into<String>, error: bool, now: Instant) {
        self.status = Some(Status {
            text: text.into(),
            error,
            good: false,
            at: now,
        });
    }

    /// That what they pressed is done.
    pub(super) fn set_done(&mut self, text: String, now: Instant) {
        self.status = Some(Status {
            text,
            error: false,
            good: true,
            at: now,
        });
    }

    pub fn status_now(&self, now: Instant) -> Option<&Status> {
        // It is only true as long as a second press would quit.
        let quits = self.input.is_empty() && within(self.quit_armed, now, CONFIRM_WINDOW);
        self.status
            .as_ref()
            .filter(|s| within(Some(s.at), now, STATUS_SHOWN))
            .filter(|s| quits || s.text != QUIT_AGAIN)
            .or(self.waiting_open.as_ref().map(|w| &w.status))
            .or_else(|| self.reply_back())
    }

    /// Sessions a first ctrl+x armed for removal.
    pub fn armed(&self, now: Instant) -> &[String] {
        match &self.armed {
            Some((ids, at)) if within(Some(*at), now, CONFIRM_WINDOW) => ids,
            _ => &[],
        }
    }

    pub fn esc_armed(&self, now: Instant) -> bool {
        within(self.esc_armed, now, CONFIRM_WINDOW)
    }

    /// Show each starting row until the session it stands for is listed (or never will be). The
    /// snapshot must hold no starting rows yet. A cursor on a row whose session is now listed
    /// moves to that session, and one asked to open opens.
    fn keep_starting(&mut self, now: Instant) {
        let mut found = Vec::new();
        let snap = &self.snap;
        self.taken_by_name
            .retain(|_, at| now.duration_since(*at) <= STARTING_MAX);
        // Exact matches first, so a guess by name never takes a session another start owns.
        let exact: Vec<Option<usize>> = self
            .starting
            .iter()
            .map(|st| snap.sessions.iter().position(|s| st.is(s)))
            .collect();
        let mut claimed: HashSet<usize> = exact.iter().flatten().copied().collect();
        let mut guessed = Vec::with_capacity(exact.len());
        for (st, hit) in self.starting.iter().zip(&exact) {
            let guess = hit.is_none().then(|| {
                (0..snap.sessions.len()).find(|i| {
                    let s = &snap.sessions[*i];
                    !claimed.contains(i)
                        && !self.taken_by_name.contains_key(&s.info.session_id)
                        && st.likely(s)
                })
            });
            let guess = guess.flatten();
            if let Some(i) = guess {
                claimed.insert(i);
                self.taken_by_name
                    .insert(snap.sessions[i].info.session_id.clone(), now);
            }
            guessed.push(guess);
        }
        let mut hits = exact.iter().zip(&guessed).map(|(e, g)| e.or(*g));
        self.starting.retain(|st| {
            if let Some(i) = hits.next().flatten() {
                found.push((
                    st.row.info.session_id.clone(),
                    st.open,
                    snap.sessions[i].clone(),
                ));
                return false;
            }
            // Until the answer comes, however long that takes (a repo is cloned first): it may be that
            // the start failed, and what was typed is only here.
            let answered = st.job.is_some() || st.session_id.is_some();
            !answered || now.duration_since(st.since) <= STARTING_MAX
        });
        for st in &self.starting {
            self.snap.sessions.push(st.row.clone());
        }
        for (placeholder, open, s) in found {
            self.reply_id(&placeholder, s.info.session_id.clone());
            let on_it = self.selected.as_ref().and_then(RowId::session_id) == Some(&placeholder);
            let awaited = Awaited {
                machine: s.machine.clone(),
                job: s.info.job_id.clone(),
                since: now,
                row: None,
            };
            if open && self.pending_attach.is_none() {
                self.pending_attach = Some(awaited.clone());
            }
            if on_it {
                self.pending_select = Some(awaited);
            }
        }
    }

    /// As when a list comes at `now`.
    #[cfg(test)]
    pub(super) fn keep_started(&mut self, now: Instant) {
        self.refresh_starting(now);
    }

    /// Take the starting rows out of the snapshot and put back those still waiting.
    fn refresh_starting(&mut self, now: Instant) {
        self.snap
            .sessions
            .retain(|s| !is_starting(&s.info.session_id));
        self.keep_starting(now);
        self.select_pending(now);
        self.fix_selection();
        self.reply_left(now);
    }

    /// The fleet could not start `client_ref`: its row goes, and what was typed comes back to
    /// the input (before anything typed since, its images renumbered after theirs).
    pub fn start_failed(&mut self, client_ref: &str, now: Instant) {
        if let Some(i) = self
            .starting
            .iter()
            .position(|s| s.client_ref == client_ref)
        {
            let (text, images) = std::mem::take(&mut self.starting[i].draft);
            self.restore_draft(text, images);
        }
        self.started(client_ref, None, now);
    }

    fn restore_draft(&mut self, text: String, images: Vec<(u32, PathBuf)>) {
        if text.trim().is_empty() {
            return;
        }
        if self.input.is_empty() {
            self.input_images = images;
            self.input.set(&text);
            return;
        }
        let (text, images) = super::images::after(text, images, &self.input_images);
        let typed = std::mem::take(&mut self.input.text);
        self.input.set(&format!("{text}\n{typed}"));
        self.input_images.extend(images);
    }

    /// The fleet answered the start `client_ref`: `new` is the session, none when it could not
    /// start.
    pub fn started(&mut self, client_ref: &str, new: Option<Started>, now: Instant) {
        let at = self
            .starting
            .iter()
            .position(|s| s.client_ref == client_ref);
        let Some(new) = new else {
            if let Some(i) = at {
                self.starting.remove(i);
            }
            self.refresh_starting(now);
            return;
        };
        let mut open = new.attach;
        if let Some(st) = at.map(|i| &mut self.starting[i]) {
            st.job = Some((new.machine.clone(), new.job_id.clone()));
            st.since = now;
            st.session_id = new.session_id.clone();
            st.real = new.row.clone();
            open |= st.open;
            // The open is handed to `pending_attach` below: a later snapshot listing the
            // session must not open it again.
            st.open = false;
        }
        // Listed already (its report beat the answer): the placeholder goes now, and the cursor
        // on it moves to the session. Otherwise that happens when a snapshot lists it.
        self.refresh_starting(now);
        if open {
            self.pending_attach = Some(Awaited {
                machine: new.machine,
                job: new.job_id,
                since: now,
                row: new.row,
            });
        }
    }

    /// Open this session as soon as it shows up in the snapshot.
    pub fn attach_when_listed(&mut self, machine: String, job_id: String, now: Instant) {
        self.pending_attach = Some(Awaited {
            machine,
            job: job_id,
            since: now,
            row: None,
        });
    }

    /// Select this new session as soon as it shows up in the snapshot.
    pub fn select_when_listed(&mut self, machine: String, job_id: String, now: Instant) {
        self.pending_select = Some(Awaited {
            machine,
            job: job_id,
            since: now,
            row: None,
        });
        self.select_pending(now);
        self.reply_left(now);
    }

    fn select_pending(&mut self, now: Instant) {
        let Some(want) = self.pending_select.clone() else {
            return;
        };
        let found = want.listed(&self.snap).map(|s| {
            (
                s.info.session_id.clone(),
                super::model::section_key(s, self.mode),
            )
        });
        if let Some((id, group)) = found {
            self.pending_select = None;
            self.collapsed.remove(&group);
            self.selected = Some(RowId::Session(id));
            self.fix_selection();
        } else if want.expired(now) {
            self.pending_select = None;
        }
    }

    /// Open `s`, whose machine is offline, once a snapshot lists it live again (Esc stops
    /// waiting).
    pub fn wait_to_open(&mut self, s: &FleetSession, now: Instant) {
        let status = Status {
            text: format!(
                "{}: {} opens once it is back · esc stops waiting",
                self.offline_words(&s.machine),
                s.info.name
            ),
            error: false,
            good: false,
            at: now,
        };
        self.status = Some(status.clone());
        self.waiting_open = Some(WaitOpen {
            id: s.info.session_id.clone(),
            machine: s.machine.clone(),
            name: s.info.name.clone(),
            since: now,
            status,
            moving: false,
            seen: now,
        });
    }

    /// Wait for `s` instead of opening it when the snapshot shows it moving: it opens on its
    /// new machine once it runs there. Whether it waits.
    pub fn wait_if_moving(&mut self, s: &FleetSession, now: Instant) -> bool {
        let id = &s.info.session_id;
        let row = self
            .snap
            .sessions
            .iter()
            .find(|x| x.info.session_id == *id)
            .unwrap_or(s);
        if !row.info.moving.as_ref().is_some_and(move_under_way) {
            return false;
        }
        let row = row.clone();
        self.wait_for_move(&row, now);
        true
    }

    /// Open `s`, which is moving, on its new machine once the move lands there (Esc stops
    /// waiting); where it is if the move ends without moving it.
    pub fn wait_for_move(&mut self, s: &FleetSession, now: Instant) {
        // The wait's own status shows (and follows the move) instead of an older one.
        self.status = None;
        self.left = None;
        self.waiting_open = Some(WaitOpen {
            id: s.info.session_id.clone(),
            machine: s.machine.clone(),
            name: s.info.name.clone(),
            since: now,
            status: Status {
                text: move_wait_text(s),
                error: false,
                good: false,
                at: now,
            },
            moving: true,
            seen: now,
        });
    }

    /// An attach of `s` ended: if the session is moving (the move closed it), wait to open it
    /// on its new machine; a move first seen within [`LEFT_INTO_MOVE`] counts too.
    pub fn attach_ended(&mut self, s: &FleetSession, now: Instant) {
        self.left = Some((s.info.session_id.clone(), now));
        self.left_into_move(now);
    }

    /// The session a link names `id`, by the fleet's own rule ([`named`]); not one just removed
    /// here.
    fn linkable(&self, id: &str) -> Option<&FleetSession> {
        named(&self.snap.sessions, &[], id)
            .filter(|s| !self.pending.removed.contains_key(&s.info.session_id))
    }

    /// The ids a link names `s` by.
    pub fn link_ids(&self, s: &FleetSession) -> Vec<String> {
        let id = &s.info.session_id;
        let mut ids = s.info.other_ids.clone();
        ids.retain(|o| {
            self.linkable(o)
                .is_some_and(|other| other.info.session_id == *id)
        });
        ids.push(id.clone());
        ids
    }

    /// `s`, opened over `trail`, was left by `end`: a clicked link opens its session next, and
    /// leaving goes back to where the link was clicked. One that ended by itself goes to the
    /// list, which says why.
    pub fn follow(&mut self, s: &FleetSession, end: &End, mut trail: Vec<String>) {
        self.linked = match end {
            End::Open(id) => {
                trail.push(s.info.session_id.clone());
                let id = id.clone();
                let clicked = true;
                Some(Linked { id, trail, clicked })
            }
            End::Returned | End::Detached => trail.pop().map(|id| Linked {
                id,
                trail,
                clicked: false,
            }),
            End::Exited(_) | End::Ended(_) => None,
        };
        if *end == End::Returned {
            self.left_led_here(Instant::now());
        }
    }

    /// Whether [`App::open_linked`] has a session to open: until then what is typed is dropped,
    /// as it was meant for the session just left.
    pub fn has_linked(&self) -> bool {
        self.linked.is_some()
    }

    /// Open the session [`App::follow`] set, if there is one: only one listed here, in the
    /// profiles shown.
    pub fn open_linked(&mut self, now: Instant) -> Action {
        let Some(Linked {
            id,
            mut trail,
            clicked,
        }) = self.linked.take()
        else {
            return Action::None;
        };
        let why = match self.linkable(&id) {
            Some(s) if !self.profile.matches(&s.info) => {
                "that session is in a profile not shown here (opt+p changes it)"
            }
            Some(s) => {
                let s = s.clone();
                // Clicked in this same session (it was not known by that id then): nothing to
                // go back to.
                let last = trail.last().and_then(|t| self.linkable(t));
                if last.is_some_and(|t| t.info.session_id == s.info.session_id) {
                    trail.pop();
                }
                let over = trail.len().saturating_sub(TRAIL_MAX);
                trail.drain(..over);
                self.waiting_open = None;
                self.left = None;
                // One that has to be waited for is waited for in the list, and leads back there.
                let waits =
                    s.offline_since.is_some() || s.info.moving.as_ref().is_some_and(move_under_way);
                self.trail = if waits { Vec::new() } else { trail };
                // At a prompt that can be answered from here, the box is what it is opened for.
                if clicked && self.answerable(&s) && self.select_shown(&s) {
                    self.trail.clear();
                    self.peek = true;
                    self.ask_leave();
                    self.ask_sync();
                    return Action::None;
                }
                return Action::Attach(s);
            }
            None => "that session is not in the list: it is gone, or not in this fleet",
        };
        self.set_status(why, true, now);
        Action::None
    }

    fn left_into_move(&mut self, now: Instant) {
        let Some((id, at)) = self.left.clone() else {
            return;
        };
        if self.waiting_open.is_some() || now.saturating_duration_since(at) > LEFT_INTO_MOVE {
            self.left = None;
            return;
        }
        let row = self.snap.sessions.iter().find(|s| s.info.session_id == id);
        if let Some(row) = row.filter(|s| s.info.moving.as_ref().is_some_and(move_under_way)) {
            let row = row.clone();
            self.wait_for_move(&row, now);
        }
    }

    /// Where the move of `s` (waited for) is: the session to open now, if it is time.
    fn follow_move(&mut self, s: FleetSession, now: Instant) -> Option<FleetSession> {
        let live = s.offline_since.is_none();
        let open = |app: &mut Self, s: FleetSession| {
            app.waiting_open = None;
            Some(s)
        };
        let Some(m) = s.info.moving.clone() else {
            // Over, and its note gone: open it wherever it is now.
            if live {
                return open(self, s);
            }
            self.wait_to_open(&s, now);
            return None;
        };
        if move_under_way(&m) {
            self.set_wait_text(move_wait_text(&s));
            return None;
        }
        if move_landed(m.step) {
            if live && s.machine == m.to {
                return open(self, s);
            }
            self.set_wait_text(format!(
                "{} moved to {}: opens once {} is back · esc stops waiting",
                s.info.name, m.to, m.to
            ));
            return None;
        }
        // Aborted or failed: it stays where it was.
        let running = !matches!(s.info.state, SessionState::Stopped | SessionState::Failed);
        if live && running {
            return open(self, s);
        }
        self.waiting_open = None;
        let why = m
            .error
            .or(m.detail)
            .unwrap_or_else(|| "it is not running".to_owned());
        self.set_status(
            format!("the move of {} {}: {why}", s.info.name, step_words(m.step)),
            true,
            now,
        );
        None
    }

    fn set_wait_text(&mut self, text: String) {
        if let Some(w) = &mut self.waiting_open {
            w.status.text = text;
        }
    }

    /// Stop waiting for an offline session when `action` opens something else.
    fn opened_other(&mut self, action: &Action) {
        let other = match action {
            Action::Attach(s) => s.offline_since.is_none(),
            Action::Dispatch { .. } => true,
            _ => false,
        };
        if other {
            self.waiting_open = None;
        }
    }

    pub fn take_pending_attach(&mut self, now: Instant) -> Option<FleetSession> {
        if let Some(w) = self
            .waiting_open
            .take_if(|w| !w.moving && now.saturating_duration_since(w.since) >= WAIT_OPEN_FOR)
        {
            self.set_status(
                format!(
                    "{}: gave up opening {}",
                    self.offline_words(&w.machine),
                    w.name
                ),
                true,
                now,
            );
        }
        self.left_into_move(now);
        if let Some((id, moving, seen)) = self
            .waiting_open
            .as_ref()
            .map(|w| (w.id.clone(), w.moving, w.seen))
        {
            let row = self
                .snap
                .sessions
                .iter()
                .find(|s| s.info.session_id == id)
                .cloned();
            if let (Some(_), Some(w)) = (&row, &mut self.waiting_open) {
                w.seen = now;
            }
            match row {
                Some(s) if moving => {
                    if let Some(s) = self.follow_move(s, now) {
                        return Some(s);
                    }
                }
                // A moving session may drop out of the list for a moment on its way.
                None if moving && now.saturating_duration_since(seen) < MOVE_UNLISTED_FOR => {}
                Some(s) if s.offline_since.is_none() => {
                    self.waiting_open = None;
                    return Some(s.clone());
                }
                Some(_) => {}
                None => {
                    self.waiting_open = None;
                    self.set_status("that session is gone from its machine", true, now);
                }
            }
        }
        let want = self.pending_attach.as_ref()?;
        let found = want.listed(&self.snap).cloned();
        if found.is_none() && want.expired(now) {
            self.pending_attach = None;
            self.set_status(
                "the new session is not listed yet: open it from the list once it shows",
                true,
                now,
            );
        } else if found.is_some() {
            self.pending_attach = None;
        }
        found
    }

    fn step(&mut self, delta: isize) {
        let items = self.items();
        if items.is_empty() {
            return;
        }
        let cur = self.cursor_pos(&items).unwrap_or(0);
        let mut next = (cur as isize)
            .saturating_add(delta)
            .clamp(0, items.len() as isize - 1) as usize;
        // With the peek open, moving goes session to session over the group headers, as in
        // Claude Code; at either end it stays put.
        if self.peek && !items[next].0.is_session() {
            let sessions = |i: &usize| items[*i].0.is_session();
            let found = if delta > 0 {
                (next..items.len()).find(sessions)
            } else {
                (0..=next).rev().find(sessions)
            };
            next = found.unwrap_or(cur);
        }
        self.set_cursor(&items, next);
        self.peek &= self.selected_session().is_some();
    }

    fn jump(&mut self, to_end: bool) {
        self.step(if to_end {
            isize::MAX / 2
        } else {
            isize::MIN / 2
        });
    }

    /// The previous (`forward` false) or next group header; stays put at the ends. From a
    /// session, back goes to its own group's header first.
    fn jump_group(&mut self, forward: bool) {
        let items = self.items();
        let Some(cur) = self.cursor_pos(&items) else {
            return;
        };
        let is_head = |i: &usize| items[*i].0.is_header();
        let target = if forward {
            (cur + 1..items.len()).find(is_head)
        } else {
            (0..cur).rev().find(is_head)
        };
        if let Some(i) = target {
            self.set_cursor(&items, i);
            self.peek = false;
        }
    }

    /// Put pasted `text` where the user is typing. A pasted (or dropped) image file becomes an
    /// image, as in Claude Code; other text goes in as typed, lines and all, and never sends.
    pub fn paste(&mut self, text: &str, now: Instant) -> Action {
        // Most terminals paste a line's end as Enter sends it.
        let text = &text.replace("\r\n", "\n").replace('\r', "\n");
        self.left_waiting_goes(now);
        if self.on_start() {
            self.start_paste(text);
            return Action::None;
        }
        if self.on_page() {
            self.page_paste(text, now);
            return Action::None;
        }
        self.reply_left(now);
        if self.reply_of_rest(now).is_some() {
            match image_file(text) {
                Some(path) => self.add_image(path, now),
                None => self.reply_rest_paste(text, now),
            }
            return Action::None;
        }
        if self.renaming.is_none() && self.ask_paste(text, now) {
            return Action::None;
        }
        if self.renaming.is_none() && !self.finding {
            if let Some(path) = image_file(text) {
                self.add_image(path, now);
                return Action::None;
            }
        }
        let single_line = self.renaming.is_some() || self.finding;
        let empty = self.reply.is_empty();
        self.editing().paste(text, single_line);
        self.reply_begins(empty);
        Action::None
    }

    /// Add the image at `path` to the prompt or reply being typed as `[Image #n]`.
    pub fn add_image(&mut self, path: PathBuf, now: Instant) {
        if self.on_page() {
            return self.page_image(path, now);
        }
        if let Some((input, images)) = self.reply_of_rest(now) {
            return put_image(input, images, path);
        }
        if self.renaming.is_some() || self.finding {
            self.set_status("an image can only go in a prompt or a reply", true, now);
            return;
        }
        if self.ask_in() {
            self.set_status("only words can go with a Deny", true, now);
            return;
        }
        let (input, images) = if self.peek {
            (&mut self.reply, &mut self.reply_images)
        } else {
            (&mut self.input, &mut self.input_images)
        };
        put_image(input, images, path);
    }

    fn editing(&mut self) -> &mut Input {
        if self.renaming.is_none() && matches!(self.ask_words(), Some(Some(_))) {
            return self.ask_words().flatten().expect("just there");
        }
        if let Some((_, name)) = &mut self.renaming {
            name
        } else if self.peek {
            &mut self.reply
        } else if self.finding {
            &mut self.filter_text
        } else {
            &mut self.input
        }
    }

    fn open_nth(&mut self, n: usize, now: Instant) -> Action {
        match self.session_ids().get(n).cloned() {
            Some(id) => {
                self.select(&RowId::Session(id));
                self.attach_selected(now)
            }
            None => Action::None,
        }
    }

    /// The session under the cursor, to change it; none, and why, while it is still being started: no
    /// machine has it yet.
    fn session_to_change(&mut self, now: Instant) -> Option<FleetSession> {
        let s = self.selected_session()?.clone();
        if is_starting(&s.info.session_id) {
            let why = format!("{} is still starting: try again in a moment", s.info.name);
            self.set_status(why, false, now);
            return None;
        }
        Some(s)
    }

    fn toggle_pin(&mut self, now: Instant) -> Action {
        let Some(s) = self.session_to_change(now) else {
            return Action::None;
        };
        let want = !s.info.pinned;
        // One that is offline is refused, so nothing changes.
        if s.offline_since.is_none() {
            let id = s.info.session_id.clone();
            self.pending.pins.insert(id, (want, now));
        }
        self.apply_pending(now);
        self.fix_selection();
        self.reply_left(now);
        Action::Pin(s, want)
    }

    /// Alt+A: tag the selected session automated, or untag it.
    fn toggle_automated(&mut self, now: Instant) -> Action {
        let Some(s) = self.session_to_change(now) else {
            return Action::None;
        };
        if !self.can_automate() {
            let why = "the fleet server can't mark sessions automated: update pooltime there";
            self.set_status(why, true, now);
            return Action::None;
        }
        let (id, had) = (s.info.session_id.clone(), s.info.automated.clone());
        // A paused assistant's that waits for the owner is listed as theirs, tagged all the same.
        let want = had.is_none() && !s.info.handed_over;
        if s.info.handed_over {
            let text = format!(
                "{} stays yours, also once its assistant goes on",
                s.info.name
            );
            self.set_status(text, false, now);
        }
        if s.offline_since.is_none() {
            let tag = want.then(Automated::default);
            self.pending.untagged.insert(id.clone(), had);
            self.pending.automated.insert(id, (tag, now));
        }
        self.apply_pending(now);
        self.fix_selection();
        self.reply_left(now);
        Action::Automated(s, want)
    }

    /// A change to the session's place is being sent only now (reorders wait for the keys to
    /// stop): show it until the fleet reports it, for a full grace from here.
    pub fn hold_place(&mut self, session_id: &str, now: Instant) {
        let p = &mut self.pending;
        if let Some((_, at)) = p.orders.get_mut(session_id) {
            *at = now;
        }
        // A pin move shifts its neighbours, shown pending too.
        if p.pin_orders.contains_key(session_id) {
            for (_, at) in p.pin_orders.values_mut() {
                *at = now;
            }
        }
    }

    /// The fleet refused a change: show the session as it is again.
    pub fn change_failed(&mut self, session_id: &str) {
        let p = &mut self.pending;
        let pin = p.pins.remove(session_id);
        p.automated.remove(session_id);
        let tag = p.untagged.remove(session_id);
        p.names.remove(session_id);
        let name = p.renamed.remove(session_id);
        p.orders.remove(session_id);
        p.pin_orders.remove(session_id);
        p.stopped.remove(session_id);
        p.removed.remove(session_id);
        if let Some((want, _)) = pin {
            if let Some(s) = self
                .snap
                .sessions
                .iter_mut()
                .find(|s| s.info.session_id == session_id)
            {
                s.info.pinned = !want;
            }
        }
        if let Some(name) = name {
            let all = self.snap.sessions.iter_mut();
            for s in all.filter(|s| s.info.session_id == session_id) {
                s.info.name.clone_from(&name);
            }
        }
        if let Some(had) = tag {
            let all = self.snap.sessions.iter_mut();
            for s in all.filter(|s| s.info.session_id == session_id) {
                s.info.automated = had.clone();
            }
        }
        self.flag_refused(session_id);
        self.fix_selection();
        self.reply_left(Instant::now());
    }

    /// The fleet refused a change of these sessions, and why.
    pub(super) fn change_refused<'a>(
        &mut self,
        ids: impl IntoIterator<Item = &'a String>,
        why: String,
        now: Instant,
    ) {
        let before = self.reply_rest_on();
        ids.into_iter().for_each(|id| self.change_failed(id));
        // That may have moved the cursor off a reply being typed.
        let text = match self.reply_rest_on() && !before {
            true => format!("{why} · the reply you began is kept with its session"),
            false => why,
        };
        self.set_status(text, true, now);
    }

    fn toggle_collapse(&mut self) -> Action {
        if let Some(h) = self.selected_head() {
            if !self.collapsed.remove(&h.key) {
                self.collapsed.insert(h.key);
            }
            self.fix_selection();
        }
        Action::None
    }

    /// The mouse: hovering marks a row, the wheel moves the cursor, a click on a row opens it (or
    /// folds its group).
    pub fn handle_mouse(&mut self, kind: MouseEventKind, at: Pointer, now: Instant) -> Action {
        if self.on_start() {
            let at = match at {
                Pointer::Start(i) => Some(i),
                _ => None,
            };
            self.start_mouse(kind, at);
            return Action::None;
        }
        if self.on_page() {
            let at = match at {
                Pointer::PageLink(_, url) if kind == MouseEventKind::Down(MouseButton::Left) => {
                    return Action::OpenUrl(url);
                }
                Pointer::Page(spot) => Some(spot),
                Pointer::PageLink(spot, _) => spot,
                _ => None,
            };
            return self.page_mouse(kind, at, now);
        }
        if kind != MouseEventKind::Moved {
            self.reply_rest_over();
        }
        let action = self.mouse(kind, at, now);
        self.ask_sync();
        self.opened_other(&action);
        action
    }

    fn mouse(&mut self, kind: MouseEventKind, at: Pointer, now: Instant) -> Action {
        match kind {
            MouseEventKind::Moved => {
                self.hover = match at {
                    Pointer::Row(id) => Some(id),
                    _ => None,
                };
                Action::None
            }
            // The cursor stays on the session whose name is being typed.
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp if self.renaming.is_some() => {
                Action::None
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let delta = if kind == MouseEventKind::ScrollDown {
                    1
                } else {
                    -1
                };
                if self.ask_wheel(delta) {
                    return Action::None;
                }
                if self.mode == ViewMode::Machines {
                    self.scroll_machines(delta);
                } else {
                    self.step(delta);
                }
                Action::None
            }
            MouseEventKind::Down(MouseButton::Left) => match at {
                Pointer::Link(url) => Action::OpenUrl(url),
                Pointer::Ask(choice) => self.ask_choose(choice, now),
                // One click acts: the row under the pointer is already shaded, so a click that
                // only selected felt lost (the owner had to double-click).
                Pointer::Row(id) if self.renaming.is_none() => {
                    if self.selected.as_ref() != Some(&id) {
                        self.select(&id);
                        self.peek &= self.selected_session().is_some();
                    }
                    if self.selected_head().is_some() {
                        self.toggle_collapse()
                    } else {
                        self.attach_selected(now)
                    }
                }
                _ => Action::None,
            },
            _ => Action::None,
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent, now: Instant) -> Action {
        if self.swallow.is_none() && self.left_before(&key, now) {
            return Action::None;
        }
        if self.on_page() || self.on_start() {
            let quit =
                key.code == KeyCode::Char('z') && key.modifiers.contains(KeyModifiers::CONTROL);
            return match self.swallowing(&key, now) {
                true => Action::None,
                false if quit => Action::Quit,
                false if self.on_start() => self.start_key(key, now),
                false => self.page_key(key, now),
            };
        }
        self.reply_left(now);
        self.ask_before(key, now);
        let empty = self.reply.is_empty();
        let action = self.key(key, now);
        if key.code == KeyCode::Right {
            self.arrow_opened_page(now);
        }
        self.reply_begins(empty);
        self.reply_done();
        self.ask_after(key);
        self.ask_sync();
        self.opened_other(&action);
        action
    }

    fn key(&mut self, key: KeyEvent, now: Instant) -> Action {
        if self.swallowing(&key, now) || self.reply_rest(key, now) {
            return Action::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            // An open picker closes first; what is typed stays.
            KeyCode::Char('c') if ctrl && self.place_pick.is_some() => {
                self.close_place_pick();
                return Action::None;
            }
            KeyCode::Char('c') if ctrl && self.move_pick.is_some() => {
                self.move_pick = None;
                return Action::None;
            }
            KeyCode::Char('c') if ctrl && self.clear_typed() => return Action::None,
            KeyCode::Char('c') if ctrl => return self.interrupt(now),
            // Claude Code's agent view closes on ctrl+z too, rather than suspending.
            KeyCode::Char('z') if ctrl => return Action::Quit,
            _ => {}
        }
        self.cleared = false;
        let second_esc = key.code == KeyCode::Esc && self.esc_armed(now);
        self.esc_armed = None;
        if key.code != KeyCode::Char('x') || !ctrl {
            self.armed = None;
        }
        if self.renaming.is_some() {
            return self.rename_key(key, now);
        }
        if self.move_pick.is_some() {
            return self.move_pick_key(key, now);
        }
        if self.place_pick.is_some() {
            self.place_pick_key(key, now);
            return Action::None;
        }
        let peeking = self.peek;
        let action = self.key_in_view(key, now, second_esc);
        if self.peek != peeking {
            // The prompt and the reply each start with their own completions.
            self.sugg_dismissed = None;
            self.sugg_index = 0;
        }
        action
    }

    fn key_in_view(&mut self, key: KeyEvent, now: Instant, second_esc: bool) -> Action {
        if self.ask_in() {
            return match self.ask_key(key, now) {
                Some(a) => a,
                None => self.list_key(key, now, second_esc),
            };
        }
        if self.peek {
            if let Some(a) = self.suggestion_key(key) {
                return a;
            }
            if let Some(a) = self.peek_key(key, now) {
                return a;
            }
        }
        self.list_key(key, now, second_esc)
    }

    fn rename_key(&mut self, key: KeyEvent, now: Instant) -> Action {
        match key.code {
            KeyCode::Esc => {
                self.renaming = None;
                Action::None
            }
            KeyCode::Enter => {
                let Some((id, name)) = self.renaming.take() else {
                    return Action::None;
                };
                let name = name.text.trim().to_owned();
                let Some(s) = self
                    .selected_session()
                    .filter(|s| s.info.session_id == id)
                    .cloned()
                else {
                    return Action::None;
                };
                if name.is_empty() || name == s.info.name || name == self.rename_from.trim() {
                    return Action::None;
                }
                if s.offline_since.is_none() {
                    // Of two quick ones, the name before the first.
                    let had = self.pending.renamed.entry(id.clone());
                    had.or_insert_with(|| s.info.name.clone());
                    self.pending.names.insert(id, (name.clone(), now));
                    self.apply_pending(now);
                }
                Action::Rename(s, name)
            }
            _ => self.edit_key(key).unwrap_or(Action::None),
        }
    }

    /// Keys while the peek box is open; `None` hands the key to the list.
    fn peek_key(&mut self, key: KeyEvent, now: Instant) -> Option<Action> {
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if let Some(a) = self.newline_or_paste(key) {
            return Some(a);
        }
        Some(match key.code {
            KeyCode::Esc => {
                self.peek = false;
                self.reply.clear();
                Action::None
            }
            KeyCode::Char(' ') if self.reply.is_empty() => {
                self.peek = false;
                Action::None
            }
            KeyCode::Enter | KeyCode::Right if self.reply.text.trim().is_empty() => {
                self.attach_selected(now)
            }
            KeyCode::Enter => {
                let s = self.selected_session()?.clone();
                // Words could count as the answer. Its box takes the reply's place, where it has one.
                if super::allow::at_a_prompt(&s.info) && !super::allow::at_a_plan(&s.info) {
                    self.replies.up = None;
                    let name = &s.info.name;
                    let why = format!(
                        "not sent: {name} waits at a permission prompt · your reply is kept"
                    );
                    self.set_status(why, true, now);
                    return Some(Action::None);
                }
                if is_starting(&s.info.session_id) {
                    let name = &s.info.name;
                    let why = format!("not sent: {name} is still starting · your reply is kept");
                    self.set_status(why, true, now);
                    return Some(Action::None);
                }
                let plan = match self.reply_plan(&s) {
                    Ok(plan) => plan,
                    Err(why) => {
                        self.set_status(why, true, now);
                        return Some(Action::None);
                    }
                };
                let text = self.reply.text.trim().to_owned();
                let images = referenced(&text, std::mem::take(&mut self.reply_images));
                // The box stays on the session, as in Claude Code, to follow what it does next.
                self.reply.clear();
                Action::Reply(s, text, images, plan)
            }
            KeyCode::Up | KeyCode::Down if self.arrow_in_text(key) => Action::None,
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown => return None,
            KeyCode::Char('x' | 't') if ctrl => return None,
            KeyCode::Char('d') if alt => return None,
            KeyCode::Char(c) if !ctrl && !alt => {
                self.reply.insert(c);
                Action::None
            }
            _ => return self.edit_key(key),
        })
    }

    /// Keys that add a line to what is being typed ([`is_newline`], or Enter after a `\\`), and
    /// ctrl+v for an image; `None` for any other key.
    pub(super) fn newline_or_paste(&mut self, key: KeyEvent) -> Option<Action> {
        let input = self.editing();
        if is_newline(key) {
            input.insert('\n');
            return Some(Action::None);
        }
        if key.code == KeyCode::Enter && input.continue_line() {
            return Some(Action::None);
        }
        let paste = key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('v');
        paste.then_some(Action::PasteImage)
    }

    /// A plain ↑/↓ moves the cursor between the rows of a prompt or reply that spans several
    /// (lines or wrapped rows), as in Claude Code; on its first row ↑, and on its last row ↓,
    /// go to the list instead (where Claude Code goes to its history). Whether it moved.
    pub(super) fn arrow_in_text(&mut self, key: KeyEvent) -> bool {
        if !key.modifiers.is_empty() || self.finding || self.renaming.is_some() {
            return false;
        }
        let (input, room) = if self.peek {
            (
                &mut self.reply,
                super::ui::input_room(super::ui::peek_inner(self.width)),
            )
        } else {
            (&mut self.input, super::ui::input_room(self.width))
        };
        match key.code {
            KeyCode::Up => input.up(room),
            KeyCode::Down => input.down(room),
            _ => false,
        }
    }

    /// Readline-style editing of the active field; `None` when `key` is not an edit.
    pub(super) fn edit_key(&mut self, key: KeyEvent) -> Option<Action> {
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match (key.code, edit_op(key)) {
            (_, Some(op)) => op(self.editing()),
            (KeyCode::Char(c), None) if plain => self.editing().insert(c),
            _ => return None,
        }
        Some(self.edited())
    }

    /// After an edit: the find box re-filters the list.
    fn edited(&mut self) -> Action {
        if self.finding && self.renaming.is_none() && !self.peek {
            self.fix_selection();
        }
        Action::None
    }

    /// Completions for the word being typed: in the prompt `@repo`, `@machine`, and a leading
    /// `/command` for where the session will run; in the peek box's reply, as in that session's
    /// own prompt, `@file` of its folder and a leading `/command` of its machine and repo.
    pub fn suggestions(&self) -> Vec<Suggestion> {
        if self.finding || self.renaming.is_some() {
            return Vec::new();
        }
        if self.replying().is_some() {
            return self.reply_suggestions();
        }
        let input = &self.input;
        let (start, word) = word_at(&input.text, input.cursor);
        if self.sugg_dismissed.as_deref() == Some(word.as_str()) {
            return Vec::new();
        }
        if let Some(prefix) = word.strip_prefix('@') {
            return mention_suggestions(&self.snap, prefix);
        }
        match word.strip_prefix('/') {
            // The prompt's first word: at the start, or after only `@machine`/`@repo` targets
            // (`@app /resume`), which are taken out of the prompt when the session starts.
            Some(prefix) if self.only_targets_before(start) => self.prompt_commands(prefix),
            _ => Vec::new(),
        }
    }

    /// The commands a new session has where it will run, those matching `prefix`.
    fn prompt_commands(&self, prefix: &str) -> Vec<Suggestion> {
        let repo = self.target().map(|(r, _)| r);
        let machine = self.placement();
        command_suggestions(
            &self.snap,
            machine.as_deref(),
            repo.as_deref(),
            self.profile.id(),
            prefix,
        )
    }

    /// What is typed to a session in the peek box, and that session.
    fn replying(&self) -> Option<(&Input, &FleetSession)> {
        let s = self.selected_session().filter(|_| self.peek)?;
        Some((&self.reply, s))
    }

    /// The reply's completions ([`Self::suggestions`]).
    fn reply_suggestions(&self) -> Vec<Suggestion> {
        let Some((reply, s)) = self.replying() else {
            return Vec::new();
        };
        let (start, word) = word_at(&reply.text, reply.cursor);
        if self.sugg_dismissed.as_deref() == Some(word.as_str()) {
            return Vec::new();
        }
        if word.starts_with('@') {
            return match self.reply_file_query() {
                Some((id, query)) => self.file_list(&id, &query),
                None => Vec::new(),
            };
        }
        match word.strip_prefix('/') {
            // Claude Code runs a command only as the message's first word.
            Some(prefix) if reply.text.chars().take(start).all(char::is_whitespace) => {
                let repo = session_repo(&self.snap, s);
                command_suggestions(
                    &self.snap,
                    Some(&s.machine),
                    repo.as_deref(),
                    s.info.profile.as_deref(),
                    prefix,
                )
            }
            _ => Vec::new(),
        }
    }

    /// The session the reply goes to and the `@` word being typed in it (without the `@` or an
    /// opening quote), when that session's machine lists files.
    fn reply_file_query(&self) -> Option<(String, String)> {
        if self.finding || self.renaming.is_some() {
            return None;
        }
        let (reply, s) = self.replying()?;
        if is_starting(&s.info.session_id) {
            return None;
        }
        let (_, word) = word_at(&reply.text, reply.cursor);
        if self.sugg_dismissed.as_deref() == Some(word.as_str()) {
            return None;
        }
        let query = word.strip_prefix('@')?.trim_start_matches('"');
        let lists = self.snap.machines.iter().any(|m| {
            m.name == s.machine && m.capabilities.iter().any(|c| c == capability::LIST_FILES)
        });
        lists.then(|| (s.info.session_id.clone(), query.to_owned()))
    }

    /// The files answered for `query` in session `id`; until that answer is in, those of the
    /// longest query it extends that has one, narrowed to `query`. Answers to other queries
    /// never show.
    fn file_list(&self, id: &str, query: &str) -> Vec<Suggestion> {
        let answers = &self.files.answers;
        let files = answers.get(&(id.to_owned(), query.to_owned())).or_else(|| {
            answers
                .iter()
                .filter(|((sid, q), _)| sid == id && query.starts_with(q.as_str()))
                .max_by_key(|((_, q), _)| q.len())
                .map(|(_, files)| files)
        });
        let mut list = files
            .map(|f| file_suggestions(f, query))
            .unwrap_or_default();
        list.truncate(FILES_SHOWN);
        list
    }

    /// A file lookup for the reply's `@` word to send now, as (session id, query): once the word
    /// has stayed the same for [`FILES_WAIT`], and only once per session and query. The event
    /// loop asks each turn and hands the answer to [`Self::files_answered`].
    pub fn files_wanted(&mut self, now: Instant) -> Option<(String, String)> {
        let Some(want) = self.reply_file_query() else {
            self.files.typed = None;
            return None;
        };
        if self.files.asked.contains(&want) {
            return None;
        }
        match &self.files.typed {
            Some((typed, at)) if *typed == want => {
                if now.duration_since(*at) < FILES_WAIT {
                    return None;
                }
            }
            _ => {
                self.files.typed = Some((want, now));
                return None;
            }
        }
        self.files.typed = None;
        self.files.asked.insert(want.clone());
        Some(want)
    }

    /// The files session `session_id`'s machine listed for `query` (none when it could not).
    pub fn files_answered(&mut self, session_id: String, query: String, files: Vec<String>) {
        if self.files.answers.len() >= FILES_KEPT {
            self.files.answers.clear();
            self.files.asked.clear();
        }
        let key = (session_id, query);
        self.files.asked.insert(key.clone());
        self.files.answers.insert(key, files);
    }

    /// Whether the text before character `start` of the input is empty or only `@machine`/`@repo`
    /// targets, so a word at `start` is the first word of the prompt the session gets.
    fn only_targets_before(&self, start: usize) -> bool {
        let before: String = self.input.text.chars().take(start).collect();
        let req = NewSession::parse(&before, &Targets::of(&self.snap));
        req.prompt.is_empty()
    }

    /// Keys while completions are shown: ↑/↓ pick, Tab/Enter take, Esc dismisses.
    fn suggestion_key(&mut self, key: KeyEvent) -> Option<Action> {
        let list = self.suggestions();
        if list.is_empty()
            || key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        let n = list.len();
        let input = if self.peek {
            &mut self.reply
        } else {
            &mut self.input
        };
        match key.code {
            KeyCode::Up => self.sugg_index = (self.sugg_index + n - 1) % n,
            KeyCode::Down => self.sugg_index = (self.sugg_index + 1) % n,
            KeyCode::Tab | KeyCode::Enter => {
                let pick = &list[self.sugg_index.min(n - 1)];
                let (start, word) = word_at(&input.text, input.cursor);
                if key.code == KeyCode::Enter && word == pick.text {
                    return None;
                }
                let chars: Vec<char> = input.text.chars().collect();
                let before: String = chars[..start].iter().collect();
                let after: String = chars[input.cursor.min(chars.len())..].iter().collect();
                let after = after.trim_start();
                input.set(&format!("{before}{} {after}", pick.text));
                input.cursor = before.chars().count() + pick.text.chars().count() + 1;
                self.sugg_index = 0;
            }
            KeyCode::Esc => {
                self.sugg_dismissed = Some(word_at(&input.text, input.cursor).1);
                self.sugg_index = 0;
            }
            _ => {
                self.sugg_index = 0;
                return None;
            }
        }
        Some(Action::None)
    }

    fn list_key(&mut self, key: KeyEvent, now: Instant, second_esc: bool) -> Action {
        if let Some(a) = self.suggestion_key(key) {
            return a;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let has_text = !self.editing().is_empty();
        if !self.finding {
            if let Some(a) = self.newline_or_paste(key) {
                return a;
            }
        }
        if self.arrow_in_text(key) {
            return Action::None;
        }
        // Also over the machines, whose header names the profile too. Not out of an open box: what it
        // is about could leave the list.
        let plain = !ctrl && !alt && self.input.is_empty() && !self.finding;
        let switches = match key.code {
            KeyCode::Char('p') => alt && !ctrl,
            // What a Mac terminal types for opt+p unless it is told otherwise. The cost: a task can't
            // start with this Greek letter where there are profiles to switch between.
            KeyCode::Char('π') => plain && self.profiles().len() > 1,
            _ => false,
        };
        if switches && !self.peek {
            if self.profiles().len() > 1 {
                self.cycle_profile();
            }
            return Action::None;
        }
        if self.mode == ViewMode::Machines {
            return self.machines_key(key, now, second_esc);
        }
        // No row shows the cursor while a task is typed: nobody sees which session such a key would change.
        let on_a_session = match key.code {
            KeyCode::Char('x' | 't' | 'r' | 'l' | 'g' | 'p') => ctrl,
            KeyCode::Char('a' | 'd') => alt,
            _ => false,
        };
        if on_a_session {
            if !self.input.is_empty() && !self.finding {
                self.set_status(NONE_PICKED, false, now);
                return Action::None;
            }
            self.status.take_if(|s| s.text == NONE_PICKED);
        }
        match key.code {
            KeyCode::Tab if self.ask.is_some() && self.input.is_empty() && !self.finding => {
                self.ask_step_in(true, now);
                Action::None
            }
            KeyCode::Char('o') if ctrl => {
                self.open_place_pick(now);
                Action::None
            }
            KeyCode::Char('x') if ctrl => self.ctrl_x(now),
            KeyCode::Char('g') if ctrl => {
                self.open_move_pick(now);
                Action::None
            }
            KeyCode::Char('t') if ctrl => self.toggle_pin(now),
            KeyCode::Char('a') if alt => self.toggle_automated(now),
            KeyCode::Char('d') if alt => {
                self.toggle_dismissed(now);
                Action::None
            }
            KeyCode::Char('l') if ctrl => match self.session_to_change(now) {
                Some(s) if self.can_respawn() => Action::Respawn(s),
                Some(_) => {
                    let why = "the fleet server can't respawn sessions: update pooltime there";
                    self.set_status(why, true, now);
                    Action::None
                }
                None => Action::None,
            },
            KeyCode::Char('r') if ctrl => {
                if let Some(s) = self.session_to_change(now) {
                    let mut name = Input::default();
                    name.set(&s.info.name);
                    let (id, from) = (s.info.session_id.clone(), s.info.name.clone());
                    self.renaming = Some((id, name));
                    self.rename_from = from;
                    self.peek = false;
                    self.help = false;
                }
                Action::None
            }
            KeyCode::Char('s') if ctrl => {
                self.switch_view();
                Action::None
            }
            KeyCode::Char('p') if ctrl => self.in_browser(now),
            KeyCode::Char('f') if ctrl => {
                self.finding = true;
                self.help = false;
                Action::None
            }
            KeyCode::Up | KeyCode::Down if shift && !ctrl && !alt => {
                self.reorder(key.code == KeyCode::Down, now)
            }
            KeyCode::Up | KeyCode::Down if ctrl || alt => {
                self.jump_group(key.code == KeyCode::Down);
                Action::None
            }
            KeyCode::Up => {
                self.step(-1);
                Action::None
            }
            KeyCode::Down => {
                self.step(1);
                Action::None
            }
            KeyCode::PageUp => {
                self.step(-(self.page as isize));
                Action::None
            }
            KeyCode::PageDown => {
                self.step(self.page as isize);
                Action::None
            }
            KeyCode::Home | KeyCode::End if !has_text => {
                self.jump(key.code == KeyCode::End);
                Action::None
            }
            KeyCode::Right if !has_text && !self.finding => self.attach_selected(now),
            KeyCode::Char(d @ '1'..='9') if alt => self.open_nth(d as usize - '1' as usize, now),
            KeyCode::Enter if self.selected_head().is_some() && (self.finding || !has_text) => {
                self.toggle_collapse()
            }
            KeyCode::Enter if self.finding => self.attach_selected(now),
            KeyCode::Enter if self.input.text.trim().is_empty() => self.attach_selected(now),
            KeyCode::Enter if EXIT_COMMANDS.contains(&self.input.text.trim()) => Action::Quit,
            KeyCode::Enter => self.dispatch(alt, now),
            KeyCode::Esc => self.escape(second_esc, now),
            KeyCode::Char(' ') if self.input.is_empty() && !self.finding => {
                // The box beside the list, if any, is the cursor's.
                self.ask_sync();
                self.peek = self.selected_session().is_some();
                self.help = false;
                Action::None
            }
            KeyCode::Char('?') if self.input.is_empty() && !self.finding => {
                self.help = !self.help;
                Action::None
            }
            _ => {
                if matches!(key.code, KeyCode::Char(_)) && !ctrl && !alt {
                    self.help = false;
                }
                self.edit_key(key).unwrap_or(Action::None)
            }
        }
    }

    /// Whether `key` belongs to a terminal reply, which is dropped whole: it starts on Alt+`P`
    /// or Alt+`]` and ends at its terminator, after a second, or after 256 keys, whichever is
    /// first. The key that finds the second over is handled normally.
    fn swallowing(&mut self, key: &KeyEvent, now: Instant) -> bool {
        let Some(sw) = &mut self.swallow else {
            if starts_reply(key) {
                self.swallow = Some(Swallow {
                    since: now,
                    keys: 1,
                });
                return true;
            }
            return false;
        };
        if now.duration_since(sw.since) >= REPLY_MAX_AGE {
            self.swallow = None;
            return self.swallowing(key, now);
        }
        sw.keys += 1;
        if ends_reply(key) || sw.keys >= REPLY_MAX_KEYS {
            self.swallow = None;
        }
        true
    }

    /// ctrl+c in another field than the prompt: what is typed there goes, and a new name or the search
    /// ends. ctrl+y brings a reply back. Whether there was anything.
    fn clear_typed(&mut self) -> bool {
        let field = self.renaming.is_some() || self.finding || self.peek;
        // A permission prompt is in the box's place, with no words being typed for it.
        let asked = self.renaming.is_none() && matches!(self.ask_words(), Some(None));
        if !field || asked || (self.renaming.is_none() && self.editing().is_empty()) {
            return false;
        }
        if self.renaming.take().is_none() {
            self.editing().clear();
            if !self.peek {
                self.finding = false;
                self.fix_selection();
            }
        }
        self.quit_armed = None;
        true
    }

    /// ctrl+c, as in Claude Code: clears typed text, else asks for a second press to quit.
    pub(super) fn interrupt(&mut self, now: Instant) -> Action {
        if !self.input.is_empty() {
            self.input.clear();
            self.cleared = true;
            self.quit_armed = None;
            return Action::None;
        }
        if within(self.quit_armed, now, CONFIRM_WINDOW) {
            return Action::Quit;
        }
        self.quit_armed = Some(now);
        self.set_status(QUIT_AGAIN, false, now);
        Action::None
    }

    /// Esc closes what is open; typed text needs a second Esc to clear (ctrl+y restores it);
    /// with nothing left it quits.
    fn escape(&mut self, second: bool, now: Instant) -> Action {
        if self.waiting_open.take().is_some() {
            self.set_status("stopped waiting for it", false, now);
        } else if self.help {
            self.help = false;
        } else if self.finding {
            self.finding = false;
            self.filter_text.clear();
            self.fix_selection();
        } else if !self.input.is_empty() {
            if second {
                self.input.clear();
                self.cleared = true;
            } else {
                self.esc_armed = Some(now);
            }
        } else if !self.filter_text.is_empty() {
            self.filter_text.clear();
            self.fix_selection();
        } else {
            return Action::Quit;
        }
        Action::None
    }

    pub(super) fn attach_selected(&mut self, now: Instant) -> Action {
        let sel = self.selected.as_ref().and_then(RowId::session_id);
        if let Some(st) = self
            .starting
            .iter_mut()
            .find(|st| Some(st.row.info.session_id.as_str()) == sel)
        {
            if let Some(real) = st.real.clone() {
                return Action::Attach(real);
            }
            // Before the answer, the answer opens it; after, `pending_attach` does (once).
            match st.job.clone() {
                None => st.open = true,
                Some((m, j)) => self.attach_when_listed(m, j, now),
            }
            self.set_status("opening it once it has started…", false, now);
            return Action::None;
        }
        if self.selected == Some(RowId::SetUp) {
            self.open_start(now);
            return Action::None;
        }
        match self.selected_session().cloned() {
            // An assistant's list; the session itself is behind Tab there.
            Some(s) if self.open_page(&s) => Action::None,
            Some(s) if self.wait_if_moving(&s, now) => Action::None,
            Some(s) if s.offline_since.is_some() => {
                self.wait_to_open(&s, now);
                Action::None
            }
            Some(s) => {
                self.peek = false;
                if self.reply.text.trim().is_empty() {
                    self.reply.clear();
                }
                Action::Attach(s)
            }
            None if self.selected_head().is_some() => Action::None,
            None => {
                self.set_status("no session to open", true, now);
                Action::None
            }
        }
    }

    /// First ctrl+x arms (a session also stops); a second within the window removes. On a group
    /// header it arms the whole group.
    fn ctrl_x(&mut self, now: Instant) -> Action {
        let armed = self.armed(now).to_vec();
        if !armed.is_empty() {
            self.armed = None;
            let gone: Vec<FleetSession> = self
                .snap
                .sessions
                .iter()
                .filter(|s| armed.contains(&s.info.session_id))
                .cloned()
                .collect();
            for s in &gone {
                self.pending.removed.insert(s.info.session_id.clone(), now);
            }
            self.peek = false;
            self.fix_selection();
            return Action::Remove(gone);
        }
        if let Some(h) = self.selected_head() {
            if !h.removable {
                return Action::None;
            }
            let ids: Vec<String> = self
                .items()
                .into_iter()
                .filter(|(_, sec)| *sec == h.key)
                .filter_map(|(id, _)| id.session_id().map(str::to_owned))
                .collect();
            let ids = if ids.is_empty() {
                // Collapsed: its sessions are not rows, but they are still the group's.
                self.collapsed_members(&h.key)
            } else {
                ids
            };
            // One that is still starting is no session yet.
            let ids: Vec<String> = ids.into_iter().filter(|id| !is_starting(id)).collect();
            if ids.is_empty() {
                return Action::None;
            }
            self.armed = Some((ids, now));
            return Action::None;
        }
        if self.selected == Some(RowId::SetUp) {
            self.hide_set_up(now);
            return Action::None;
        }
        let Some(s) = self.session_to_change(now) else {
            return Action::None;
        };
        if self.ask_to_stop(&s, now) || self.ask_to_turn(&s, now) {
            return Action::None;
        }
        self.armed = Some((vec![s.info.session_id.clone()], now));
        // Nothing to stop where nobody can be reached.
        let away = s.offline_since.is_some() && self.can_remove_away();
        if s.info.status.is_none() || away {
            return Action::None;
        }
        self.pending.stopped.insert(s.info.session_id.clone(), now);
        self.apply_pending(now);
        Action::Stop(s)
    }

    fn collapsed_members(&self, key: &GroupKey) -> Vec<String> {
        let mut open = self.collapsed.clone();
        open.remove(key);
        let mut in_group = false;
        let mut ids = Vec::new();
        for e in self.entries_with(&open) {
            match e {
                Entry::Header(h) => in_group = h.key == *key,
                Entry::Session(i) if in_group => {
                    ids.push(self.snap.sessions[i].info.session_id.clone())
                }
                Entry::Session(_) | Entry::SetUp => {}
            }
        }
        ids
    }

    /// Shift+↑/↓: swap places with the neighbouring session of the same group, by trading
    /// `stateOrder` stamps or, for pinned sessions, places in the pin list.
    fn reorder(&mut self, down: bool, now: Instant) -> Action {
        let Some(s) = self.selected_session().cloned() else {
            return Action::None;
        };
        let items = self.items();
        let Some(cur) = items
            .iter()
            .position(|(id, _)| id.session_id() == Some(s.info.session_id.as_str()))
        else {
            return Action::None;
        };
        let other = if down {
            items.get(cur + 1)
        } else {
            cur.checked_sub(1).and_then(|i| items.get(i))
        };
        let Some((other_id, sec)) = other else {
            return Action::None;
        };
        let Some(other_id) = other_id.session_id().filter(|_| *sec == items[cur].1) else {
            return Action::None;
        };
        let Some(n) = self
            .snap
            .sessions
            .iter()
            .find(|x| x.info.session_id == other_id)
            .cloned()
        else {
            return Action::None;
        };
        let by_age = matches!(sec, GroupKey::Project(_) | GroupKey::Folder { .. });
        if by_age {
            let why =
                "by folder, sessions stand by age: ctrl+s twice for the list by state, to reorder them";
            self.set_status(why, false, now);
            return Action::None;
        }
        if [&s, &n].iter().any(|x| is_starting(&x.info.session_id)) {
            self.set_status("not moved: a session is still starting", false, now);
            return Action::None;
        }
        // Those that wait for their owner stand above the others, whatever their order.
        let assists = *sec == GroupKey::State(Group::Assistants);
        if assists && self.assistant_waits(&s) != self.assistant_waits(&n) {
            let first = if self.assistant_waits(&s) { &s } else { &n };
            let name = super::ui::row_name(self, first);
            let why =
                format!("not moved: {name} waits for you, and stays above the others until then");
            self.set_status(why, false, now);
            return Action::None;
        }
        if s.info.pinned {
            return self.swap_pins(s, n, now);
        }
        let stamp = now_ms();
        let (a, b) = (s.info.order.unwrap_or(stamp), n.info.order.unwrap_or(stamp));
        let (mine, theirs) = match (a == b, down) {
            (false, _) => (b, a),
            (true, true) => (b.saturating_sub(1), b),
            (true, false) => (b + 1, b),
        };
        let mut out = Vec::new();
        let away = [&s, &n].iter().any(|x| x.offline_since.is_some());
        for (x, v) in [(s, mine), (n, theirs)] {
            if x.info.order != Some(v) {
                if !away {
                    let id = x.info.session_id.clone();
                    self.pending.orders.insert(id, (v, now));
                }
                out.push((x, v));
            }
        }
        self.apply_pending(now);
        self.fix_selection();
        Action::Reorder(out)
    }

    fn swap_pins(&mut self, s: FleetSession, n: FleetSession, now: Instant) -> Action {
        if s.machine != n.machine && !self.one_pin_order() {
            self.set_status(
                "update the fleet server to reorder pins across machines",
                true,
                now,
            );
            return Action::None;
        }
        let (Some(a), Some(b)) = (s.info.pin_order, n.info.pin_order) else {
            return Action::None;
        };
        if s.offline_since.is_none() {
            for (x, v) in [(&s, b), (&n, a)] {
                let id = x.info.session_id.clone();
                self.pending.pin_orders.insert(id, (v, now));
            }
        }
        self.apply_pending(now);
        self.fix_selection();
        Action::MovePin(s, b)
    }

    /// ctrl+s: the next list mode, by state → by folder → machines → by state.
    pub(super) fn switch_view(&mut self) {
        self.mode = match self.mode {
            ViewMode::State => ViewMode::Folder,
            ViewMode::Folder => ViewMode::Machines,
            ViewMode::Machines => ViewMode::State,
        };
        self.machines_scroll = 0;
        self.peek = false;
        self.renaming = None;
        self.fix_selection();
    }

    /// Machines that can take a new session, in fleet order.
    pub(super) fn placeable(&self) -> Vec<String> {
        self.snap
            .machines
            .iter()
            .filter(|m| m.online && m.capabilities.iter().any(|c| c == "dispatch"))
            .map(|m| m.name.clone())
            .collect()
    }

    /// Whether the fleet has machines at both locations (offline ones too).
    fn both_locations(&self) -> bool {
        let at = |l| {
            self.snap
                .machines
                .iter()
                .any(|m| m.effective_location() == l)
        };
        at(MachineLocation::Local) && at(MachineLocation::Remote)
    }

    /// Where a session that names no machine goes, by the server's own rule. An older server has
    /// no default: any machine.
    fn default_target(&self) -> Target<'static> {
        default_target(
            self.snap.start_on.unwrap_or(StartOn::Any),
            self.snap.machines.iter().map(|m| m.effective_location()),
        )
    }

    /// The fleet's default in words: `@remote`, `@local` or `any machine`.
    pub fn default_place(&self) -> String {
        match self.default_target() {
            Target::Prefer(l) => at_word(l),
            _ => ANY_MACHINE.to_owned(),
        }
    }

    /// No machine is online at the location the fleet's default prefers.
    pub fn default_offline(&self) -> bool {
        matches!(self.default_target(), Target::Prefer(l) if !self.online_at(l))
    }

    /// Ctrl+O: the picker for where new sessions go, on the current choice.
    pub(super) fn open_place_pick(&mut self, now: Instant) {
        match self.placeable().as_slice() {
            [] => return self.set_status("no machine online", true, now),
            [only] if self.place.is_none() => {
                let text = format!("{only} is the only machine online");
                return self.set_status(text, false, now);
            }
            _ => {}
        }
        self.place_pick = Some(PlacePick {
            on: self.place.clone(),
            peek: self
                .selected_session()
                .filter(|_| self.peek)
                .map(|s| s.info.session_id.clone()),
        });
        self.peek = false;
        self.help = false;
    }

    /// The ctrl+o picker's rows and the one it is on: the fleet's default, the locations (when
    /// the fleet has both), then each online machine that starts sessions.
    pub fn place_choices(&self) -> Option<(Vec<MoveChoice>, usize)> {
        let pick = self.place_pick.as_ref()?;
        let repo = self.target().map(|(r, _)| r);
        let both = self.both_locations();
        let location = |l: MachineLocation| {
            let Some(repo) = &repo else {
                return "the server picks the machine".to_owned();
            };
            match self.pick(repo, Target::Location(l)) {
                Ok(p) => format!("→ {} ({})", p.machine, why(&p)),
                Err(e) => e.to_string(),
            }
        };
        let default = self.default_target();
        let mut out = vec![MoveChoice {
            label: self.default_place(),
            detail: match default {
                Target::Prefer(l) => format!("fleet default · {}", location(l)),
                _ => "fleet default · the server picks the machine".into(),
            },
            to: None,
        }];
        for l in [MachineLocation::Remote, MachineLocation::Local] {
            if both && default != Target::Prefer(l) {
                out.push(MoveChoice {
                    label: at_word(l),
                    detail: location(l),
                    to: Some(at_word(l)),
                });
            }
        }
        let profile = self.dispatch_profile(None);
        for name in self.placeable() {
            let machine = self.snap.machines.iter().find(|m| m.name == name);
            let lacks = profile
                .as_ref()
                .filter(|p| machine.is_some_and(|m| !m.profiles.is_empty() && !serves(m, p)));
            let detail = match &repo {
                _ if lacks.is_some() => {
                    let label = self.profile_label(lacks.map_or("", |p| p));
                    format!("doesn't serve profile {label}")
                }
                None => String::new(),
                Some(repo) => {
                    match (self.clones(&name, repo), self.lacks_repo(Some(&name), repo)) {
                        (Some(project), _) => format!("will clone {project} first"),
                        (None, Some(_)) => format!("doesn't have {}", short(repo)),
                        (None, None) => match self.pick(repo, Target::Machine(&name)) {
                            // `mini-1: asked for · busy 2/8 · …`: the load, after who picked it.
                            Ok(p) => p
                                .summary
                                .split(" · ")
                                .skip(1)
                                .collect::<Vec<_>>()
                                .join(" · "),
                            Err(e) => e.to_string(),
                        },
                    }
                }
            };
            let at = machine
                .filter(|_| both)
                .map(|m| m.effective_location().as_str());
            let parts: Vec<&str> = at
                .into_iter()
                .chain(Some(detail.as_str()).filter(|d| !d.is_empty()))
                .collect();
            out.push(MoveChoice {
                detail: parts.join(" · "),
                to: Some(name.clone()),
                label: name,
            });
        }
        let index = out.iter().position(|c| c.to == pick.on).unwrap_or(0);
        Some((out, index))
    }

    /// Keys while the ctrl+o picker is open.
    fn place_pick_key(&mut self, key: KeyEvent, now: Instant) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let Some((choices, index)) = self.place_choices() else {
            return;
        };
        let n = choices.len();
        let to = match key.code {
            KeyCode::Up => (index + n - 1) % n,
            KeyCode::Down | KeyCode::Tab => (index + 1) % n,
            KeyCode::Char('o') if ctrl => (index + 1) % n,
            KeyCode::Enter => {
                self.close_place_pick();
                let chosen = &choices[index];
                self.place = chosen.to.clone();
                let on = match &chosen.to {
                    None if chosen.label.starts_with('@') => {
                        format!("the fleet default, {}", chosen.label)
                    }
                    _ => chosen.label.clone(),
                };
                return self.set_status(format!("new sessions start on {on}"), false, now);
            }
            KeyCode::Esc => return self.close_place_pick(),
            _ => return,
        };
        if let Some(pick) = &mut self.place_pick {
            pick.on = choices[to].to.clone();
        }
    }

    fn close_place_pick(&mut self) {
        if let Some(pick) = self.place_pick.take() {
            let selected = self.selected_session().map(|s| &s.info.session_id);
            // Not on another session than the one it was open on.
            self.peek = pick.peek.is_some() && pick.peek.as_ref() == selected;
        }
    }

    pub(super) fn set_machines_overflow(&mut self, lines: usize) {
        self.machines_overflow = lines;
        self.machines_scroll = self.machines_scroll.min(lines);
    }

    fn scroll_machines(&mut self, by: isize) {
        self.machines_scroll = self
            .machines_scroll
            .saturating_add_signed(by)
            .min(self.machines_overflow);
    }

    /// Keys on the machines screen: typing a task still works; session keys do not apply.
    fn machines_key(&mut self, key: KeyEvent, now: Instant, second_esc: bool) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('s') if ctrl => self.switch_view(),
            KeyCode::Char('o') if ctrl => self.open_place_pick(now),
            KeyCode::Esc if self.input.is_empty() && !self.help => {
                self.mode = ViewMode::State;
                self.fix_selection();
            }
            KeyCode::Esc => return self.escape(second_esc, now),
            KeyCode::Char('?') if self.input.is_empty() => self.help = !self.help,
            KeyCode::Up => self.scroll_machines(-1),
            KeyCode::Down => self.scroll_machines(1),
            KeyCode::PageUp => self.scroll_machines(-(self.page as isize)),
            KeyCode::PageDown => self.scroll_machines(self.page as isize),
            KeyCode::Home if self.input.is_empty() => self.machines_scroll = 0,
            KeyCode::End if self.input.is_empty() => {
                self.machines_scroll = self.machines_overflow;
            }
            KeyCode::Enter if EXIT_COMMANDS.contains(&self.input.text.trim()) => {
                return Action::Quit
            }
            KeyCode::Enter if !self.input.text.trim().is_empty() => return self.dispatch(alt, now),
            _ => return self.edit_key(key).unwrap_or(Action::None),
        }
        Action::None
    }

    /// Start what is typed as a new session.
    pub(super) fn dispatch(&mut self, attach: bool, now: Instant) -> Action {
        let req = self.new_session();
        if req.prompt.is_empty() {
            self.set_status("describe the task first", true, now);
            return Action::None;
        }
        let destination = self.destination();
        match pick_repo(&req, &self.snap, self.here.as_ref()) {
            Ok((repo, _)) if self.lacks_repo(req.machine.as_deref(), &repo).is_some() => {
                let why = self.lacks_repo(req.machine.as_deref(), &repo);
                self.set_status(why.unwrap_or_default(), true, now);
                Action::None
            }
            Ok((repo, subdir)) => {
                let text = self.input.text.clone();
                self.input.clear();
                let pasted = std::mem::take(&mut self.input_images);
                let draft = (text, pasted.clone());
                self.set_status("starting…", false, now);
                let sent = destination.sent;
                let machine = sent.clone().filter(|m| !m.starts_with('@'));
                let client_ref = format!("{}-{}", self.ref_prefix, self.next_ref);
                self.next_ref += 1;
                let profile = self.dispatch_profile(machine.as_deref());
                let row = Placeholder {
                    name: req.name(),
                    repo: repo.clone(),
                    machine: machine.clone(),
                    profile: profile.clone(),
                };
                self.show_starting(row, &client_ref, draft, now);
                let images = referenced(&req.prompt, pasted);
                Action::Dispatch {
                    repo,
                    subdir,
                    name: req.name(),
                    prompt: req.prompt,
                    machine: sent,
                    attach,
                    images,
                    client_ref,
                    profile,
                }
            }
            Err(e) => {
                self.set_status(e, true, now);
                Action::None
            }
        }
    }

    /// Put the new session in the list at once, selected, as Claude Code's agent view does.
    fn show_starting(&mut self, new: Placeholder, client_ref: &str, draft: Draft, now: Instant) {
        let Placeholder {
            name,
            repo,
            machine,
            profile,
        } = new;
        let id = format!("{STARTING_ID}{client_ref}");
        let listed_before = self
            .snap
            .sessions
            .iter()
            .map(|s| s.info.session_id.clone())
            .filter(|id| !is_starting(id))
            .collect();
        let row = FleetSession {
            machine: machine.unwrap_or_default(),
            info: SessionInfo {
                session_id: id.clone(),
                name,
                project: repo,
                profile,
                state: crate::fleet::proto::SessionState::Working,
                status: Some(crate::fleet::proto::SessionStatus::Busy),
                detail: Some("starting…".into()),
                created_at: Some(now_ms()),
                ..Default::default()
            },
            offline_since: None,
            placement: None,
        };
        self.snap.sessions.push(row.clone());
        self.starting.push(Starting {
            row,
            client_ref: client_ref.to_owned(),
            since: now,
            job: None,
            session_id: None,
            real: None,
            open: false,
            listed_before,
            draft,
        });
        self.selected = Some(RowId::session(&id));
        self.fix_selection();
    }

    fn new_session(&self) -> NewSession {
        NewSession::parse(&self.input.text, &Targets::of(&self.snap))
    }

    /// Why `machine` can't start a session in `profile`, when it says which it serves.
    fn not_served(&self, machine: &str, profile: &str) -> Option<String> {
        let info = self.snap.machines.iter().find(|x| x.name == machine)?;
        if info.profiles.is_empty() || info.profiles.iter().any(|p| p.id == profile) {
            return None;
        }
        let label = self.profile_label(profile);
        Some(format!(
            "{machine} doesn't serve profile {label}: ctrl+o or @machine to pick another"
        ))
    }

    /// The repo (and folder in it) the next new session goes to, when that is settled.
    pub fn target(&self) -> Option<(String, Option<String>)> {
        pick_repo(&self.new_session(), &self.snap, self.here.as_ref()).ok()
    }

    /// The machine the next new session is sent to by name; none when the server picks.
    pub fn placement(&self) -> Option<String> {
        self.destination().sent.filter(|m| !m.starts_with('@'))
    }

    /// Where the next new session goes: an `@word` in the text, else ctrl+o's choice while it
    /// can take the session, else the fleet's default.
    pub fn destination(&self) -> Destination {
        let req = self.new_session();
        let repo = self.target().map(|(r, _)| r);
        let likely = |l| {
            let p = self.pick(repo.as_deref()?, Target::Location(l)).ok()?;
            Some(p.machine)
        };
        if let Some(l) = req.location {
            let likely = likely(l);
            let nobody = likely.is_none() && !self.online_at(l);
            return Destination {
                sent: req.machine_field(),
                place: Some(at_word(l)),
                likely,
                note: nobody.then(|| format!("no {} machine online", l.as_str())),
                warning: None,
                mention: true,
            };
        }
        if let Some(m) = req.machine {
            return Destination {
                sent: Some(m.clone()),
                place: Some(m),
                note: Some("@mention".into()),
                mention: true,
                ..Default::default()
            };
        }
        let Some(place) = &self.place else {
            return self.default_destination(repo.as_deref());
        };
        let refused = self.refuses(place, repo.as_deref());
        let Some((why, note)) = refused else {
            return Destination {
                sent: Some(place.clone()),
                place: Some(place.clone()),
                likely: location_word(place).and_then(likely),
                ..Default::default()
            };
        };
        // Passed over, as when nothing is chosen; the choice stays for the next session.
        let d = self.default_destination(repo.as_deref());
        let on = d.likely.as_ref().or(d.place.as_ref());
        let on = on.map_or_else(|| ANY_MACHINE.to_owned(), Clone::clone);
        Destination {
            note: Some(note),
            warning: Some(format!("{why}: this starts on {on}")),
            ..d
        }
    }

    /// Where a session in `repo` goes when nobody says.
    fn default_destination(&self, repo: Option<&str>) -> Destination {
        let Target::Prefer(l) = self.default_target() else {
            return Destination::default();
        };
        let at = || Destination {
            place: Some(at_word(l)),
            ..Default::default()
        };
        let Some(repo) = repo else {
            return at();
        };
        let placed = match self.pick(repo, Target::Prefer(l)) {
            Ok(p) => p,
            Err(_) => return at(),
        };
        if placed.rule != placement_rule::LOCATION_FALLBACK {
            return Destination {
                likely: Some(placed.machine),
                ..at()
            };
        }
        let m = placed.machine;
        let (why, note) = self.nobody_at(l, repo);
        Destination {
            place: Some(m.clone()),
            note: Some(note),
            warning: Some(format!("{why}: this starts on {m}")),
            ..Default::default()
        }
    }

    /// Why no machine at `l` takes a session in `repo` (in full, and in brackets).
    fn nobody_at(&self, l: MachineLocation, repo: &str) -> (String, String) {
        let word = l.as_str();
        if !self.online_at(l) {
            return (
                format!("no {word} machine is online"),
                format!("no {word} online"),
            );
        }
        if let Some(p) = self.dispatch_profile(None) {
            let mut there = self.snap.machines.iter().filter(|m| m.online);
            if !there.any(|m| m.effective_location() == l && serves(m, &p)) {
                let label = self.profile_label(&p);
                return (
                    format!("no {word} machine serves profile {label}"),
                    format!("no {word} serves {label}"),
                );
            }
        }
        let why = match repo {
            super::model::FOLDER => {
                format!("no {word} machine can start a session without a project")
            }
            _ => format!("no {word} machine has {} or can clone it", short(repo)),
        };
        (why, format!("no {word} can take it"))
    }

    fn online_at(&self, l: MachineLocation) -> bool {
        self.snap
            .machines
            .iter()
            .any(|m| m.online && m.effective_location() == l)
    }

    /// Why ctrl+o's choice `place` can't take a session in `repo` (in full, and in brackets).
    fn refuses(&self, place: &str, repo: Option<&str>) -> Option<(String, String)> {
        if let Some(l) = location_word(place) {
            let able = match repo {
                Some(repo) => self.pick(repo, Target::Location(l)).is_ok(),
                None => self.online_at(l),
            };
            return (!able).then(|| self.nobody_at(l, repo.unwrap_or_default()));
        }
        let Some(m) = self.snap.machines.iter().find(|m| m.name == place) else {
            return Some((format!("{place} is gone"), format!("{place} is gone")));
        };
        if !m.online {
            let why = self.offline_words(place);
            return Some((why.clone(), why));
        }
        self.lacks_repo(Some(place), repo?)?;
        let what = match repo? {
            super::model::FOLDER => "can't start a session without a project".to_owned(),
            repo => format!("doesn't have {}", short(repo)),
        };
        Some((format!("{place} {what}"), format!("{place} can't take it")))
    }

    /// The server's placement run on what the view knows: every project counts as medium, since
    /// the view doesn't know the server's weights.
    fn pick(&self, repo: &str, requested: Target<'_>) -> Result<Placement, PlacementError> {
        let reports = self.machine_reports();
        let profile = self.dispatch_profile(None);
        let candidates: Vec<Candidate<'_>> = self
            .snap
            .machines
            .iter()
            .zip(&reports)
            .filter(|(m, _)| match (&profile, requested) {
                (None, _) | (_, Target::Machine(_)) => true,
                (Some(p), _) => {
                    serves(m, p)
                        || (m.profiles.is_empty()
                            && m.capabilities.iter().any(|c| c == capability::PROFILES)
                            && super::model::machine_has_repo(m, repo))
                }
            })
            .map(|(m, report)| Candidate {
                name: &m.name,
                report,
                online: m.online,
                pending: 0.0,
            })
            .collect();
        choose(
            &candidates,
            &Request {
                repo,
                requested,
                weights: &Weights::new(),
                work: Work::ByProject,
                is_light: &|s| s.automated.is_some(),
                round_robin: 0,
            },
        )
    }

    /// Why `machine` (named with `@machine`) can't take a session in `repo`: it is listed and
    /// has no clone of it. Said before Enter, and Enter keeps the prompt.
    fn lacks_repo(&self, machine: Option<&str>, repo: &str) -> Option<String> {
        if repo == super::model::FOLDER && !self.server_folders() {
            return Some("the fleet server is too old for no-project sessions: update it".into());
        }
        let m = self
            .snap
            .machines
            .iter()
            .find(|m| Some(m.name.as_str()) == machine)?;
        if super::model::machine_has_repo(m, repo) {
            return None;
        }
        if repo == super::model::FOLDER {
            return Some(format!(
                "{} can't start a session without a project (its pooltime is older)",
                m.name
            ));
        }
        let short = repo.rsplit_once('/').map_or(repo, |(_, r)| r);
        if super::model::can_clone(m) {
            return match super::model::clone_source(&self.snap, repo) {
                Some(_) => None,
                None => Some(format!(
                    "no machine has a GitHub copy of {short}: add @owner/repo to clone one onto {}",
                    m.name
                )),
            };
        }
        let others: Vec<&str> = self
            .snap
            .machines
            .iter()
            .filter(|o| o.online && super::model::machine_has_repo(o, repo))
            .map(|o| o.name.as_str())
            .collect();
        Some(if others.is_empty() {
            format!("{} doesn't have {short}", m.name)
        } else {
            format!(
                "{} doesn't have {short}: drop @{} or use @{}",
                m.name,
                m.name,
                others.join(" or @")
            )
        })
    }

    /// The GitHub project `machine` clones before a session in `repo` starts: it has no copy,
    /// and can clone one.
    fn clones(&self, machine: &str, repo: &str) -> Option<String> {
        let m = self.snap.machines.iter().find(|m| m.name == machine)?;
        (!super::model::machine_has_repo(m, repo) && super::model::can_clone(m))
            .then(|| super::model::clone_source(&self.snap, repo))
            .flatten()
    }

    /// What to know before Enter: the session goes elsewhere than the owner would expect, or
    /// the machine it is sent to would clone the repo first, lacks it, or doesn't serve the
    /// profile the view shows.
    pub fn placement_warning(&self) -> Option<String> {
        let d = self.destination();
        if d.warning.is_some() {
            return d.warning;
        }
        let m = self.placement()?;
        if let Some((repo, _)) = self.target() {
            if let Some(why) = self.lacks_repo(Some(&m), &repo) {
                return Some(why);
            }
            if let Some(project) = self.clones(&m, &repo) {
                return Some(format!("{m} will clone {project} first"));
            }
        }
        let profile = self.dispatch_profile(Some(&m))?;
        self.not_served(&m, &profile)
    }
}

impl App {
    /// What the view knows of each machine (in fleet order), as the reports placement reads.
    fn machine_reports(&self) -> Vec<crate::fleet::proto::MachineReport> {
        self.snap
            .machines
            .iter()
            .map(|m| crate::fleet::proto::MachineReport {
                machine: m.name.clone(),
                capabilities: m.capabilities.clone(),
                repos: m.repos.clone(),
                load: m.load.clone(),
                resources: m.resources.clone(),
                role: m.role,
                location: m.location,
                capacity: m.capacity,
                sessions: self
                    .snap
                    .sessions
                    .iter()
                    .filter(|s| s.machine == m.name)
                    .map(|s| s.info.clone())
                    .collect(),
                ..Default::default()
            })
            .collect()
    }

    /// The fleet server starts sessions with no project: an older one would ignore the request's
    /// `folder` and fail to place it.
    pub fn server_folders(&self) -> bool {
        self.snap
            .server_capabilities
            .iter()
            .any(|c| c == server_capability::HOME_FOLDER)
    }

    /// The fleet server removes sessions that can't be reached: an older one refuses.
    pub fn can_remove_away(&self) -> bool {
        self.snap
            .server_capabilities
            .iter()
            .any(|c| c == server_capability::REMOVE_AWAY)
    }

    /// The fleet server moves sessions: an older one doesn't, and ctrl+g is hidden.
    pub fn can_move(&self) -> bool {
        self.snap
            .server_capabilities
            .iter()
            .any(|c| c == server_capability::MOVE)
    }

    /// The fleet server keeps automated tags: with an older one alt+a is hidden.
    pub fn can_automate(&self) -> bool {
        self.snap
            .server_capabilities
            .iter()
            .any(|c| c == server_capability::AUTOMATED)
    }

    /// The fleet server keeps one order for pins; an older one leaves it to each machine.
    fn one_pin_order(&self) -> bool {
        self.snap
            .server_capabilities
            .iter()
            .any(|c| c == server_capability::PIN_ORDER)
    }

    /// The fleet server respawns sessions: with an older one ctrl+l is hidden.
    pub fn can_respawn(&self) -> bool {
        self.snap
            .server_capabilities
            .iter()
            .any(|c| c == server_capability::RESPAWN)
    }

    /// Ctrl+G on a session: where it can move to, or the abort of the move it is in.
    fn open_move_pick(&mut self, now: Instant) {
        if !self.can_move() {
            self.set_status(
                "the fleet server can't move sessions: update pooltime there",
                true,
                now,
            );
            return;
        }
        let Some(s) = self
            .selected_session()
            .filter(|s| !is_starting(&s.info.session_id))
            .cloned()
        else {
            return;
        };
        let choices = match s.info.moving.as_ref() {
            Some(m) => match move_phase(m.step) {
                MovePhase::Abortable => vec![MoveChoice {
                    label: "abort move".into(),
                    detail: format!(
                        "keep it on {} (moving to {}: {})",
                        m.from,
                        m.to,
                        step_words(m.step)
                    ),
                    to: None,
                }],
                MovePhase::Committed => {
                    let text = format!("already moved to {}: it can't be aborted now", m.to);
                    self.set_status(text, true, now);
                    return;
                }
                MovePhase::Aborting => {
                    self.set_status("the move is being aborted", false, now);
                    return;
                }
                MovePhase::Over => self.move_choices(&s),
            },
            None => self.move_choices(&s),
        };
        self.move_pick = Some(MovePick {
            session_id: s.info.session_id.clone(),
            choices,
            index: 0,
        });
        self.peek = false;
        self.help = false;
    }

    /// Where `s` can move: `@remote`, `@local`, then each online machine (not its own) whose
    /// agent moves sessions and serves its profile, with the placement summary of each.
    fn move_choices(&self, s: &FleetSession) -> Vec<MoveChoice> {
        use crate::fleet::proto::{effective_location, MachineLocation};
        use crate::fleet::server::placement::{
            self as placement, choose, Candidate, Request, Target, Weights, Work,
        };
        let reports = self.machine_reports();
        // The repo as the server keys it for the move (its GitHub project, else its name).
        let repo = reports
            .iter()
            .find(|r| r.machine == s.machine)
            .and_then(|r| placement::session_repo(r, &s.info));
        let profile = s.info.profile.as_deref();
        // Every machine stays a candidate (a clone's source may be any), only those that can
        // take it online.
        let candidates: Vec<Candidate<'_>> = self
            .snap
            .machines
            .iter()
            .zip(&reports)
            .map(|(m, report)| Candidate {
                name: &m.name,
                report,
                online: m.online
                    && m.name != s.machine
                    && m.capabilities.iter().any(|c| c == capability::MOVE)
                    && profile.is_none_or(|p| m.profiles.iter().any(|x| x.id == p)),
                pending: 0.0,
            })
            .collect();
        // The view doesn't know the server's project weights: every project counts as medium.
        let weights = Weights::new();
        let work = match s.info.automated {
            Some(_) => Work::Light,
            None => Work::ByProject,
        };
        let place = |requested| {
            repo.as_deref().map(|repo| {
                choose(
                    &candidates,
                    &Request {
                        repo,
                        requested,
                        weights: &weights,
                        work,
                        is_light: &|s| s.automated.is_some(),
                        round_robin: 0,
                    },
                )
            })
        };
        let mut out = Vec::new();
        for loc in [MachineLocation::Remote, MachineLocation::Local] {
            let at = format!("@{}", loc.as_str());
            let there = candidates
                .iter()
                .any(|c| c.online && effective_location(c.report) == loc);
            let detail = match place(Target::Location(loc)) {
                _ if !there => format!("no other {} machine can take it", loc.as_str()),
                Some(Ok(p)) => {
                    let why = p
                        .summary
                        .strip_prefix(&format!("{}: ", p.machine))
                        .unwrap_or(&p.summary);
                    format!("→ {} ({why})", p.machine)
                }
                Some(Err(e)) => e.to_string(),
                None => "the server picks the machine".into(),
            };
            out.push(MoveChoice {
                label: at.clone(),
                detail,
                to: Some(at),
            });
        }
        for c in candidates.iter().filter(|c| c.online) {
            let detail = match place(Target::Machine(c.name)) {
                // `mini-1: asked for · busy 2/8 · …`: the load, after who picked it.
                Some(Ok(p)) => p
                    .summary
                    .split(" · ")
                    .skip(1)
                    .collect::<Vec<_>>()
                    .join(" · "),
                Some(Err(e)) => e.to_string(),
                None => String::new(),
            };
            out.push(MoveChoice {
                label: c.name.to_owned(),
                detail,
                to: Some(c.name.to_owned()),
            });
        }
        out
    }

    /// Keys while the ctrl+g picker is open.
    fn move_pick_key(&mut self, key: KeyEvent, now: Instant) -> Action {
        let Some(pick) = self.move_pick.as_mut() else {
            return Action::None;
        };
        let n = pick.choices.len();
        match key.code {
            KeyCode::Up if n > 0 => pick.index = (pick.index + n - 1) % n,
            KeyCode::Down | KeyCode::Tab if n > 0 => pick.index = (pick.index + 1) % n,
            KeyCode::Enter => {
                let Some(pick) = self.move_pick.take() else {
                    return Action::None;
                };
                let Some(choice) = pick.choices.get(pick.index) else {
                    return Action::None;
                };
                let Some(session) = self
                    .snap
                    .sessions
                    .iter()
                    .find(|s| s.info.session_id == pick.session_id)
                    .cloned()
                else {
                    self.set_status("that session is gone", true, now);
                    return Action::None;
                };
                return match (&choice.to, &session.info.moving) {
                    (Some(to), _) => {
                        // Moved on purpose: not reopened on the new machine.
                        self.left = None;
                        self.set_status(
                            format!("moving {} to {to}…", session.info.name),
                            false,
                            now,
                        );
                        Action::Move {
                            session,
                            to: to.clone(),
                        }
                    }
                    (None, Some(m)) => {
                        let move_id = m.move_id.clone();
                        self.set_status(
                            format!("aborting the move of {}…", session.info.name),
                            false,
                            now,
                        );
                        Action::AbortMove { session, move_id }
                    }
                    (None, None) => Action::None,
                };
            }
            KeyCode::Esc => self.move_pick = None,
            KeyCode::Char('g') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_pick = None
            }
            _ => {}
        }
        Action::None
    }
}

/// How a session with no preferred place is said.
pub const ANY_MACHINE: &str = "any machine";

fn at_word(l: MachineLocation) -> String {
    format!("@{}", l.as_str())
}

/// The location `@remote` / `@local` names.
fn location_word(place: &str) -> Option<MachineLocation> {
    match parse_target(Some(place)) {
        Target::Location(l) => Some(l),
        _ => None,
    }
}

/// Whether `m` lists `profile` among those it serves.
fn serves(m: &crate::fleet::proto::MachineInfo, profile: &str) -> bool {
    m.profiles.iter().any(|x| x.id == profile)
}

/// `repo` without its owner.
fn short(repo: &str) -> &str {
    repo.rsplit_once('/').map_or(repo, |(_, r)| r)
}

/// A placement's reason, without the machine's name before it.
fn why(p: &Placement) -> &str {
    p.summary
        .strip_prefix(&format!("{}: ", p.machine))
        .unwrap_or(&p.summary)
}

/// The images whose `[Image #id]` tag is still in `text`.
pub(super) fn referenced(text: &str, images: Vec<(u32, PathBuf)>) -> Vec<(u32, PathBuf)> {
    images
        .into_iter()
        .filter(|(id, _)| text.contains(&format!("[Image #{id}]")))
        .collect()
}

/// Image types a session can be sent.
pub const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp"];

/// The image file `text` names, when it is one path (as a terminal pastes a dropped file:
/// maybe quoted, spaces maybe escaped) to an existing image.
pub(super) fn image_file(text: &str) -> Option<PathBuf> {
    let t = text.trim();
    let t = t
        .strip_prefix('\'')
        .and_then(|r| r.strip_suffix('\''))
        .or_else(|| t.strip_prefix('"').and_then(|r| r.strip_suffix('"')))
        .map_or_else(|| t.replace("\\ ", " "), str::to_owned);
    let t = t.strip_prefix("file://").unwrap_or(&t);
    if !t.starts_with('/') || t.contains('\n') {
        return None;
    }
    let path = Path::new(t);
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    (IMAGE_EXTS.contains(&ext.as_str()) && path.is_file()).then(|| path.to_path_buf())
}

/// Keys that add a line to what is being typed, as in Claude Code: Shift+Enter (in terminals
/// that report it) and Ctrl+J. A `\\` before Enter does too ([`Input::continue_line`]).
pub(super) fn is_newline(key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Enter => key.modifiers.contains(KeyModifiers::SHIFT),
        KeyCode::Char('j') => key.modifiers.contains(KeyModifiers::CONTROL),
        _ => false,
    }
}

/// The status line while waiting for a moving session:
/// `api refactor is moving to mini-1 · downloading · 40%: opens there once it is running`.
fn move_wait_text(s: &FleetSession) -> String {
    let Some(m) = &s.info.moving else {
        return format!(
            "{} opens once its move is over · esc stops waiting",
            s.info.name
        );
    };
    let detail = m
        .detail
        .as_deref()
        .map(|d| format!(" · {d}"))
        .unwrap_or_default();
    format!(
        "{} is moving to {} · {}{detail}: opens there once it is running · esc stops waiting",
        s.info.name,
        m.to,
        step_words(m.step)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{MachineInfo, Repo, SessionInfo, SessionState, SessionStatus};
    use crate::fleet::view::model::Group;
    use crate::fleet::view::ui;
    use ratatui::layout::Rect;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn machine(name: &str, host: &str, repos: &[&str]) -> MachineInfo {
        MachineInfo {
            update: None,
            ssh_open: None,
            restart: None,
            name: name.into(),
            host: host.into(),
            user: String::new(),
            ssh: None,
            claude_cmd: None,
            cc_version: None,
            online: true,
            repos: repos
                .iter()
                .map(|r| Repo {
                    name: r.to_string(),
                    path: String::new(),
                    project: None,
                })
                .collect(),
            load: Default::default(),
            capabilities: vec!["dispatch".into()],
            resources: Default::default(),
            pooltime_version: None,
            profiles: vec![],
            capacity: None,
            role: None,
            location: None,
        }
    }

    fn sess(id: &str, name: &str, state: SessionState, started: u64) -> FleetSession {
        FleetSession {
            machine: "a".into(),
            info: SessionInfo {
                session_id: id.into(),
                job_id: format!("job-{id}"),
                name: name.into(),
                state,
                started_at: Some(started),
                ..Default::default()
            },
            offline_since: None,
            placement: None,
        }
    }

    fn app() -> App {
        let mut a = App::new(Some("a".into()));
        a.set_snapshot(Snapshot {
            machines: vec![
                machine("a", "a.local", &["app"]),
                machine("b", "b.local", &["app"]),
            ],
            sessions: vec![
                sess("1", "ask", SessionState::Blocked, 3),
                sess("2", "w1", SessionState::Working, 2),
                sess("3", "w2", SessionState::Working, 1),
            ],
            ..Default::default()
        });
        a
    }

    /// `app()` with machine `b` offline and its session `9` listed offline.
    fn with_offline(b_online: bool) -> (App, Snapshot) {
        let mut a = app();
        let mut snap = a.snap.clone();
        snap.machines[1].online = b_online;
        let mut off = sess("9", "watcher", SessionState::Working, 4);
        off.machine = "b".into();
        off.offline_since = Some(1_000);
        snap.offline_sessions = vec![off];
        a.set_snapshot(snap.clone());
        (a, snap)
    }

    #[test]
    fn an_offline_session_is_listed_under_offline_and_not_counted() {
        let (a, _) = with_offline(false);
        let row = a
            .snap
            .sessions
            .iter()
            .find(|s| s.info.session_id == "9")
            .expect("listed");
        assert_eq!(super::super::model::row_group(row), Group::Offline);
        assert_eq!(super::super::model::counts(&a.snap).working, 2);
        let note = super::super::model::offline_note(row, &a.snap, None, 61_000).unwrap();
        assert!(note.starts_with("b offline for"), "{note}");
        let (a, _) = with_offline(true);
        let row = a
            .snap
            .sessions
            .iter()
            .find(|s| s.info.session_id == "9")
            .unwrap();
        let note = super::super::model::offline_note(row, &a.snap, None, 61_000).unwrap();
        assert!(note.contains("reconnecting"), "{note}");
    }

    /// Offline lists pinned sessions with the rest. Their order must hold for any mix of them:
    /// `sort_by` panics on one that contradicts itself, which ended the view (#452).
    #[test]
    fn a_machine_with_pinned_sessions_going_offline_keeps_the_view_up() {
        let mut a = app();
        let mut snap = a.snap.clone();
        snap.machines[1].online = false;
        for seed in 0..200u64 {
            // A small generator: the same mixes every run.
            let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
            let mut next = |n: u64| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x % n
            };
            snap.offline_sessions = (0..60)
                .map(|i| {
                    let mut s = sess(&format!("off-{i}"), "w", SessionState::Done, next(50));
                    s.machine = "b".into();
                    s.offline_since = Some(1_000);
                    s.info.pinned = next(3) == 0;
                    s.info.pin_order = s.info.pinned.then(|| next(60) as u32);
                    s.info.order = (next(5) > 0).then(|| next(1_000));
                    s
                })
                .collect();
            a.set_snapshot(snap.clone());
            let pinned: Vec<bool> = a
                .entries()
                .iter()
                .filter_map(|e| match e {
                    Entry::Session(i) => Some(&a.snap.sessions[*i]),
                    _ => None,
                })
                .filter(|s| s.offline_since.is_some())
                .map(|s| s.info.pinned)
                .collect();
            assert_eq!(pinned.len(), 60);
            assert!(pinned.is_sorted_by(|x, y| x >= y), "pinned ones first");
        }
    }

    /// The view runs on `b`, so `b` is on: only its agent can be away.
    #[test]
    fn the_views_own_machine_is_never_called_offline() {
        use super::super::model::offline_note;
        let (mut a, _) = with_offline(false);
        let row = a.snap.sessions.iter().find(|s| s.info.session_id == "9");
        let row = row.unwrap().clone();
        // Another machine's view still says which one is offline.
        let other = offline_note(&row, &a.snap, Some("a"), 61_000).unwrap();
        assert!(other.starts_with("b offline for"), "{other}");
        assert_eq!(a.offline_words("b"), "b is offline");
        a.agent_machine = Some("b".into());
        let note = offline_note(&row, &a.snap, Some("b"), 61_000).unwrap();
        assert_eq!(note, "agent not connected for 1m");
        let now = Instant::now();
        a.wait_to_open(&row, now);
        let said = a.status.as_ref().unwrap().text.clone();
        assert!(said.starts_with("this machine's agent is not"), "{said}");
        assert!(a.take_pending_attach(now + WAIT_OPEN_FOR).is_none());
        let said = a.status.as_ref().unwrap().text.clone();
        assert!(said.contains("gave up opening"), "{said}");
        assert!(!said.contains("offline"), "{said}");
    }

    /// A machine back online that doesn't list the session yet is neither offline nor away.
    #[test]
    fn a_machine_that_is_back_is_said_to_be_reconnecting() {
        let (mut a, _) = with_offline(true);
        assert_eq!(a.offline_words("b"), "b is reconnecting");
        a.agent_machine = Some("b".into());
        assert_eq!(a.offline_words("b"), "b is reconnecting");
    }

    #[test]
    fn opening_an_offline_session_waits_and_opens_it_once_it_is_live() {
        let (mut a, mut snap) = with_offline(false);
        let now = Instant::now();
        a.select(&RowId::session("9"));
        assert_eq!(a.handle_key(key(KeyCode::Enter), now), Action::None);
        assert!(a.take_pending_attach(now).is_none(), "still offline");
        // Back: the session is live again under the same id.
        snap.machines[1].online = true;
        let mut live = snap.offline_sessions.pop().unwrap();
        live.offline_since = None;
        snap.sessions.push(live);
        a.set_snapshot(snap);
        let opened = a.take_pending_attach(now).expect("opened once live");
        assert_eq!(opened.info.session_id, "9");
        assert!(a.take_pending_attach(now).is_none(), "once");
    }

    #[test]
    fn esc_stops_waiting_for_an_offline_session() {
        let (mut a, mut snap) = with_offline(false);
        let now = Instant::now();
        a.select(&RowId::session("9"));
        a.handle_key(key(KeyCode::Enter), now);
        a.handle_key(key(KeyCode::Esc), now);
        let mut live = snap.offline_sessions.pop().unwrap();
        live.offline_since = None;
        snap.sessions.push(live);
        a.set_snapshot(snap);
        assert!(a.take_pending_attach(now).is_none());
    }

    /// `snap` with offline session `9` live again on machine `b`.
    fn back_online(mut snap: Snapshot) -> Snapshot {
        snap.machines[1].online = true;
        let mut live = snap.offline_sessions.pop().unwrap();
        live.offline_since = None;
        snap.sessions.push(live);
        snap
    }

    #[test]
    fn opening_another_session_stops_waiting_for_an_offline_one() {
        let (mut a, snap) = with_offline(false);
        let now = Instant::now();
        a.select(&RowId::session("9"));
        a.handle_key(key(KeyCode::Enter), now);
        a.select(&RowId::session("1"));
        assert!(matches!(
            a.handle_key(key(KeyCode::Enter), now),
            Action::Attach(s) if s.info.session_id == "1"
        ));
        a.set_snapshot(back_online(snap));
        assert!(
            a.take_pending_attach(now).is_none(),
            "not opened out of the blue later"
        );
    }

    #[test]
    fn waiting_for_an_offline_session_stays_shown_and_gives_up_after_a_while() {
        let (mut a, snap) = with_offline(false);
        let now = Instant::now();
        a.select(&RowId::session("9"));
        a.handle_key(key(KeyCode::Enter), now);
        let later = now + STATUS_SHOWN * 3;
        assert!(a.take_pending_attach(later).is_none());
        let shown = a.status_now(later).expect("still shown").text.clone();
        assert!(shown.contains("esc stops waiting"), "{shown}");
        let past = now + WAIT_OPEN_FOR + Duration::from_secs(1);
        assert!(a.take_pending_attach(past).is_none());
        let why = a.status_now(past).expect("says so").text.clone();
        assert!(
            why.contains("is offline") && why.contains("gave up"),
            "{why}"
        );
        a.set_snapshot(back_online(snap));
        assert!(a.take_pending_attach(past).is_none());
    }

    fn listed(a: &App, id: &str) -> FleetSession {
        let mut all = a.snap.sessions.iter();
        all.find(|s| s.info.session_id == id).unwrap().clone()
    }

    /// Session `from`, just opened, is left by `end`: the session opened next.
    fn leave(a: &mut App, from: &str, end: End) -> Option<String> {
        let (s, trail) = (listed(a, from), std::mem::take(&mut a.trail));
        a.follow(&s, &end, trail);
        match a.open_linked(Instant::now()) {
            Action::Attach(s) => Some(s.info.session_id),
            Action::None => None,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_linked_session_opens_and_leaving_goes_back_a_click_at_a_time() {
        let mut a = app();
        let to = |id: &str| End::Open(id.into());
        let some = |id: &str| Some(id.to_owned());
        assert_eq!(leave(&mut a, "1", End::Returned), None, "to the list");
        assert_eq!(leave(&mut a, "1", to("2")), some("2"));
        assert_eq!(leave(&mut a, "2", to("3")), some("3"));
        assert_eq!(leave(&mut a, "3", to("3")), some("3"), "a link to itself");
        assert_eq!(leave(&mut a, "3", End::Returned), some("2"));
        assert_eq!(leave(&mut a, "2", End::Detached), some("1"));
        assert_eq!(leave(&mut a, "1", End::Returned), None);
        // One that ended by itself goes to the list, and so does what is opened there.
        assert_eq!(leave(&mut a, "1", to("2")), some("2"));
        assert_eq!(leave(&mut a, "2", End::Ended("gone".into())), None);
        assert_eq!(leave(&mut a, "3", End::Returned), None);
        // Back and forth for long: only so many are gone back through.
        for _ in 0..TRAIL_MAX {
            leave(&mut a, "1", to("2"));
            leave(&mut a, "2", to("1"));
        }
        assert_eq!(a.trail.len(), TRAIL_MAX);
    }

    #[test]
    fn a_link_may_name_a_session_by_another_of_its_ids() {
        let mut a = app();
        let to = |id: &str| End::Open(id.into());
        let mut others = |i: usize, ids: &[&str]| {
            a.snap.sessions[i].info.other_ids = ids.iter().map(|s| s.to_string()).collect();
        };
        // Session 1 went by 3 once too, which is another's own id now; `both` names two.
        others(0, &["1-old", "3", "both"]);
        others(1, &["2-old", "both"]);
        assert_eq!(leave(&mut a, "1", to("2-old")).as_deref(), Some("2"));
        assert_eq!(leave(&mut a, "2", End::Returned).as_deref(), Some("1"));
        assert_eq!(leave(&mut a, "1", to("3")).as_deref(), Some("3"));
        assert_eq!(leave(&mut a, "1", to("both")), None, "never a guess");
        // To itself by its other id: nothing to go back to.
        a.trail.clear();
        assert_eq!(leave(&mut a, "1", to("1-old")).as_deref(), Some("1"));
        assert!(a.trail.is_empty());
        assert_eq!(a.link_ids(&listed(&a, "1")), ["1-old", "1"]);
    }

    #[test]
    fn a_link_opens_only_a_session_the_view_shows() {
        let (mut a, _) = with_offline(false);
        let said = |a: &App| a.status_now(Instant::now()).unwrap().text.clone();
        assert_eq!(leave(&mut a, "1", End::Open("nope".into())), None);
        assert!(said(&a).contains("not in the list"), "{}", said(&a));
        assert!(!a.has_linked() && a.trail.is_empty());
        // Just removed here, though the fleet still lists it.
        a.pending.removed.insert("3".into(), Instant::now());
        assert_eq!(leave(&mut a, "1", End::Open("3".into())), None);
        assert!(said(&a).contains("not in the list"), "{}", said(&a));
        // In a profile that is not shown.
        let i = a
            .snap
            .sessions
            .iter()
            .position(|s| s.info.session_id == "2");
        a.snap.sessions[i.unwrap()].info.profile = Some("claude-work".into());
        a.profile = ProfileFilter::Only("default".into());
        assert_eq!(leave(&mut a, "1", End::Open("2".into())), None);
        assert!(said(&a).contains("profile"), "{}", said(&a));
        // On an offline machine: as from the list, which waits for it and is gone back to.
        let id = leave(&mut a, "1", End::Open("9".into()));
        assert_eq!(id.as_deref(), Some("9"));
        assert!(a.trail.is_empty());
    }

    fn type_text(a: &mut App, text: &str, now: Instant) {
        for c in text.chars() {
            a.handle_key(key(KeyCode::Char(c)), now);
        }
    }

    fn alt_char(c: char) -> KeyEvent {
        let mods = if c.is_uppercase() {
            KeyModifiers::ALT | KeyModifiers::SHIFT
        } else {
            KeyModifiers::ALT
        };
        KeyEvent::new(KeyCode::Char(c), mods)
    }

    /// The keys crossterm 0.29 emits for `bytes` of a late terminal reply: `ESC x` is Alt+x,
    /// anything else a plain character.
    fn keys_of(bytes: &str) -> Vec<KeyEvent> {
        let mut out = Vec::new();
        let mut it = bytes.chars();
        while let Some(c) = it.next() {
            out.push(if c == '\x1b' {
                alt_char(it.next().unwrap())
            } else {
                key(KeyCode::Char(c))
            });
        }
        out
    }

    #[test]
    fn a_late_xtversion_reply_is_swallowed_and_never_typed() {
        let (mut a, now) = (app(), Instant::now());
        for k in keys_of("\x1bP>|iTerm2 3.7.97501\x1b\\") {
            assert_eq!(a.handle_key(k, now), Action::None);
        }
        assert!(a.input.is_empty() && !a.finding && !a.help && !a.peek);
        assert_eq!(a.selected, sid("1"));
        // Typing afterwards works, and the reply's own letters did not leave a mode behind.
        type_text(&mut a, "ok", now);
        assert_eq!(a.input.text, "ok");
    }

    #[test]
    fn replies_that_hide_keys_do_not_trigger_actions() {
        let (mut a, now) = (app(), Instant::now());
        // Body characters that would open help, find, attach or quit if they were keys.
        let body = "\x1b]11;rgb:0000/0000/0000? \r";
        let mut keys = keys_of(body);
        keys.push(key(KeyCode::Enter));
        keys.push(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        keys.push(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        for k in keys {
            assert_eq!(a.handle_key(k, now), Action::None);
        }
        assert!(a.input.is_empty() && !a.help);
        // BEL ended the OSC reply; the next key is a key again.
        assert!(matches!(
            a.handle_key(key(KeyCode::Enter), now),
            Action::Attach(_)
        ));
    }

    #[test]
    fn the_swallow_ends_after_a_second_or_256_keys() {
        let (mut a, now) = (app(), Instant::now());
        a.handle_key(alt_char('P'), now);
        let later = now + REPLY_MAX_AGE;
        assert!(matches!(
            a.handle_key(key(KeyCode::Enter), later),
            Action::Attach(_)
        ));
        a.handle_key(alt_char('P'), now);
        for _ in 0..REPLY_MAX_KEYS - 1 {
            assert_eq!(a.handle_key(key(KeyCode::Char('x')), now), Action::None);
        }
        assert!(a.input.is_empty());
        type_text(&mut a, "y", now);
        assert_eq!(a.input.text, "y");
    }

    #[test]
    fn ordinary_alt_keys_are_not_replies() {
        let (mut a, now) = (app(), Instant::now());
        a.handle_key(alt_char('b'), now);
        a.handle_key(alt_char('f'), now);
        type_text(&mut a, "x", now);
        assert_eq!(a.input.text, "x");
    }

    #[test]
    fn selecting_the_session_left_keeps_the_find_filter() {
        let (mut a, now) = (app(), Instant::now());
        a.handle_key(
            KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
            now,
        );
        type_text(&mut a, "w", now);
        a.handle_key(key(KeyCode::Enter), now);
        a.select(&RowId::session("3"));
        let (filter, finding) = (a.filter_text.text.clone(), a.finding);
        a.select(&RowId::session("3"));
        assert_eq!(a.selected, sid("3"));
        assert_eq!((a.filter_text.text.clone(), a.finding), (filter, finding));
        assert_eq!(a.filter_text.text, "w");
    }

    #[test]
    fn local_machine_comes_only_from_the_agent_config() {
        assert_eq!(app().local_machine(), Some("a"));
        let mut a = App::new(Some("x".into()));
        a.set_snapshot(app().snap);
        assert_eq!(a.local_machine(), Some("x"));
        // A machine reporting this machine's host name is not taken as local.
        let mut b = App::new(None);
        b.set_snapshot(app().snap);
        assert_eq!(b.snap.machines[0].host, "a.local");
        assert_eq!(b.local_machine(), None);
    }

    fn sid(id: &str) -> Option<RowId> {
        Some(RowId::session(id))
    }

    fn working() -> RowId {
        RowId::Header(GroupKey::State(Group::Working))
    }

    #[test]
    fn a_session_that_drops_out_briefly_gets_the_cursor_back() {
        let (mut a, now) = (app(), Instant::now());
        alive(&mut a, "2");
        alive(&mut a, "3");
        a.select(&RowId::session("2"));
        let full = a.snap.clone();
        let mut without = full.clone();
        without.sessions.retain(|s| s.info.session_id != "2");
        a.set_snapshot(without);
        assert_eq!(a.selected, sid("3"), "its place goes to the neighbour");
        a.set_snapshot(full.clone());
        assert_eq!(a.selected, sid("2"), "and comes back with the session");
        // Ctrl+X now stops the session that was picked, not the neighbour.
        match a.handle_key(ctrl('x'), now) {
            Action::Stop(s) => assert_eq!(s.info.session_id, "2"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_cursor_moved_by_the_person_stays_where_they_put_it() {
        let (mut a, now) = (app(), Instant::now());
        a.select(&RowId::session("2"));
        let full = a.snap.clone();
        let mut without = full.clone();
        without.sessions.retain(|s| s.info.session_id != "2");
        a.set_snapshot(without);
        a.handle_key(key(KeyCode::Up), now);
        let picked = a.selected.clone();
        a.set_snapshot(full);
        assert_eq!(a.selected, picked);
    }

    #[test]
    fn renaming_and_resorting_keeps_the_cursor_on_its_session() {
        let (mut a, now) = (app(), Instant::now());
        alive(&mut a, "3");
        a.select(&RowId::session("3"));
        let mut snap = a.snap.clone();
        for s in &mut snap.sessions {
            if s.info.session_id == "3" {
                s.info.name = "aaa first".into();
                s.info.started_at = Some(9);
            }
        }
        a.set_snapshot(snap);
        assert_eq!(a.selected, sid("3"));
        match a.handle_key(ctrl('x'), now) {
            Action::Stop(s) => assert_eq!(s.info.session_id, "3"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn arrows_visit_headers_and_clamp() {
        let (mut a, now) = (app(), Instant::now());
        assert_eq!(a.selected, sid("1"));
        a.handle_key(key(KeyCode::Down), now);
        assert_eq!(a.selected, Some(working()));
        a.handle_key(key(KeyCode::Down), now);
        a.handle_key(key(KeyCode::Down), now);
        a.handle_key(key(KeyCode::Down), now);
        assert_eq!(a.selected, sid("3"));
        a.handle_key(key(KeyCode::Home), now);
        assert_eq!(
            a.selected,
            Some(RowId::Header(GroupKey::State(Group::NeedsInput)))
        );
        a.handle_key(key(KeyCode::End), now);
        assert_eq!(a.selected, sid("3"));
        a.handle_key(key(KeyCode::Up), now);
        assert_eq!(a.selected, sid("2"));
    }

    #[test]
    fn enter_and_right_attach_only_with_an_empty_input() {
        let (mut a, now) = (app(), Instant::now());
        assert!(
            matches!(a.handle_key(key(KeyCode::Enter), now), Action::Attach(s) if s.info.session_id == "1")
        );
        assert!(matches!(
            a.handle_key(key(KeyCode::Right), now),
            Action::Attach(_)
        ));
        type_text(&mut a, "x", now);
        assert_eq!(a.handle_key(key(KeyCode::Right), now), Action::None);
    }

    #[test]
    fn space_peeks_and_question_mark_helps_only_on_an_empty_input() {
        let (mut a, now) = (app(), Instant::now());
        a.handle_key(key(KeyCode::Char(' ')), now);
        assert!(a.peek);
        a.handle_key(key(KeyCode::Esc), now);
        assert!(!a.peek);
        a.handle_key(key(KeyCode::Char('?')), now);
        assert!(a.help);
        a.handle_key(key(KeyCode::Char('?')), now);
        assert!(!a.help);
        type_text(&mut a, "why ", now);
        a.handle_key(key(KeyCode::Char('?')), now);
        assert_eq!(a.input.text, "why ?");
    }

    #[test]
    fn esc_twice_clears_the_input_ctrl_y_restores_and_esc_then_quits() {
        let (mut a, t0) = (app(), Instant::now());
        type_text(&mut a, "abc", t0);
        assert_eq!(a.handle_key(key(KeyCode::Esc), t0), Action::None);
        assert_eq!(a.input.text, "abc");
        assert!(a.esc_armed(t0));
        // Too late for a second Esc: it arms again.
        let late = t0 + Duration::from_secs(2);
        a.handle_key(key(KeyCode::Esc), late);
        assert_eq!(a.input.text, "abc");
        a.handle_key(key(KeyCode::Esc), late);
        assert!(a.input.is_empty() && a.cleared);
        a.handle_key(ctrl('y'), late);
        assert_eq!(a.input.text, "abc");
        assert!(!a.cleared);
        a.input.clear();
        assert_eq!(a.handle_key(key(KeyCode::Esc), late), Action::Quit);
        assert_eq!(a.handle_key(ctrl('c'), late), Action::None);
        assert_eq!(a.handle_key(ctrl('c'), late), Action::Quit);
    }

    #[test]
    fn exit_command_and_ctrl_z() {
        let (mut a, now) = (app(), Instant::now());
        type_text(&mut a, "/exit", now);
        assert_eq!(a.handle_key(key(KeyCode::Enter), now), Action::Quit);
        assert_eq!(a.handle_key(ctrl('z'), now), Action::Quit);
    }

    fn alive(a: &mut App, id: &str) {
        let s = a
            .snap
            .sessions
            .iter_mut()
            .find(|s| s.info.session_id == id)
            .unwrap();
        s.info.status = Some(SessionStatus::Idle);
    }

    #[test]
    fn ctrl_x_stops_then_removes_at_once_and_moves_to_the_neighbour() {
        let (mut a, t0) = (app(), Instant::now());
        alive(&mut a, "2");
        a.select(&RowId::session("2"));
        assert!(matches!(a.handle_key(ctrl('x'), t0), Action::Stop(_)));
        assert_eq!(a.armed(t0), ["2"]);
        assert!(
            a.snap.sessions[1].info.status.is_none(),
            "shown stopped at once"
        );
        let t1 = t0 + Duration::from_millis(1000);
        let act = a.handle_key(ctrl('x'), t1);
        assert!(matches!(&act, Action::Remove(v) if v.len() == 1 && v[0].info.session_id == "2"));
        assert_eq!(
            a.session_ids(),
            ["1", "3"],
            "hidden before the fleet confirms"
        );
        assert_eq!(a.selected, sid("3"));
        // A stale snapshot still listing it keeps it hidden; a refusal brings it back.
        let snap = a.snap.clone();
        a.set_snapshot(snap);
        assert_eq!(a.session_ids(), ["1", "3"]);
        a.change_failed("2");
        assert_eq!(a.session_ids(), ["1", "2", "3"]);
        // An exited session only arms; too late a second press arms again.
        a.select(&RowId::session("3"));
        assert_eq!(a.handle_key(ctrl('x'), t1), Action::None);
        let late = t1 + Duration::from_secs(3);
        assert_eq!(a.handle_key(ctrl('x'), late), Action::None);
        assert_eq!(a.armed(late), ["3"]);
    }

    #[test]
    fn another_key_disarms_remove() {
        let (mut a, t0) = (app(), Instant::now());
        a.handle_key(ctrl('x'), t0);
        a.handle_key(key(KeyCode::Down), t0);
        assert!(a.armed(t0).is_empty());
    }

    #[test]
    fn headers_collapse_and_remove_their_group() {
        let (mut a, now) = (app(), Instant::now());
        a.select(&working());
        assert_eq!(a.handle_key(key(KeyCode::Enter), now), Action::None);
        assert_eq!(a.session_ids(), ["1"]);
        assert!(a.selected_head().unwrap().collapsed);
        assert_eq!(a.handle_key(key(KeyCode::Char(' ')), now), Action::None);
        assert!(!a.peek, "nothing to peek at on a header");
        // Collapsed or not, ctrl+x twice removes the whole group.
        assert_eq!(a.handle_key(ctrl('x'), now), Action::None);
        assert_eq!(a.armed(now), ["2", "3"]);
        let act = a.handle_key(ctrl('x'), now);
        assert!(matches!(&act, Action::Remove(v) if v.len() == 2));
        assert_eq!(a.session_ids(), ["1"]);
        assert_eq!(a.selected, sid("1"));
    }

    #[test]
    fn a_session_id_that_looks_like_a_header_stays_a_session() {
        // Header rows used to be `\u{1}` + group key; a reported session id spelled like one
        // was mistaken for the Working header (cursor, open, ctrl+x).
        let (mut a, now) = (app(), Instant::now());
        let odd = "\u{1}group:Working";
        a.snap
            .sessions
            .push(sess(odd, "odd", SessionState::Working, 0));
        a.fix_selection();
        a.select(&RowId::session(odd));
        assert_eq!(a.selected, sid(odd));
        assert!(a.selected_head().is_none());
        assert_eq!(a.selected_session().unwrap().info.session_id, odd);
        // Its own row, distinct from the header's, under the mouse too.
        let rows: Vec<RowId> = a.items().into_iter().map(|(id, _)| id).collect();
        assert_eq!(rows.iter().filter(|r| **r == working()).count(), 1);
        assert_eq!(
            rows.iter().filter(|r| **r == RowId::session(odd)).count(),
            1
        );
        // ctrl+x arms the session alone, not the Working group.
        a.handle_key(ctrl('x'), now);
        assert_eq!(a.armed(now), [odd]);
        // A click on it opens it instead of folding Working.
        let act = a.handle_mouse(
            MouseEventKind::Down(MouseButton::Left),
            Pointer::Row(RowId::session(odd)),
            now,
        );
        assert!(matches!(act, Action::Attach(s) if s.info.session_id == odd));
        assert!(!a.collapsed.contains(&GroupKey::State(Group::Working)));
    }

    #[test]
    fn enter_folds_a_header_while_finding() {
        let (mut a, now) = (app(), Instant::now());
        a.handle_key(ctrl('f'), now);
        type_text(&mut a, "w", now);
        a.select(&working());
        a.handle_key(key(KeyCode::Enter), now);
        assert!(a.selected_head().unwrap().collapsed);
        assert!(a.finding);
    }

    #[test]
    fn ctrl_s_groups_by_folder_and_keeps_the_cursor() {
        let (mut a, now) = (app(), Instant::now());
        a.select(&RowId::session("3"));
        a.handle_key(ctrl('s'), now);
        assert_eq!(a.mode, ViewMode::Folder);
        assert_eq!(a.selected, sid("3"));
        assert!(a
            .items()
            .iter()
            .all(|(_, sec)| matches!(sec, GroupKey::Folder { .. })));
        a.handle_key(ctrl('s'), now);
        assert_eq!(a.mode, ViewMode::Machines);
        a.handle_key(ctrl('s'), now);
        assert_eq!(a.mode, ViewMode::State);
    }

    #[test]
    fn ctrl_r_renames_in_place() {
        let (mut a, now) = (app(), Instant::now());
        a.select(&RowId::session("2"));
        a.handle_key(ctrl('r'), now);
        assert_eq!(a.renaming.as_ref().unwrap().1.text, "w1");
        a.handle_key(key(KeyCode::Backspace), now);
        type_text(&mut a, "orker", now);
        let act = a.handle_key(key(KeyCode::Enter), now);
        assert!(matches!(&act, Action::Rename(s, n) if s.info.session_id == "2" && n == "worker"));
        assert!(a.renaming.is_none());
        assert_eq!(a.snap.sessions[1].info.name, "worker");
        // A stale snapshot does not undo it; Esc cancels a rename.
        let mut stale = a.snap.clone();
        stale.sessions[1].info.name = "w1".into();
        a.set_snapshot(stale);
        assert_eq!(a.snap.sessions[1].info.name, "worker");
        a.handle_key(ctrl('r'), now);
        type_text(&mut a, "zzz", now);
        assert_eq!(a.handle_key(key(KeyCode::Esc), now), Action::None);
        assert!(a.renaming.is_none());
        assert_eq!(a.snap.sessions[1].info.name, "worker");
        assert_eq!(a.handle_key(key(KeyCode::Esc), now), Action::Quit);
    }

    /// `a.snap` with session `id` changed by `f`.
    fn changed(a: &App, id: &str, f: impl Fn(&mut SessionInfo)) -> Snapshot {
        let mut snap = a.snap.clone();
        for s in &mut snap.sessions {
            if s.info.session_id == id {
                f(&mut s.info);
            }
        }
        snap
    }

    #[test]
    fn a_session_renaming_itself_leaves_the_name_being_typed_alone() {
        let (mut a, now) = (app(), Instant::now());
        a.select(&RowId::session("2"));
        a.handle_key(ctrl('r'), now);
        type_text(&mut a, "-mine", now);
        a.handle_key(key(KeyCode::Left), now);
        let typing = a.renaming.clone();
        // The session names itself meanwhile, and a later snapshot moves it to the top of
        // another group: the rename stays on it, text and cursor as they were.
        a.set_snapshot(changed(&a, "2", |i| i.name = "auto title".into()));
        assert_eq!(a.renaming, typing);
        a.set_snapshot(changed(&a, "2", |i| {
            i.state = SessionState::Blocked;
            i.started_at = Some(99);
        }));
        assert_eq!(a.renaming, typing);
        assert_eq!(a.selected, sid("2"));
        // Enter: the typed name wins, and stale snapshots do not bring the other back.
        let act = a.handle_key(key(KeyCode::Enter), now);
        assert!(matches!(&act, Action::Rename(s, n) if s.info.session_id == "2" && n == "w1-mine"));
        a.set_snapshot(changed(&a, "2", |i| i.name = "auto title".into()));
        assert_eq!(a.snap.sessions[1].info.name, "w1-mine");
    }

    #[test]
    fn esc_shows_the_name_the_session_has_now() {
        let (mut a, now) = (app(), Instant::now());
        a.select(&RowId::session("2"));
        a.handle_key(ctrl('r'), now);
        type_text(&mut a, "zzz", now);
        a.set_snapshot(changed(&a, "2", |i| i.name = "auto title".into()));
        a.handle_key(key(KeyCode::Esc), now);
        assert!(a.renaming.is_none());
        assert_eq!(a.snap.sessions[1].info.name, "auto title");
        // Enter on a name left as it was renames nothing, even when the session renamed itself.
        a.handle_key(ctrl('r'), now);
        a.set_snapshot(changed(&a, "2", |i| i.name = "newer title".into()));
        assert_eq!(a.handle_key(key(KeyCode::Enter), now), Action::None);
        assert_eq!(a.snap.sessions[1].info.name, "newer title");
    }

    #[test]
    fn shift_arrows_swap_order_stamps_within_a_group() {
        let (mut a, now) = (app(), Instant::now());
        a.snap.sessions[1].info.order = Some(20);
        a.snap.sessions[2].info.order = Some(10);
        let snap = a.snap.clone();
        a.set_snapshot(snap);
        a.select(&RowId::session("2"));
        let act = a.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT), now);
        let Action::Reorder(v) = act else {
            panic!("{act:?}")
        };
        let got: Vec<(&str, u64)> = v
            .iter()
            .map(|(s, o)| (s.info.session_id.as_str(), *o))
            .collect();
        assert_eq!(got, [("2", 10), ("3", 20)]);
        assert_eq!(a.session_ids(), ["1", "3", "2"]);
        assert_eq!(a.selected, sid("2"));
        // Not across groups.
        a.select(&RowId::session("1"));
        let act = a.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT), now);
        assert_eq!(act, Action::None);
    }

    #[test]
    fn pasted_text_and_images_go_into_what_is_being_typed() {
        let (mut a, now) = (app(), Instant::now());
        let t = tempfile::tempdir().unwrap();
        let shot = t.path().join("my shot.png");
        std::fs::write(&shot, b"png").unwrap();
        let other = t.path().join("b.jpg");
        std::fs::write(&other, b"jpg").unwrap();

        // Pasted text keeps its lines and never starts the session.
        assert_eq!(a.paste("fix this\nand that", now), Action::None);
        assert_eq!(a.input.text, "fix this\nand that");
        a.input.clear();
        // A pasted (or dropped) image file becomes an image, as in Claude Code.
        a.paste(&format!("{}", shot.display()).replace(' ', "\\ "), now);
        assert_eq!(a.input.text, "[Image #1] ");
        assert_eq!(
            a.handle_key(
                KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL),
                now
            ),
            Action::PasteImage
        );
        a.add_image(other.clone(), now);
        type_text(&mut a, "what changed?", now);
        assert_eq!(a.input.text, "[Image #1] [Image #2] what changed?");
        match a.handle_key(key(KeyCode::Enter), now) {
            Action::Dispatch { prompt, images, .. } => {
                assert_eq!(prompt, "[Image #1] [Image #2] what changed?");
                assert_eq!(images, vec![(1, shot.clone()), (2, other.clone())]);
            }
            other => panic!("{other:?}"),
        }

        // A reply numbers its own images from 1; one whose tag was deleted is not sent.
        a.select(&RowId::session("1"));
        a.handle_key(key(KeyCode::Char(' ')), now);
        assert!(a.peek);
        a.add_image(shot.clone(), now);
        a.add_image(other.clone(), now);
        assert_eq!(a.reply.text, "[Image #1] [Image #2] ");
        for _ in 0.."[Image #2] ".len() {
            a.handle_key(key(KeyCode::Backspace), now);
        }
        type_text(&mut a, "see", now);
        match a.handle_key(key(KeyCode::Enter), now) {
            Action::Reply(_, text, images, _) => {
                assert_eq!(text, "[Image #1] see");
                assert_eq!(images, vec![(1, shot.clone())]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn shift_enter_ctrl_j_and_backslash_enter_add_lines() {
        let (mut a, now) = (app(), Instant::now());
        let shift_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT);
        let ctrl_j = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL);
        // The new-session input.
        type_text(&mut a, "one", now);
        assert_eq!(a.handle_key(shift_enter, now), Action::None);
        type_text(&mut a, "two\\", now);
        assert_eq!(a.handle_key(key(KeyCode::Enter), now), Action::None);
        type_text(&mut a, "three", now);
        a.handle_key(ctrl_j, now);
        type_text(&mut a, "four", now);
        assert_eq!(a.input.text, "one\ntwo\nthree\nfour");
        assert!(matches!(
            a.handle_key(key(KeyCode::Enter), now),
            Action::Dispatch { .. }
        ));

        // The quick reply box.
        a.select(&RowId::session("1"));
        a.handle_key(key(KeyCode::Char(' ')), now);
        assert!(a.peek);
        type_text(&mut a, "go", now);
        assert_eq!(a.handle_key(shift_enter, now), Action::None);
        type_text(&mut a, "on\\", now);
        assert_eq!(a.handle_key(key(KeyCode::Enter), now), Action::None);
        a.handle_key(ctrl_j, now);
        type_text(&mut a, "now", now);
        let act = a.handle_key(key(KeyCode::Enter), now);
        assert!(
            matches!(&act, Action::Reply(_, t, _, _) if t == "go\non\n\nnow"),
            "{act:?}"
        );
    }

    #[test]
    fn peek_replies_and_closes() {
        let (mut a, now) = (app(), Instant::now());
        a.handle_key(key(KeyCode::Char(' ')), now);
        assert!(a.peek);
        type_text(&mut a, "go on", now);
        assert_eq!(a.reply.text, "go on");
        assert!(a.input.is_empty());
        let act = a.handle_key(key(KeyCode::Enter), now);
        assert!(
            matches!(&act, Action::Reply(s, t, _, _) if s.info.session_id == "1" && t == "go on")
        );
        assert!(a.peek && a.reply.is_empty(), "stays on the session");
        a.handle_key(key(KeyCode::Char(' ')), now);
        assert!(!a.peek, "space on an empty reply closes");
        a.handle_key(key(KeyCode::Char(' ')), now);
        type_text(&mut a, "x", now);
        a.handle_key(key(KeyCode::Esc), now);
        assert!(!a.peek && a.reply.is_empty());
    }

    #[test]
    fn right_opens_from_the_peek_box_while_the_reply_is_empty() {
        let (mut a, now) = (app(), Instant::now());
        a.handle_key(key(KeyCode::Char(' ')), now);
        assert!(matches!(
            a.handle_key(key(KeyCode::Right), now),
            Action::Attach(_)
        ));
        assert!(!a.peek, "coming back shows the list, not the box");
        a.handle_key(key(KeyCode::Char(' ')), now);
        type_text(&mut a, "ab", now);
        a.handle_key(key(KeyCode::Left), now);
        assert_eq!(a.handle_key(key(KeyCode::Right), now), Action::None);
        assert_eq!(a.reply.cursor, 2);
    }

    #[test]
    fn pr_numbers_are_terminal_links_in_the_list_and_the_peek() {
        let (mut a, now) = (app(), Instant::now());
        a.snap.sessions[0].info.prs = vec![crate::fleet::proto::PrInfo {
            number: 42,
            url: "https://example.com/pr/42".into(),
            state: "open".into(),
            ..Default::default()
        }];
        let l = ui::hit(&a, SIZE, now, 0).links;
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].url, "https://example.com/pr/42");
        a.handle_key(key(KeyCode::Char(' ')), now);
        assert_eq!(
            ui::hit(&a, SIZE, now, 0).links.len(),
            2,
            "the peek box links it too"
        );
    }

    /// The files the peek box names open where the view runs: through the view's link server
    /// for a session on another machine, as `file://` for one on this machine.
    #[test]
    fn files_the_peek_box_names_are_links_to_where_the_session_is() {
        let (mut a, now) = (app(), Instant::now());
        a.links = Some(crate::fleet::view::links::Links::fixed(
            "http://127.0.0.1:9/tok",
        ));
        // The `:3` is drawn plain: the link paints only the code span, yet opens line 3.
        let text = "wrote `docs/summary.md`:3 and /tmp/x.png";
        for s in &mut a.snap.sessions {
            s.info.needs = Some(text.into());
            s.info.detail = Some(text.into());
            s.info.cwd = "/Users/me/app".into();
        }
        let sel = a.selected_session().unwrap().info.session_id.clone();
        a.handle_key(key(KeyCode::Char(' ')), now);
        let urls = |a: &App| -> Vec<(String, String, bool)> {
            ui::hit(a, SIZE, now, 0)
                .links
                .into_iter()
                .map(|l| (l.text, l.url, l.bold))
                .collect()
        };
        assert_eq!(
            urls(&a),
            vec![
                (
                    "docs/summary.md".into(),
                    "file:///Users/me/app/docs/summary.md".into(),
                    true
                ),
                ("/tmp/x.png".into(), "file:///tmp/x.png".into(), false),
            ],
            "a session on this machine"
        );
        for s in &mut a.snap.sessions {
            s.machine = "b".into();
        }
        assert_eq!(
            urls(&a),
            vec![
                (
                    "docs/summary.md".into(),
                    format!(
                        "http://127.0.0.1:9/tok/b/{sel}/Users/me/app/docs/summary.md?line=3#L3"
                    ),
                    true
                ),
                (
                    "/tmp/x.png".into(),
                    format!("http://127.0.0.1:9/tok/b/{sel}/tmp/x.png"),
                    false
                ),
            ],
            "a session on another machine"
        );
        let hit = ui::hit(&a, SIZE, now, 0);
        let l = &hit.links[0];
        assert_eq!(
            hit.at(l.x, l.y),
            Pointer::Link(l.url.clone()),
            "a click opens it"
        );
        // A name too long for the box goes on in the next line: each part opens the whole file.
        let name = format!("/tmp/{}.md", "a".repeat(200));
        let long = format!("see {name} and then b.md");
        for s in &mut a.snap.sessions {
            s.info.needs = Some(long.clone());
            s.info.detail = Some(long.clone());
        }
        let parts = urls(&a);
        let (b, parts) = parts.split_last().unwrap();
        assert!(
            b.0 == "b.md" && b.1.ends_with("/Users/me/app/b.md"),
            "{b:?}"
        );
        assert!(parts.len() > 1, "{parts:?}");
        assert!(parts.iter().all(|p| p.1.ends_with(&name)), "{parts:?}");
        assert_eq!(parts.iter().map(|p| &p.0[..]).collect::<String>(), name);
        a.links = None;
        assert!(urls(&a).is_empty(), "no link server, no remote links");
    }

    #[test]
    fn only_plain_web_links_are_shown_or_clicked() {
        let (mut a, now) = (app(), Instant::now());
        for url in [
            "file:///etc/passwd",
            "-a Calculator",
            "https://x/\x1b]8;;evil",
            "https://x/a b",
        ] {
            a.snap.sessions[0].info.prs = vec![crate::fleet::proto::PrInfo {
                number: 42,
                url: url.into(),
                state: "open".into(),
                ..Default::default()
            }];
            a.peek = false;
            let hit = ui::hit(&a, SIZE, now, 0);
            assert!(hit.links.is_empty(), "{url:?}");
            a.handle_key(key(KeyCode::Char(' ')), now);
            let hit = ui::hit(&a, SIZE, now, 0);
            assert!(hit.links.is_empty(), "peek: {url:?}");
            for y in 0..SIZE.height {
                for x in 0..SIZE.width {
                    assert!(!matches!(hit.at(x, y), Pointer::Link(_)), "{url:?}");
                }
            }
        }
    }

    #[test]
    fn a_refused_change_drops_every_pending_value() {
        let (mut a, now) = (app(), Instant::now());
        a.pending.pin_orders.insert("1".into(), (5, now));
        a.pending.orders.insert("1".into(), (5, now));
        a.change_failed("1");
        assert!(a.pending.pin_orders.is_empty() && a.pending.orders.is_empty());
    }

    #[test]
    fn at_remote_sends_the_location_and_hints_the_likely_machine() {
        use crate::fleet::proto::MachineLocation;
        let (mut a, now) = (app(), Instant::now());
        let mut snap = a.snap.clone();
        snap.machines[0].location = Some(MachineLocation::Local);
        a.set_snapshot(snap);
        // ctrl+o's choice is set aside by the location.
        a.place = Some("a".into());
        type_text(&mut a, "@remote fix it", now);
        assert_eq!(a.placement(), None);
        let d = a.destination();
        assert!(d.mention);
        assert_eq!(d.place.as_deref(), Some("@remote"));
        assert_eq!(d.likely.as_deref(), Some("b"));
        assert!(matches!(
            a.handle_key(key(KeyCode::Enter), now),
            Action::Dispatch { machine: Some(ref m), .. } if m == "@remote"
        ));
        // Without a remote machine online, the hint says so.
        let mut snap = a.snap.clone();
        snap.machines[1].location = Some(MachineLocation::Local);
        a.set_snapshot(snap);
        type_text(&mut a, "@remote go", now);
        let d = a.destination();
        assert_eq!(d.note.as_deref(), Some("no remote machine online"));
        assert_eq!(d.sent.as_deref(), Some("@remote"), "asked for: not swapped");
    }

    #[test]
    fn a_chosen_machine_without_the_repo_is_passed_over() {
        let (mut a, now) = (app(), Instant::now());
        let mut snap = a.snap.clone();
        snap.machines[1].repos.push(Repo {
            name: "demo".into(),
            path: String::new(),
            project: None,
        });
        a.set_snapshot(snap);
        a.place = Some("a".into());
        // `a` has app: it takes the session.
        type_text(&mut a, "fix it @app", now);
        assert_eq!(a.placement().as_deref(), Some("a"));
        a.input.clear();
        // `a` lacks demo: placed automatically (on a machine that has it), not refused.
        type_text(&mut a, "fix it @demo", now);
        assert_eq!(a.placement(), None);
        let w = a.placement_warning().unwrap();
        assert_eq!(w, "a doesn't have demo: this starts on any machine");
        assert!(matches!(
            a.handle_key(key(KeyCode::Enter), now),
            Action::Dispatch { machine: None, ref repo, .. } if repo == "demo"
        ));
        // The choice stays for the next session.
        assert_eq!(a.place.as_deref(), Some("a"));
        // An @machine is what was asked for, even without the repo: said before Enter, and
        // Enter keeps the prompt instead of sending it to be refused.
        type_text(&mut a, "fix it @demo @a ", now);
        assert_eq!(a.placement().as_deref(), Some("a"));
        let w = a.placement_warning().unwrap();
        assert_eq!(w, "a doesn't have demo: drop @a or use @b");
        let started = a.starting.len();
        assert_eq!(a.handle_key(key(KeyCode::Enter), now), Action::None);
        assert_eq!(a.input.text, "fix it @demo @a ");
        assert_eq!(a.starting.len(), started, "nothing sent");
        assert_eq!(a.status.as_ref().map(|s| s.text.as_str()), Some(w.as_str()));
    }

    #[test]
    fn a_machine_that_clones_takes_a_repo_it_lacks_and_says_so() {
        let (mut a, now) = (app(), Instant::now());
        let mut snap = a.snap.clone();
        snap.machines[1].repos.push(Repo {
            name: "demo".into(),
            path: String::new(),
            project: Some("acme/demo".into()),
        });
        snap.machines[0]
            .capabilities
            .push(crate::fleet::proto::capability::CLONE.into());
        a.set_snapshot(snap);
        type_text(&mut a, "fix it @demo @a ", now);
        assert_eq!(
            a.placement_warning().as_deref(),
            Some("a will clone acme/demo first")
        );
        assert!(matches!(
            a.handle_key(key(KeyCode::Enter), now),
            Action::Dispatch { machine: Some(ref m), ref repo, .. } if m == "a" && repo == "acme/demo"
        ));
        // The project the view was started in goes to it too.
        a.here = Some(("acme/demo".into(), None));
        type_text(&mut a, "fix it @a ", now);
        assert_eq!(a.target(), Some(("acme/demo".into(), None)));
        assert_eq!(
            a.placement_warning().as_deref(),
            Some("a will clone acme/demo first")
        );
        a.input.clear();
        // Nothing to clone from: it asks for the project.
        let mut snap = a.snap.clone();
        snap.machines[1].repos.last_mut().unwrap().project = None;
        a.set_snapshot(snap);
        type_text(&mut a, "fix it @demo @a ", now);
        assert_eq!(
            a.placement_warning().as_deref(),
            Some("no machine has a GitHub copy of demo: add @owner/repo to clone one onto a")
        );
        assert_eq!(a.handle_key(key(KeyCode::Enter), now), Action::None);
    }

    #[test]
    fn a_failed_start_puts_the_prompt_back() {
        let (mut a, now) = (app(), Instant::now());
        a.add_image(PathBuf::from("/tmp/x.png"), now);
        type_text(&mut a, "fix it @app", now);
        let Action::Dispatch { client_ref, .. } = a.handle_key(key(KeyCode::Enter), now) else {
            panic!("dispatched")
        };
        assert!(a.input.is_empty());
        a.start_failed(&client_ref, now);
        assert_eq!(a.input.text, "[Image #1] fix it @app");
        assert_eq!(a.input_images, vec![(1, PathBuf::from("/tmp/x.png"))]);
        assert!(a.starting.is_empty());
        assert!(a
            .snap
            .sessions
            .iter()
            .all(|s| !is_starting(&s.info.session_id)));

        // Typed since: the failed prompt goes first, its images renumbered after the new ones.
        let Action::Dispatch { client_ref, .. } = a.handle_key(key(KeyCode::Enter), now) else {
            panic!("dispatched")
        };
        a.add_image(PathBuf::from("/tmp/y.png"), now);
        type_text(&mut a, "next", now);
        a.start_failed(&client_ref, now);
        assert_eq!(a.input.text, "[Image #2] fix it @app\n[Image #1] next");
        assert_eq!(
            a.input_images,
            vec![
                (1, PathBuf::from("/tmp/y.png")),
                (2, PathBuf::from("/tmp/x.png"))
            ]
        );
    }

    #[test]
    fn ctrl_s_reaches_the_machines_screen_and_esc_comes_back() {
        let (mut a, now) = (app(), Instant::now());
        a.select(&RowId::session("3"));
        a.handle_key(ctrl('s'), now);
        a.handle_key(ctrl('s'), now);
        assert_eq!(a.mode, ViewMode::Machines);
        assert_eq!(
            a.handle_key(key(KeyCode::Enter), now),
            Action::None,
            "no session to open"
        );
        assert_eq!(a.handle_key(ctrl('x'), now), Action::None);
        a.handle_key(key(KeyCode::Esc), now);
        assert_eq!(a.mode, ViewMode::State);
        assert_eq!(a.selected, sid("3"), "cursor kept");
    }

    #[test]
    fn at_offers_repos_and_machines_and_tab_takes_one() {
        let (mut a, now) = (app(), Instant::now());
        type_text(&mut a, "fix @", now);
        let s: Vec<String> = a.suggestions().into_iter().map(|s| s.text).collect();
        assert_eq!(s, ["@app", "@a", "@b"]);
        type_text(&mut a, "b", now);
        assert_eq!(a.suggestions()[0].text, "@b");
        a.handle_key(key(KeyCode::Tab), now);
        assert_eq!(a.input.text, "fix @b ");
        assert!(a.suggestions().is_empty());
        // ↓ picks the next one; Esc dismisses without clearing the text.
        type_text(&mut a, "@", now);
        a.handle_key(key(KeyCode::Down), now);
        a.handle_key(key(KeyCode::Enter), now);
        assert_eq!(a.input.text, "fix @b @a ");
        type_text(&mut a, "@", now);
        a.handle_key(key(KeyCode::Esc), now);
        assert!(a.suggestions().is_empty());
        assert_eq!(a.input.text, "fix @b @a @");
    }

    #[test]
    fn slash_offers_the_target_machine_and_repo_commands_then_claude_codes() {
        use crate::fleet::proto::CommandInfo;
        let cmd = |name: &str, repo: Option<&str>| CommandInfo {
            name: name.into(),
            kind: "skill".into(),
            description: format!("{name} it"),
            repo: repo.map(Into::into),
        };
        let (mut a, now) = (app(), Instant::now());
        a.snap.machines[0].resources.commands = vec![cmd("deploy", Some("app")), cmd("tidy", None)];
        a.snap.machines[1].resources.commands = vec![cmd("tidy-b", None)];
        type_text(&mut a, "/tid", now);
        let s: Vec<String> = a.suggestions().into_iter().map(|s| s.text).collect();
        assert_eq!(s, ["/tidy", "/tidy-b"]);
        // A repo's own commands only once that repo is the target (with two repos about, no
        // longer implied); `@b` narrows to machine b.
        a.snap.machines[1].repos.push(Repo {
            name: "web".into(),
            path: String::new(),
            project: None,
        });
        a.input.set("/dep");
        assert!(!a.suggestions().iter().any(|s| s.text == "/deploy"));
        a.input.set("/dep @app");
        a.input.cursor = 4;
        assert_eq!(a.suggestions()[0].text, "/deploy");
        assert_eq!(a.suggestions()[0].detail, "skill · deploy it");
        a.input.set("/tid @b");
        a.input.cursor = 4;
        let s: Vec<String> = a.suggestions().into_iter().map(|s| s.text).collect();
        assert_eq!(s, ["/tidy-b"]);
        // Built-ins, fuzzy: letters in order still match; `/` mid-prompt offers nothing.
        a.input.set("/cmpct");
        assert_eq!(a.suggestions()[0].text, "/compact");
        a.input.set("fix /c");
        assert!(a.suggestions().is_empty());
        // After only targets, `/` is still the prompt's first word: `@app /dep` offers the
        // repo's commands, `@b /tid` machine b's; an unknown `@word` is prompt text.
        a.input.set("@app /dep");
        assert_eq!(a.suggestions()[0].text, "/deploy");
        a.input.set("@b  /tid");
        let s: Vec<String> = a.suggestions().into_iter().map(|s| s.text).collect();
        assert_eq!(s, ["/tidy-b"]);
        a.input.set("@b @app /cmpct");
        assert_eq!(a.suggestions()[0].text, "/compact");
        a.input.set("@nobody /c");
        assert!(a.suggestions().is_empty());
    }

    /// The app with the peek box open on session 1 (machine a, folder `/r/app`), machine a
    /// listing files and both machines holding commands and skills.
    fn peeking() -> App {
        use crate::fleet::proto::CommandInfo;
        let cmd = |name: &str, kind: &str, repo: Option<&str>| CommandInfo {
            name: name.into(),
            kind: kind.into(),
            description: format!("{name} it"),
            repo: repo.map(Into::into),
        };
        let mut a = app();
        let mut snap = a.snap.clone();
        snap.machines[0].repos[0].path = "/r/app".into();
        snap.machines[0].capabilities.push("list_files".into());
        snap.machines[0].resources.commands = vec![
            cmd("deploy", "command", Some("app")),
            cmd("tidy", "skill", None),
            cmd("other-repo", "command", Some("web")),
        ];
        snap.machines[1].resources.commands = vec![cmd("tidy-b", "skill", None)];
        snap.sessions[0].info.project_dir = "/r/app".into();
        a.set_snapshot(snap);
        a.select(&RowId::session("1"));
        a.handle_key(key(KeyCode::Char(' ')), Instant::now());
        assert!(a.peek);
        a
    }

    fn texts(a: &App) -> Vec<String> {
        a.suggestions().into_iter().map(|s| s.text).collect()
    }

    #[test]
    fn slash_in_the_reply_offers_the_sessions_commands_and_skills() {
        let (mut a, now) = (peeking(), Instant::now());
        type_text(&mut a, "/", now);
        let s = texts(&a);
        assert!(s.contains(&"/deploy".to_owned()), "its repo's: {s:?}");
        assert!(
            s.contains(&"/tidy".to_owned()),
            "its machine's skill: {s:?}"
        );
        assert!(!s.contains(&"/tidy-b".to_owned()), "not another machine's");
        assert!(!s.contains(&"/other-repo".to_owned()), "not another repo's");
        type_text(&mut a, "tid", now);
        assert_eq!(texts(&a), ["/tidy"]);
        assert_eq!(a.suggestions()[0].detail, "skill · tidy it");
        a.handle_key(key(KeyCode::Tab), now);
        assert_eq!(a.reply.text, "/tidy ");
        assert!(a.peek && a.input.is_empty(), "the reply, not the prompt");
        assert!(a.suggestions().is_empty());
        // Not the first word: no list.
        type_text(&mut a, "now /c", now);
        assert!(a.suggestions().is_empty());
        assert_eq!(a.files_wanted(now), None);
    }

    /// A session in another profile than the machine's default offers that profile's
    /// commands and skills, not the default's.
    #[test]
    fn slash_in_the_reply_uses_the_sessions_profile() {
        use crate::fleet::proto::{CommandInfo, ProfileInfo};
        let cmd = |name: &str| CommandInfo {
            name: name.into(),
            kind: "skill".into(),
            description: String::new(),
            repo: None,
        };
        let (mut a, now) = (peeking(), Instant::now());
        let mut snap = a.snap.clone();
        snap.machines[0].profiles = vec![
            ProfileInfo {
                id: "default".into(),
                default: true,
                commands: vec![cmd("tidy")],
                ..Default::default()
            },
            ProfileInfo {
                id: "work".into(),
                commands: vec![cmd("work-only")],
                ..Default::default()
            },
        ];
        snap.sessions[0].info.profile = Some("work".into());
        a.set_snapshot(snap);
        type_text(&mut a, "/", now);
        let s = texts(&a);
        assert!(s.contains(&"/work-only".to_owned()), "{s:?}");
        assert!(!s.contains(&"/tidy".to_owned()), "not the default's: {s:?}");
    }

    #[test]
    fn at_in_the_reply_asks_for_the_sessions_files_and_offers_them() {
        let (mut a, now) = (peeking(), Instant::now());
        type_text(&mut a, "look at @sr", now);
        assert!(a.suggestions().is_empty(), "no repos or machines");
        assert_eq!(a.files_wanted(now), None, "waits for the typing to settle");
        let later = now + FILES_WAIT;
        assert_eq!(a.files_wanted(later), Some(("1".into(), "sr".into())));
        assert_eq!(a.files_wanted(later), None, "asked once");
        type_text(&mut a, "c", later);
        assert_eq!(a.files_wanted(later), None);
        let later = later + FILES_WAIT;
        assert_eq!(a.files_wanted(later), Some(("1".into(), "src".into())));
        // The newer query's answer shows; the older one's, arriving after, changes nothing.
        a.files_answered("1".into(), "src".into(), vec!["src/main.rs".into()]);
        a.files_answered(
            "1".into(),
            "sr".into(),
            vec!["src/main.rs".into(), "src/old.rs".into()],
        );
        assert_eq!(texts(&a), ["@src/main.rs"]);
        assert_eq!(a.suggestions()[0].detail, "file");
        a.handle_key(key(KeyCode::Tab), later);
        assert_eq!(a.reply.text, "look at @src/main.rs ");
        assert!(a.suggestions().is_empty());
        // A path with a space is quoted, as Claude Code reads it.
        type_text(&mut a, "@my", later);
        a.files_answered("1".into(), "my".into(), vec!["my notes.md".into()]);
        a.handle_key(key(KeyCode::Enter), later);
        assert_eq!(a.reply.text, "look at @src/main.rs @\"my notes.md\" ");
    }

    #[test]
    fn an_older_answer_narrows_until_the_newer_one_is_in() {
        let (mut a, now) = (peeking(), Instant::now());
        type_text(&mut a, "@ma", now);
        a.files_answered(
            "1".into(),
            "ma".into(),
            vec!["main.rs".into(), "map.rs".into()],
        );
        type_text(&mut a, "i", now);
        assert_eq!(texts(&a), ["@main.rs"], "map.rs does not hold `mai`");
    }

    #[test]
    fn a_machine_without_file_listing_gets_no_at_list_and_no_request() {
        let (mut a, now) = (peeking(), Instant::now());
        let mut snap = a.snap.clone();
        snap.machines[0].capabilities.retain(|c| c != "list_files");
        a.set_snapshot(snap);
        type_text(&mut a, "@sr", now);
        assert_eq!(a.files_wanted(now), None);
        assert_eq!(a.files_wanted(now + FILES_WAIT * 2), None);
        assert!(a.suggestions().is_empty());
    }

    #[test]
    fn esc_dismisses_the_reply_list_then_closes_the_peek() {
        let (mut a, now) = (peeking(), Instant::now());
        type_text(&mut a, "/tid", now);
        assert!(!a.suggestions().is_empty());
        a.handle_key(key(KeyCode::Esc), now);
        assert!(a.peek, "the list goes, the peek stays");
        assert!(a.suggestions().is_empty());
        assert_eq!(a.reply.text, "/tid");
        a.handle_key(key(KeyCode::Esc), now);
        assert!(!a.peek);
        // Back in the prompt, `@` still offers repos and machines.
        type_text(&mut a, "@", now);
        assert_eq!(texts(&a), ["@app", "@a", "@b"]);
        assert_eq!(a.files_wanted(now + FILES_WAIT * 2), None);
    }

    #[test]
    fn enter_without_a_list_sends_the_reply_and_space_still_closes() {
        let (mut a, now) = (peeking(), Instant::now());
        type_text(&mut a, "go on", now);
        assert!(a.suggestions().is_empty());
        match a.handle_key(key(KeyCode::Enter), now) {
            Action::Reply(s, text, _, _) => {
                assert_eq!(s.info.session_id, "1");
                assert_eq!(text, "go on");
            }
            other => panic!("{other:?}"),
        }
        // Enter on a command typed out in full sends it.
        type_text(&mut a, "/tidy", now);
        assert!(matches!(
            a.handle_key(key(KeyCode::Enter), now),
            Action::Reply(..)
        ));
        a.handle_key(key(KeyCode::Char(' ')), now);
        assert!(!a.peek, "space on an empty reply closes the peek");
    }

    #[test]
    fn a_new_session_is_selected_once_listed() {
        let (mut a, now) = (app(), Instant::now());
        a.select_when_listed("b".into(), "job-new".into(), now);
        assert_ne!(a.selected, sid("new"));
        let mut snap = a.snap.clone();
        let mut s = sess("new", "fresh", SessionState::Working, 9);
        s.machine = "b".into();
        snap.sessions.push(s);
        a.set_snapshot(snap);
        assert_eq!(a.selected, sid("new"));
    }

    #[test]
    fn arrows_move_between_the_lines_of_a_prompt_before_the_list() {
        let (mut a, now) = (app(), Instant::now());
        a.select(&RowId::session("3"));
        a.paste("first line\nsecond", now);
        // On the last line: ↑ moves the cursor up, keeping its column; the list stays.
        a.handle_key(key(KeyCode::Up), now);
        assert_eq!((a.input.cursor, a.selected.clone()), (6, sid("3")));
        // On the first line ↑ moves the list, as Claude Code's goes to its history.
        a.handle_key(key(KeyCode::Up), now);
        assert_eq!(a.selected, sid("2"));
        assert_eq!(a.input.cursor, 6);
        a.handle_key(key(KeyCode::Down), now);
        assert_eq!((a.input.cursor, a.selected.clone()), (17, sid("2")));
        a.handle_key(key(KeyCode::Down), now);
        assert_eq!(a.selected, sid("3"));
        // Shift+↑ still reorders and ctrl+↑ still jumps groups, text or not.
        assert!(matches!(
            a.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT), now),
            Action::Reorder(_)
        ));
        assert_eq!(a.input.cursor, 17);
    }

    #[test]
    fn arrows_follow_wrapped_rows_and_a_single_row_leaves_them_to_the_list() {
        let (mut a, now) = (app(), Instant::now());
        a.width = 15; // 12 characters a row
        a.select(&RowId::session("3"));
        type_text(&mut a, "fix the slow login", now);
        a.handle_key(key(KeyCode::Up), now);
        assert_eq!(a.selected, sid("3"));
        // `fix the ` / `slow login`: from column 10 of row two to the end of row one.
        assert_eq!(a.input.cursor, 7);
        // Wide enough for one row: ↑/↓ are the list's again.
        a.width = 80;
        a.handle_key(key(KeyCode::End), now);
        a.handle_key(key(KeyCode::Up), now);
        assert_eq!(a.selected, sid("2"));
    }

    #[test]
    fn arrows_move_in_a_multi_line_reply_and_completions_keep_them() {
        let (mut a, now) = (app(), Instant::now());
        a.select(&RowId::session("2"));
        a.handle_key(key(KeyCode::Char(' ')), now);
        assert!(a.peek);
        a.paste("yes\nand ship it", now);
        a.handle_key(key(KeyCode::Up), now);
        assert_eq!((a.reply.cursor, a.selected.clone()), (3, sid("2")));
        a.handle_key(key(KeyCode::Down), now);
        assert_eq!(a.reply.cursor, 7);
        a.handle_key(key(KeyCode::Down), now);
        assert_eq!(a.selected, sid("3"), "the last line hands ↓ to the list");
        assert!(a.peek);

        // Completions shown: ↑/↓ pick among them, even in a multi-line prompt.
        let (mut a, now) = (app(), Instant::now());
        a.paste("check this\n@", now);
        assert!(!a.suggestions().is_empty());
        let cursor = a.input.cursor;
        a.handle_key(key(KeyCode::Down), now);
        assert_eq!((a.sugg_index, a.input.cursor), (1, cursor));
    }

    #[test]
    fn with_the_peek_open_moving_skips_group_headers() {
        let (mut a, now) = (app(), Instant::now());
        // The last "Needs input" session, then down: the next group's first session.
        a.selected = sid("1");
        a.handle_key(key(KeyCode::Char(' ')), now);
        assert!(a.peek);
        a.handle_key(key(KeyCode::Down), now);
        assert!(a.peek, "the peek stays open");
        assert_eq!(a.selected, sid("2"));
        a.handle_key(key(KeyCode::Up), now);
        assert_eq!(a.selected, sid("1"));
        // At the top there's only a header above: stay put.
        a.handle_key(key(KeyCode::Up), now);
        assert_eq!(a.selected, sid("1"));
        assert!(a.peek);
    }

    #[test]
    fn shift_moves_a_pinned_session_within_its_machines_pin_list() {
        let (mut a, now) = (app(), Instant::now());
        let mut snap = a.snap.clone();
        for (id, order) in [("2", 0), ("3", 1)] {
            let s = snap
                .sessions
                .iter_mut()
                .find(|s| s.info.session_id == id)
                .unwrap();
            s.info.pinned = true;
            s.info.pin_order = Some(order);
        }
        a.set_snapshot(snap);
        a.selected = sid("2");
        let act = a.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT), now);
        assert!(
            matches!(act, Action::MovePin(ref s, 1) if s.info.session_id == "2"),
            "{act:?}"
        );
        // Shown in its new place at once, still selected.
        let pinned: Vec<String> = a
            .items()
            .into_iter()
            .filter_map(|(id, _)| id.session_id().map(str::to_owned))
            .filter(|id| id == "2" || id == "3")
            .collect();
        assert_eq!(pinned, ["3", "2"]);
        assert_eq!(a.selected, sid("2"));
    }

    #[test]
    fn pins_on_different_machines_swap_when_the_server_keeps_their_order() {
        let (mut a, now) = (app(), Instant::now());
        let mut snap = a.snap.clone();
        let mut pins = Vec::new();
        for (order, s) in snap.sessions.iter_mut().take(2).enumerate() {
            s.machine = format!("mini-{order}");
            s.info.pinned = true;
            s.info.pin_order = Some(order as u32);
            pins.push(s.info.session_id.clone());
        }
        a.set_snapshot(snap.clone());
        a.selected = sid(&pins[0]);
        let down = KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT);
        assert_eq!(a.handle_key(down, now), Action::None, "an older server");
        snap.server_capabilities = vec![server_capability::PIN_ORDER.into()];
        a.set_snapshot(snap);
        let act = a.handle_key(down, now);
        assert!(
            matches!(act, Action::MovePin(ref s, 1) if s.info.session_id == pins[0]),
            "{act:?}"
        );
    }

    #[test]
    fn ctrl_j_adds_a_line() {
        let (mut a, now) = (app(), Instant::now());
        type_text(&mut a, "a", now);
        a.handle_key(ctrl('j'), now);
        type_text(&mut a, "b", now);
        assert_eq!(a.input.text, "a\nb");
    }

    #[test]
    fn find_filters_the_list_enter_opens_and_esc_restores_it() {
        let (mut a, now) = (app(), Instant::now());
        a.handle_key(ctrl('f'), now);
        type_text(&mut a, "s:work n:w2", now);
        assert_eq!(a.selected, sid("3"));
        assert_eq!(a.session_ids(), ["3"]);
        assert!(
            matches!(a.handle_key(key(KeyCode::Enter), now), Action::Attach(s) if s.info.session_id == "3")
        );
        a.handle_key(key(KeyCode::Esc), now);
        assert!(!a.finding);
        assert_eq!(a.session_ids().len(), 3);
    }

    #[test]
    fn dispatch_resolves_repo_and_machine() {
        let (mut a, now) = (app(), Instant::now());
        type_text(&mut a, "fix the login @b", now);
        let act = a.handle_key(key(KeyCode::Enter), now);
        let client_ref = format!("{}-1", a.ref_prefix);
        assert_eq!(
            act,
            Action::Dispatch {
                repo: "app".into(),
                subdir: None,
                name: "fix the login".into(),
                prompt: "fix the login".into(),
                machine: Some("b".into()),
                attach: false,
                images: vec![],
                client_ref,
                profile: None,
            }
        );
        assert!(a.input.is_empty());
        type_text(&mut a, "again", now);
        let alt = KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT);
        assert!(matches!(
            a.handle_key(alt, now),
            Action::Dispatch { attach: true, .. }
        ));
    }

    #[test]
    fn dispatch_without_a_unique_repo_explains() {
        let (mut a, now) = (app(), Instant::now());
        a.snap.machines[1].repos.push(Repo {
            name: "web".into(),
            path: String::new(),
            project: None,
        });
        type_text(&mut a, "do it", now);
        assert_eq!(a.handle_key(key(KeyCode::Enter), now), Action::None);
        let st = a.status_now(now).unwrap();
        assert!(st.error && st.text.contains("app, web"), "{}", st.text);
        assert_eq!(a.input.text, "do it");
    }

    #[test]
    fn a_named_machine_with_no_repo_starts_in_a_new_folder() {
        let (mut a, now) = (app(), Instant::now());
        let names: Vec<String> = a.snap.machines.iter().map(|m| m.name.clone()).collect();
        let m = names[1].clone();
        a.snap.machines[1].repos.push(Repo {
            name: "web".into(),
            path: String::new(),
            project: None,
        });
        // A server too old for folders: said before anything else.
        type_text(&mut a, &format!("@{m} @home sketch"), now);
        assert_eq!(a.handle_key(key(KeyCode::Enter), now), Action::None);
        let st = a.status_now(now).unwrap();
        assert_eq!(
            st.text,
            "the fleet server is too old for no-project sessions: update it"
        );
        a.snap
            .server_capabilities
            .push(crate::fleet::proto::server_capability::HOME_FOLDER.into());
        // A machine too old to make folders: Enter keeps the prompt and says why.
        assert_eq!(a.handle_key(key(KeyCode::Enter), now), Action::None);
        let st = a.status_now(now).unwrap();
        assert!(st.text.contains("without a project"), "{}", st.text);
        a.input.clear();
        a.snap.machines[1]
            .capabilities
            .push(crate::fleet::proto::capability::HOME_FOLDER.into());
        type_text(&mut a, &format!("@{m} sketch an idea"), now);
        match a.handle_key(key(KeyCode::Enter), now) {
            Action::Dispatch {
                repo,
                machine,
                prompt,
                ..
            } => {
                assert_eq!(repo, super::super::model::FOLDER);
                assert_eq!(machine.as_deref(), Some(m.as_str()));
                assert_eq!(prompt, "sketch an idea");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn pending_attach_waits_for_the_session() {
        let (mut a, t0) = (app(), Instant::now());
        a.attach_when_listed("a".into(), "job-9".into(), t0);
        assert!(a.take_pending_attach(t0).is_none());
        let mut snap = a.snap.clone();
        snap.sessions
            .push(sess("9", "new", SessionState::Working, 9));
        a.set_snapshot(snap);
        assert_eq!(a.take_pending_attach(t0).unwrap().info.session_id, "9");
        assert!(a.take_pending_attach(t0).is_none());
        a.attach_when_listed("a".into(), "nope".into(), t0);
        assert!(a
            .take_pending_attach(t0 + ATTACH_WAIT + Duration::from_secs(1))
            .is_none());
        assert!(a.pending_attach.is_none());
    }

    /// Start a session from the prompt: its `client_ref` and starting row id.
    fn start(a: &mut App, text: &str, t0: Instant) -> (String, String) {
        type_text(a, text, t0);
        let Action::Dispatch { client_ref, .. } = a.handle_key(key(KeyCode::Enter), t0) else {
            panic!("no dispatch");
        };
        let id = format!("{STARTING_ID}{client_ref}");
        (client_ref, id)
    }

    fn real(id: &str, job: &str, machine: &str) -> FleetSession {
        let mut s = sess(id, "fix the login", SessionState::Working, 9);
        s.info.job_id = job.into();
        s.machine = machine.into();
        s
    }

    fn answer(row: Option<FleetSession>, attach: bool) -> Option<Started> {
        Some(Started {
            machine: "b".into(),
            job_id: "job-9".into(),
            session_id: Some("9".into()),
            row,
            attach,
        })
    }

    /// The snapshot as the server sends it: without starting rows.
    fn served(a: &App, extra: Vec<FleetSession>) -> Snapshot {
        let mut snap = a.snap.clone();
        snap.sessions.retain(|s| {
            !is_starting(&s.info.session_id)
                && !extra.iter().any(|x| x.info.session_id == s.info.session_id)
        });
        snap.sessions.extend(extra);
        snap
    }

    fn count(a: &App, id: &str) -> usize {
        a.snap
            .sessions
            .iter()
            .filter(|s| s.info.session_id == id)
            .count()
    }

    fn rows(a: &App) -> usize {
        a.snap.sessions.len()
    }

    #[test]
    fn a_new_session_is_listed_and_selected_at_once_and_right_opens_it_once_started() {
        let (mut a, t0) = (app(), Instant::now());
        let before = rows(&a);
        let (cref, id) = start(&mut a, "fix the login @b", t0);
        assert_eq!(a.selected, sid(&id));
        let row = a.selected_session().unwrap().clone();
        assert_eq!(
            (row.machine.as_str(), row.info.name.as_str()),
            ("b", "fix the login")
        );
        // A snapshot from before the agent answered keeps the row.
        a.set_snapshot(served(&a, vec![]));
        assert_eq!(a.selected, sid(&id));
        assert_eq!(a.handle_key(key(KeyCode::Right), t0), Action::None);
        // An older agent: the answer has no row, so it opens once listed.
        a.started(&cref, answer(None, false), t0);
        assert!(a.take_pending_attach(t0).is_none());
        a.set_snapshot(served(&a, vec![real("9", "job-9", "b")]));
        assert_eq!(a.take_pending_attach(t0).unwrap().info.session_id, "9");
        assert_eq!(count(&a, &id), 0);
        assert_eq!(rows(&a), before + 1);
        assert_eq!(a.selected, sid("9"));
    }

    #[test]
    fn a_session_listed_before_its_answer_is_one_row_matched_by_its_ref() {
        let (mut a, t0) = (app(), Instant::now());
        let before = rows(&a);
        let (cref, id) = start(&mut a, "fix the login @b", t0);
        // The agent's report lists the session (carrying the ref) before the dispatch answers.
        let mut s = real("9", "job-9", "b");
        s.info.client_ref = Some(cref.clone());
        a.set_snapshot(served(&a, vec![s.clone()]));
        assert_eq!(count(&a, &id), 0, "the placeholder is gone");
        assert_eq!(rows(&a), before + 1);
        assert_eq!(a.selected, sid("9"), "the cursor followed it");
        // The answer, arriving later, adds nothing.
        a.started(&cref, answer(Some(s.clone()), false), t0);
        assert_eq!(rows(&a), before + 1);
        a.set_snapshot(served(&a, vec![s]));
        assert_eq!(rows(&a), before + 1);
        assert!(a.take_pending_attach(t0).is_none());
    }

    #[test]
    fn a_session_reported_before_its_answer_without_a_ref_is_one_row() {
        // The agent's jobs-folder watcher reports the session while `claude --bg` is still
        // running: it has no job id yet, so the row carries no ref. It is the placeholder's row
        // (same machine and name, new since the start), never a second one.
        for attach in [false, true] {
            let (mut a, t0) = (app(), Instant::now());
            let before = rows(&a);
            type_text(&mut a, "fix the login @b", t0);
            let enter = if attach {
                KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)
            } else {
                key(KeyCode::Enter)
            };
            let Action::Dispatch { client_ref, .. } = a.handle_key(enter, t0) else {
                panic!("no dispatch");
            };
            let id = format!("{STARTING_ID}{client_ref}");
            let s = real("9", "job-9", "b");
            a.set_snapshot(served(&a, vec![s.clone()]));
            assert_eq!(count(&a, &id), 0, "the placeholder is gone");
            assert_eq!(rows(&a), before + 1);
            assert_eq!(a.selected, sid("9"), "the cursor followed it");
            // The answer, then the tagged report, add nothing; an open happens once.
            let mut tagged = s.clone();
            tagged.info.client_ref = Some(client_ref.clone());
            a.started(&client_ref, answer(Some(tagged.clone()), attach), t0);
            assert_eq!(rows(&a), before + 1);
            assert_eq!(a.take_pending_attach(t0).is_some(), attach);
            a.set_snapshot(served(&a, vec![tagged]));
            assert_eq!(rows(&a), before + 1);
            assert!(a.take_pending_attach(t0).is_none());
        }
    }

    #[test]
    fn an_answer_before_the_report_is_one_row_at_every_step() {
        let (mut a, t0) = (app(), Instant::now());
        let before = rows(&a);
        let (cref, id) = start(&mut a, "fix the login @b", t0);
        let mut s = real("9", "job-9", "b");
        s.info.client_ref = Some(cref.clone());
        a.started(&cref, answer(Some(s.clone()), false), t0);
        assert_eq!(rows(&a), before + 1);
        // A snapshot from before the answer reached the server.
        a.set_snapshot(served(&a, vec![]));
        assert_eq!((rows(&a), count(&a, &id)), (before + 1, 1));
        // The server's provisional row (tagged), then a report without the ref.
        a.set_snapshot(served(&a, vec![s.clone()]));
        assert_eq!((rows(&a), count(&a, &id)), (before + 1, 0));
        a.set_snapshot(served(&a, vec![real("9", "job-9", "b")]));
        assert_eq!(rows(&a), before + 1);
        assert_eq!(a.selected, sid("9"));
    }

    #[test]
    fn a_provisional_row_before_the_report_is_one_row() {
        let (mut a, t0) = (app(), Instant::now());
        let before = rows(&a);
        let (cref, id) = start(&mut a, "fix the login @b", t0);
        // The server lists the answer's row before the view has the answer itself.
        let mut s = real("9", "job-9", "b");
        s.info.client_ref = Some(cref.clone());
        a.set_snapshot(served(&a, vec![s.clone()]));
        assert_eq!((rows(&a), count(&a, &id)), (before + 1, 0));
        a.started(&cref, answer(Some(s.clone()), false), t0);
        assert_eq!(rows(&a), before + 1);
        a.set_snapshot(served(&a, vec![s]));
        assert_eq!(rows(&a), before + 1);
        assert_eq!(a.selected, sid("9"));
    }

    #[test]
    fn two_starts_reported_before_their_answers_each_get_their_own_row() {
        let (mut a, t0) = (app(), Instant::now());
        let before = rows(&a);
        let (r1, id1) = start(&mut a, "first @b", t0);
        let (r2, id2) = start(&mut a, "second @b", t0);
        let named = |id: &str, name: &str| {
            let mut s = real(id, &format!("job-{id}"), "b");
            s.info.name = name.into();
            s
        };
        // The second is reported first, untagged: it takes the second's row only.
        a.set_snapshot(served(&a, vec![named("n2", "second")]));
        assert_eq!((count(&a, &id1), count(&a, &id2)), (1, 0));
        assert_eq!(rows(&a), before + 2);
        a.set_snapshot(served(
            &a,
            vec![named("n2", "second"), named("n1", "first")],
        ));
        assert_eq!((count(&a, &id1), count(&a, &id2)), (0, 0));
        assert_eq!(rows(&a), before + 2);
        for (r, id) in [(&r1, "n1"), (&r2, "n2")] {
            let n = &a.snap.sessions.iter().find(|s| s.info.session_id == id);
            let new = Started {
                job_id: format!("job-{id}"),
                session_id: Some(id.into()),
                row: n.cloned(),
                ..answer(None, false).unwrap()
            };
            a.started(r, Some(new), t0);
            assert_eq!(rows(&a), before + 2);
        }
    }

    #[test]
    fn two_starts_with_the_same_name_take_one_session_each() {
        let (mut a, t0) = (app(), Instant::now());
        let before = rows(&a);
        let (_, id1) = start(&mut a, "fix the login @b", t0);
        let (_, id2) = start(&mut a, "fix the login @b", t0);
        let one = real("n1", "job-n1", "b");
        a.set_snapshot(served(&a, vec![one.clone()]));
        assert_eq!((count(&a, &id1), count(&a, &id2)), (0, 1));
        assert_eq!(rows(&a), before + 2);
        // The same session in the next snapshot is still the first start's only.
        a.set_snapshot(served(&a, vec![one.clone()]));
        assert_eq!((count(&a, &id1), count(&a, &id2)), (0, 1));
        a.set_snapshot(served(&a, vec![one, real("n2", "job-n2", "b")]));
        assert_eq!((count(&a, &id1), count(&a, &id2)), (0, 0));
        assert_eq!(rows(&a), before + 2);
    }

    #[test]
    fn a_session_listed_before_the_start_or_named_otherwise_is_not_taken() {
        let (mut a, t0) = (app(), Instant::now());
        let mut old = real("old", "job-old", "b");
        old.info.name = "fix the login".into();
        a.set_snapshot(served(&a, vec![old.clone()]));
        let before = rows(&a);
        let (cref, id) = start(&mut a, "fix the login @b", t0);
        let mut other = real("x", "job-x", "b");
        other.info.name = "something else".into();
        let mut elsewhere = real("y", "job-y", "c");
        elsewhere.info.name = "fix the login".into();
        let mut theirs = real("z", "job-z", "b");
        theirs.info.client_ref = Some("someone-else".into());
        a.set_snapshot(served(&a, vec![old, other, elsewhere, theirs]));
        assert_eq!(count(&a, &id), 1, "the placeholder stays");
        assert_eq!(rows(&a), before + 4);
        a.started(&cref, None, t0);
        assert_eq!(count(&a, &id), 0);
    }

    #[test]
    fn start_and_open_opens_the_answered_session_before_it_is_listed() {
        let (mut a, t0) = (app(), Instant::now());
        type_text(&mut a, "fix the login @b", t0);
        let alt = KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT);
        let Action::Dispatch {
            client_ref, attach, ..
        } = a.handle_key(alt, t0)
        else {
            panic!("no dispatch");
        };
        assert!(attach);
        let s = real("9", "job-9", "b");
        a.started(&client_ref, answer(Some(s.clone()), true), t0);
        assert_eq!(a.take_pending_attach(t0), Some(s.clone()));
        assert!(a.take_pending_attach(t0).is_none(), "opened once");
        // → on a starting row whose answer has come opens it at once too.
        let (cref, id) = start(&mut a, "another @b", t0);
        let mut other = real("10", "job-10", "b");
        other.info.name = "another".into();
        a.started(
            &cref,
            Some(Started {
                job_id: "job-10".into(),
                session_id: Some("10".into()),
                row: Some(other.clone()),
                ..answer(None, false).unwrap()
            }),
            t0,
        );
        assert_eq!(a.selected, sid(&id));
        assert_eq!(a.handle_key(key(KeyCode::Right), t0), Action::Attach(other));
    }

    #[test]
    fn right_then_answer_then_listed_opens_once() {
        let (mut a, t0) = (app(), Instant::now());
        let (cref, id) = start(&mut a, "fix the login @b", t0);
        assert_eq!(a.selected, sid(&id));
        assert_eq!(a.handle_key(key(KeyCode::Right), t0), Action::None);
        let mut s = real("9", "job-9", "b");
        s.info.client_ref = Some(cref.clone());
        a.started(&cref, answer(Some(s.clone()), false), t0);
        assert_eq!(a.take_pending_attach(t0), Some(s.clone()));
        // The user leaves the session; the snapshot listing it opens nothing more.
        a.set_snapshot(served(&a, vec![s.clone()]));
        assert!(a.take_pending_attach(t0).is_none());
        a.set_snapshot(served(&a, vec![s]));
        assert!(a.take_pending_attach(t0).is_none());
    }

    #[test]
    fn start_and_open_then_right_before_the_answer_opens_once() {
        let (mut a, t0) = (app(), Instant::now());
        type_text(&mut a, "fix the login @b", t0);
        let alt = KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT);
        let Action::Dispatch { client_ref, .. } = a.handle_key(alt, t0) else {
            panic!("no dispatch");
        };
        assert_eq!(a.handle_key(key(KeyCode::Right), t0), Action::None);
        let mut s = real("9", "job-9", "b");
        s.info.client_ref = Some(client_ref.clone());
        a.started(&client_ref, answer(Some(s.clone()), true), t0);
        assert_eq!(a.take_pending_attach(t0), Some(s.clone()));
        a.set_snapshot(served(&a, vec![s]));
        assert!(a.take_pending_attach(t0).is_none());
    }

    #[test]
    fn right_after_an_answer_without_a_row_opens_once_listed() {
        let (mut a, t0) = (app(), Instant::now());
        let (cref, _) = start(&mut a, "fix the login @b", t0);
        a.started(&cref, answer(None, false), t0);
        assert_eq!(a.handle_key(key(KeyCode::Right), t0), Action::None);
        assert!(a.take_pending_attach(t0).is_none());
        let s = real("9", "job-9", "b");
        a.set_snapshot(served(&a, vec![s.clone()]));
        assert_eq!(a.take_pending_attach(t0), Some(s.clone()));
        a.set_snapshot(served(&a, vec![s]));
        assert!(a.take_pending_attach(t0).is_none());
    }

    #[test]
    fn two_sessions_started_together_each_keep_their_own_row() {
        let (mut a, t0) = (app(), Instant::now());
        let before = rows(&a);
        let (r1, id1) = start(&mut a, "first @b", t0);
        let (r2, id2) = start(&mut a, "second @b", t0);
        assert_ne!(r1, r2);
        assert_eq!(rows(&a), before + 2);
        assert_eq!(a.selected, sid(&id2));
        // The second answers first; the first's placeholder stays.
        a.started(
            &r2,
            Some(Started {
                job_id: "job-2".into(),
                session_id: Some("new-2".into()),
                ..answer(None, false).unwrap()
            }),
            t0,
        );
        a.set_snapshot(served(&a, vec![real("new-2", "job-2", "b")]));
        assert_eq!((count(&a, &id1), count(&a, &id2)), (1, 0));
        assert_eq!(rows(&a), before + 2);
        a.started(&r1, None, t0);
        assert_eq!(count(&a, &id1), 0);
        assert_eq!(rows(&a), before + 1);
    }

    #[test]
    fn a_session_that_never_lists_stops_the_wait_with_a_message() {
        let (mut a, t0) = (app(), Instant::now());
        let (cref, _) = start(&mut a, "fix it @b", t0);
        a.started(&cref, answer(None, true), t0);
        assert!(a.take_pending_attach(t0 + Duration::from_secs(9)).is_none());
        assert!(
            a.pending_attach.is_some(),
            "still waiting after the old 8 s"
        );
        let late = t0 + ATTACH_WAIT + Duration::from_secs(1);
        assert!(a.take_pending_attach(late).is_none());
        assert!(a.pending_attach.is_none());
        let st = a.status_now(late).unwrap();
        assert!(
            st.error && st.text.contains("not listed yet"),
            "{}",
            st.text
        );
    }

    #[test]
    fn a_session_that_could_not_start_drops_its_row() {
        let (mut a, t0) = (app(), Instant::now());
        let (cref, id) = start(&mut a, "fix it @b", t0);
        a.started(&cref, None, t0);
        assert_eq!(count(&a, &id), 0);
        assert_ne!(a.selected, sid(&id));
    }

    fn alt(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::ALT)
    }

    const SIZE: Rect = Rect {
        x: 0,
        y: 0,
        width: 100,
        height: 30,
    };

    #[test]
    fn selection_follows_the_session_across_reorders() {
        let (mut a, now) = (app(), Instant::now());
        a.select(&RowId::session("2"));
        assert_eq!(a.selected, sid("2"));
        let mut snap = a.snap.clone();
        // "3" becomes the newest working session: "2" moves down the list.
        snap.sessions[2].info.started_at = Some(99);
        a.set_snapshot(snap);
        assert_eq!(a.selected, sid("2"));
        a.handle_key(key(KeyCode::Up), now);
        assert_eq!(a.selected, sid("3"));
    }

    #[test]
    fn the_cursor_follows_a_job_only_from_the_session_it_is_on() {
        let mut a = app();
        // Picked "1" when the last snapshot came, then moved to "2".
        a.select(&RowId::session("1"));
        a.set_snapshot(a.snap.clone());
        a.select(&RowId::session("2"));
        // "2" filtered out, or hidden: "1"'s job is no reason to go back to "1".
        assert_eq!(a.same_job(&a.items()), None);
        // On "1" and "1" re-listed under a new id: followed.
        a.select(&RowId::session("1"));
        a.set_snapshot(a.snap.clone());
        let mut snap = a.snap.clone();
        let s = snap
            .sessions
            .iter_mut()
            .find(|s| s.info.session_id == "1")
            .unwrap();
        s.info.session_id = "1-resumed".into();
        a.set_snapshot(snap.clone());
        assert_eq!(a.selected, sid("1-resumed"));
        // Never onto a session being removed.
        a.set_snapshot(a.snap.clone());
        let s = snap
            .sessions
            .iter_mut()
            .find(|s| s.info.session_id == "1-resumed")
            .unwrap();
        s.info.session_id = "1-again".into();
        a.pending.removed.insert("1-again".into(), Instant::now());
        a.set_snapshot(snap);
        assert_ne!(a.selected, sid("1-again"));
    }

    #[test]
    fn removing_the_selected_session_selects_its_neighbour() {
        let (mut a, _) = (app(), Instant::now());
        a.select(&RowId::session("2"));
        let without = |a: &App, id: &str| {
            let mut snap = a.snap.clone();
            snap.sessions.retain(|s| s.info.session_id != id);
            snap
        };
        // Middle one gone: the one that slid into its place.
        let snap = without(&a, "2");
        a.set_snapshot(snap);
        assert_eq!(a.selected, sid("3"));
        // Last one gone: the previous one.
        let snap = without(&a, "3");
        a.set_snapshot(snap);
        assert_eq!(a.selected, sid("1"));
        let snap = without(&a, "1");
        a.set_snapshot(snap);
        assert_eq!(a.selected, None);
    }

    #[test]
    fn alt_and_ctrl_arrows_jump_between_group_headers() {
        let (mut a, now) = (app(), Instant::now());
        let needs = RowId::Header(GroupKey::State(Group::NeedsInput));
        a.handle_key(alt(KeyCode::Down), now);
        assert_eq!(a.selected, Some(working()));
        a.handle_key(alt(KeyCode::Down), now);
        assert_eq!(a.selected, Some(working()), "last header: stays");
        a.select(&RowId::session("3"));
        a.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL), now);
        assert_eq!(a.selected, Some(working()), "own header first");
        a.handle_key(alt(KeyCode::Up), now);
        assert_eq!(a.selected, Some(needs.clone()));
        a.handle_key(alt(KeyCode::Up), now);
        assert_eq!(a.selected, Some(needs));
        // Works the same with a group folded.
        a.handle_key(key(KeyCode::Enter), now);
        a.handle_key(alt(KeyCode::Down), now);
        assert_eq!(a.selected, Some(working()));
    }

    #[test]
    fn page_keys_and_alt_digits_move_and_open() {
        let (mut a, now) = (app(), Instant::now());
        a.page = 2;
        a.handle_key(key(KeyCode::PageDown), now);
        assert_eq!(a.selected, sid("2"));
        a.handle_key(key(KeyCode::PageUp), now);
        assert_eq!(a.selected, sid("1"));
        assert!(matches!(
            a.handle_key(alt(KeyCode::Char('2')), now),
            Action::Attach(s) if s.info.session_id == "2"
        ));
        assert_eq!(a.selected, sid("2"));
        assert_eq!(a.handle_key(alt(KeyCode::Char('9')), now), Action::None);
    }

    #[test]
    fn ctrl_t_pins_at_once_and_a_refusal_unpins() {
        let (mut a, now) = (app(), Instant::now());
        a.select(&RowId::session("2"));
        let act = a.handle_key(ctrl('t'), now);
        assert!(matches!(&act, Action::Pin(s, true) if s.info.session_id == "2"));
        assert!(a.snap.sessions[1].info.pinned);
        assert_eq!(a.session_ids()[0], "2", "pinned goes to the top group");
        assert_eq!(a.selected, sid("2"), "the cursor follows it");
        // A snapshot from before the server saw the pin does not undo it.
        let stale = Snapshot {
            machines: a.snap.machines.clone(),
            sessions: {
                let mut v = a.snap.sessions.clone();
                v[1].info.pinned = false;
                v
            },
            ..Default::default()
        };
        a.set_snapshot(stale);
        assert!(a.snap.sessions[1].info.pinned);
        assert_eq!(a.selected, sid("2"));
        a.change_failed("2");
        assert!(!a.snap.sessions[1].info.pinned);
        let act = a.handle_key(ctrl('t'), now);
        assert!(matches!(act, Action::Pin(_, true)));
        a.handle_key(ctrl('t'), now);
        assert!(!a.snap.sessions[1].info.pinned);
    }

    #[test]
    fn alt_a_tags_and_untags_and_automated_starts_folded() {
        let (mut a, now) = (app(), Instant::now());
        a.snap.server_capabilities = vec!["automated".into()];
        a.select(&RowId::session("2"));
        let act = a.handle_key(alt(KeyCode::Char('a')), now);
        assert!(matches!(&act, Action::Automated(s, true) if s.info.session_id == "2"));
        assert!(!a.session_ids().contains(&"2".to_owned()), "folded away");
        assert_ne!(a.selected, sid("2"));
        // A snapshot from before the server saw the tag does not undo it; a refusal does.
        let mut stale = a.snap.clone();
        stale.sessions[1].info.automated = None;
        a.set_snapshot(stale);
        assert!(a.snap.sessions[1].info.automated.is_some());
        a.change_failed("2");
        assert!(a.session_ids().contains(&"2".to_owned()));
        // Unfolded, the same key untags it, and a refusal then keeps its hold.
        let held = crate::fleet::proto::Automated {
            waiting_on: Some("chat".into()),
            ..Default::default()
        };
        a.snap.sessions[1].info.automated = Some(held.clone());
        a.select(&RowId::Header(GroupKey::State(Group::Automated)));
        a.handle_key(key(KeyCode::Enter), now);
        a.select(&RowId::session("2"));
        let act = a.handle_key(alt(KeyCode::Char('a')), now);
        assert!(matches!(&act, Action::Automated(_, false)));
        assert_eq!(a.snap.sessions[1].info.automated, None);
        a.change_failed("2");
        assert_eq!(a.snap.sessions[1].info.automated, Some(held));
    }

    #[test]
    fn alt_a_on_an_older_server_says_it_needs_a_newer_one() {
        let (mut a, now) = (app(), Instant::now());
        a.select(&RowId::session("2"));
        assert_eq!(a.handle_key(alt(KeyCode::Char('a')), now), Action::None);
        assert!(a.snap.sessions[1].info.automated.is_none());
        let said = a.status.as_ref().unwrap();
        assert!(said.error && said.text.contains("update pooltime there"));
    }

    #[test]
    fn input_editing_keys() {
        let (mut a, now) = (app(), Instant::now());
        type_text(&mut a, "fix the login bug", now);
        a.handle_key(alt(KeyCode::Backspace), now);
        assert_eq!(a.input.text, "fix the login ");
        a.handle_key(ctrl('w'), now);
        assert_eq!(a.input.text, "fix the ");
        a.handle_key(key(KeyCode::Left), now);
        a.handle_key(key(KeyCode::Char('X')), now);
        assert_eq!(a.input.text, "fix theX ");
        a.handle_key(alt(KeyCode::Char('b')), now);
        a.handle_key(ctrl('k'), now);
        assert_eq!(a.input.text, "fix ");
        a.handle_key(ctrl('y'), now);
        assert_eq!(a.input.text, "fix theX ");
        a.handle_key(ctrl('a'), now);
        a.handle_key(alt(KeyCode::Char('f')), now);
        a.handle_key(key(KeyCode::Char('!')), now);
        assert_eq!(a.input.text, "fix! theX ");
        a.handle_key(key(KeyCode::Home), now);
        a.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT), now);
        assert_eq!(a.input.cursor, 4);
        a.handle_key(ctrl('e'), now);
        a.handle_key(ctrl('u'), now);
        assert!(a.input.is_empty());
        a.handle_key(ctrl('y'), now);
        assert_eq!(a.input.text, "fix! theX ");
        // Esc twice clears; Ctrl+Y brings it back.
        a.handle_key(key(KeyCode::Esc), now);
        a.handle_key(key(KeyCode::Esc), now);
        assert!(a.input.is_empty());
        a.handle_key(ctrl('y'), now);
        assert_eq!(a.input.text, "fix! theX ");
    }

    #[test]
    fn home_and_end_edit_only_when_there_is_text() {
        let (mut a, now) = (app(), Instant::now());
        a.handle_key(key(KeyCode::End), now);
        assert_eq!(a.selected, sid("3"));
        type_text(&mut a, "abc", now);
        a.handle_key(key(KeyCode::Home), now);
        assert_eq!(a.input.cursor, 0);
        assert_eq!(a.selected, sid("3"));
        a.handle_key(key(KeyCode::Right), now);
        assert_eq!(a.input.cursor, 1);
    }

    #[test]
    fn find_box_edits_like_the_input() {
        let (mut a, now) = (app(), Instant::now());
        a.handle_key(ctrl('f'), now);
        type_text(&mut a, "w1 zzz", now);
        a.handle_key(ctrl('w'), now);
        assert_eq!(a.filter_text.text, "w1 ");
        assert_eq!(a.selected, sid("2"));
        a.handle_key(key(KeyCode::Right), now);
        assert!(a.finding);
    }
}
