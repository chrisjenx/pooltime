//! The line at the bottom of a project's page: `/` writes on it, and `enter` starts a new session
//! in that project and profile, by the same way as the sessions list's box ([`App::dispatch`]).
//! Only a machine can be named on it: any other `@word` is part of the task.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::home::Key;
use super::page::fit_keys;
use super::{App, Field, Images, State, ViewMode, OWN_MOVE_FOR};
use crate::fleet::view::app::{Action, ANY_MACHINE};
use crate::fleet::view::input::Input;
use crate::fleet::view::model::truncate;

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
    pub(in crate::fleet::view) fn line_back(&mut self, key: Key, text: String, images: Images) {
        let project = key.1.clone();
        let there = self.assistant.start_images.entry(key.clone()).or_default();
        let (text, images) = super::images_after(text, images, there);
        there.extend(images);
        let line = self.assistant.starts.entry(key).or_default();
        let typed = std::mem::take(&mut line.text);
        if typed.is_empty() {
            line.set(&text);
        } else {
            line.set(&format!("{text}\n{typed}"));
        }
        if let Some(s) = self.status.as_mut().filter(|s| s.error) {
            s.text
                .push_str(&format!(" · your words are back on the line of {project}"));
        }
    }

    /// ` (Personal)`: the profile of `key`'s line, where several are on screen.
    fn line_of(&self, key: &Key) -> String {
        if self.profile.id().is_none() && self.profiles().len() > 1 {
            format!(" ({})", self.profile_label(&key.0))
        } else {
            String::new()
        }
    }

    /// What the line `key` started runs on `machine`: said until the next key, with where it is.
    pub(in crate::fleet::view) fn line_started(&mut self, key: &Key, machine: &str) {
        if self.mode == ViewMode::Assistant {
            let of = self.line_of(key);
            let said = format!("started in {}{of}, on {machine} · under Working", key.1);
            self.assistant.said = Some(said);
        }
    }

    /// The footer while the line is written: what `enter` does, and where.
    pub(super) fn line_footer(&self, width: usize) -> String {
        let Some(key) = self.line_key() else {
            return String::new();
        };
        let place = self.destination().place;
        let place = place.as_deref().unwrap_or(ANY_MACHINE);
        let (project, of) = (&key.1, self.line_of(&key));
        const BACK: &str = "esc back";
        let room = width.saturating_sub(3);
        let left = room.saturating_sub(BACK.len() + 3);
        // The way out stays: the sentence gets shorter, then the machine goes.
        let short = format!("enter start in {project}{of}");
        let enter = [
            format!("enter start a new session in {project}{of}, on {place}"),
            format!("{short}, {place}"),
        ];
        let enter = (enter.into_iter())
            .find(|t| t.chars().count() <= left)
            .unwrap_or_else(|| truncate(&short, left));
        let keys = vec![
            (enter, 0),
            ("ctrl+o machine".into(), 2),
            (BACK.into(), 0),
            ("ctrl+c clear".into(), 1),
        ];
        fit_keys(keys, room)
    }
}
