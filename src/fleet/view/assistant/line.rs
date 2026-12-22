//! The line at the bottom of a project's page: `/` writes on it, and `enter` starts a new session
//! in that project and profile, by the same way as the sessions list's box ([`App::dispatch`]).
//! Only a machine can be named on it: any other `@word` is part of the task.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::home::Key;
use super::page::fit_keys;
use super::{App, Field, State, ViewMode, OWN_MOVE_FOR};
use crate::fleet::view::app::{Action, ANY_MACHINE};
use crate::fleet::view::input::Input;

/// A session the line started, while the footer says that `o` opens it.
#[derive(Clone, Debug)]
pub(super) struct Fresh {
    client_ref: String,
    session_id: Option<String>,
}

impl State {
    /// Whether the line is being written.
    pub fn on_line(&self) -> bool {
        self.field == Some(Field::Start)
    }

    /// The words of project `key`'s line, off it.
    pub(in crate::fleet::view) fn line_take(&mut self, key: &Key) -> String {
        let text = self.starts.get(key).map(|i| i.text.clone());
        self.starts.remove(key);
        text.unwrap_or_default()
    }
}

impl App {
    /// The profile and project whose line shows: the open page's. A page of sessions with no
    /// project has none, nor has the first screen.
    pub(in crate::fleet::view) fn line_key(&self) -> Option<Key> {
        let p = self.assistant.page.as_ref()?;
        (self.mode == ViewMode::Assistant && !p.project.is_empty())
            .then(|| (p.profile.clone(), p.project.clone()))
    }

    /// What is written on the line that shows.
    pub(in crate::fleet::view) fn line_text(&self) -> Option<&Input> {
        self.assistant.starts.get(&self.line_key()?)
    }

    /// `/`: write on the page's line.
    pub(super) fn line_open(&mut self, now: Instant) {
        let Some(key) = self.line_key() else {
            self.set_status("no project to start work in here", false, now);
            return;
        };
        self.help = false;
        self.assistant.starts.entry(key).or_default();
        self.assistant.field = Some(Field::Start);
        self.fresh_completions();
        // A hint about what was there before is done with.
        if self.status.as_ref().is_some_and(|s| !s.error) {
            self.status = None;
        }
    }

    /// `ctrl+c` on the line: its words go (`ctrl+y` puts them back). Whether it was written.
    pub(super) fn line_clear(&mut self) -> bool {
        if !self.assistant.on_line() {
            return false;
        }
        self.assistant.typing_mut().clear();
        self.assistant.field = None;
        true
    }

    /// Keys while the line is written: every one is text.
    pub(super) fn line_key_press(&mut self, key: KeyEvent, now: Instant) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if let Some(a) = self.newline_or_paste(key) {
            return a;
        }
        if self.arrow_in_text(key) {
            return Action::None;
        }
        match key.code {
            // The words stay on it.
            KeyCode::Esc => self.assistant.field = None,
            KeyCode::Char('o') if ctrl => self.open_place_pick(now),
            KeyCode::Tab | KeyCode::Up | KeyCode::Down => {}
            KeyCode::Enter => return self.dispatch(false, now),
            KeyCode::PageUp | KeyCode::PageDown => {
                let by = if key.code == KeyCode::PageUp { -1 } else { 1 };
                self.asked_scroll(by, true, now);
            }
            _ => return self.edit_key(key).unwrap_or(Action::None),
        }
        Action::None
    }

    /// The line's words went out as a new session: back to the page, where a second `enter` sends
    /// nothing.
    pub(in crate::fleet::view) fn line_sent(&mut self, now: Instant) {
        self.assistant.field = None;
        self.assistant.enter_after = Some((now + OWN_MOVE_FOR, "starting: press again to send"));
    }

    /// A start that failed: its words are back on their line, before what was typed since.
    pub(in crate::fleet::view) fn line_back(&mut self, key: Key, text: &str) {
        let project = key.1.clone();
        let line = self.assistant.starts.entry(key).or_default();
        let typed = std::mem::take(&mut line.text);
        if typed.is_empty() {
            line.set(text);
        } else {
            line.set(&format!("{text}\n{typed}"));
        }
        if let Some(s) = self.status.as_mut().filter(|s| s.error) {
            s.text
                .push_str(&format!(" · your words are back on the line of {project}"));
        }
    }

    /// What the line of `project` started runs on `machine`: said until the next key, which opens
    /// it when it is `o`.
    pub(in crate::fleet::view) fn line_started(
        &mut self,
        project: &str,
        machine: &str,
        client_ref: &str,
        session_id: Option<String>,
    ) {
        if self.mode != ViewMode::Assistant {
            return;
        }
        let st = &mut self.assistant;
        let mut said = format!("started in {project}, on {machine}");
        if !st.writing() && !st.confirming() && st.picker.is_none() {
            said.push_str(" · o opens it");
            st.fresh = Some(Fresh {
                client_ref: client_ref.to_owned(),
                session_id,
            });
        }
        st.said = Some(said);
    }

    pub(super) fn line_open_started(&mut self, f: &Fresh, now: Instant) -> Action {
        self.open_started(&f.client_ref, f.session_id.as_deref(), now)
    }

    /// The footer while the line is written: what `enter` does, and where.
    pub(super) fn line_footer(&self, width: usize) -> String {
        let Some((profile, project)) = self.line_key() else {
            return String::new();
        };
        let place = self.destination().place;
        let place = place.as_deref().unwrap_or(ANY_MACHINE);
        // With several profiles on screen, it says which.
        let of = if self.profile.id().is_none() && self.profiles().len() > 1 {
            format!(" ({})", self.profile_label(&profile))
        } else {
            String::new()
        };
        let keys = vec![
            (
                format!("enter start a new session in {project}{of}, on {place}"),
                0,
            ),
            ("ctrl+o machine".into(), 3),
            ("esc back".into(), 1),
            ("ctrl+c clear".into(), 2),
        ];
        fit_keys(keys, width.saturating_sub(3))
    }
}
