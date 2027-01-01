//! What the list shows: grouping, ordering, filters, glyphs, ages and the new-session input.

use std::collections::{HashMap, HashSet};
use unicode_width::UnicodeWidthStr;

use serde::{Deserialize, Serialize};

use crate::fleet::proto::valid_github_project;
use crate::fleet::proto::{
    ActivityKind, CommandInfo, FleetSession, MachineInfo, MachineLocation, MoveStep, Moving,
    PrInfo, SessionInfo, SessionState, Snapshot, UpdateProblem, With,
};
pub use crate::fleet::server::covers::asks;
use crate::fleet::server::push::watch::flag_blocks;

/// What a respawn's answer says.
pub fn respawn_words(r: &crate::fleet::proto::CommandResult) -> &'static str {
    use crate::fleet::proto::model_change;
    match r.model_change.as_deref() {
        Some(model_change::AFTER_TURN) => "respawns when its work ends",
        Some(model_change::NEXT_START) => {
            "not running; its next message starts it on the installed Claude Code"
        }
        _ => "respawned",
    }
}

/// The line saying a session runs an older Claude Code than its machine has; `None` on the
/// installed one.
pub fn claude_line(s: &SessionInfo) -> Option<String> {
    let c = s.claude.as_ref()?;
    let next = match (&c.error, c.pending) {
        (Some(e), _) => e.clone(),
        (None, true) => "respawns when its work ends".into(),
        (None, false) => "ctrl+l to respawn".into(),
    };
    match &c.update {
        Some(to) => Some(format!(
            "Claude Code {} · {to} installed · {next}",
            c.version
        )),
        None if c.pending || c.error.is_some() => {
            Some(format!("Claude Code {} · {next}", c.version))
        }
        None => None,
    }
}

const NAME_WORDS: usize = 5;
pub const SCROLL_PAD: usize = 2;
const SPINNER: [char; 6] = ['✻', '✽', '✶', '✳', '✢', '·'];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Group {
    /// The assistants, whatever they are doing, and the way to set one up.
    Assistants,
    Pinned,
    NeedsInput,
    Working,
    /// Finished: may want looking at or cleaning up, so above Idle.
    Completed,
    /// Claude Code says working, but nothing runs or is scheduled: out of the way, below Completed.
    Idle,
    /// Done for now, but a wake-up (cron, loop) brings it back: out of the way, below Completed.
    Scheduled,
    /// Tagged automated, whatever it is doing: apart from the owner's own sessions.
    Automated,
    /// On a machine that is offline, or back but not listing it again yet: last.
    Offline,
}

/// State groups in list order.
pub const GROUP_ORDER: [Group; 9] = [
    Group::Assistants,
    Group::Pinned,
    Group::NeedsInput,
    Group::Working,
    Group::Completed,
    Group::Idle,
    Group::Scheduled,
    Group::Automated,
    Group::Offline,
];

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::Assistants => "Assistants",
            Group::Pinned => "Pinned",
            Group::NeedsInput => "Needs input",
            Group::Working => "Working",
            Group::Idle => "Idle",
            Group::Completed => "Completed",
            Group::Scheduled => "Scheduled",
            Group::Automated => "Automated",
            Group::Offline => "Offline",
        }
    }
}

/// The group a row is listed in: a session whose machine is offline under Offline, whatever
/// else it is; otherwise [`group_of`].
pub fn row_group(s: &FleetSession) -> Group {
    if s.offline_since.is_some() {
        Group::Offline
    } else {
        group_of(&s.info)
    }
}

/// What an offline row ([`FleetSession::offline_since`]) says instead of its summary: its
/// machine is offline (for how long), or back and not listing it yet. `local`: the machine the
/// view runs on, which is plainly on: only its agent is away ([`offline_banner`] says what to run).
pub fn offline_note(
    s: &FleetSession,
    snap: &Snapshot,
    local: Option<&str>,
    now_ms: u64,
) -> Option<String> {
    let since = s.offline_since?;
    let back = snap
        .machines
        .iter()
        .any(|m| m.name == s.machine && m.online);
    Some(if back {
        format!("{} is back: reconnecting…", s.machine)
    } else if local == Some(s.machine.as_str()) {
        format!("agent not connected for {}", age(now_ms, Some(since)))
    } else {
        format!(
            "{} offline for {} · reconnects when it is back",
            s.machine,
            age(now_ms, Some(since))
        )
    })
}

/// What the list says above its rows about each offline machine; of the view's own (`local`),
/// what to run too (`true`: it needs a look). Said once here, so the rows stay short.
pub fn offline_banner(machine: &str, local: Option<&str>) -> (String, bool) {
    if local == Some(machine) {
        (
            "this machine's agent is not connected · run pooltime agent doctor".to_owned(),
            true,
        )
    } else {
        (format!("{machine} offline"), false)
    }
}

/// What the list says above its rows about an update that failed, in `width` columns: what can go
/// goes before the command does.
pub fn update_banner(p: &UpdateProblem, local: Option<&str>, width: usize) -> String {
    let len = |s: &str| s.width();
    if p.offline && local == Some(p.machine.as_str()) {
        let end = format!(
            "not connected since its update to {} · run pooltime agent doctor",
            p.version
        );
        let long = format!("this machine's agent is {end}");
        return if len(&long) <= width {
            long
        } else {
            format!("agent {end}")
        };
    }
    let line = |name: &str, still: bool, waits: bool, again: bool| {
        let mut s = format!("{name}: {}", p.what());
        if let Some(on) = p.still().filter(|_| still) {
            s.push_str(&format!(", {on}"));
        }
        if let Some(w) = p.waits().filter(|_| waits) {
            s.push_str(&format!(" · {w}"));
        }
        s.push_str(&format!(" · {}", p.todo()));
        if again && !p.offline {
            s.push_str(" to try again");
        }
        s
    };
    let shorter = [
        (true, true, true),
        (true, true, false),
        (true, false, false),
        (false, false, false),
    ];
    for (still, waits, again) in shorter {
        let s = line(&p.machine, still, waits, again);
        if len(&s) <= width {
            return s;
        }
    }
    let rest = len(&line("", false, false, false));
    let name = truncate(&p.machine, width.saturating_sub(rest).max(1));
    line(&name, false, false, false)
}

/// That `machine`, which `snap` has offline, is; of the view's own (`local`), that its agent is
/// not connected; of one back that doesn't list its sessions yet, that it is reconnecting.
pub fn offline_words(machine: &str, snap: &Snapshot, local: Option<&str>) -> String {
    if snap.machines.iter().any(|m| m.name == machine && m.online) {
        format!("{machine} is reconnecting")
    } else if local == Some(machine) {
        "this machine's agent is not connected".to_owned()
    } else {
        format!("{machine} is offline")
    }
}

/// Why nothing can be sent to `s` now, when its machine is offline.
pub fn offline_refusal(s: &FleetSession, snap: &Snapshot, local: Option<&str>) -> Option<String> {
    s.offline_since.map(|_| {
        format!(
            "{}: {} can be reached again once it is back",
            offline_words(&s.machine, snap, local),
            s.info.name
        )
    })
}

/// The group a session is listed in: pinned ones first whatever their state, and automated ones
/// together, even while they wait for an answer (it comes from elsewhere).
pub fn group_of(info: &SessionInfo) -> Group {
    if info.pinned {
        Group::Pinned
    } else if info.automated.is_some() {
        Group::Automated
    } else {
        state_group(info)
    }
}

/// What the session is really doing, by the agent's reading; none from older agents (which are
/// grouped by state alone) or for a kind this build does not know.
pub fn activity_of(info: &SessionInfo) -> Option<ActivityKind> {
    info.activity
        .as_ref()
        .map(|a| a.kind)
        .filter(|k| *k != ActivityKind::Unknown)
}

/// Waiting for an answer from its owner: the rule the server's "needs input" push follows. One
/// whose question another session has on its board isn't ([`SessionInfo::with`]).
pub fn needs_input(info: &SessionInfo) -> bool {
    asks(info) && info.with.is_none()
}

/// How many questions for its owner are on the session's own board, while that is live: they stand
/// in the list there, once.
pub fn board_asks(info: &SessionInfo) -> u32 {
    let board = info.board.as_ref().filter(|b| b.live);
    board.map_or(0, |b| b.waiting)
}

/// What a row says of a session with questions on its board.
fn board_words(n: u32) -> String {
    match n {
        1 => "1 question".to_owned(),
        n => format!("{n} questions"),
    }
}

/// What a row says of a session whose wait another one has: an arrow to it once it is on its list.
fn with_words(with: &With) -> String {
    let name = plain(&with.name);
    match with.pending {
        true => format!("{name} first"),
        false => format!("→ {name}"),
    }
}

/// What a row starts with, where that is about a board: the session's own, or the one that has its
/// wait.
pub fn board_note(info: &SessionInfo) -> Option<String> {
    let questions = board_asks(info);
    let own = (questions > 0).then(|| board_words(questions));
    let note: Vec<String> = own
        .into_iter()
        .chain(info.with.as_ref().map(with_words))
        .collect();
    (!note.is_empty()).then(|| note.join(" · "))
}

/// `text` cut to `width`. Where that would leave nothing of what follows `note`, which it starts
/// with, it ends there: `→ shop lead`, not `→ shop lead · …`.
pub fn truncate_after(note: &str, text: &str, width: usize) -> String {
    let (n, all) = (note.width(), text.width());
    let bare = n + " · …".width();
    match n > 0 && all > width && (n..=bare).contains(&width) {
        true => note.to_owned(),
        false => truncate(text, width),
    }
}

/// Waiting for its owner: for an answer, or with a flag up ([`SessionInfo::needs_you`]), which it
/// may have while it works.
pub fn needs_owner(info: &SessionInfo) -> bool {
    needs_input(info) || info.needs_you.is_some()
}

/// It has a flag up and goes on with other work meanwhile, by the server's rule for reminders. One
/// at a question doesn't.
pub fn still_working(info: &SessionInfo) -> bool {
    info.needs_you.is_some() && !asks(info) && !flag_blocks(info)
}

/// `text` on one line without control characters: a session's own words never reach the terminal
/// as a control.
pub fn plain(text: &str) -> String {
    let shown = text.replace(char::is_control, " ");
    shown.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Before what a flag asks for, where no header says it.
pub const NEEDS_YOU: &str = "needs you: ";
/// After what a flag asks for, while its session has other work.
pub const STILL_WORKING: &str = " · still working";
/// What a flag asks for keeps this many characters, or [`STILL_WORKING`] goes.
const WHAT_LEAST: usize = 20;

/// `lead` and `what` in `width` characters, and whether [`STILL_WORKING`] goes after them, for
/// which there is room then.
pub fn fit_what(lead: &str, what: &str, working: bool, width: usize) -> (String, bool) {
    let text = format!("{lead}{what}");
    let room = width.saturating_sub(STILL_WORKING.width());
    let fits = text.width() <= room || room >= lead.width() + WHAT_LEAST;
    let tail = working && fits;
    (truncate(&text, if tail { room } else { width }), tail)
}

/// Its turn ended (Claude Code says `done`) but work it started, such as subagents, background
/// shells or MCP tasks, is still running: that is working.
pub fn done_but_working(info: &SessionInfo) -> bool {
    info.state == SessionState::Done && activity_of(info) == Some(ActivityKind::Background)
}

/// The group a session's flag, state and activity put it in, pins aside.
pub fn state_group(info: &SessionInfo) -> Group {
    if needs_owner(info) || board_asks(info) > 0 {
        return Group::NeedsInput;
    }
    work_group(info)
}

/// The same with its flag aside: how its own work stands.
pub fn work_group(info: &SessionInfo) -> Group {
    if needs_input(info) {
        return Group::NeedsInput;
    }
    if asks(info) {
        // Another session has its question: nothing runs until that is answered.
        return Group::Idle;
    }
    let activity = activity_of(info);
    match info.state {
        // Only by a guess, or it would ask.
        SessionState::Blocked => match activity {
            None | Some(ActivityKind::Idle) => Group::Idle,
            Some(ActivityKind::Scheduled) => Group::Scheduled,
            Some(_) => Group::Working,
        },
        SessionState::Done if done_but_working(info) => Group::Working,
        SessionState::Done if activity == Some(ActivityKind::Scheduled) => Group::Scheduled,
        SessionState::Done | SessionState::Failed | SessionState::Stopped => Group::Completed,
        SessionState::Working | SessionState::Unknown => match activity {
            Some(ActivityKind::Idle) => Group::Idle,
            Some(ActivityKind::Scheduled) => Group::Scheduled,
            _ => Group::Working,
        },
    }
}

/// The agent's words for why a session is not simply working (`waiting on 2 subagents`,
/// `next wake-up daily 08:17`, `idle`); none while it runs a turn.
pub fn activity_label(info: &SessionInfo) -> Option<String> {
    let kind = activity_of(info)?;
    if kind == ActivityKind::Active {
        return None;
    }
    let label = info
        .activity
        .as_ref()
        .map(|a| a.label.trim())
        .filter(|l| !l.is_empty());
    match (kind, label) {
        (_, Some(l)) => Some(l.to_owned()),
        (ActivityKind::Idle, None) => Some("idle".to_owned()),
        (ActivityKind::Scheduled, None) => Some("next wake-up scheduled".to_owned()),
        _ => None,
    }
}

/// How the list is grouped (ctrl+s switches): by state, or by the folder a session runs in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ViewMode {
    #[default]
    State,
    Folder,
    /// The machines themselves: load, disk, worktrees, cleanups.
    Machines,
}

/// A group header's stable identity: what folding remembers and the cursor rests on.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GroupKey {
    /// A state group; the pinned group in every view.
    State(Group),
    /// A GitHub project's sessions, whichever machine and folder they run in (folder view).
    Project(String),
    /// Sessions outside any project, by machine and the folder they started in (folder view).
    Folder { machine: String, dir: String },
}

impl std::fmt::Display for GroupKey {
    /// The key as text (`group:Working`, `project:o/r`, `folder:mini-1:/Users/me/x`): the folder
    /// view breaks title ties on it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GroupKey::State(g) => write!(f, "group:{}", g.title()),
            GroupKey::Project(p) => write!(f, "project:{p}"),
            GroupKey::Folder { machine, dir } => write!(f, "folder:{machine}:{dir}"),
        }
    }
}

/// A row of the list the cursor, the mouse and folding can point at.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RowId {
    /// A group header.
    Header(GroupKey),
    /// A session, by its session id.
    Session(String),
    /// Set up an assistant.
    SetUp,
}

impl RowId {
    pub fn session(id: impl Into<String>) -> RowId {
        RowId::Session(id.into())
    }

    /// The session id, when the row is a session.
    pub fn session_id(&self) -> Option<&str> {
        match self {
            RowId::Session(id) => Some(id),
            RowId::Header(_) | RowId::SetUp => None,
        }
    }

    /// The group key, when the row is a group header.
    pub fn group(&self) -> Option<&GroupKey> {
        match self {
            RowId::Header(k) => Some(k),
            RowId::Session(_) | RowId::SetUp => None,
        }
    }

    pub fn is_session(&self) -> bool {
        matches!(self, RowId::Session(_))
    }

    pub fn is_header(&self) -> bool {
        matches!(self, RowId::Header(_))
    }
}

/// A group header in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    /// Stable identity, for collapsing and the cursor.
    pub key: GroupKey,
    pub title: String,
    /// Sessions in the group (shown next to the title while collapsed).
    pub count: usize,
    pub collapsed: bool,
    /// What the Automated group holds, by state (`2 waiting · 5 working`), and how many of the
    /// assistants wait while those are folded; empty for the others.
    pub inside: String,
    /// Whether removing the whole group is offered (state groups only, as in Claude Code).
    pub removable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Header(Head),
    /// Index into `Snapshot::sessions`.
    Session(usize),
    /// Set up an assistant: the last row of their group.
    SetUp,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub blocked: usize,
    pub working: usize,
    pub idle: usize,
    pub completed: usize,
    pub scheduled: usize,
    /// Listed under Automated, and in none of the others.
    pub automated: usize,
    /// Those with news the owner has not seen, whatever else they count as.
    pub news: usize,
}

pub fn counts(snap: &Snapshot) -> Counts {
    counts_for(snap, &ProfileFilter::All, |_| false)
}

/// [`counts`] of the sessions `profile` shows. Those that `waits` wait for their owner, whatever they do.
pub fn counts_for(
    snap: &Snapshot,
    profile: &ProfileFilter,
    waits: impl Fn(&FleetSession) -> bool,
) -> Counts {
    let mut c = Counts::default();
    let mine = snap.sessions.iter().filter(|s| profile.matches(&s.info));
    c.news = mine.filter(|s| super::news::unseen(&s.info)).count();
    for s in snap
        .sessions
        .iter()
        .filter(|s| (s.offline_since.is_none() || waits(s)) && profile.matches(&s.info))
    {
        if group_of(&s.info) == Group::Automated {
            c.automated += 1;
            continue;
        }
        match state_group(&s.info) {
            _ if waits(s) => c.blocked += 1,
            Group::NeedsInput => c.blocked += 1,
            Group::Working | Group::Pinned => c.working += 1,
            Group::Idle => c.idle += 1,
            Group::Completed => c.completed += 1,
            Group::Scheduled => c.scheduled += 1,
            // Never a state.
            Group::Assistants | Group::Automated | Group::Offline => {}
        }
    }
    c
}

/// Which Claude Code profile's sessions the view shows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProfileFilter {
    #[default]
    All,
    /// One profile id (`claude-work`, `default`).
    Only(String),
}

impl ProfileFilter {
    /// Sessions without a profile (from older agents) show under every filter.
    pub fn matches(&self, info: &SessionInfo) -> bool {
        match self {
            ProfileFilter::All => true,
            ProfileFilter::Only(id) => info.profile.as_deref().is_none_or(|p| p == id),
        }
    }

    pub fn id(&self) -> Option<&str> {
        match self {
            ProfileFilter::All => None,
            ProfileFilter::Only(id) => Some(id),
        }
    }
}

/// The view's profile filter: `--profile ID`, else `--all-profiles`, else the profile of the
/// `CLAUDE_CONFIG_DIR` the view was started with (unset or empty: all profiles).
pub fn profile_filter(
    env_dir: Option<&std::ffi::OsStr>,
    flag: Option<&str>,
    all: bool,
    home: &std::path::Path,
) -> ProfileFilter {
    let cwd = std::env::current_dir().unwrap_or_else(|_| home.to_path_buf());
    profile_filter_in(env_dir, flag, all, home, &cwd)
}

/// [`profile_filter`], with relative paths taken from `cwd`.
pub fn profile_filter_in(
    env_dir: Option<&std::ffi::OsStr>,
    flag: Option<&str>,
    all: bool,
    home: &std::path::Path,
    cwd: &std::path::Path,
) -> ProfileFilter {
    if let Some(id) = flag.map(str::trim).filter(|id| !id.is_empty()) {
        return ProfileFilter::Only(id.to_owned());
    }
    if all {
        return ProfileFilter::All;
    }
    match env_dir.filter(|d| !d.is_empty()) {
        Some(dir) => ProfileFilter::Only(profile_id_of(dir, home, cwd)),
        None => ProfileFilter::All,
    }
}

/// The id of the profile in settings dir `dir` as the agent names it: `~` expanded, made
/// absolute, symlinks resolved and a trailing `/` dropped, then
/// [`crate::claude_code::Profile::from_dir`].
pub fn profile_id_of(
    dir: &std::ffi::OsStr,
    home: &std::path::Path,
    cwd: &std::path::Path,
) -> String {
    let text = dir.to_string_lossy();
    let path = if text == "~" {
        home.to_path_buf()
    } else if let Some(rest) = text.strip_prefix("~/") {
        home.join(rest)
    } else {
        cwd.join(std::path::Path::new(dir))
    };
    let home = resolve(home);
    crate::claude_code::Profile::from_dir(&resolve(&path), &home).id
}

/// `path` with symlinks resolved when it exists, else with `.` and `..` worked out by hand.
fn resolve(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;
    if let Ok(p) = std::fs::canonicalize(path) {
        return p;
    }
    let mut out = std::path::PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    // The nearest existing parent may itself be a symlink (`/tmp` on macOS).
    match (out.parent().map(std::fs::canonicalize), out.file_name()) {
        (Some(Ok(parent)), Some(name)) => parent.join(name),
        _ => out,
    }
}

/// `snap` with only the sessions `profile` shows (`pooltime view --json`); machines all stay.
pub fn filter_snapshot(mut snap: Snapshot, profile: &ProfileFilter) -> Snapshot {
    snap.sessions.retain(|s| profile.matches(&s.info));
    snap
}

/// Search terms from the find box: plain words match name or summary; `s:<state>` and `n:<text>`
/// narrow by state and name. `profile` is the view's profile filter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub text: String,
    pub state: Option<String>,
    pub name: Option<String>,
    pub profile: ProfileFilter,
}

impl Filter {
    pub fn parse(input: &str) -> Filter {
        let mut f = Filter::default();
        let mut words = Vec::new();
        for tok in input.split_whitespace() {
            if let Some(v) = tok.strip_prefix("s:").filter(|v| !v.is_empty()) {
                f.state = Some(v.to_lowercase());
            } else if let Some(v) = tok.strip_prefix("n:").filter(|v| !v.is_empty()) {
                f.name = Some(v.to_lowercase());
            } else {
                words.push(tok.to_lowercase());
            }
        }
        f.text = words.join(" ");
        f
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty() && self.state.is_none() && self.name.is_none()
    }

    pub fn matches(&self, s: &FleetSession) -> bool {
        if !self.profile.matches(&s.info) {
            return false;
        }
        let name = s.info.name.to_lowercase();
        if let Some(n) = &self.name {
            if !name.contains(n) {
                return false;
            }
        }
        if let Some(want) = &self.state {
            if !state_words(s).iter().any(|w| w.starts_with(want.as_str())) {
                return false;
            }
        }
        self.text.is_empty()
            || name.contains(&self.text)
            || summary(s).to_lowercase().contains(&self.text)
            || (s.info.needs_you.as_ref())
                .is_some_and(|f| plain(&f.what).to_lowercase().contains(&self.text))
            || super::news::of(&s.info).is_some_and(|(t, ..)| t.to_lowercase().contains(&self.text))
    }
}

/// The words `s:` finds `s` by: those of its group's header, and its own state.
fn state_words(s: &FleetSession) -> Vec<&'static str> {
    let mut words: Vec<&str> = match state_group(&s.info) {
        Group::NeedsInput => vec!["needs", "input", "waiting"],
        // Working means the Working group: not idle, scheduled or waiting ones.
        Group::Working => vec!["working"],
        Group::Completed => vec!["completed"],
        Group::Idle => vec!["idle"],
        Group::Scheduled => vec!["scheduled"],
        // Never a state.
        Group::Assistants | Group::Pinned | Group::Automated | Group::Offline => Vec::new(),
    };
    words.extend(match s.info.state {
        SessionState::Working => None,
        SessionState::Blocked => Some("blocked"),
        SessionState::Done => Some("done"),
        SessionState::Failed => Some("failed"),
        SessionState::Stopped => Some("stopped"),
        SessionState::Unknown => Some("unknown"),
    });
    words.extend(s.info.pinned.then_some("pinned"));
    words.extend(s.info.automated.is_some().then_some("automated"));
    words.extend(s.offline_since.is_some().then_some("offline"));
    words
}

/// The row's text: the question a waiting session asks, else what it is doing, led by why it
/// is not simply working when it is not (`waiting on 2 subagents · Running the tests`).
pub fn summary(s: &FleetSession) -> String {
    summary_after(s, activity_label(&s.info))
}

/// [`summary`] on a row in `mode`: where the header or its state says "idle", it doesn't too.
pub fn row_summary(s: &FleetSession, mode: ViewMode) -> String {
    // By folder its state stands before it.
    let said = mode == ViewMode::Folder || row_group(s) == Group::Idle;
    let label = activity_label(&s.info);
    summary_after(s, label.filter(|_| !said || !is_idle(&s.info)))
}

fn is_idle(info: &SessionInfo) -> bool {
    activity_of(info) == Some(ActivityKind::Idle)
}

/// What a row says before its session's news: in the folder view its state, and what it waits on,
/// each followed by ` · `.
pub fn news_lead(s: &FleetSession, mode: ViewMode) -> String {
    let state = (mode == ViewMode::Folder).then(|| state_label(&s.info).to_owned());
    let label = activity_label(&s.info).filter(|_| !is_idle(&s.info));
    let lead = state.into_iter().chain(label);
    lead.map(|t| format!("{t} · ")).collect()
}

/// [`summary`] with the session's activity as `label` says it.
fn summary_after(s: &FleetSession, label: Option<String>) -> String {
    let text = if asks(&s.info) {
        s.info.needs.as_deref().or(s.info.detail.as_deref())
    } else {
        s.info.detail.as_deref()
    };
    let text = text.unwrap_or("");
    // Not the owner's to answer here.
    let elsewhere = asks(&s.info) && s.info.with.is_some();
    let text = text
        .trim_start()
        .strip_prefix(crate::fleet::dialog::LINE)
        .filter(|_| elsewhere)
        .unwrap_or(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let tag = s.info.automated.as_ref();
    let held = tag.and_then(|t| match (&t.waiting_on, &t.kept) {
        (Some(w), _) => Some(format!("waiting on {w}")),
        (None, Some(why)) => Some(format!("not removed: {why}")),
        (None, None) => None,
    });
    let note = board_note(&s.info);
    [note, held, label, Some(text)]
        .into_iter()
        .flatten()
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Where a session's move stands, for what ctrl+g offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MovePhase {
    /// Under way and not committed: it can be aborted.
    Abortable,
    Aborting,
    /// The target owns the session now; it is still starting it there.
    Committed,
    /// Ended, or the target runs it: a new move may start.
    Over,
}

pub fn move_phase(step: MoveStep) -> MovePhase {
    match step {
        MoveStep::Committed | MoveStep::Resuming => MovePhase::Committed,
        MoveStep::Aborting => MovePhase::Aborting,
        MoveStep::Running
        | MoveStep::CleaningUp
        | MoveStep::Done
        | MoveStep::Aborted
        | MoveStep::Failed => MovePhase::Over,
        // A newer server's step: the server refuses an abort that no longer applies.
        _ => MovePhase::Abortable,
    }
}

/// A move step for people: `winding down`, `packing`.
pub fn step_words(step: MoveStep) -> String {
    serde_json::to_value(step)
        .ok()
        .and_then(|v| v.as_str().map(|w| w.replace('_', " ")))
        .unwrap_or_default()
}

/// How a session row's move note looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveTone {
    /// Under way, with or without progress (`fetching 40%`).
    Busy,
    /// A detail once it is over: a warning (`schedule not restored`).
    Warning,
    Error,
    /// Over, nothing to say.
    Quiet,
}

/// The move put the session on its target (it runs there, the source may still be cleaning up).
pub fn move_landed(step: MoveStep) -> bool {
    matches!(
        step,
        MoveStep::Running | MoveStep::CleaningUp | MoveStep::Done
    )
}

/// The move ended without moving the session.
pub fn move_ended(step: MoveStep) -> bool {
    matches!(step, MoveStep::Aborted | MoveStep::Failed)
}

/// The move is still under way: neither landed nor ended.
pub fn move_under_way(m: &Moving) -> bool {
    !move_landed(m.step) && !move_ended(m.step)
}

/// Where a session under way to another machine goes, for its machine column: `laptop → mini-1`.
pub fn move_route(s: &FleetSession) -> Option<String> {
    let m = s.info.moving.as_ref().filter(|m| move_under_way(m))?;
    Some(format!("{} → {}", m.from, m.to))
}

/// What a session's row says of its move: `moving → mini-1 · packing`, `move failed: <error>`,
/// `moved from laptop · schedule not restored`.
pub fn move_note(m: &Moving) -> (String, MoveTone) {
    let landed = move_landed(m.step);
    let ended = move_ended(m.step);
    let head = if landed {
        format!("moved from {}", m.from)
    } else if ended {
        "move aborted".to_owned()
    } else {
        format!("moving → {} · {}", m.to, step_words(m.step))
    };
    if let Some(e) = &m.error {
        let text = if landed || move_phase(m.step) == MovePhase::Committed {
            format!("{head} · {e}")
        } else {
            format!("move failed: {e}")
        };
        return (text, MoveTone::Error);
    }
    match &m.detail {
        // Under way, a detail is progress (`fetching 40%`); after, a warning.
        Some(d) if !landed && !ended => (format!("{head} · {d}"), MoveTone::Busy),
        Some(d) => (format!("{head} · {d}"), MoveTone::Warning),
        None if landed || ended => (head, MoveTone::Quiet),
        None => (head, MoveTone::Busy),
    }
}

/// When the session was created; the start time stands in for older reports.
pub fn created(info: &SessionInfo) -> Option<u64> {
    info.created_at.or(info.started_at)
}

/// A project's header: the folder most of its sessions started in (machines may clone it in
/// different places), the first alphabetically on a tie.
fn common_title(snap: &Snapshot, idx: &[usize]) -> String {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for &i in idx {
        let t = tilde(start_dir(&snap.sessions[i].info));
        // One that is still starting has no folder yet.
        if t.is_empty() {
            continue;
        }
        match counts.iter_mut().find(|(c, _)| *c == t) {
            Some((_, n)) => *n += 1,
            None => counts.push((t, 1)),
        }
    }
    counts.sort_by(|(ta, na), (tb, nb)| nb.cmp(na).then_with(|| ta.cmp(tb)));
    counts
        .into_iter()
        .next()
        .map(|(t, _)| t)
        .unwrap_or_default()
}

/// Order inside a group: pinned ones first (Offline lists both kinds), by the pin list; the rest
/// follow Claude Code's `stateOrder` stamp, highest first with unstamped (new) sessions on top,
/// then newest created.
pub(super) fn list_order(a: &SessionInfo, b: &SessionInfo) -> std::cmp::Ordering {
    let by_created = || {
        created(b)
            .cmp(&created(a))
            .then_with(|| a.name.cmp(&b.name))
    };
    // Each kind has an order of its own, so the two are never compared by either: `sort_by`
    // panics on an order that contradicts itself.
    if a.pinned != b.pinned {
        return b.pinned.cmp(&a.pinned);
    }
    if a.pinned {
        let pin = |i: &SessionInfo| i.pin_order.unwrap_or(u32::MAX);
        return pin(a).cmp(&pin(b)).then_with(by_created);
    }
    let stamp = |i: &SessionInfo| i.order.unwrap_or(u64::MAX);
    stamp(b).cmp(&stamp(a)).then_with(by_created)
}

/// A session's folder as Claude Code shows it: under the home directory as `~/…`.
pub fn tilde(path: &str) -> String {
    let parts: Vec<&str> = path.splitn(4, '/').collect();
    match parts.as_slice() {
        ["", "Users" | "home", _user, rest] => format!("~/{rest}"),
        ["", "Users" | "home", _user] => "~".to_owned(),
        _ => path.to_owned(),
    }
}

/// The list: group headers and the sessions under them, in display order (see `list_order`).
/// Sessions in `hidden` are left out; a collapsed group keeps only its header. Those that `assists` are
/// the assistants.
pub fn entries(
    snap: &Snapshot,
    filter: &Filter,
    mode: ViewMode,
    collapsed: &HashSet<GroupKey>,
    hidden: &HashSet<String>,
    assists: impl Fn(&FleetSession) -> bool,
) -> Vec<Entry> {
    let mut sections: Vec<(GroupKey, String, bool, Vec<usize>)> = Vec::new();
    let mut at: HashMap<GroupKey, usize> = HashMap::new();
    let shown = snap
        .sessions
        .iter()
        .enumerate()
        .filter(|(_, s)| filter.matches(s) && !hidden.contains(&s.info.session_id));
    for (i, s) in shown {
        let (key, title, removable) = match assists(s) {
            true => {
                let g = Group::Assistants;
                (GroupKey::State(g), g.title().to_owned(), false)
            }
            false => section_of(s, mode),
        };
        let n = *at.entry(key.clone()).or_insert_with(|| {
            sections.push((key, title, removable, Vec::new()));
            sections.len() - 1
        });
        sections[n].3.push(i);
    }
    let assistants_key = GroupKey::State(Group::Assistants);
    let pinned_key = GroupKey::State(Group::Pinned);
    let automated_key = GroupKey::State(Group::Automated);
    for sec in &mut sections {
        let apart = [&assistants_key, &pinned_key, &automated_key].contains(&&sec.0);
        let order = if mode == ViewMode::Folder && !apart {
            folder_order
        } else {
            list_order
        };
        sec.3
            .sort_by(|&a, &b| order(&snap.sessions[a].info, &snap.sessions[b].info));
        if mode == ViewMode::Folder && matches!(sec.0, GroupKey::Project(_)) {
            sec.1 = common_title(snap, &sec.3);
        }
        if sec.1.is_empty() {
            sec.1 = match &sec.0 {
                GroupKey::Project(p) => p.clone(),
                _ => "no project".into(),
            };
        }
    }
    match mode {
        ViewMode::State | ViewMode::Machines => sections
            .sort_by_key(|(key, ..)| GROUP_ORDER.iter().position(|g| GroupKey::State(*g) == *key)),
        ViewMode::Folder => {
            // The assistants, pinned ones, then folders by path, then automated ones.
            sections.sort_by(|a, b| {
                let rank = |k: &GroupKey| match k {
                    k if *k == assistants_key => 0,
                    k if *k == pinned_key => 1,
                    k if *k == automated_key => 3,
                    _ => 2,
                };
                rank(&a.0)
                    .cmp(&rank(&b.0))
                    .then_with(|| a.1.cmp(&b.1))
                    .then_with(|| a.0.to_string().cmp(&b.0.to_string()))
            });
            // A path on more than one machine names the machine.
            let mut seen: HashMap<String, usize> = HashMap::new();
            for (_, title, ..) in &sections {
                *seen.entry(title.clone()).or_default() += 1;
            }
            for (_, title, _, idx) in &mut sections {
                if seen[title.as_str()] > 1 {
                    let machine = &snap.sessions[idx[0]].machine;
                    *title = format!("{title} · {machine}");
                }
            }
        }
    }
    let mut out = Vec::new();
    for (key, title, removable, idx) in sections {
        let automated = key == automated_key;
        // A search looks inside the Automated group, folded or not.
        let folded = collapsed.contains(&key) && !(automated && !filter.is_empty());
        let inside = if automated {
            inside(idx.iter().map(|&i| &snap.sessions[i].info))
        } else {
            String::new()
        };
        out.push(Entry::Header(Head {
            key,
            title,
            count: idx.len(),
            collapsed: folded,
            inside,
            removable,
        }));
        if !folded {
            out.extend(idx.into_iter().map(Entry::Session));
        }
    }
    out
}

/// How many of `rows` are in each state, for the Automated group's header.
fn inside<'a>(rows: impl Iterator<Item = &'a SessionInfo>) -> String {
    let mut n = [0usize; 5];
    for i in rows {
        n[match state_group(i) {
            Group::NeedsInput => 0,
            Group::Completed => 2,
            Group::Idle => 3,
            Group::Scheduled => 4,
            _ => 1,
        }] += 1;
    }
    ["waiting", "working", "completed", "idle", "scheduled"]
        .iter()
        .zip(n)
        .filter(|(_, n)| *n > 0)
        .map(|(what, n)| format!("{n} {what}"))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The key of the group `s` lists under.
pub fn section_key(s: &FleetSession, mode: ViewMode) -> GroupKey {
    section_of(s, mode).0
}

fn section_of(s: &FleetSession, mode: ViewMode) -> (GroupKey, String, bool) {
    let g = row_group(s);
    if mode != ViewMode::Folder || matches!(g, Group::Pinned | Group::Automated | Group::Offline) {
        return (
            GroupKey::State(g),
            g.title().to_owned(),
            // Removing every automated session would take the watcher that starts them too.
            mode != ViewMode::Folder && g != Group::Automated,
        );
    }
    let i = &s.info;
    let key = if i.project.is_empty() {
        GroupKey::Folder {
            machine: s.machine.clone(),
            dir: start_dir(i).to_owned(),
        }
    } else {
        GroupKey::Project(i.project.clone())
    };
    (key, tilde(start_dir(i)), false)
}

/// The folder a session was started in (older agents report only where it runs).
fn start_dir(i: &SessionInfo) -> &str {
    if i.project_dir.is_empty() {
        &i.cwd
    } else {
        &i.project_dir
    }
}

/// Folder view order inside a project: oldest created first, as Claude Code lists it.
fn folder_order(a: &SessionInfo, b: &SessionInfo) -> std::cmp::Ordering {
    created(a)
        .cmp(&created(b))
        .then_with(|| a.name.cmp(&b.name))
}

/// The state word the folder view puts before a session's summary.
pub fn state_label(info: &SessionInfo) -> &'static str {
    match state_group(info) {
        Group::NeedsInput => return "Needs input",
        Group::Idle => return "Idle",
        Group::Scheduled => return "Scheduled",
        _ if done_but_working(info) => return "Working",
        _ => {}
    }
    match info.state {
        // Blocked only by a guess here: it works.
        SessionState::Blocked | SessionState::Working => "Working",
        SessionState::Done => "Done",
        SessionState::Failed => "Failed",
        SessionState::Stopped => "Stopped",
        SessionState::Unknown => "Idle",
    }
}

pub fn spinner(tick: u64) -> char {
    SPINNER[(tick % SPINNER.len() as u64) as usize]
}

/// Whether the session's Claude Code process is still running (`claude agents` reports a
/// status only for live ones).
pub fn process_alive(info: &SessionInfo) -> bool {
    info.status.is_some()
}

/// Glyph for a session: the shape follows the process (`✻` alive, `∙` exited), running ones
/// cycle with `tick` (one tick per animation frame), one that needs its owner too while it still
/// works; idle ones show `◦` and ones waiting on a wake-up `↻`. Colour, which follows the state,
/// is the caller's.
pub fn glyph(info: &SessionInfo, tick: u64) -> char {
    match state_group(info) {
        Group::Scheduled => return '↻',
        // One that Claude Code calls blocked too, whatever became of its process.
        Group::Idle if process_alive(info) || info.state == SessionState::Blocked => return '◦',
        Group::NeedsInput if still_working(info) => return spinner(tick),
        // Only for the questions on its board: it goes on meanwhile.
        Group::NeedsInput if !needs_owner(info) && work_group(info) == Group::Working => {
            return spinner(tick)
        }
        Group::NeedsInput => return '✻',
        _ => {}
    }
    if !process_alive(info) && info.state != SessionState::Blocked {
        return '∙';
    }
    match info.state {
        SessionState::Working | SessionState::Unknown => spinner(tick),
        SessionState::Done if done_but_working(info) => spinner(tick),
        SessionState::Blocked if work_group(info) == Group::Working => spinner(tick),
        _ => '✻',
    }
}

/// The age a row shows: since creation while the session works or waits, since it finished once
/// done, failed or stopped, since it last did anything while idle or waiting on a wake-up. With a
/// flag up, since that was raised.
pub fn row_age(info: &SessionInfo) -> Option<u64> {
    let flag = info.needs_you.as_ref().map(|f| f.since);
    flag.or_else(|| work_age(info))
}

/// The same with its flag aside.
pub fn work_age(info: &SessionInfo) -> Option<u64> {
    if matches!(work_group(info), Group::Idle | Group::Scheduled) {
        if let Some(since) = info.activity.as_ref().and_then(|a| a.since) {
            return Some(since);
        }
    }
    match info.state {
        SessionState::Done if done_but_working(info) => created(info),
        SessionState::Done | SessionState::Failed | SessionState::Stopped => {
            info.finished_at.or_else(|| created(info))
        }
        _ => created(info),
    }
}

pub fn age(now_ms: u64, since: Option<u64>) -> String {
    let Some(start) = since else {
        return String::new();
    };
    crate::util::human_duration(std::time::Duration::from_millis(
        now_ms.saturating_sub(start),
    ))
}

/// Colour family of a PR in the list and the peek box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrTone {
    Merged,
    /// Open with failed or pending checks.
    Attention,
    /// Open and passing.
    Passing,
    /// Draft, closed or unknown.
    Muted,
}

pub fn pr_tone(pr: &PrInfo) -> PrTone {
    match pr.state.as_str() {
        "merged" => PrTone::Merged,
        "open" if pr.checks_failed > 0 || pr.checks_pending > 0 => PrTone::Attention,
        "open" => PrTone::Passing,
        _ => PrTone::Muted,
    }
}

/// The PR cell of a row: `#N` for one PR, `N PRs` for several, empty for none.
pub fn pr_cell(prs: &[PrInfo]) -> String {
    match prs {
        [] => String::new(),
        [one] => format!("#{}", one.number),
        many => format!("{} PRs", many.len()),
    }
}

/// Background of a coloured session name (Claude Code's agent colours), by colour name.
pub fn badge_rgb(name: &str) -> Option<(u8, u8, u8)> {
    Some(match name.to_lowercase().as_str() {
        "green" => (0x16, 0xa3, 0x4a),
        "yellow" => (0xca, 0x8a, 0x04),
        "pink" => (0xc4, 0x66, 0x86),
        "blue" => (0x6a, 0x9b, 0xcc),
        "red" => (0xdc, 0x26, 0x26),
        "purple" => (0x93, 0x33, 0xea),
        "orange" => (0xea, 0x58, 0x0c),
        "cyan" => (0x08, 0x91, 0xb2),
        _ => return None,
    })
}

/// First row of the list window: the selected line sits mid-screen once the list outgrows the
/// screen, and the end of the list scrolls up `SCROLL_PAD` lines clear of the input.
/// Of `total` lines in `height`; the selected row is on those from `selected` to `last`, and all
/// of it is in view.
pub fn scroll_offset(selected: usize, last: usize, total: usize, height: usize) -> usize {
    if total <= height {
        return 0;
    }
    let max = total + SCROLL_PAD - height;
    let at = selected.saturating_sub(height / 2).min(max);
    at.max((last + 1).saturating_sub(height)).min(selected)
}

/// `s` in at most `width` columns, ended by `…` when cut.
pub fn truncate(s: &str, width: usize) -> String {
    super::news::cut(s, width)
}

/// `s` followed by spaces up to `width` columns.
pub fn pad(s: &str, width: usize) -> String {
    format!("{s}{}", " ".repeat(width.saturating_sub(s.width())))
}

/// `text` broken into lines of at most `width` columns at spaces (a longer word is cut);
/// each line break of `text` starts a new line.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    for para in text.lines() {
        let mut line = String::new();
        for word in para.split_whitespace() {
            let mut word = word;
            while word.width() > width {
                if !line.is_empty() {
                    out.push(std::mem::take(&mut line));
                }
                // Measured together: some characters are wider beside others. One at least, however
                // narrow it is.
                let ends = word.char_indices().map(|(i, c)| i + c.len_utf8());
                let fits = |end: &usize| word[..*end].width() <= width;
                let one = word.chars().next().map_or(0, char::len_utf8);
                let end = ends.take_while(fits).last().unwrap_or(one);
                let (first, rest) = word.split_at(end);
                out.push(first.to_owned());
                word = rest;
            }
            if word.is_empty() {
                continue;
            }
            let used = line.width();
            if used == 0 {
                line = word.to_owned();
            } else if used + 1 + word.width() <= width {
                line.push(' ');
                line.push_str(word);
            } else {
                out.push(std::mem::replace(&mut line, word.to_owned()));
            }
        }
        if !line.is_empty() {
            out.push(line);
        }
    }
    out
}

/// A new-session request typed into the bottom input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewSession {
    pub machine: Option<String>,
    /// `@remote` / `@local`: the server picks a machine there.
    pub location: Option<MachineLocation>,
    /// A repo name, or the GitHub project (`owner/repo`) when it has one.
    pub repo: Option<String>,
    /// A folder inside the repo (`@repo/sub/folder`).
    pub subdir: Option<String>,
    /// `@home` (or `@~`): no project, a new folder of the session's own.
    pub folder: bool,
    pub prompt: String,
}

/// What [`pick_repo`] answers for a session with no project (`@home`): the server's own word for
/// it, which no repo name can be.
pub use crate::fleet::server::placement::FOLDER;

/// `home` (any case) or `~`: the `@word`s for a session with no project.
fn home_word(w: &str) -> bool {
    w.eq_ignore_ascii_case("home") || w == "~"
}

/// The machine can start a session with no project.
pub fn makes_folders(m: &MachineInfo) -> bool {
    m.capabilities
        .iter()
        .any(|c| c == crate::fleet::proto::capability::HOME_FOLDER)
}

/// What `@words` can name: machines, and repos by folder name or GitHub project (`repo` or
/// `owner/repo`), each with what placement goes by (the project when there is one).
pub struct Targets {
    pub machines: Vec<String>,
    /// The locations some machine is tagged with (an untagged one is not counted).
    tags: Vec<MachineLocation>,
    repos: Vec<(String, String)>,
    /// The GitHub owners of the machines' projects.
    owners: Vec<String>,
}

/// What an `@word` for where to run names.
enum Place {
    Machine(String),
    At(MachineLocation),
}

impl Targets {
    /// The machine or location `w` (without its `@`) names. A machine named `remote` or `local`
    /// is meant only while no machine is tagged with the location.
    fn place(&self, w: &str) -> Option<Place> {
        let named = self.machines.iter().find(|x| x.eq_ignore_ascii_case(w));
        match (location_word(w), named) {
            (Some(l), Some(m)) if !self.tags.contains(&l) => Some(Place::Machine(m.clone())),
            (Some(l), _) => Some(Place::At(l)),
            (None, Some(m)) => Some(Place::Machine(m.clone())),
            (None, None) => None,
        }
    }

    pub fn of(snap: &Snapshot) -> Targets {
        let mut repos = Vec::new();
        for r in snap
            .machines
            .iter()
            .filter(|m| m.online)
            .flat_map(|m| &m.repos)
        {
            let target = r.project.clone().unwrap_or_else(|| r.name.clone());
            repos.push((r.name.clone(), target.clone()));
            if let Some(p) = &r.project {
                repos.push((p.clone(), target.clone()));
                if let Some((_, short)) = p.split_once('/') {
                    repos.push((short.to_owned(), target.clone()));
                }
            }
        }
        let mut owners: Vec<String> = snap
            .machines
            .iter()
            .flat_map(|m| &m.repos)
            .filter_map(|r| Some(r.project.as_deref()?.split_once('/')?.0.to_owned()))
            .collect();
        owners.sort();
        owners.dedup();
        Targets {
            machines: snap.machines.iter().map(|m| m.name.clone()).collect(),
            tags: snap.machines.iter().filter_map(|m| m.location).collect(),
            repos,
            owners,
        }
    }

    /// `repo`, `owner/repo` or either followed by `/sub/folder`: the longest leading part that
    /// names a repo wins, the rest is the folder.
    pub fn repo(&self, word: &str) -> Option<(String, Option<String>)> {
        let w = word.trim_end_matches('/');
        let mut end = Some(w.len());
        while let Some(e) = end {
            let head = &w[..e];
            if let Some((_, t)) = self
                .repos
                .iter()
                .find(|(a, _)| a.eq_ignore_ascii_case(head))
            {
                let sub = w[e..].trim_matches('/');
                return Some((t.clone(), (!sub.is_empty()).then(|| sub.to_owned())));
            }
            end = head.rfind('/');
        }
        None
    }
}

impl NewSession {
    /// Pull `@machine` (or `@remote` / `@local`), `@repo` and `@home` (`@~`) tokens out of
    /// `text`; other `@words` stay in the prompt. A machine named `remote` or `local` is meant
    /// by that word only while no machine is tagged with the location; a machine or repo named
    /// `home` wins over `@home`.
    pub fn parse(text: &str, t: &Targets) -> NewSession {
        let (mut machine, mut location, mut repo, mut subdir) = (None, None, None, None);
        let mut folder = false;
        // Where each `@word` taken out of the prompt is, in bytes.
        let mut taken: Vec<std::ops::Range<usize>> = Vec::new();
        let mut words = Vec::new();
        let mut end = 0;
        for tok in text.split_whitespace() {
            let start = end + text[end..].find(tok).unwrap_or_default();
            end = start + tok.len();
            if let Some(w) = tok.strip_prefix('@') {
                if machine.is_none() && location.is_none() {
                    match t.place(w) {
                        Some(Place::Machine(m)) => machine = Some(m),
                        Some(Place::At(l)) => location = Some(l),
                        None => {}
                    }
                    if machine.is_some() || location.is_some() {
                        taken.push(start..end);
                        continue;
                    }
                }
                if repo.is_none() {
                    if let Some((r, sub)) = t.repo(w) {
                        (repo, subdir) = (Some(r), sub);
                        taken.push(start..end);
                        continue;
                    }
                }
                if !folder && home_word(w) {
                    folder = true;
                    taken.push(start..end);
                    continue;
                }
            }
            words.push((start, tok));
        }
        // With a machine named, an `@owner/repo` no machine has is a repo to clone there: of
        // an owner some machine has a project of (else it may be a file), or any written
        // `@github.com/owner/repo`.
        if (machine.is_some() || location.is_some()) && repo.is_none() && !folder {
            let project = |w: &str| {
                let p = w.strip_prefix('@')?.trim_end_matches('/');
                let (p, explicit) = match p.strip_prefix("github.com/") {
                    Some(rest) => (rest, true),
                    None => (p, false),
                };
                let owner = p.split_once('/')?.0;
                (valid_github_project(p) && (explicit || t.owners.iter().any(|o| o == owner)))
                    .then(|| p.to_owned())
            };
            if let Some((at, p)) = words
                .iter()
                .find_map(|(at, w)| project(w).map(|p| (*at..at + w.len(), p)))
            {
                taken.push(at);
                repo = Some(p);
            }
        }
        NewSession {
            machine,
            location,
            repo,
            subdir,
            folder,
            prompt: without(text, taken),
        }
    }

    /// Where it goes, as the server reads `machine`: a machine name, `@remote` / `@local`, or
    /// none for the server to pick.
    pub fn machine_field(&self) -> Option<String> {
        self.machine
            .clone()
            .or_else(|| self.location.map(|l| format!("@{}", l.as_str())))
    }

    /// The session name: the first few words of the prompt.
    pub fn name(&self) -> String {
        let words: Vec<&str> = self.prompt.split_whitespace().collect();
        let mut kept: Vec<&str> = Vec::new();
        let mut i = 0;
        // `[Image #1]` tags say nothing about the task.
        while i < words.len() {
            if words[i] == "[Image" && words.get(i + 1).is_some_and(|w| is_image_number(w)) {
                i += 2;
                continue;
            }
            kept.push(words[i]);
            i += 1;
        }
        kept.into_iter()
            .take(NAME_WORDS)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// `text` without the words at `taken` (in bytes), and without the blanks around it. Each takes the
/// blanks after it along, or those before it at the end of a line; all else stays as typed, lines and
/// indents too.
fn without(text: &str, mut taken: Vec<std::ops::Range<usize>>) -> String {
    let blank = |c: char| c.is_whitespace() && c != '\n';
    taken.sort_by_key(|at| at.start);
    let (mut out, mut from) = (String::new(), 0);
    for at in taken {
        out.push_str(&text[from..at.start]);
        let after = text[at.end..].trim_start_matches(blank);
        from = text.len() - after.len();
        if after.is_empty() || after.starts_with('\n') {
            out.truncate(out.trim_end_matches(blank).len());
            // A line it had to itself goes too.
            from += usize::from(!after.is_empty() && (out.is_empty() || out.ends_with('\n')));
        }
    }
    out.push_str(&text[from..]);
    out.trim().to_owned()
}

/// The location `remote` or `local` (any case) names.
fn location_word(w: &str) -> Option<MachineLocation> {
    [MachineLocation::Remote, MachineLocation::Local]
        .into_iter()
        .find(|l| w.eq_ignore_ascii_case(l.as_str()))
}

/// The online machines a request can go to: the one named, those at its location, or all.
fn eligible<'a>(req: &'a NewSession, snap: &'a Snapshot) -> impl Iterator<Item = &'a MachineInfo> {
    snap.machines.iter().filter(move |m| {
        m.online
            && req.machine.as_deref().is_none_or(|n| m.name == n)
            && req.location.is_none_or(|l| m.effective_location() == l)
    })
}

/// `#12]`, the second half of an `[Image #12]` tag.
fn is_image_number(w: &str) -> bool {
    w.strip_prefix('#')
        .and_then(|r| r.strip_suffix(']'))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether `m` has `repo` (one of its repo names, or a GitHub project it has a clone of); for
/// [`FOLDER`], whether it makes folders for sessions with no project.
pub fn machine_has_repo(m: &MachineInfo, repo: &str) -> bool {
    if repo == FOLDER {
        return makes_folders(m);
    }
    m.repos.iter().any(|r| r.is(repo))
}

/// The machine clones a repo it has no copy of before starting a session in it.
pub fn can_clone(m: &MachineInfo) -> bool {
    m.capabilities
        .iter()
        .any(|c| c == crate::fleet::proto::capability::CLONE)
}

/// The GitHub project a machine without `repo` would clone: the one a machine's copy of it
/// comes from, else `repo` itself when it is an `owner/repo` (as the server decides).
pub fn clone_source(snap: &Snapshot, repo: &str) -> Option<String> {
    snap.machines
        .iter()
        .flat_map(|m| &m.repos)
        .filter(|r| r.is(repo))
        .find_map(|r| r.project.clone())
        .or_else(|| valid_github_project(repo).then(|| repo.to_owned()))
        .filter(|p| valid_github_project(p))
}

/// The repo (and folder in it) a request goes to: the one named; [`FOLDER`] for `@home`; else
/// `here`, the project the view was started in, when a machine has it (the machine asked for
/// clones it when it has none); else the only one there is. A machine named with no repo and
/// several to choose from gets a new folder (when it makes them) rather than a refusal.
pub fn pick_repo(
    req: &NewSession,
    snap: &Snapshot,
    here: Option<&(String, Option<String>)>,
) -> Result<(String, Option<String>), String> {
    if let Some(r) = &req.repo {
        return Ok((r.clone(), req.subdir.clone()));
    }
    if req.folder {
        return Ok((FOLDER.to_owned(), None));
    }
    if let Some((project, sub)) = here {
        // A target that can clone takes a project any online machine has a copy of.
        let targeted = req.machine.is_some() || req.location.is_some();
        let cloner = targeted && eligible(req, snap).any(can_clone);
        let has = snap
            .machines
            .iter()
            .filter(|m| m.online && (cloner || eligible(req, snap).any(|e| e.name == m.name)))
            .flat_map(|m| &m.repos)
            .any(|r| r.project.as_deref() == Some(project.as_str()));
        if has {
            return Ok((project.clone(), sub.clone()));
        }
    }
    let mut names: Vec<String> = eligible(req, snap)
        .flat_map(|m| m.repos.iter().map(|r| r.name.clone()))
        .collect();
    names.sort();
    names.dedup();
    let named_makes_folders = req.machine.is_some() && eligible(req, snap).any(makes_folders);
    match names.as_slice() {
        [one] => Ok((one.clone(), None)),
        _ if named_makes_folders => Ok((FOLDER.to_owned(), None)),
        [] => Err("no machine reports a repo to start a session in".into()),
        many if eligible(req, snap).any(makes_folders) => Err(format!(
            "add @repo (or @home for a new folder): {}",
            many.join(", ")
        )),
        many => Err(format!("add @repo: {}", many.join(", "))),
    }
}

/// One completion offered under the prompt: what it inserts and what it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    pub text: String,
    pub detail: String,
}

/// The word being typed at `cursor` (characters), and where it starts.
pub fn word_at(text: &str, cursor: usize) -> (usize, String) {
    let chars: Vec<char> = text.chars().collect();
    let end = cursor.min(chars.len());
    let mut start = end;
    while start > 0 && !chars[start - 1].is_whitespace() {
        start -= 1;
    }
    (start, chars[start..end].iter().collect())
}

/// `@` completions: `@remote` / `@local` (while the online machines are at both, so there is a
/// choice), repos (with the machines that have them) and machines, the one named `prefix` first, then
/// those whose name starts with it, then those containing it.
pub fn mention_suggestions(snap: &Snapshot, prefix: &str) -> Vec<Suggestion> {
    let p = prefix.to_lowercase();
    let online = snap.machines.iter().filter(|m| m.online).count();
    let locations = [MachineLocation::Remote, MachineLocation::Local]
        .into_iter()
        .filter_map(|l| {
            let n = snap
                .machines
                .iter()
                .filter(|m| m.online && m.effective_location() == l)
                .count();
            (n > 0 && n < online).then(|| Suggestion {
                text: format!("@{}", l.as_str()),
                detail: format!("any {} machine · {n} online", l.as_str()),
            })
        });
    let mut repos: Vec<(String, Vec<String>, String)> = Vec::new();
    for m in snap.machines.iter().filter(|m| m.online) {
        for r in &m.repos {
            match repos.iter_mut().find(|(n, ..)| *n == r.name) {
                Some((_, ms, _)) => ms.push(m.name.clone()),
                None => repos.push((r.name.clone(), vec![m.name.clone()], r.path.clone())),
            }
        }
    }
    let mut all: Vec<Suggestion> = locations.collect();
    // No project: offered while some online machine makes folders and nothing is named `home`.
    let folders = snap
        .machines
        .iter()
        .filter(|m| m.online && makes_folders(m))
        .count();
    let home_taken = snap.machines.iter().any(|m| {
        m.name.eq_ignore_ascii_case("home")
            || m.repos.iter().any(|r| r.name.eq_ignore_ascii_case("home"))
    });
    if folders > 0 && !home_taken {
        all.push(Suggestion {
            text: "@home".into(),
            detail: "no project · a new folder, deleted 7 days after the session finishes".into(),
        });
    }
    all.extend(repos.into_iter().map(|(name, machines, path)| Suggestion {
        text: format!("@{name}"),
        detail: if machines.len() == 1 {
            format!("repo · {}:{}", machines[0], tilde(&path))
        } else {
            format!("repo · {}", machines.join(", "))
        },
    }));
    all.extend(snap.machines.iter().filter(|m| m.online).map(|m| {
        let n = snap.sessions.iter().filter(|s| s.machine == m.name).count();
        Suggestion {
            text: format!("@{}", m.name),
            detail: format!("machine · {n} session{}", if n == 1 { "" } else { "s" }),
        }
    }));
    let key = |s: &Suggestion| s.text[1..].to_lowercase();
    let mut out: Vec<Suggestion> = all
        .iter()
        .filter(|s| key(s).starts_with(&p))
        .cloned()
        .collect();
    // Enter takes the first: written out, `@app` is not `@app-web`.
    out.sort_by_key(|s| key(s) != p);
    out.extend(
        all.into_iter()
            .filter(|s| !key(s).starts_with(&p) && key(s).contains(&p)),
    );
    out
}

/// How a file path is mentioned in a prompt: `@path`, or `@"path"` when it holds a space, as
/// Claude Code reads quoted mentions.
pub fn file_mention(path: &str) -> String {
    if path.chars().any(char::is_whitespace) {
        format!("@\"{path}\"")
    } else {
        format!("@{path}")
    }
}

/// `@` completions for files of a session's folder: those of `files` (relative paths, as its
/// machine listed them) containing `query`, in their order.
pub fn file_suggestions(files: &[String], query: &str) -> Vec<Suggestion> {
    let q = query.to_lowercase();
    files
        .iter()
        .filter(|f| f.to_lowercase().contains(&q))
        .map(|f| Suggestion {
            text: file_mention(f),
            detail: "file".into(),
        })
        .collect()
}

/// The repo (as its machine names it) a session runs in: the machine's repo holding its folder,
/// else the GitHub project it belongs to (`owner/repo`), which [`command_suggestions`] also
/// takes.
pub fn session_repo(snap: &Snapshot, s: &FleetSession) -> Option<String> {
    let m = snap.machines.iter().find(|m| m.name == s.machine)?;
    let under = |dir: &str, root: &str| {
        !root.is_empty()
            && (dir == root
                || dir
                    .strip_prefix(root.trim_end_matches('/'))
                    .is_some_and(|rest| rest.starts_with('/')))
    };
    let found = [&s.info.project_dir, &s.info.cwd]
        .into_iter()
        .find_map(|dir| {
            m.repos
                .iter()
                .filter(|r| under(dir, &r.path))
                .max_by_key(|r| r.path.len())
        });
    if let Some(r) = found {
        return Some(r.name.clone());
    }
    let p = &s.info.project;
    let mut parts = p.split('/');
    match (parts.next(), parts.next()) {
        (Some(owner), Some(repo)) if !owner.is_empty() && owner != "~" && !repo.is_empty() => {
            Some(format!("{owner}/{repo}"))
        }
        _ => None,
    }
}

/// Claude Code's own slash commands, regenerated with each supported Claude Code release.
fn builtin_commands() -> &'static [CommandInfo] {
    #[derive(serde::Deserialize)]
    struct Builtins {
        commands: Vec<CommandInfo>,
    }
    static BUILTINS: std::sync::OnceLock<Vec<CommandInfo>> = std::sync::OnceLock::new();
    BUILTINS.get_or_init(|| {
        serde_json::from_str::<Builtins>(include_str!("cc_commands.json"))
            .map(|b| b.commands)
            .unwrap_or_default()
    })
}

/// The commands and skills a session in `profile` on `m` can use: that profile's list, else
/// (no profile, or an agent from before profiles) the machine's default one.
pub fn profile_commands<'a>(m: &'a MachineInfo, profile: Option<&str>) -> &'a [CommandInfo] {
    profile
        .and_then(|id| m.profiles.iter().find(|p| p.id == id))
        .map_or(&m.resources.commands, |p| &p.commands)
}

/// `/` completions for a new session on `machine` (any online one when unset) in `repo` and
/// `profile` (the machine's default when unset): that repo's commands and skills, the profile's
/// own, then Claude Code's. Names starting with `prefix` come first, then those containing it,
/// then those holding its letters in order within twice its length (the earliest and tightest
/// such match first).
pub fn command_suggestions(
    snap: &Snapshot,
    machine: Option<&str>,
    repo: Option<&str>,
    profile: Option<&str>,
    prefix: &str,
) -> Vec<Suggestion> {
    let machines = snap
        .machines
        .iter()
        .filter(|m| m.online && machine.is_none_or(|n| m.name == n));
    let mut all: Vec<&CommandInfo> = Vec::new();
    for m in machines {
        // `repo` may be a GitHub project; commands name the machine's repo folder.
        let is_target = |name: &str| {
            repo.is_some_and(|t| {
                name == t
                    || m.repos
                        .iter()
                        .any(|r| r.name == name && r.project.as_deref() == Some(t))
            })
        };
        all.extend(
            profile_commands(m, profile)
                .iter()
                .filter(|c| match &c.repo {
                    Some(r) => is_target(r),
                    None => true,
                }),
        );
    }
    all.sort_by_key(|c| c.repo.is_none());
    all.extend(builtin_commands());
    let p = prefix.to_lowercase();
    let mut ranked: Vec<((u8, usize, usize), &CommandInfo)> = Vec::new();
    for c in all {
        if ranked.iter().any(|(_, k)| k.name == c.name) {
            continue;
        }
        let name = c.name.to_lowercase();
        let rank = if name.starts_with(&p) {
            (0, 0, 0)
        } else if let Some(at) = name.find(&p) {
            (1, at, 0)
        } else if let Some((at, span)) =
            subsequence(&p, &name).filter(|&(_, span)| span <= 2 * p.chars().count())
        {
            (2, at, span)
        } else {
            continue;
        };
        ranked.push((rank, c));
    }
    ranked.sort_by(|(ra, a), (rb, b)| ra.cmp(rb).then_with(|| a.name.cmp(&b.name)));
    ranked
        .into_iter()
        .map(|(_, c)| Suggestion {
            text: format!("/{}", c.name),
            detail: if c.description.is_empty() {
                c.kind.clone()
            } else {
                format!("{} · {}", c.kind, c.description)
            },
        })
        .collect()
}

/// Where `needle`'s characters first appear in order in `hay`: start index and span.
fn subsequence(needle: &str, hay: &str) -> Option<(usize, usize)> {
    let mut it = hay.chars().enumerate();
    let mut first = None;
    let mut last = 0;
    for c in needle.chars() {
        let (i, _) = it.find(|&(_, h)| h == c)?;
        first.get_or_insert(i);
        last = i;
    }
    let first = first.unwrap_or(0);
    Some((first, last + 1 - first))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{SessionInfo, SessionStatus};

    #[test]
    fn a_sessions_repo_is_the_one_holding_its_folder_else_its_project() {
        use crate::fleet::proto::{MachineInfo, Repo};
        let repo = |name: &str, path: &str| Repo {
            name: name.into(),
            path: path.into(),
            project: None,
        };
        let snap = Snapshot {
            machines: vec![MachineInfo {
                name: "m".into(),
                repos: vec![repo("app", "/r/app"), repo("app-web", "/r/app/web")],
                ..Default::default()
            }],
            sessions: vec![],
            ..Default::default()
        };
        let mut s = sess("s", SessionState::Working, 1);
        s.info.project_dir = "/r/app/web/src".into();
        assert_eq!(session_repo(&snap, &s).as_deref(), Some("app-web"));
        s.info.project_dir = "/r/application".into();
        s.info.project = "acct-a/app/sub".into();
        assert_eq!(session_repo(&snap, &s).as_deref(), Some("acct-a/app"));
        s.info.project = "~/notes".into();
        assert_eq!(session_repo(&snap, &s), None);
        assert_eq!(file_mention("src/a.rs"), "@src/a.rs");
        assert_eq!(file_mention("my notes.md"), "@\"my notes.md\"");
    }

    fn sess(name: &str, state: SessionState, started: u64) -> FleetSession {
        FleetSession {
            machine: "m".into(),
            info: SessionInfo {
                session_id: name.into(),
                name: name.into(),
                state,
                started_at: Some(started),
                ..Default::default()
            },
            offline_since: None,
            placement: None,
        }
    }

    fn snap(sessions: Vec<FleetSession>) -> Snapshot {
        Snapshot {
            machines: vec![],
            sessions,
            ..Default::default()
        }
    }

    fn names(s: &Snapshot, e: &[Entry]) -> Vec<String> {
        e.iter()
            .map(|e| match e {
                Entry::Header(h) if h.collapsed => format!("# {} {}", h.title, h.count),
                Entry::Header(h) => format!("# {}", h.title),
                Entry::Session(i) => s.sessions[*i].info.name.clone(),
                Entry::SetUp => "+".into(),
            })
            .collect()
    }

    fn auto(name: &str, state: SessionState) -> FleetSession {
        let mut s = sess(name, state, 1);
        s.info.automated = Some(Default::default());
        s
    }

    fn listed(s: &Snapshot, find: &str, mode: ViewMode, fold: &[GroupKey]) -> Vec<String> {
        let fold = fold.iter().cloned().collect();
        let e = entries(
            s,
            &Filter::parse(find),
            mode,
            &fold,
            &HashSet::new(),
            |_| false,
        );
        names(s, &e)
    }

    #[test]
    fn a_tagged_session_waiting_for_input_lists_under_automated() {
        let mut pinned = auto("pinned", SessionState::Working);
        pinned.info.pinned = true;
        let mut off = auto("off", SessionState::Working);
        off.offline_since = Some(1);
        let s = snap(vec![
            auto("asks", SessionState::Blocked),
            sess("mine", SessionState::Blocked, 1),
            pinned,
            off,
        ]);
        let want = [
            "# Pinned",
            "pinned",
            "# Needs input",
            "mine",
            "# Automated",
            "asks",
            "# Offline",
            "off",
        ];
        assert_eq!(listed(&s, "", ViewMode::State, &[]), want);
    }

    #[test]
    fn automated_is_one_group_in_the_folder_view_too() {
        let mut mine = sess("mine", SessionState::Working, 1);
        mine.info.project_dir = "/z/app".into();
        let mut worker = auto("worker", SessionState::Working);
        worker.info.project_dir = "/z/app".into();
        let mut other = auto("other", SessionState::Done);
        other.info.project_dir = "/a/lib".into();
        let s = snap(vec![worker, other, mine]);
        let got = listed(&s, "", ViewMode::Folder, &[]);
        assert_eq!(got[..3], ["# /z/app", "mine", "# Automated"]);
        assert_eq!(got.len(), 5);
    }

    #[test]
    fn counts_leave_automated_out() {
        let c = counts(&snap(vec![
            auto("a", SessionState::Blocked),
            auto("b", SessionState::Done),
            sess("mine", SessionState::Working, 1),
        ]));
        assert_eq!(
            (c.blocked, c.working, c.completed, c.automated),
            (0, 1, 0, 2)
        );
    }

    #[test]
    fn the_automated_header_says_what_is_inside_and_cant_remove_all() {
        let s = snap(vec![
            auto("a", SessionState::Blocked),
            auto("b", SessionState::Working),
            auto("c", SessionState::Working),
            auto("d", SessionState::Done),
        ]);
        let key = GroupKey::State(Group::Automated);
        let fold = [key].into();
        let e = entries(
            &s,
            &Filter::default(),
            ViewMode::State,
            &fold,
            &HashSet::new(),
            |_| false,
        );
        let [Entry::Header(h)] = &e[..] else {
            panic!("{e:?}")
        };
        assert_eq!(h.inside, "1 waiting · 2 working · 1 completed");
        assert_eq!((h.count, h.removable), (4, false));
        let s = snap(vec![sess("mine", SessionState::Working, 1)]);
        let e = entries(
            &s,
            &Filter::default(),
            ViewMode::State,
            &fold,
            &HashSet::new(),
            |_| false,
        );
        assert!(matches!(&e[0], Entry::Header(h) if h.inside.is_empty() && h.removable));
    }

    #[test]
    fn a_search_match_shows_inside_the_folded_automated_group() {
        let s = snap(vec![auto("worker", SessionState::Working)]);
        let fold = [GroupKey::State(Group::Automated)];
        assert_eq!(listed(&s, "", ViewMode::State, &fold), ["# Automated 1"]);
        assert_eq!(
            listed(&s, "work", ViewMode::State, &fold),
            ["# Automated", "worker"]
        );
    }

    #[test]
    fn an_automated_rows_summary_says_what_holds_it() {
        let mut s = auto("a", SessionState::Done);
        s.info.detail = Some("asked in the thread".into());
        assert_eq!(summary(&s), "asked in the thread");
        s.info.automated.as_mut().unwrap().waiting_on = Some("chat".into());
        assert_eq!(summary(&s), "waiting on chat · asked in the thread");
        let tag = s.info.automated.as_mut().unwrap();
        tag.waiting_on = None;
        tag.kept = Some("commits on no remote".into());
        assert_eq!(
            summary(&s),
            "not removed: commits on no remote · asked in the thread"
        );
    }

    #[test]
    fn group_keys_spell_as_before() {
        // The folder view breaks title ties on this text, so it keeps the old spelling.
        assert_eq!(GroupKey::State(Group::Working).to_string(), "group:Working");
        assert_eq!(GroupKey::Project("o/r".into()).to_string(), "project:o/r");
        let folder = GroupKey::Folder {
            machine: "mini-1".into(),
            dir: "/Users/me/x".into(),
        };
        assert_eq!(folder.to_string(), "folder:mini-1:/Users/me/x");
    }

    #[test]
    fn groups_are_ordered_and_newest_first() {
        let mut pinned = sess("pin", SessionState::Done, 0);
        pinned.info.pinned = true;
        let s = snap(vec![
            sess("old-work", SessionState::Working, 1),
            sess("fin", SessionState::Done, 5),
            sess("ask", SessionState::Blocked, 2),
            sess("new-work", SessionState::Working, 9),
            sess("odd", SessionState::Unknown, 3),
            pinned,
        ]);
        let e = all(&s);
        assert_eq!(
            names(&s, &e),
            [
                "# Pinned",
                "pin",
                "# Needs input",
                "ask",
                "# Working",
                "new-work",
                "odd",
                "old-work",
                "# Completed",
                "fin"
            ]
        );
        assert_eq!(
            counts(&s),
            Counts {
                blocked: 1,
                working: 3,
                completed: 2,
                ..Counts::default()
            }
        );
    }

    #[test]
    fn created_at_orders_ahead_of_the_start_time() {
        let mut old = sess("old", SessionState::Working, 100);
        old.info.created_at = Some(1);
        let new = sess("new", SessionState::Working, 50);
        let s = snap(vec![old, new]);
        let n = names(&s, &all(&s));
        assert_eq!(n, ["# Working", "new", "old"]);
    }

    fn all(s: &Snapshot) -> Vec<Entry> {
        entries(
            s,
            &Filter::default(),
            ViewMode::State,
            &HashSet::new(),
            &HashSet::new(),
            |_| false,
        )
    }

    #[test]
    fn every_session_is_listed_and_collapsed_groups_keep_their_header() {
        let s = snap(
            (0..8)
                .map(|i| sess(&format!("c{i}"), SessionState::Done, i))
                .chain([sess("w", SessionState::Working, 1)])
                .collect(),
        );
        let n = names(&s, &all(&s));
        assert_eq!(n.len(), 2 + 9);
        assert_eq!(n[3], "c7");
        let folded = HashSet::from([GroupKey::State(Group::Completed)]);
        let hidden = HashSet::from(["c7".to_owned()]);
        let e = entries(
            &s,
            &Filter::default(),
            ViewMode::State,
            &folded,
            &hidden,
            |_| false,
        );
        assert_eq!(names(&s, &e), ["# Working", "w", "# Completed 7"]);
    }

    #[test]
    fn folder_view_groups_by_folder_after_pinned() {
        let mut a = sess("a", SessionState::Done, 1);
        a.info.cwd = "/Users/me/git/app".into();
        let mut b = sess("b", SessionState::Working, 2);
        b.info.cwd = "/srv/tool".into();
        let mut c = sess("c", SessionState::Blocked, 3);
        c.info.cwd = "/Users/me/git/app".into();
        c.machine = "other".into();
        let mut p = sess("p", SessionState::Done, 4);
        p.info.pinned = true;
        let s = snap(vec![a, b, c, p]);
        let e = entries(
            &s,
            &Filter::default(),
            ViewMode::Folder,
            &HashSet::new(),
            &HashSet::new(),
            |_| false,
        );
        assert_eq!(
            names(&s, &e),
            [
                "# Pinned",
                "p",
                "# /srv/tool",
                "b",
                "# ~/git/app · m",
                "a",
                "# ~/git/app · other",
                "c",
            ]
        );
        assert!(e
            .iter()
            .all(|e| !matches!(e, Entry::Header(h) if h.removable)));
    }

    #[test]
    fn folder_view_groups_one_project_across_machines_and_worktrees() {
        let at = |name: &str, machine: &str, dir: &str, project: &str, created: u64| {
            let mut s = sess(name, SessionState::Working, 0);
            s.machine = machine.into();
            s.info.created_at = Some(created);
            s.info.project_dir = dir.into();
            s.info.cwd = format!("{dir}/.claude/worktrees/{name}");
            s.info.project = project.into();
            s
        };
        let s = snap(vec![
            at("new", "laptop", "/Users/me/git/app", "acme/app", 30),
            at("old", "mini", "/Users/ci/work/app", "acme/app", 10),
            at("mid", "laptop", "/Users/me/git/app", "acme/app", 20),
            at("scout", "laptop", "/Users/me/git", "~/git", 5),
            at(
                "api",
                "mini",
                "/Users/ci/work/app/backend",
                "acme/app/backend",
                1,
            ),
        ]);
        let e = entries(
            &s,
            &Filter::default(),
            ViewMode::Folder,
            &HashSet::new(),
            &HashSet::new(),
            |_| false,
        );
        assert_eq!(
            names(&s, &e),
            [
                "# ~/git",
                "scout",
                "# ~/git/app",
                "old",
                "mid",
                "new",
                "# ~/work/app/backend",
                "api",
            ]
        );
    }

    #[test]
    fn filter_parses_prefixes_and_matches() {
        let f = Filter::parse("s:blocked n:Ask   rest of");
        assert_eq!(f.state.as_deref(), Some("blocked"));
        assert_eq!(f.name.as_deref(), Some("ask"));
        assert_eq!(f.text, "rest of");
        assert!(Filter::parse("  ").is_empty());
        assert_eq!(Filter::parse("s:").text, "s:");

        let mut a = sess("Ask the user", SessionState::Blocked, 1);
        a.info.needs = Some("which file?".into());
        let w = sess("asker", SessionState::Working, 1);
        assert!(Filter::parse("s:blocked n:ask").matches(&a));
        assert!(!Filter::parse("s:blocked").matches(&w));
        assert!(Filter::parse("s:needs").matches(&a));
        assert!(Filter::parse("which").matches(&a));
        assert!(!Filter::parse("nothing").matches(&a));
        assert!(Filter::parse("s:work").matches(&w));
    }

    #[test]
    fn a_state_is_found_by_the_word_over_its_group_from_its_first_letters() {
        let blocked = sess("a", SessionState::Blocked, 1);
        let working = sess("b", SessionState::Working, 1);
        let done = sess("c", SessionState::Done, 1);
        let failed = sess("d", SessionState::Failed, 1);
        let mut pinned = sess("e", SessionState::Working, 1);
        pinned.info.pinned = true;
        let mut tagged = sess("f", SessionState::Working, 1);
        tagged.info.automated = Some(Default::default());
        let mut away = sess("g", SessionState::Done, 1);
        away.offline_since = Some(1);
        let all = [blocked, working, done, failed, pinned, tagged, away];
        for (typed, want) in [
            ("s:n", "a"),
            ("s:need", "a"),
            ("s:needs", "a"),
            ("s:input", "a"),
            ("s:blocked", "a"),
            ("s:working", "bef"),
            ("s:comp", "cdg"),
            ("s:Completed", "cdg"),
            ("s:done", "cg"),
            ("s:failed", "d"),
            ("s:pinned", "e"),
            ("s:auto", "f"),
            ("s:offline", "g"),
            ("s:nonsense", ""),
        ] {
            let f = Filter::parse(typed);
            let found = all.iter().filter(|s| f.matches(s));
            let found: String = found.map(|s| s.info.name.as_str()).collect();
            assert_eq!(found, want, "{typed}");
        }
    }

    #[test]
    fn summary_prefers_needs_only_when_blocked() {
        let mut s = sess("x", SessionState::Working, 1);
        s.info.needs = Some("question".into());
        s.info.detail = Some("doing\nthings".into());
        assert_eq!(summary(&s), "doing things");
        s.info.state = SessionState::Blocked;
        assert_eq!(summary(&s), "question");
    }

    fn live(state: SessionState, alive: bool) -> SessionInfo {
        SessionInfo {
            state,
            status: alive.then_some(SessionStatus::Busy),
            ..Default::default()
        }
    }

    fn doing(
        name: &str,
        state: SessionState,
        kind: ActivityKind,
        label: &str,
        started: u64,
    ) -> FleetSession {
        let mut s = sess(name, state, started);
        s.info.status = Some(SessionStatus::Idle);
        s.info.activity = Some(crate::fleet::proto::Activity {
            kind,
            label: label.into(),
            since: Some(7),
            ..Default::default()
        });
        s
    }

    #[test]
    fn a_finished_turn_with_background_work_is_working() {
        let s = doing(
            "fan-out",
            SessionState::Done,
            ActivityKind::Background,
            "waiting on 3 background tasks",
            8,
        );
        assert_eq!(state_group(&s.info), Group::Working);
        assert_eq!(state_label(&s.info), "Working");
        assert_eq!(glyph(&s.info, 0), spinner(0));
        // Nothing pending any more: done.
        let mut s = s;
        s.info.activity = None;
        assert_eq!(state_group(&s.info), Group::Completed);
        assert_eq!(state_label(&s.info), "Done");
    }

    #[test]
    fn idle_and_scheduled_sessions_leave_working() {
        use ActivityKind::*;
        let mut busy = sess("busy", SessionState::Working, 9);
        busy.info.status = Some(SessionStatus::Busy);
        let mut bg = doing(
            "fan-out",
            SessionState::Working,
            Background,
            "waiting on 2 subagents",
            8,
        );
        bg.info.detail = Some("Reviewing the  diff".into());
        let parked = doing(
            "nightly",
            SessionState::Working,
            Scheduled,
            "next wake-up daily 08:17",
            7,
        );
        let rewakes = doing(
            "rewakes",
            SessionState::Done,
            Scheduled,
            "next wake-up scheduled",
            6,
        );
        let stalled = doing("stalled", SessionState::Working, Idle, "idle", 5);
        // An older agent: no activity, grouped by state alone (between steps of a fan-out its
        // process is idle too).
        let mut old = sess("old-agent", SessionState::Working, 4);
        old.info.status = Some(SessionStatus::Idle);
        let fin = sess("fin", SessionState::Done, 3);
        let ask = sess("ask", SessionState::Blocked, 2);
        // A kind from a newer agent: as before.
        let future = doing("future", SessionState::Working, Unknown, "?", 1);
        // Working, but Claude Code's status says it waits for an answer.
        let mut asks = sess("asks-while-working", SessionState::Working, 0);
        asks.info.status = Some(SessionStatus::Waiting);
        asks.info.needs = Some("Which branch?".into());
        let s = snap(vec![
            busy, bg, parked, rewakes, stalled, old, fin, ask, future, asks,
        ]);
        assert_eq!(
            names(&s, &all(&s)),
            [
                "# Needs input",
                "ask",
                "asks-while-working",
                "# Working",
                "busy",
                "fan-out",
                "old-agent",
                "future",
                "# Completed",
                "fin",
                "# Idle",
                "stalled",
                "# Scheduled",
                "nightly",
                "rewakes",
            ]
        );
        assert_eq!(
            counts(&s),
            Counts {
                news: 0,
                blocked: 2,
                working: 4,
                idle: 1,
                completed: 1,
                scheduled: 2,
                automated: 0,
            }
        );
        let by = |n: &str| s.sessions.iter().find(|x| x.info.name == n).unwrap();
        assert_eq!(
            summary(by("fan-out")),
            "waiting on 2 subagents · Reviewing the diff"
        );
        assert_eq!(summary(by("nightly")), "next wake-up daily 08:17");
        assert_eq!(summary(by("old-agent")), "");
        assert_eq!(summary(by("asks-while-working")), "Which branch?");
        assert_eq!(state_label(&by("asks-while-working").info), "Needs input");
        assert_eq!(glyph(&by("asks-while-working").info, 1), '✻');
        assert!(Filter::parse("s:needs").matches(by("asks-while-working")));
        assert!(!Filter::parse("s:work").matches(by("asks-while-working")));
        assert!(!Filter::parse("s:work").matches(by("stalled")));
        assert!(!Filter::parse("s:work").matches(by("nightly")));
        assert_eq!(summary(by("busy")), "");
        assert_eq!(state_label(&by("nightly").info), "Scheduled");
        assert_eq!(state_label(&by("rewakes").info), "Scheduled");
        assert_eq!(state_label(&by("stalled").info), "Idle");
        assert_eq!(state_label(&by("fan-out").info), "Working");
        // Only work in progress spins.
        assert_eq!(glyph(&by("fan-out").info, 1), '✽');
        assert_eq!(glyph(&by("stalled").info, 1), '◦');
        assert_eq!(glyph(&by("nightly").info, 1), '↻');
        assert_eq!(glyph(&by("rewakes").info, 1), '↻');
        // Idle and scheduled rows age from their last activity.
        assert_eq!(row_age(&by("stalled").info), Some(7));
        assert_eq!(row_age(&by("old-agent").info), Some(4));
        assert!(Filter::parse("s:idle").matches(by("stalled")));
        assert!(!Filter::parse("s:idle").matches(by("busy")));
        assert!(Filter::parse("s:sched").matches(by("nightly")));
        assert!(Filter::parse("s:stopped").matches(&{
            let mut x = sess("x", SessionState::Stopped, 1);
            x.info.status = None;
            x
        }));
        assert!(Filter::parse("s:work").matches(by("fan-out")));
    }

    #[test]
    fn a_session_stuck_on_the_model_api_is_working_and_says_why() {
        let mut s = doing(
            "s",
            SessionState::Working,
            ActivityKind::Stalled,
            "can't reach the model API, retrying",
            1,
        );
        s.info.detail = Some("Running the tests".into());
        assert_eq!(state_group(&s.info), Group::Working);
        assert_eq!(
            summary(&s),
            "can't reach the model API, retrying · Running the tests"
        );
    }

    #[test]
    fn pinned_idle_sessions_stay_pinned_and_folders_keep_them() {
        let mut p = doing("p", SessionState::Working, ActivityKind::Idle, "idle", 1);
        p.info.pinned = true;
        let q = doing("q", SessionState::Working, ActivityKind::Scheduled, "", 2);
        let s = snap(vec![p, q]);
        assert_eq!(names(&s, &all(&s)), ["# Pinned", "p", "# Scheduled", "q"]);
        assert_eq!(summary(&s.sessions[1]), "next wake-up scheduled");
        let e = entries(
            &s,
            &Filter::default(),
            ViewMode::Folder,
            &HashSet::new(),
            &HashSet::new(),
            |_| false,
        );
        assert_eq!(names(&s, &e), ["# Pinned", "p", "# no project", "q"]);
    }

    #[test]
    fn glyph_shape_follows_the_process_and_only_live_work_animates() {
        use SessionState::*;
        assert_eq!(glyph(&live(Done, false), 3), '∙');
        assert_eq!(
            glyph(&live(Blocked, false), 3),
            '✻',
            "needs input always shows the star"
        );
        assert_eq!(glyph(&live(Working, false), 1), '∙');
        assert_eq!(glyph(&live(Done, true), 3), '✻');
        assert_eq!(glyph(&live(Blocked, true), 3), '✻');
        assert_eq!(glyph(&live(Working, true), 0), '✻');
        assert_eq!(glyph(&live(Working, true), 1), '✽');
        assert_eq!(glyph(&live(Working, true), 6), '✻');
    }

    #[test]
    fn ages_run_from_creation_until_finished_then_from_the_finish() {
        use SessionState::*;
        let mut i = live(Working, true);
        i.created_at = Some(100);
        i.finished_at = Some(900);
        assert_eq!(row_age(&i), Some(100));
        i.state = Blocked;
        assert_eq!(row_age(&i), Some(100));
        for done in [Done, Failed, Stopped] {
            i.state = done;
            assert_eq!(row_age(&i), Some(900));
        }
        i.finished_at = None;
        assert_eq!(row_age(&i), Some(100));
    }

    #[test]
    fn ages_format() {
        let now = 10_000_000_000;
        assert_eq!(age(now, Some(now - 5_000)), "5s");
        assert_eq!(age(now, Some(now - 125_000)), "2m");
        assert_eq!(age(now, Some(now - 7_300_000)), "2h");
        assert_eq!(age(now, Some(now - 3 * 86_400_000)), "3d");
        assert_eq!(age(now, None), "");
        assert_eq!(age(1, Some(5)), "0s");
    }

    fn pr(state: &str, failed: u32, pending: u32) -> PrInfo {
        PrInfo {
            number: 7,
            state: state.into(),
            checks_failed: failed,
            checks_pending: pending,
            ..Default::default()
        }
    }

    #[test]
    fn pr_tones_follow_state_and_checks() {
        assert_eq!(pr_tone(&pr("merged", 0, 0)), PrTone::Merged);
        assert_eq!(pr_tone(&pr("open", 1, 0)), PrTone::Attention);
        assert_eq!(pr_tone(&pr("open", 0, 2)), PrTone::Attention);
        assert_eq!(pr_tone(&pr("open", 0, 0)), PrTone::Passing);
        assert_eq!(pr_tone(&pr("draft", 0, 0)), PrTone::Muted);
        assert_eq!(pr_tone(&pr("closed", 0, 0)), PrTone::Muted);
        assert_eq!(pr_tone(&pr("", 0, 0)), PrTone::Muted);
    }

    #[test]
    fn pr_cell_counts() {
        assert_eq!(pr_cell(&[]), "");
        assert_eq!(pr_cell(&[pr("open", 0, 0)]), "#7");
        assert_eq!(pr_cell(&[pr("open", 0, 0), pr("merged", 0, 0)]), "2 PRs");
    }

    #[test]
    fn colour_names_map_to_badge_backgrounds() {
        assert_eq!(badge_rgb("green"), Some((0x16, 0xa3, 0x4a)));
        assert_eq!(badge_rgb("Pink"), Some((0xc4, 0x66, 0x86)));
        assert_eq!(badge_rgb("cyan"), Some((0x08, 0x91, 0xb2)));
        for n in ["yellow", "blue", "red", "purple", "orange"] {
            assert!(badge_rgb(n).is_some(), "{n}");
        }
        assert_eq!(badge_rgb("mauve"), None);
    }

    #[test]
    fn the_list_window_centres_the_selection_and_pads_the_end() {
        assert_eq!(scroll_offset(5, 5, 10, 20), 0);
        assert_eq!(scroll_offset(0, 0, 100, 20), 0);
        assert_eq!(scroll_offset(9, 9, 100, 20), 0);
        assert_eq!(scroll_offset(50, 50, 100, 20), 40);
        // The last line stays SCROLL_PAD rows above the bottom of the window.
        let off = scroll_offset(99, 99, 100, 20);
        assert_eq!(off, 100 + SCROLL_PAD - 20);
        assert_eq!(20 - (99 - off) - 1, SCROLL_PAD);
    }

    #[test]
    fn truncate_and_pad_count_columns() {
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("abc", 3), "abc");
        assert_eq!(truncate("ab", 0), "");
        assert_eq!(pad("ab", 4), "ab  ");
        assert_eq!(pad("abcd", 2), "abcd");
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// An online machine at `location` (`None`: untagged) with `repos`.
    fn placed_machine(
        name: &str,
        location: Option<MachineLocation>,
        repos: &[&str],
    ) -> MachineInfo {
        MachineInfo {
            name: name.into(),
            online: true,
            repos: repos
                .iter()
                .map(|r| crate::fleet::proto::Repo {
                    name: r.to_string(),
                    path: format!("/r/{r}"),
                    project: None,
                })
                .collect(),
            location,
            ..Default::default()
        }
    }

    #[test]
    fn parse_takes_remote_and_local_words() {
        let mut s = snap(vec![]);
        s.machines = vec![
            placed_machine("laptop", Some(MachineLocation::Local), &["app"]),
            placed_machine("mini-1", None, &["app"]),
        ];
        let t = Targets::of(&s);
        let r = NewSession::parse("@remote fix it", &t);
        assert_eq!(r.location, Some(MachineLocation::Remote));
        assert_eq!(r.machine, None);
        assert_eq!(r.prompt, "fix it");
        assert_eq!(r.machine_field().as_deref(), Some("@remote"));
        let r = NewSession::parse("fix @app on @LOCAL", &t);
        assert_eq!(r.location, Some(MachineLocation::Local));
        assert_eq!(r.repo.as_deref(), Some("app"));
        assert_eq!(r.prompt, "fix on");
        // One target only: a second stays in the prompt.
        let r = NewSession::parse("@remote @mini-1 go", &t);
        assert_eq!(
            (r.location, r.machine),
            (Some(MachineLocation::Remote), None)
        );
        assert_eq!(r.prompt, "@mini-1 go");
        // A location picks among its machines' repos.
        let req = NewSession::parse("@local go", &t);
        assert_eq!(pick_repo(&req, &s, None), Ok(("app".to_owned(), None)));
    }

    #[test]
    fn machine_named_remote_wins_only_without_tags() {
        let mut s = snap(vec![]);
        s.machines = vec![
            placed_machine("remote", None, &["app"]),
            placed_machine("laptop", None, &["app"]),
        ];
        let r = NewSession::parse("@remote go", &Targets::of(&s));
        assert_eq!((r.machine.as_deref(), r.location), (Some("remote"), None));
        assert_eq!(r.machine_field().as_deref(), Some("remote"));
        // Once a machine is tagged remote, the word is the location.
        s.machines[1].location = Some(MachineLocation::Remote);
        let r = NewSession::parse("@remote go", &Targets::of(&s));
        assert_eq!(
            (r.machine, r.location),
            (None, Some(MachineLocation::Remote))
        );
    }

    #[test]
    fn mention_suggestions_lists_remote_and_local_first_for_at() {
        let mut s = snap(vec![]);
        s.machines = vec![
            placed_machine("laptop", Some(MachineLocation::Local), &["app"]),
            placed_machine("mini-1", None, &["app"]),
            placed_machine("mini-2", Some(MachineLocation::Remote), &["remote-tools"]),
        ];
        let texts = |s: &Snapshot, p: &str| -> Vec<String> {
            mention_suggestions(s, p)
                .into_iter()
                .map(|x| x.text)
                .collect()
        };
        let all = texts(&s, "");
        assert_eq!(all[..2], ["@remote", "@local"]);
        assert_eq!(
            mention_suggestions(&s, "")[0].detail,
            "any remote machine · 2 online"
        );
        assert_eq!(texts(&s, "re")[0], "@remote");
        assert_eq!(texts(&s, "lo"), ["@local"]);
        // With every online machine at one location there is no choice: neither is offered.
        s.machines[0].online = false;
        assert!(!texts(&s, "")
            .iter()
            .any(|t| t == "@remote" || t == "@local"));
    }

    #[test]
    fn input_tokens_are_pulled_out() {
        let t = Targets {
            machines: strs(&["mini-1", "laptop"]),
            tags: vec![],
            repos: [("app", "app"), ("web", "web")]
                .map(|(a, b)| (a.to_owned(), b.to_owned()))
                .to_vec(),
            owners: strs(&["acme"]),
        };
        // With a machine named, an `@owner/repo` of a known owner (or any written
        // `@github.com/…`) is a repo to clone; other paths stay in the prompt.
        let r = NewSession::parse("@mini-1 fix @src/lib.rs in @acme/new", &t);
        assert_eq!(r.repo.as_deref(), Some("acme/new"));
        assert_eq!(r.prompt, "fix @src/lib.rs in");
        let r = NewSession::parse("@mini-1 go @github.com/other/thing/", &t);
        assert_eq!(r.repo.as_deref(), Some("other/thing"));
        let r = NewSession::parse("go @acme/new", &t);
        assert_eq!(r.repo, None, "no machine named: nowhere to clone it");
        let r = NewSession::parse("fix the @app login bug on @mini-1 now please @bob", &t);
        assert_eq!(r.machine.as_deref(), Some("mini-1"));
        assert_eq!(r.repo.as_deref(), Some("app"));
        assert_eq!(r.prompt, "fix the login bug on now please @bob");
        assert_eq!(r.name(), "fix the login bug on");
        let r = NewSession::parse("@WEB   hello", &t);
        assert_eq!((r.repo.as_deref(), r.machine), (Some("web"), None));
        assert_eq!(r.prompt, "hello");
    }

    #[test]
    fn a_repo_is_named_by_folder_or_project_with_an_optional_subfolder() {
        use crate::fleet::proto::{MachineInfo, Repo};
        let repo = |name: &str, project: Option<&str>| Repo {
            name: name.into(),
            path: String::new(),
            project: project.map(Into::into),
        };
        let mut s = snap(vec![]);
        s.machines = vec![
            MachineInfo {
                name: "laptop".into(),
                online: true,
                repos: vec![repo("web-app", Some("acme/app")), repo("notes", None)],
                ..Default::default()
            },
            MachineInfo {
                name: "mini".into(),
                online: true,
                // The same project, cloned under another folder name.
                repos: vec![repo("app", Some("acme/app"))],
                ..Default::default()
            },
        ];
        let t = Targets::of(&s);
        let project = || Some("acme/app".to_owned());
        for word in ["web-app", "app", "Acme/App", "web-app/"] {
            assert_eq!(t.repo(word), Some((project().unwrap(), None)), "{word}");
        }
        assert_eq!(
            t.repo("web-app/backend/src"),
            Some((project().unwrap(), Some("backend/src".into())))
        );
        assert_eq!(
            t.repo("acme/app/backend"),
            Some((project().unwrap(), Some("backend".into())))
        );
        assert_eq!(t.repo("notes/x"), Some(("notes".into(), Some("x".into()))));
        assert_eq!(t.repo("nope/backend"), None);
        let r = NewSession::parse("@app/backend fix the slow test", &t);
        assert_eq!((r.repo, r.subdir), (project(), Some("backend".into())));

        // No @repo: the project the view was started in, when a machine has it.
        let req = NewSession::parse("fix it", &t);
        let here = ("acme/app".to_owned(), Some("shared".to_owned()));
        assert_eq!(
            pick_repo(&req, &s, Some(&here)),
            Ok((here.0.clone(), here.1.clone()))
        );
        let elsewhere = ("acme/other".to_owned(), None);
        assert!(pick_repo(&req, &s, Some(&elsewhere)).is_err());
    }

    #[test]
    fn repo_is_picked_or_explained() {
        use crate::fleet::proto::{MachineInfo, Repo};
        let machine = |name: &str, online: bool, repos: &[&str]| MachineInfo {
            update: None,
            ssh_open: None,
            restart: None,
            name: name.into(),
            host: String::new(),
            user: String::new(),
            ssh: None,
            claude_cmd: None,
            cc_version: None,
            online,
            repos: repos
                .iter()
                .map(|r| Repo {
                    name: r.to_string(),
                    path: String::new(),
                    project: None,
                })
                .collect(),
            load: Default::default(),
            capabilities: vec![],
            resources: Default::default(),
            pooltime_version: None,
            profiles: vec![],
            capacity: None,
            role: None,
            location: None,
        };
        let mut s = snap(vec![]);
        s.machines = vec![
            machine("a", true, &["app"]),
            machine("b", true, &["app", "web"]),
            machine("c", false, &["gone"]),
        ];
        let req = |machine: Option<&str>, repo: Option<&str>| NewSession {
            machine: machine.map(Into::into),
            location: None,
            repo: repo.map(Into::into),
            subdir: None,
            folder: false,
            prompt: "p".into(),
        };
        let picked = |r: &str| Ok((r.to_owned(), None));
        assert_eq!(pick_repo(&req(None, Some("web")), &s, None), picked("web"));
        assert_eq!(pick_repo(&req(Some("a"), None), &s, None), picked("app"));
        assert_eq!(
            pick_repo(&req(None, None), &s, None),
            Err("add @repo: app, web".into())
        );
        assert!(pick_repo(&req(None, None), &snap(vec![]), None).is_err());
    }

    #[test]
    fn at_home_starts_a_session_with_no_project() {
        let machine = |name: &str, repos: &[&str], folders: bool| MachineInfo {
            name: name.into(),
            online: true,
            repos: repos
                .iter()
                .map(|r| crate::fleet::proto::Repo {
                    name: r.to_string(),
                    path: String::new(),
                    project: None,
                })
                .collect(),
            capabilities: if folders {
                vec![crate::fleet::proto::capability::HOME_FOLDER.into()]
            } else {
                vec![]
            },
            ..MachineInfo::default()
        };
        let mut s = snap(vec![]);
        s.machines = vec![
            machine("mini", &["app", "web"], true),
            machine("old", &["app", "web"], false),
        ];
        let t = Targets::of(&s);
        for text in [
            "@home sketch an idea",
            "sketch an idea @~",
            "@HOME sketch an idea",
        ] {
            let r = NewSession::parse(text, &t);
            assert!(r.folder, "{text}");
            assert_eq!(r.prompt, "sketch an idea");
            assert_eq!(pick_repo(&r, &s, None), Ok((FOLDER.to_owned(), None)));
        }
        // A named machine with several repos and none named: a new folder, not a refusal.
        let r = NewSession::parse("@mini sketch", &t);
        assert_eq!(pick_repo(&r, &s, None), Ok((FOLDER.to_owned(), None)));
        // Unless it can't make one.
        let r = NewSession::parse("@old sketch", &t);
        assert_eq!(pick_repo(&r, &s, None), Err("add @repo: app, web".into()));
        // No machine named: the refusal stays, offering @home.
        let r = NewSession::parse("sketch", &t);
        assert_eq!(
            pick_repo(&r, &s, None),
            Err("add @repo (or @home for a new folder): app, web".into())
        );
        // A repo named `home`, or a machine, wins over the word.
        s.machines.push(machine("x", &["home"], true));
        let r = NewSession::parse("@home go", &Targets::of(&s));
        assert!(!r.folder);
        assert_eq!(r.repo.as_deref(), Some("home"));
        s.machines.pop();
        s.machines.push(machine("home", &[], true));
        let r = NewSession::parse("@home go", &Targets::of(&s));
        assert!(!r.folder);
        assert_eq!(r.machine.as_deref(), Some("home"));
        // Offered as a completion while no machine or repo is named `home`.
        assert!(!mention_suggestions(&s, "ho")
            .iter()
            .any(|x| x.text == "@home" && x.detail.starts_with("no project")));
        s.machines.pop();
        assert!(mention_suggestions(&s, "ho")
            .iter()
            .any(|x| x.text == "@home" && x.detail.starts_with("no project")));
        assert!(machine_has_repo(&s.machines[0], FOLDER));
        assert!(!machine_has_repo(&s.machines[1], FOLDER));
    }

    #[test]
    fn groups_follow_state_order_with_unstamped_on_top_and_pins_in_pin_order() {
        let mut v: Vec<FleetSession> = [
            ("stamped-low", 5, 100),
            ("stamped-high", 9, 100),
            ("fresh-old", 0, 1),
            ("fresh-new", 0, 2),
        ]
        .into_iter()
        .map(|(n, order, started)| {
            let mut s = sess(n, SessionState::Working, started);
            s.info.order = (order > 0).then_some(order);
            s
        })
        .collect();
        for (n, pin) in [("pin-b", 1), ("pin-a", 0), ("pin-none", 9)] {
            let mut s = sess(n, SessionState::Done, 1);
            s.info.pinned = true;
            s.info.pin_order = (pin != 9).then_some(pin);
            v.push(s);
        }
        let s = snap(v);
        assert_eq!(
            names(&s, &all(&s)),
            [
                "# Pinned",
                "pin-a",
                "pin-b",
                "pin-none",
                "# Working",
                "fresh-new",
                "fresh-old",
                "stamped-high",
                "stamped-low",
            ]
        );
    }
}
