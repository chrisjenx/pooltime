//! The assistant in `pooltime view`: what the server's `/fleet/v1/assistant` routes answer, the
//! Assistant mode's state, keys and screen, the small additions to the session list, and the
//! text of `pooltime view assistant`.
//!
//! Everything here is inert unless the server has the assistant on ([`App::assistant_on`]): no
//! request is made and the list renders as it always did.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use serde::Deserialize;

use super::app::{Action, App};
use super::input::Input;
use super::model::{age, counts_for, pad, truncate, ProfileFilter, ViewMode};
use super::ui::{AMBER, DARK_GREY, GREY, LAVENDER};
use crate::config::{Care, Level};
use crate::fleet::proto::{server_capability, FleetSession, Snapshot};

/// A reply or "that was wrong" is only for a reply the assistant sent.
const SENT_KINDS: [&str; 2] = ["handled", "guessed"];
/// A session the assistant answered this recently says so in the list.
const ANSWERED_FOR: Duration = Duration::from_secs(10 * 60);
/// How long a failed fetch waits before the next try: in the mode, where it is shown, and
/// elsewhere, where it is not.
const RETRY_SHOWN: Duration = Duration::from_secs(5);
const RETRY_QUIET: Duration = Duration::from_secs(30);
/// After the row under the cursor vanished and the cursor landed on a neighbour, keys that act
/// at once ignore this long (unless the cursor is moved), so a key meant for the old row never
/// lands on the new one.
const DISPLACED_FOR: Duration = Duration::from_millis(1500);
const LEVEL_WIDTH: usize = 9;
const CARE_WIDTH: usize = 7;
const AGE_WIDTH: usize = 4;
/// The levels in the order `l` steps through them.
const LEVELS: [Level; 5] = [
    Level::Off,
    Level::Watch,
    Level::Shadow,
    Level::Safe,
    Level::Autopilot,
];
const CARES: [Care; 3] = [Care::Strict, Care::Normal, Care::Relaxed];

// ---- what the routes answer (the parts the view uses) ----

/// One item of `GET /fleet/v1/assistant` (the server's store `Item`, read leniently).
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct AItem {
    pub id: i64,
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub name: String,
    pub level: Level,
    pub care: Care,
    /// `held`, `handled`, `guessed`, `would_reply` or `would_hold`.
    pub kind: String,
    #[serde(default)]
    pub stall: String,
    #[serde(default)]
    pub question: Option<String>,
    /// What was sent, or would have been.
    #[serde(default)]
    pub reply: Option<String>,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub resolution: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Budget {
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub used_share: Option<f64>,
    #[serde(default)]
    pub allowance: f64,
    /// `ok` or `paused`.
    #[serde(default)]
    pub state: String,
}

/// `GET /fleet/v1/assistant`.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Overview {
    pub paused: bool,
    pub needs_you: Vec<AItem>,
    pub to_check: Vec<AItem>,
    pub handled: Vec<AItem>,
    pub judging: Vec<String>,
    pub budgets: Vec<Budget>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Figures {
    pub shadow_matched: u32,
    pub shadow_differed: u32,
    pub sent: u32,
    pub kept: u32,
    pub undone: u32,
    pub wrong: u32,
}

/// A change of level the track record argues for: `{"raise": "safe"}` or `{"lower": "shadow"}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Suggest {
    Raise(Level),
    Lower(Level),
}

/// One project of `GET /fleet/v1/assistant/projects`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ProjectRow {
    pub profile: String,
    pub project: String,
    pub level: Level,
    pub care: Care,
    #[serde(default)]
    pub figures: Figures,
    #[serde(default)]
    pub suggestion: Option<Suggest>,
}

/// What a fetch brought back.
#[derive(Clone, Debug, PartialEq)]
pub struct Fetched {
    /// The brief's version it was asked at.
    pub version: u64,
    /// The profile it was asked for; `None` is every profile.
    pub profile: Option<String>,
    pub overview: Overview,
    /// Left out when the fetch was for a list mode's header only.
    pub projects: Option<Vec<ProjectRow>>,
}

/// What the event loop is asked to fetch ([`App::assistant_wanted`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub version: u64,
    pub profile: Option<String>,
    pub projects: bool,
    pub since: u64,
}

/// What a level or care setting applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    Project { profile: String, project: String },
    Session(String),
}

// ---- the mode's state ----

/// A row the cursor can rest on, by identity (so a refresh keeps it).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Sel {
    Item(i64),
    Project(String, String),
    Handled,
}

/// What the bottom input line is being used for in the mode.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Compose {
    Reply { id: i64, label: String },
    Wrong { id: i64, label: String },
}

/// An answer the server wanted a second thought about (a 409 that `force` overrides).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Confirm {
    id: i64,
    /// "project · session", so the prompt says which answer it is.
    label: String,
    text: String,
    reason: String,
}

#[derive(Default)]
pub struct State {
    pub overview: Option<Overview>,
    pub projects: Vec<ProjectRow>,
    /// "Handled since": what the handled count and its clock time start from.
    pub since: u64,
    /// Whether the assistant was on at some point (so `since` is worth saving).
    pub seen: bool,
    /// (version, profile, with projects) of the last answer.
    fetched: Option<(u64, Option<String>, bool)>,
    in_flight: bool,
    retry_at: Option<Instant>,
    sel: Option<Sel>,
    idx: usize,
    handled_open: bool,
    compose: Option<Compose>,
    /// What is typed for a reply or a "wrong" note: its own, so the list's prompt draft (and
    /// its yank slot) are never touched.
    pub draft: Input,
    confirm: Option<Confirm>,
    /// Until when keys that act at once are ignored ([`DISPLACED_FOR`]).
    guard_until: Option<Instant>,
    /// Sessions the owner took over, as the server last said.
    driving: HashSet<String>,
}

impl State {
    /// Forget everything fetched, as when the server turns the assistant off.
    pub fn reset(&mut self) {
        *self = State {
            since: self.since,
            seen: self.seen,
            ..State::default()
        };
    }

    /// Leaving the mode: nothing typed or asked carries over.
    pub fn leave(&mut self) {
        self.compose = None;
        self.confirm = None;
        self.draft.clear();
        self.guard_until = None;
    }

    /// A confirmation to send anyway is waiting for `y` or `n`.
    pub fn confirming(&self) -> bool {
        self.confirm.is_some()
    }

    /// What the footer says in the mode while something is being asked, if anything.
    pub fn prompt(&self) -> Option<String> {
        if let Some(c) = &self.confirm {
            return Some(format!(
                "{}: {} — y to send anyway, n or esc to cancel",
                c.label, c.reason
            ));
        }
        match &self.compose {
            Some(Compose::Reply { .. }) => Some("enter to send · esc to cancel".into()),
            Some(Compose::Wrong { .. }) => Some("enter to mark it wrong · esc to cancel".into()),
            None => None,
        }
    }

    /// The input line's hint in the mode.
    pub fn placeholder(&self) -> String {
        match &self.compose {
            Some(Compose::Reply { label, .. }) => format!("reply to {label}"),
            Some(Compose::Wrong { label, .. }) => {
                format!("what was wrong with {label}? (optional)")
            }
            None => "r to reply to the selected item · ? for keys".into(),
        }
    }

    /// Whether the input line is in use for a reply or a "wrong" note.
    pub fn composing(&self) -> bool {
        self.compose.is_some()
    }
}

/// The part of a 409 that says why, when sending with `force` would get past it ("the session
/// has moved on", "couldn't check the session before sending"); `None` for any other refusal
/// (already resolved, another answer on its way), which `force` does not override.
pub fn force_reason(message: &str) -> Option<String> {
    if !message.contains("\"force\": true") {
        return None;
    }
    let why = message
        .split(": send with")
        .next()
        .unwrap_or(message)
        .trim();
    Some(why.to_owned())
}

/// The next level in the cycle `l` steps through (off, watch, shadow, safe, autopilot, then off).
pub fn next_level(level: Level) -> Level {
    let at = LEVELS.iter().position(|l| *l == level).unwrap_or(0);
    LEVELS[(at + 1) % LEVELS.len()]
}

/// The next care in the cycle `c` steps through (strict, normal, relaxed, then strict).
pub fn next_care(care: Care) -> Care {
    let at = CARES.iter().position(|c| *c == care).unwrap_or(0);
    CARES[(at + 1) % CARES.len()]
}

/// `HH:MM` on this machine's clock.
pub fn clock(ms: u64) -> String {
    let at = time::OffsetDateTime::from_unix_timestamp((ms / 1000) as i64)
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    let at = at.to_offset(crate::analytics::local_offset(at));
    format!("{:02}:{:02}", at.hour(), at.minute())
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What an item says it needs, in one line, as the lists show it.
pub fn item_text(i: &AItem) -> String {
    let said = |text: &Option<String>| text.as_deref().map(one_line).filter(|t| !t.is_empty());
    let asked = || said(&i.question).unwrap_or_else(|| stall_label(&i.stall).into());
    match i.kind.as_str() {
        "would_reply" => match said(&i.reply) {
            Some(r) => format!("I would have said \"{r}\""),
            None => asked(),
        },
        "guessed" => match said(&i.reply) {
            Some(r) => format!("answered \"{r}\" (a guess)"),
            None => asked(),
        },
        "handled" => match said(&i.reply) {
            Some(r) => format!("answered \"{r}\""),
            None => asked(),
        },
        _ => asked(),
    }
}

/// A stall kind in words, for an item whose text is not stored.
fn stall_label(stall: &str) -> &'static str {
    match stall {
        "permission" => "Needs a permission",
        "offer" => "Made an offer",
        "loose_ends" => "Left loose ends",
        "silent_end" => "Stopped without saying why",
        "waiting" => "Is waiting for something",
        "buried_ask" => "Has an ask buried under later output",
        _ => "Asked a question",
    }
}

/// The track record in one line: how shadow decisions matched, what was sent and kept, and the
/// level the figures argue for.
pub fn figures_text(p: &ProjectRow) -> String {
    let f = &p.figures;
    let mut parts = Vec::new();
    let shadow = f.shadow_matched + f.shadow_differed;
    if shadow > 0 {
        parts.push(format!("{} of {shadow} matched", f.shadow_matched));
        if f.shadow_differed > 0 {
            parts.push(format!("{} differed", f.shadow_differed));
        }
    }
    if f.sent > 0 {
        parts.push(format!("{} sent", f.sent));
        parts.push(format!("{} kept", f.kept));
    }
    if f.undone > 0 {
        parts.push(format!("{} undone", f.undone));
    }
    if f.wrong > 0 {
        parts.push(format!("{} wrong", f.wrong));
    }
    if let Some(Suggest::Raise(to) | Suggest::Lower(to)) = p.suggestion {
        parts.push(format!("move to {}?", to.as_str()));
    }
    parts.join(" · ")
}

fn budget_text(b: &Budget) -> String {
    if b.state == "paused" {
        return "budget used up for now".into();
    }
    let allowed = format!("{:.0}%", b.allowance * 100.0);
    match b.used_share {
        Some(used) => format!("budget {:.0}% of {allowed} this week", used * 100.0),
        None => format!("budget {allowed} this week"),
    }
}

// ---- the app's side ----

/// A row in display order.
enum Row<'a> {
    Item(&'a AItem),
    Project(&'a ProjectRow),
    Handled,
}

impl Row<'_> {
    fn key(&self) -> Sel {
        match self {
            Row::Item(i) => Sel::Item(i.id),
            Row::Project(p) => Sel::Project(p.profile.clone(), p.project.clone()),
            Row::Handled => Sel::Handled,
        }
    }
}

impl App {
    /// The server runs the assistant: it says so and sends its brief.
    pub fn assistant_on(&self) -> bool {
        self.snap.assistant.is_some()
            && self
                .snap
                .server_capabilities
                .iter()
                .any(|c| c == server_capability::ASSISTANT)
    }

    /// Whether an item (or anything of a session) shows under the profile filter: by its
    /// session when that is listed, else by its own profile.
    fn assistant_visible(&self, session_id: &str, profile: &str) -> bool {
        match self
            .snap
            .sessions
            .iter()
            .find(|s| s.info.session_id == session_id)
        {
            Some(s) => self.profile.matches(&s.info),
            None => self.profile.id().is_none_or(|id| id == profile),
        }
    }

    fn assistant_items<'a>(&'a self, list: &'a [AItem]) -> impl Iterator<Item = &'a AItem> {
        list.iter()
            .filter(|i| self.assistant_visible(&i.session_id, &i.profile))
    }

    /// The handled items since [`State::since`] (the fetch reaches further back).
    fn assistant_handled(&self) -> impl Iterator<Item = &AItem> {
        let since = self.assistant.since;
        self.assistant
            .overview
            .iter()
            .flat_map(|ov| self.assistant_items(&ov.handled))
            .filter(move |i| i.created_at >= since)
    }

    fn assistant_projects(&self) -> impl Iterator<Item = &ProjectRow> {
        self.assistant
            .projects
            .iter()
            .filter(|p| self.profile.id().is_none_or(|id| id == p.profile))
    }

    /// Rows the cursor visits, in the order they show.
    fn assistant_rows(&self) -> Vec<Row<'_>> {
        let mut rows = Vec::new();
        if let Some(ov) = &self.assistant.overview {
            rows.extend(self.assistant_items(&ov.needs_you).map(Row::Item));
            rows.extend(self.assistant_items(&ov.to_check).map(Row::Item));
        }
        rows.push(Row::Handled);
        if self.assistant.handled_open {
            rows.extend(self.assistant_handled().map(Row::Item));
        }
        rows.extend(self.assistant_projects().map(Row::Project));
        rows
    }

    /// Put the cursor back on its row after the rows changed; if the row is gone, on the one
    /// now at its place.
    pub(super) fn assistant_fix(&mut self) {
        let keys: Vec<Sel> = self.assistant_rows().iter().map(Row::key).collect();
        let st = &mut self.assistant;
        let found = st
            .sel
            .as_ref()
            .and_then(|s| keys.iter().position(|k| k == s));
        if found.is_none() && st.sel.is_some() {
            // The row the cursor was on is gone and it lands on another.
            st.guard_until = Some(Instant::now() + DISPLACED_FOR);
        }
        let at = found.unwrap_or_else(|| st.idx.min(keys.len().saturating_sub(1)));
        st.idx = at;
        st.sel = keys.get(at).cloned();
    }

    pub(super) fn assistant_step(&mut self, delta: isize) {
        let n = self.assistant_rows().len();
        let st = &mut self.assistant;
        st.idx = (st.idx as isize + delta).clamp(0, n as isize - 1) as usize;
        st.sel = None;
        st.guard_until = None;
        self.assistant_fix();
    }

    fn assistant_paused(&self) -> bool {
        self.snap.assistant.as_ref().is_some_and(|b| b.paused)
    }

    fn assistant_item_at_cursor(&self) -> Option<&AItem> {
        match self.assistant_rows().into_iter().nth(self.assistant.idx)? {
            Row::Item(i) => Some(i),
            _ => None,
        }
    }

    /// The project row of `profile`/`project`, when listed.
    fn assistant_project(&self, profile: &str, project: &str) -> Option<&ProjectRow> {
        self.assistant
            .projects
            .iter()
            .find(|p| p.profile == profile && p.project == project)
    }

    /// The level shown for a session: the one the brief gives (sessions at shadow or above),
    /// else its project's, else what the item was made at.
    fn assistant_level_of(&self, i: &AItem) -> Level {
        self.snap
            .assistant
            .as_ref()
            .and_then(|b| b.levels.get(&i.session_id).copied())
            .or_else(|| {
                self.assistant_project(&i.profile, &i.project)
                    .map(|p| p.level)
            })
            .unwrap_or(i.level)
    }

    // -- fetching --

    /// What to fetch now, if anything: once the mode is first asked for, again whenever the
    /// brief's version or the profile filter changes, and (for the header's handled count) in
    /// the list modes too. One at a time; a failure waits. With the assistant off, nothing.
    pub fn assistant_wanted(&mut self, now: Instant) -> Option<Request> {
        if !self.assistant_on() {
            if self.assistant.fetched.is_some() || self.assistant.in_flight {
                self.assistant.reset();
            }
            return None;
        }
        let version = self.snap.assistant.as_ref()?.version;
        let profile = self.profile.id().map(str::to_owned);
        let projects = self.mode == ViewMode::Assistant;
        let st = &mut self.assistant;
        st.seen = true;
        if st.in_flight || st.retry_at.is_some_and(|t| now < t) {
            return None;
        }
        let stale = match &st.fetched {
            None => true,
            Some((v, p, with)) => *v != version || *p != profile || (projects && !with),
        };
        if !stale {
            return None;
        }
        st.in_flight = true;
        Some(Request {
            version,
            profile,
            projects,
            // Far enough back to know what was answered in the last 10 minutes ("answered 2m
            // ago"), whatever "handled since" counts from.
            since: st
                .since
                .min(crate::util::now_ms().saturating_sub(ANSWERED_FOR.as_millis() as u64)),
        })
    }

    pub fn assistant_loaded(&mut self, f: Fetched) {
        let st = &mut self.assistant;
        st.in_flight = false;
        st.retry_at = None;
        st.fetched = Some((f.version, f.profile, f.projects.is_some()));
        st.overview = Some(f.overview);
        if let Some(projects) = f.projects {
            st.projects = projects;
        }
        self.assistant_fix();
    }

    pub fn assistant_failed(&mut self, text: String, now: Instant) {
        let shown = self.mode == ViewMode::Assistant;
        let st = &mut self.assistant;
        st.in_flight = false;
        st.retry_at = Some(now + if shown { RETRY_SHOWN } else { RETRY_QUIET });
        if shown {
            self.set_status(text, true, now);
        }
    }

    /// The server refused an answer in a way `force` gets past. The reply arrives late, so it
    /// only asks (`y` sends anyway) when the owner is in the mode with nothing being typed and
    /// no earlier question open; otherwise it is an error naming the item, and the owner
    /// answers again from the mode.
    pub fn assistant_conflict(&mut self, id: i64, text: String, reason: String, now: Instant) {
        let label = self.assistant_label(id);
        let st = &self.assistant;
        if self.mode != ViewMode::Assistant || st.composing() || st.confirming() {
            self.set_status(
                format!("{label}: {reason}. Answer it again from the Assistant mode (ctrl+s)"),
                true,
                now,
            );
            return;
        }
        self.assistant.confirm = Some(Confirm {
            id,
            label,
            text,
            reason,
        });
    }

    /// "project · session" of item `id`, as far as the fetched lists know it.
    fn assistant_label(&self, id: i64) -> String {
        self.assistant
            .overview
            .iter()
            .flat_map(|ov| ov.needs_you.iter().chain(&ov.to_check).chain(&ov.handled))
            .find(|i| i.id == id)
            .map_or_else(|| "that item".to_owned(), item_label)
    }

    /// The server said whether the owner now drives a session.
    pub fn assistant_driving(&mut self, session_id: &str, on: bool) {
        if on {
            self.assistant.driving.insert(session_id.to_owned());
        } else {
            self.assistant.driving.remove(session_id);
        }
    }

    // -- the list's additions --

    /// The clause at the end of the list header's counts: `· 3 need you · 7 handled since
    /// 23:40`, each part only when there is something; empty when the assistant is off.
    pub fn assistant_clause(&self) -> String {
        if !self.assistant_on() {
            return String::new();
        }
        let (needs, handled) = self.assistant_counts();
        let mut out = String::new();
        if needs > 0 {
            out.push_str(&format!(" · {needs} need you"));
        }
        if handled > 0 {
            out.push_str(&format!(
                " · {handled} handled since {}",
                clock(self.assistant.since)
            ));
        }
        out
    }

    /// (needing you, handled since), under the profile filter.
    fn assistant_counts(&self) -> (usize, usize) {
        let handled = self.assistant_handled().count();
        let needs = match (&self.profile, &self.snap.assistant) {
            (ProfileFilter::All, Some(b)) => b.needs_you as usize,
            _ => self
                .assistant
                .overview
                .as_ref()
                .map_or(0, |ov| self.assistant_items(&ov.needs_you).count()),
        };
        (needs, handled)
    }

    /// What replaces a session's detail text in the list while the assistant is on it:
    /// "answering…" while it judges, "answered 2m ago" for ten minutes after it replied.
    pub fn assistant_note(&self, s: &FleetSession, now_ms: u64) -> Option<String> {
        let brief = self
            .snap
            .assistant
            .as_ref()
            .filter(|_| self.assistant_on())?;
        let id = &s.info.session_id;
        if brief.judging.contains(id) {
            return Some("answering…".into());
        }
        let ov = self.assistant.overview.as_ref()?;
        let window = ANSWERED_FOR.as_millis() as u64;
        ov.handled
            .iter()
            .filter(|i| i.session_id == *id && i.resolution.as_deref() != Some("undone"))
            .map(|i| i.created_at)
            .filter(|at| now_ms.saturating_sub(*at) < window)
            .max()
            .map(|at| format!("answered {} ago", age(now_ms, Some(at))))
    }

    /// The level shown at a list row's right edge: only for sessions at shadow or above.
    pub fn assistant_row_level(&self, s: &FleetSession) -> Option<Level> {
        if !self.assistant_on() {
            return None;
        }
        self.snap
            .assistant
            .as_ref()?
            .levels
            .get(&s.info.session_id)
            .copied()
    }

    // -- keys --

    /// Keys in the Assistant mode. Bare letters are commands here (there is no new-session
    /// prompt); the input line only takes text while a reply or a "wrong" note is typed.
    pub(super) fn assistant_key(&mut self, key: KeyEvent, now: Instant) -> Action {
        if let Some(c) = self.assistant.confirm.clone() {
            // Only `y` sends: an Enter meant for something else never does.
            return match key.code {
                KeyCode::Char('y' | 'Y') => {
                    self.assistant.confirm = None;
                    Action::AssistantAnswer {
                        id: c.id,
                        text: c.text,
                        force: true,
                    }
                }
                KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    // Leaving the mode drops the question.
                    self.switch_view();
                    Action::None
                }
                KeyCode::Esc | KeyCode::Char('n' | 'N') => {
                    self.assistant.confirm = None;
                    self.set_status("not sent", false, now);
                    Action::None
                }
                _ => Action::None,
            };
        }
        if self.assistant.compose.is_some() {
            return self.compose_key(key, now);
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        if ctrl || alt {
            return match key.code {
                KeyCode::Char('s') if ctrl => {
                    self.switch_view();
                    Action::None
                }
                _ => Action::None,
            };
        }
        match key.code {
            KeyCode::Esc if self.help => self.help = false,
            KeyCode::Esc => {
                self.mode = ViewMode::State;
                self.assistant.leave();
                self.fix_selection();
            }
            KeyCode::Char('?') => self.help = !self.help,
            KeyCode::Up => self.assistant_step(-1),
            KeyCode::Down => self.assistant_step(1),
            KeyCode::PageUp => self.assistant_step(-(self.page as isize)),
            KeyCode::PageDown => self.assistant_step(self.page as isize),
            KeyCode::Home => self.assistant_step(isize::MIN / 2),
            KeyCode::End => self.assistant_step(isize::MAX / 2),
            KeyCode::Enter | KeyCode::Right | KeyCode::Left => {
                if self.assistant.sel == Some(Sel::Handled) {
                    self.assistant.handled_open = match key.code {
                        KeyCode::Left => false,
                        KeyCode::Right => true,
                        _ => !self.assistant.handled_open,
                    };
                    self.assistant_fix();
                }
            }
            KeyCode::Char('p') if !shift => self.cycle_profile(),
            KeyCode::Char('P' | 'p') => {
                return Action::AssistantPause(!self.assistant_paused());
            }
            KeyCode::Char('o') => return self.assistant_open(now),
            KeyCode::Char('r') => self.assistant_start(true, now),
            KeyCode::Char('w') => self.assistant_start(false, now),
            KeyCode::Char('t' | 'l' | 'L' | 'c' | 'x' | 'u') if self.assistant_guarded(now) => {}
            KeyCode::Char('t') => return self.assistant_drive(now),
            KeyCode::Char('l') => return self.assistant_level(false, now),
            KeyCode::Char('L') => return self.assistant_level(true, now),
            KeyCode::Char('c') => return self.assistant_care(now),
            KeyCode::Char('x') => return self.assistant_resolve(Resolve::Dismiss, now),
            KeyCode::Char('u') => return self.assistant_resolve(Resolve::Undo, now),
            _ => {}
        }
        Action::None
    }

    /// Whether keys that act at once are ignored now (see [`DISPLACED_FOR`]); says so when so.
    fn assistant_guarded(&mut self, now: Instant) -> bool {
        let guarded = self.assistant.guard_until.is_some_and(|t| now < t);
        if guarded {
            self.set_status("the list just changed: move or press again", false, now);
        }
        guarded
    }

    fn compose_key(&mut self, key: KeyEvent, now: Instant) -> Action {
        if let Some(a) = self.newline_or_paste(key) {
            return a;
        }
        if self.arrow_in_text(key) {
            return Action::None;
        }
        match key.code {
            KeyCode::Esc => {
                self.assistant.compose = None;
                self.assistant.draft.clear();
                Action::None
            }
            KeyCode::Enter => {
                let text = self.assistant.draft.text.trim().to_owned();
                let Some(compose) = self.assistant.compose.clone() else {
                    return Action::None;
                };
                match compose {
                    Compose::Reply { .. } if text.is_empty() => {
                        self.set_status("write the answer first", true, now);
                        Action::None
                    }
                    Compose::Reply { id, .. } => {
                        self.assistant.compose = None;
                        self.assistant.draft.clear();
                        Action::AssistantAnswer {
                            id,
                            text,
                            force: false,
                        }
                    }
                    Compose::Wrong { id, .. } => {
                        self.assistant.compose = None;
                        self.assistant.draft.clear();
                        Action::AssistantWrong {
                            id,
                            text: Some(text).filter(|t| !t.is_empty()),
                        }
                    }
                }
            }
            _ => self.edit_key(key).unwrap_or(Action::None),
        }
    }

    /// `r` (a reply) or `w` ("that was wrong") on the item under the cursor.
    fn assistant_start(&mut self, reply: bool, now: Instant) {
        let Some(i) = self.assistant_item_at_cursor() else {
            self.set_status("pick an item first", true, now);
            return;
        };
        let (id, label) = (i.id, format!("{} · {}", i.project, i.name));
        if !reply && !SENT_KINDS.contains(&i.kind.as_str()) {
            self.set_status("nothing was sent for this item", true, now);
            return;
        }
        self.assistant.draft.clear();
        self.assistant.compose = Some(if reply {
            Compose::Reply { id, label }
        } else {
            Compose::Wrong { id, label }
        });
    }

    fn assistant_open(&mut self, now: Instant) -> Action {
        let Some(i) = self.assistant_item_at_cursor() else {
            self.set_status("pick an item first", true, now);
            return Action::None;
        };
        match self
            .snap
            .sessions
            .iter()
            .find(|s| s.info.session_id == i.session_id)
        {
            Some(s) => Action::Attach(s.clone()),
            None => {
                self.set_status("that session is not online", true, now);
                Action::None
            }
        }
    }

    fn assistant_drive(&mut self, now: Instant) -> Action {
        let Some(i) = self.assistant_item_at_cursor() else {
            self.set_status("pick an item first", true, now);
            return Action::None;
        };
        let on = !self.assistant.driving.contains(&i.session_id);
        Action::AssistantDriving {
            session_id: i.session_id.clone(),
            on,
        }
    }

    /// `l`: the level of the project under the cursor (of an item's project too); `L`: the
    /// override of an item's own session.
    fn assistant_level(&mut self, session: bool, now: Instant) -> Action {
        let rows = self.assistant_rows();
        let (scope, current) = match rows.into_iter().nth(self.assistant.idx) {
            Some(Row::Item(_)) if session && self.assistant_paused() => {
                self.set_status(
                    "paused: levels are capped at shadow, so a session's level can't be set; resume first",
                    true,
                    now,
                );
                return Action::None;
            }
            Some(Row::Item(i)) if session => (
                Scope::Session(i.session_id.clone()),
                self.assistant_level_of(i),
            ),
            Some(Row::Item(i)) if i.project.is_empty() => {
                self.set_status(
                    "this session has no project: L sets its own level",
                    true,
                    now,
                );
                return Action::None;
            }
            Some(Row::Item(i)) => (
                Scope::Project {
                    profile: i.profile.clone(),
                    project: i.project.clone(),
                },
                self.assistant_project(&i.profile, &i.project)
                    .map_or(i.level, |p| p.level),
            ),
            Some(Row::Project(p)) if !session => (
                Scope::Project {
                    profile: p.profile.clone(),
                    project: p.project.clone(),
                },
                p.level,
            ),
            _ => {
                let what = if session {
                    "an item to set its session"
                } else {
                    "a project or an item"
                };
                self.set_status(format!("pick {what} first"), true, now);
                return Action::None;
            }
        };
        Action::AssistantSetting {
            scope,
            level: Some(next_level(current)),
            care: None,
        }
    }

    fn assistant_care(&mut self, now: Instant) -> Action {
        let rows = self.assistant_rows();
        let (scope, current) = match rows.into_iter().nth(self.assistant.idx) {
            Some(Row::Item(i)) if !i.project.is_empty() => (
                Scope::Project {
                    profile: i.profile.clone(),
                    project: i.project.clone(),
                },
                self.assistant_project(&i.profile, &i.project)
                    .map_or(i.care, |p| p.care),
            ),
            Some(Row::Project(p)) => (
                Scope::Project {
                    profile: p.profile.clone(),
                    project: p.project.clone(),
                },
                p.care,
            ),
            _ => {
                self.set_status("pick a project or an item first", true, now);
                return Action::None;
            }
        };
        Action::AssistantSetting {
            scope,
            level: None,
            care: Some(next_care(current)),
        }
    }

    fn assistant_resolve(&mut self, what: Resolve, now: Instant) -> Action {
        let Some(i) = self.assistant_item_at_cursor() else {
            self.set_status("pick an item first", true, now);
            return Action::None;
        };
        let id = i.id;
        match what {
            Resolve::Dismiss => Action::AssistantDismiss(id),
            Resolve::Undo if SENT_KINDS.contains(&i.kind.as_str()) => Action::AssistantUndo(id),
            Resolve::Undo => {
                self.set_status("nothing was sent for this item", true, now);
                Action::None
            }
        }
    }

    // -- the screen --

    /// The mode's lines and the line the cursor is on.
    pub(super) fn assistant_lines(&self, width: usize, now_ms: u64) -> (Vec<Line<'static>>, usize) {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let grey = Style::new().fg(GREY);
        let mut out: Vec<Line<'static>> = Vec::new();
        let mut cursor_line = 0;
        let cursor = self.assistant.idx;
        let mut at = 0usize;
        let focus = !self.assistant.composing() && !self.assistant.confirming();

        let (needs, handled) = self.assistant_counts();
        let working = counts_for(&self.snap, &self.profile).working;
        let mut head = format!(" Assistant · {needs} need you");
        if handled > 0 {
            head.push_str(&format!(
                " · {handled} handled since {}",
                clock(self.assistant.since)
            ));
        }
        if working > 0 {
            head.push_str(&format!(" · {working} working"));
        }
        let budgets: Vec<&Budget> = self
            .assistant
            .overview
            .iter()
            .flat_map(|ov| &ov.budgets)
            .filter(|b| self.profile.id().is_none_or(|id| id == b.profile))
            .collect();
        let mut spans = vec![Span::styled(head.clone(), bold)];
        if let [one] = budgets.as_slice() {
            let text = budget_text(one);
            let room = width.saturating_sub(head.chars().count() + text.chars().count() + 1);
            spans.push(Span::raw(" ".repeat(room.max(2))));
            spans.push(Span::styled(text, grey));
        }
        out.push(Line::from(spans));
        if budgets.len() > 1 {
            for b in &budgets {
                let label = self.profile_label(&b.profile);
                out.push(Line::styled(
                    format!("   {label}: {}", budget_text(b)),
                    grey,
                ));
            }
        }
        if self.snap.assistant.as_ref().is_some_and(|b| b.paused) {
            out.push(Line::styled(
                " Paused: nothing is sent",
                Style::new().fg(AMBER),
            ));
        }
        out.push(Line::raw(""));

        let Some(ov) = &self.assistant.overview else {
            out.push(Line::styled(" loading…", grey));
            return (out, 0);
        };
        let needs_list: Vec<&AItem> = self.assistant_items(&ov.needs_you).collect();
        let check_list: Vec<&AItem> = self.assistant_items(&ov.to_check).collect();
        let shown: Vec<&AItem> = needs_list.iter().chain(&check_list).copied().collect();
        let handled_list: Vec<&AItem> = if self.assistant.handled_open {
            self.assistant_handled().collect()
        } else {
            Vec::new()
        };
        let label_w = shown
            .iter()
            .chain(&handled_list)
            .map(|i| item_label(i).chars().count())
            .max()
            .unwrap_or(0)
            .min(width / 3);
        let item_line = |i: &AItem, selected: bool| -> Line<'static> {
            let cursor_mark = if selected && focus { "❯ " } else { "  " };
            let level = self.assistant_level_of(i);
            let fixed = 2 + label_w + 2 + 2 + LEVEL_WIDTH + 2 + AGE_WIDTH;
            let text_w = width.saturating_sub(fixed + 1);
            let label_style = if selected {
                Style::new().fg(LAVENDER)
            } else {
                Style::new()
            };
            Line::from(vec![
                Span::styled(cursor_mark, Style::new().fg(LAVENDER)),
                Span::styled(
                    pad(&truncate(&item_label(i), label_w), label_w),
                    label_style,
                ),
                Span::raw("  "),
                Span::styled(pad(&truncate(&item_text(i), text_w), text_w), grey),
                Span::raw("  "),
                Span::styled(pad(level.as_str(), LEVEL_WIDTH), grey),
                Span::styled(
                    format!("{:>w$}", age(now_ms, Some(i.created_at)), w = AGE_WIDTH + 2),
                    grey,
                ),
            ])
        };

        out.push(Line::styled(" Needs you", bold));
        if needs_list.is_empty() {
            out.push(Line::styled("   nothing needs you", grey));
        }
        for i in &needs_list {
            if at == cursor {
                cursor_line = out.len();
            }
            out.push(item_line(i, at == cursor));
            at += 1;
        }
        if !check_list.is_empty() {
            out.push(Line::raw(""));
            out.push(Line::styled(" To check", bold));
        }
        for i in &check_list {
            if at == cursor {
                cursor_line = out.len();
            }
            out.push(item_line(i, at == cursor));
            at += 1;
        }
        out.push(Line::raw(""));
        // The collapsed counts. The handled line is a row of its own: it opens to its items.
        if at == cursor {
            cursor_line = out.len();
        }
        let mark = if at == cursor && focus { "❯ " } else { "  " };
        let open = if self.assistant.handled_open {
            "▾"
        } else {
            "▸"
        };
        out.push(Line::from(vec![
            Span::styled(mark, Style::new().fg(LAVENDER)),
            Span::styled(
                format!(
                    "Handled since {}  {} {open}",
                    clock(self.assistant.since),
                    self.assistant_handled().count()
                ),
                grey,
            ),
            Span::styled(format!("       Working  {working}"), grey),
        ]));
        at += 1;
        for i in &handled_list {
            if at == cursor {
                cursor_line = out.len();
            }
            out.push(item_line(i, at == cursor));
            at += 1;
        }

        let projects: Vec<&ProjectRow> = self.assistant_projects().collect();
        out.push(Line::raw(""));
        let name_w = projects
            .iter()
            .map(|p| p.project.chars().count())
            .max()
            .unwrap_or(0)
            .clamp(8, (width / 3).max(8));
        out.push(Line::from(vec![
            Span::styled(" Projects", bold),
            Span::styled(
                format!(
                    "{}{}{}last 2 weeks",
                    " ".repeat((name_w + 3).saturating_sub(9)),
                    pad("level", LEVEL_WIDTH + 2),
                    pad("care", CARE_WIDTH + 2)
                ),
                grey,
            ),
        ]));
        let several = projects
            .iter()
            .map(|p| p.profile.as_str())
            .collect::<HashSet<_>>()
            .len()
            > 1;
        let mut group: Option<&str> = None;
        for p in &projects {
            if several && group != Some(p.profile.as_str()) {
                group = Some(p.profile.as_str());
                out.push(Line::styled(
                    format!("   {}", self.profile_label(&p.profile)),
                    grey.add_modifier(Modifier::BOLD),
                ));
            }
            if at == cursor {
                cursor_line = out.len();
            }
            let selected = at == cursor;
            let mark = if selected && focus { "❯ " } else { "  " };
            let name_style = if selected {
                Style::new().fg(LAVENDER)
            } else {
                Style::new()
            };
            let used = 2 + name_w + 2 + LEVEL_WIDTH + 2 + CARE_WIDTH + 2;
            out.push(Line::from(vec![
                Span::styled(mark, Style::new().fg(LAVENDER)),
                Span::styled(pad(&truncate(&p.project, name_w), name_w), name_style),
                Span::raw("  "),
                Span::styled(
                    pad(p.level.as_str(), LEVEL_WIDTH),
                    Style::new().fg(if p.level == Level::Off {
                        DARK_GREY
                    } else {
                        GREY
                    }),
                ),
                Span::raw("  "),
                Span::styled(pad(p.care.as_str(), CARE_WIDTH), grey),
                Span::raw("  "),
                Span::styled(truncate(&figures_text(p), width.saturating_sub(used)), grey),
            ]));
            at += 1;
        }
        if projects.is_empty() {
            out.push(Line::styled("   none yet", grey));
        }
        (out, cursor_line)
    }
}

enum Resolve {
    Dismiss,
    Undo,
}

fn item_label(i: &AItem) -> String {
    if i.project.is_empty() {
        i.name.clone()
    } else {
        format!("{} · {}", i.project, i.name)
    }
}

/// The shortcuts the help grid shows in the mode (4 rows of 4).
pub fn help_cells() -> [&'static str; 16] {
    [
        "r to reply",
        "t to take over / hand back",
        "o to open the session",
        "x to dismiss",
        "l to change the level",
        "L to set the session's level",
        "c to change the care",
        "u to undo a sent reply",
        "w to say it was wrong",
        "P to pause / resume all",
        "p to switch profiles",
        "enter to open Handled",
        "ctrl+s to switch views",
        "esc to go back",
        "↑/↓ to move",
        "? to close",
    ]
}

// ---- `pooltime view assistant` ----

/// The report `pooltime view assistant` prints: Needs you, To check and Projects.
pub fn report(ov: &Overview, projects: &[ProjectRow], now_ms: u64) -> String {
    let mut out = String::new();
    if ov.paused {
        out.push_str("Paused: nothing is sent\n\n");
    }
    let items = |out: &mut String, title: &str, list: &[AItem], none: &str| {
        out.push_str(&format!("{title}\n"));
        if list.is_empty() {
            out.push_str(&format!("  {none}\n"));
        }
        let w = list
            .iter()
            .map(|i| item_label(i).chars().count())
            .max()
            .unwrap_or(0);
        for i in list {
            out.push_str(&format!(
                "  {}  {}  {}  {}\n",
                pad(&item_label(i), w),
                item_text(i),
                i.level.as_str(),
                age(now_ms, Some(i.created_at))
            ));
        }
        out.push('\n');
    };
    items(&mut out, "Needs you", &ov.needs_you, "nothing needs you");
    items(&mut out, "To check", &ov.to_check, "nothing to check");
    if !ov.handled.is_empty() {
        out.push_str(&format!("Handled: {}\n\n", ov.handled.len()));
    }
    out.push_str("Projects\n");
    if projects.is_empty() {
        out.push_str("  none yet\n");
    }
    let several = projects
        .iter()
        .map(|p| p.profile.as_str())
        .collect::<HashSet<_>>()
        .len()
        > 1;
    let w = projects
        .iter()
        .map(|p| p.project.chars().count())
        .max()
        .unwrap_or(0);
    let mut group: Option<&str> = None;
    for p in projects {
        if several && group != Some(p.profile.as_str()) {
            group = Some(p.profile.as_str());
            out.push_str(&format!("  [{}]\n", p.profile));
        }
        let line = format!(
            "  {}  {}  {}  {}",
            pad(&p.project, w),
            pad(p.level.as_str(), LEVEL_WIDTH),
            pad(p.care.as_str(), CARE_WIDTH),
            figures_text(p)
        );
        out.push_str(line.trim_end());
        out.push('\n');
    }
    for b in &ov.budgets {
        out.push_str(&format!("\n{}: {}", b.profile, budget_text(b)));
    }
    if !ov.budgets.is_empty() {
        out.push('\n');
    }
    out
}

/// What `level` names: a project (optionally in a profile) or a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Project {
        profile: Option<String>,
        project: String,
    },
    Session(String),
}

/// Decide whether `arg` names a project or a session: a name with a `/` (`owner/repo`) or one
/// of the projects the server lists is a project; otherwise it is tried as a session id against
/// `sessions`. A project's profile is `profile` when given, else the one profile that lists it
/// (none known: the server's default).
pub fn resolve_target(
    arg: &str,
    projects: &[ProjectRow],
    sessions: &Snapshot,
    profile: Option<&str>,
) -> Result<Target, String> {
    let known: Vec<&ProjectRow> = projects.iter().filter(|p| p.project == arg).collect();
    if arg.contains('/') || !known.is_empty() {
        let profile = match profile {
            Some(p) => Some(p.to_owned()),
            None => {
                let mut ids: Vec<&str> = known.iter().map(|p| p.profile.as_str()).collect();
                ids.sort();
                ids.dedup();
                match ids.as_slice() {
                    [] => None,
                    [one] => Some((*one).to_owned()),
                    many => {
                        return Err(format!(
                            "{arg} is in several profiles ({}): add --profile ID",
                            many.join(", ")
                        ))
                    }
                }
            }
        };
        return Ok(Target::Project {
            profile,
            project: arg.to_owned(),
        });
    }
    if sessions.sessions.iter().any(|s| s.info.session_id == arg) {
        return Ok(Target::Session(arg.to_owned()));
    }
    Err(format!(
        "no project or session called {arg:?} (a project is named like owner/repo; a session by its id)"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{SessionInfo, SessionState};
    use crate::fleet::server::assistant::budget::BudgetView;
    use crate::fleet::server::assistant::levels::Suggestion;
    use crate::fleet::server::assistant::store::{
        Figures as ServerFigures, Item, ItemKind, Outcome, Resolution,
    };
    use serde_json::json;

    fn server_item(kind: ItemKind) -> Item {
        Item {
            id: 7,
            profile: "default".into(),
            text_stored: true,
            session_id: "s1".into(),
            machine: "laptop".into(),
            project: "shop-app".into(),
            name: "checkout-v2".into(),
            level: Level::Safe,
            care: Care::Relaxed,
            kind,
            stall: crate::fleet::proto::StallKind::Question,
            question: Some("Deploy now?\n  Really?".into()),
            steps: vec!["one".into()],
            suggested_answers: vec!["yes".into()],
            reply: Some("yes".into()),
            reason: "because".into(),
            precedent: None,
            confidence: Some(crate::fleet::proto::Confidence::High),
            always_ask: false,
            decision_key: None,
            fingerprint: "f".into(),
            created_at: 5,
            resolved_at: Some(9),
            resolution: Some(Resolution::Undone),
            owner_text: None,
            outcome: Some(Outcome::Undone),
        }
    }

    #[test]
    fn the_servers_own_shapes_decode_into_the_views() {
        // A shape drifting on the server side breaks here, not on the owner's screen.
        let item: AItem = serde_json::from_value(
            serde_json::to_value(server_item(ItemKind::WouldReply)).unwrap(),
        )
        .unwrap();
        assert_eq!(item.id, 7);
        assert_eq!(item.kind, "would_reply");
        assert_eq!(item.level, Level::Safe);
        assert_eq!(item.resolution.as_deref(), Some("undone"));
        assert_eq!(item_text(&item), "I would have said \"yes\"");
        let budget = BudgetView {
            profile: "default".into(),
            used_share: Some(0.04),
            allowance: 0.15,
            runs_today: 3,
            cap: 100,
            state: "ok".into(),
        };
        let b: Budget = serde_json::from_value(serde_json::to_value(&budget).unwrap()).unwrap();
        assert_eq!(budget_text(&b), "budget 4% of 15% this week");
        let figures: Figures = serde_json::from_value(
            serde_json::to_value(ServerFigures {
                sent: 4,
                kept: 3,
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!((figures.sent, figures.kept), (4, 3));
        for (s, want) in [
            (Suggestion::Raise(Level::Safe), Suggest::Raise(Level::Safe)),
            (
                Suggestion::Lower(Level::Shadow),
                Suggest::Lower(Level::Shadow),
            ),
        ] {
            let got: Suggest = serde_json::from_value(serde_json::to_value(s).unwrap()).unwrap();
            assert_eq!(got, want);
        }
    }

    #[test]
    fn an_item_without_text_says_what_kind_of_stall_it_was() {
        let mut item: AItem = serde_json::from_value(json!({
            "id": 1, "level": "watch", "care": "normal", "kind": "held",
            "stall": "permission", "question": null
        }))
        .unwrap();
        assert_eq!(item_text(&item), "Needs a permission");
        item.stall = "nonsense".into();
        assert_eq!(item_text(&item), "Asked a question");
        item.question = Some("  Which\nregion? ".into());
        assert_eq!(item_text(&item), "Which region?");
    }

    #[test]
    fn levels_and_cares_cycle_and_wrap() {
        let mut level = Level::Off;
        let mut seen = vec![];
        for _ in 0..6 {
            level = next_level(level);
            seen.push(level);
        }
        assert_eq!(
            seen,
            [
                Level::Watch,
                Level::Shadow,
                Level::Safe,
                Level::Autopilot,
                Level::Off,
                Level::Watch
            ]
        );
        assert_eq!(next_care(Care::Strict), Care::Normal);
        assert_eq!(next_care(Care::Relaxed), Care::Strict);
    }

    #[test]
    fn only_a_force_able_409_asks_for_confirmation() {
        let moved = "the session has moved on: send with \"force\": true to answer anyway";
        assert_eq!(
            force_reason(moved).as_deref(),
            Some("the session has moved on")
        );
        let unchecked = "couldn't check the session before sending: send with \"force\": true \
                         to answer anyway";
        assert_eq!(
            force_reason(unchecked).as_deref(),
            Some("couldn't check the session before sending")
        );
        assert_eq!(force_reason("that item is already resolved"), None);
        assert_eq!(force_reason("another answer is on its way"), None);
    }

    fn project(profile: &str, name: &str) -> ProjectRow {
        serde_json::from_value(json!({
            "profile": profile, "project": name, "level": "watch", "care": "normal"
        }))
        .unwrap()
    }

    fn snap_with(ids: &[&str]) -> Snapshot {
        Snapshot {
            sessions: ids
                .iter()
                .map(|id| FleetSession {
                    machine: "laptop".into(),
                    info: SessionInfo {
                        session_id: (*id).into(),
                        state: SessionState::Working,
                        ..Default::default()
                    },
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn a_target_is_a_project_when_it_has_a_slash_or_is_known_else_a_session() {
        let projects = [
            project("claude-personal", "homelab"),
            project("claude-work", "homelab"),
        ];
        let snap = snap_with(&["abc123"]);
        // A slash: a project, whatever is known.
        assert_eq!(
            resolve_target("me/new-repo", &[], &snap, None),
            Ok(Target::Project {
                profile: None,
                project: "me/new-repo".into()
            })
        );
        // Known in one profile only: that profile.
        assert_eq!(
            resolve_target("homelab", &projects[..1], &snap, None),
            Ok(Target::Project {
                profile: Some("claude-personal".into()),
                project: "homelab".into()
            })
        );
        // Known in two: the owner has to say which; a profile flag settles it.
        let err = resolve_target("homelab", &projects, &snap, None).unwrap_err();
        assert!(
            err.contains("claude-personal, claude-work") && err.contains("--profile"),
            "{err}"
        );
        assert_eq!(
            resolve_target("homelab", &projects, &snap, Some("claude-work")),
            Ok(Target::Project {
                profile: Some("claude-work".into()),
                project: "homelab".into()
            })
        );
        // Not a project: a session id on the snapshot.
        assert_eq!(
            resolve_target("abc123", &projects, &snap, None),
            Ok(Target::Session("abc123".into()))
        );
        let err = resolve_target("nothing", &projects, &snap, None).unwrap_err();
        assert!(
            err.contains("no project or session called \"nothing\""),
            "{err}"
        );
    }

    #[test]
    fn the_report_lists_needs_you_to_check_and_projects() {
        let ov: Overview = serde_json::from_value(json!({
            "paused": true,
            "needs_you": [{"id": 1, "profile": "default", "session_id": "s1",
                "project": "shop-app", "name": "checkout-v2", "level": "shadow",
                "care": "strict", "kind": "held", "question": "Deploy now?",
                "created_at": 1_000_000}],
            "to_check": [{"id": 2, "profile": "default", "session_id": "s2",
                "project": "shop-site", "name": "seo-fixes", "level": "shadow",
                "care": "strict", "kind": "would_reply", "reply": "fix it",
                "created_at": 1_000_000}],
            "handled": [{"id": 3, "level": "safe", "care": "normal", "kind": "handled"}],
            "budgets": [{"profile": "default", "used_share": 0.04, "allowance": 0.15,
                "state": "ok"}]
        }))
        .unwrap();
        let mut homelab = project("default", "homelab");
        homelab.level = Level::Safe;
        homelab.figures = Figures {
            sent: 11,
            kept: 11,
            ..Default::default()
        };
        homelab.suggestion = Some(Suggest::Raise(Level::Autopilot));
        let text = report(&ov, &[homelab], 1_000_000 + 12 * 60_000);
        let at = |s: &str| {
            text.find(s)
                .unwrap_or_else(|| panic!("{s:?} missing:\n{text}"))
        };
        assert!(at("Paused: nothing is sent") < at("Needs you"));
        assert!(at("Needs you") < at("To check") && at("To check") < at("Projects"));
        assert!(
            text.contains("shop-app · checkout-v2  Deploy now?  shadow  12m"),
            "{text}"
        );
        assert!(text.contains("I would have said \"fix it\""), "{text}");
        assert!(text.contains("Handled: 1"), "{text}");
        assert!(
            text.contains("homelab  safe       normal   11 sent · 11 kept · move to autopilot?"),
            "{text}"
        );
        assert!(
            text.contains("default: budget 4% of 15% this week"),
            "{text}"
        );
    }
}
