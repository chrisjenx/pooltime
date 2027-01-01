//! The row over an assistant's chat that was opened from the list's page: the project, what waits there
//! for the owner meanwhile, and the way back (`super::super::top_row`).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use serde_json::Value;

use super::super::app::App;
use super::super::client::Client;
use super::super::newest::Newest;
use super::super::ui::AMBER;
use super::levels::here;
use super::rows::ends;
use super::{data, questions_of, Head, Key, NotRead, Page, Read};
use crate::fleet::list::state::State;
use crate::fleet::proto::{FleetSession, Snapshot};

/// The row's own ground, as the approved picture has it.
const GROUND: (u8, u8, u8) = (0x26, 0x30, 0x4d);
/// The text on it: said, as the terminal's own colour may be a dark one.
const TEXT: Color = Color::Rgb(0xe6, 0xe6, 0xe6);
/// How often the list is asked for while its chat is open.
const EVERY: Duration = Duration::from_secs(2);

/// What the row goes by: the list's page as it was left, with what became known since.
pub struct Chat {
    app: App,
    list: String,
    /// What was answered before, and may not be there yet. One that is refused meanwhile counts again
    /// on the page.
    given: HashSet<Key>,
    /// The requests that they said to be fine, or what is missing at, the same way.
    /// Each with the press that it stood with then.
    settled: HashMap<u64, Option<Value>>,
    waits: usize,
    /// The number of the fleet's list that it goes by.
    seen: Option<u64>,
    /// The list as it was read since.
    read: Arc<Mutex<Option<Read>>>,
}

impl App {
    /// The row over `s`, if that is the assistant whose list's page is open.
    pub(in crate::fleet::view) fn chat(&self, s: &FleetSession) -> Option<Chat> {
        let page = self.lists.page.as_ref()?;
        // Opened by a link from another session, the way back leads there.
        if !self.trail.is_empty() {
            return None;
        }
        let read = page.read.as_ref()?;
        if data::assistant(self, read)?.info.session_id != s.info.session_id {
            return None;
        }
        let held = self.lists.held.iter().filter(|h| h.list == page.list);
        let mut given: HashSet<Key> = held.map(|h| h.key.clone()).collect();
        let mut app = App::new(None);
        app.snap = self.snap.clone();
        app.lists.just = self.lists.just.clone();
        app.lists.given = self.lists.given.clone();
        // What is over for the owner though the fleet's list still has it.
        let listed = data::listed(&app, read).into_iter();
        let listed = listed.chain(page.changes.iter().map(|n| Key::Change(*n)));
        given.extend(listed.filter(|k| !self.waits(k)));
        let settled = read.whole.requests.keys().copied();
        let mut stood = data::states(self, read, read.now);
        let mut press = |n| stood.remove(&n).and_then(|s| s.press);
        let settled = settled.filter(|n| page.is_settled(*n));
        let settled = settled.map(|n| (n, press(n))).collect();
        let mut own = Page::new(page.list.clone());
        own.read = Some(read.clone());
        app.lists.page = Some(own);
        let mut chat = Chat {
            app,
            list: page.list.clone(),
            given,
            settled,
            waits: 0,
            seen: None,
            read: Arc::default(),
        };
        chat.count();
        Some(chat)
    }
}

/// The list as it was asked for last: another is read only once its head says something else.
pub(super) struct Known {
    pub rev: u64,
    pub mark: Option<String>,
}

impl Known {
    pub fn is_behind(&self, h: &Head) -> bool {
        // A head without a mark says nothing of how its requests stand.
        h.rev > self.rev || (h.mark.is_some() && h.mark != self.mark)
    }

    /// What came for `h` is as new as that says, or newer. One that can't be read isn't asked for again
    /// either, until it is another.
    pub fn came(&mut self, h: Head, got: &Result<Read, NotRead>) {
        let (rev, mark) = match got {
            Ok(read) => (read.rev, read.mark.clone()),
            Err(e) => (e.rev.unwrap_or(h.rev), None),
        };
        (self.rev, self.mark) = (rev, h.mark.or(mark));
    }
}

impl Chat {
    /// Read the list again and again, until this is dropped or stopped.
    pub(in crate::fleet::view) fn follow(
        &self,
        client: Client,
    ) -> impl std::future::Future<Output = ()> + std::marker::Send + 'static {
        let (list, slot) = (self.list.clone(), self.read.clone());
        let page = self.app.lists.page.as_ref();
        let read = page.and_then(|p| p.read.as_ref());
        let mut known = Known {
            rev: read.map_or(0, |r| r.rev),
            mark: read.and_then(|r| r.mark.clone()),
        };
        async move {
            loop {
                tokio::time::sleep(EVERY).await;
                let heads = client.lists().await.unwrap_or_default();
                let Some(h) = heads.into_iter().find(|h| h.id == list) else {
                    continue;
                };
                if !known.is_behind(&h) {
                    continue;
                }
                let Ok(got) = client.list(&list).await else {
                    continue;
                };
                let got = Read::of(&got, crate::util::now_ms());
                known.came(h, &got);
                if let Ok(read) = got {
                    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(read);
                }
            }
        }
    }

    /// The newest list of the fleet, where one came since.
    pub(in crate::fleet::view) fn look(&mut self, newest: &Newest) {
        let read = self.read.lock().unwrap_or_else(|e| e.into_inner()).take();
        let snap = newest.since(self.seen);
        self.seen = snap.as_ref().map_or(self.seen, |(n, _)| Some(*n));
        self.came(snap.map(|(_, s)| s), read);
    }

    pub(super) fn came(&mut self, snap: Option<Snapshot>, read: Option<Read>) {
        if let Some(mut s) = snap {
            let away = std::mem::take(&mut s.offline_sessions);
            s.sessions.extend(away);
            self.app.snap = s;
        }
        if let (Some(read), Some(p)) = (read, &mut self.app.lists.page) {
            p.read = Some(read);
        }
        self.count();
    }

    fn count(&mut self) {
        let Some(read) = self.app.page_read() else {
            return;
        };
        let all = questions_of(&self.app, read);
        let waits = |k: &&Key| self.app.waits(k) && !self.given.contains(k);
        // As the page counts ([`super::rows::Builder::all_counts`]).
        let (l, now) = (&read.whole, crate::util::now_ms());
        let open = l.changes.iter().filter(|(_, c)| c.open() && here(c));
        let changes: Vec<Key> = open.map(|(n, _)| Key::Change(*n)).collect();
        let coming = l.decisions.values().filter(|d| d.waits(now)).count();
        let steps = data::states(&self.app, read, now).into_iter();
        let steps = steps.filter(|(_, s)| !s.part && s.state == Some(State::Pass));
        let steps: HashMap<u64, _> = steps.map(|(n, s)| (n, s.press)).collect();
        // Once it got further, another step of theirs in it counts again.
        self.settled.retain(|n, was| steps.get(n) == Some(was));
        let steps = steps.keys().filter(|n| !self.settled.contains_key(n));
        let keys = all.iter().chain(&changes);
        self.waits = keys.filter(waits).count() + coming + steps.count();
    }

    /// The row in `cols`, with its colours.
    pub(in crate::fleet::view) fn row(&self, cols: u16) -> Vec<u8> {
        let title = self.app.page_read().map_or(String::new(), Read::title);
        let room = usize::from(cols);
        let text = Style::new().fg(TEXT);
        let count = match self.waits {
            0 => String::new(),
            n => format!("{n} to answer"),
        };
        let width = |parts: [&str; 4]| -> usize {
            let all = parts.iter().map(|p| Span::raw(*p).width());
            all.sum::<usize>() + 7
        };
        // What says where they are goes first, and the way back is said shorter.
        let (whose, back) = [
            (" · the assistant's chat", "← back to the list"),
            ("", "← back to the list"),
            ("", "← back"),
        ]
        .into_iter()
        .find(|(whose, back)| width([&title, whose, &count, back]) <= room)
        .unwrap_or(("", "←"));
        let left = vec![
            Span::raw(" "),
            Span::styled(title, text.add_modifier(Modifier::BOLD)),
            Span::styled(whose, text),
        ];
        let gap = if count.is_empty() { "" } else { "   " };
        let right = vec![
            Span::styled(count, Style::new().fg(AMBER)),
            Span::raw(gap),
            Span::styled(back, text),
            Span::raw(" "),
        ];
        let (r, g, b) = GROUND;
        let ground = format!("\x1b[0;48;2;{r};{g};{b}m");
        let mut out = String::new();
        for s in ends(left, right, room).spans {
            out.push_str(&ground);
            if s.style.add_modifier.contains(Modifier::BOLD) {
                out.push_str("\x1b[1m");
            }
            if let Some(Color::Rgb(r, g, b)) = s.style.fg {
                out.push_str(&format!("\x1b[38;2;{r};{g};{b}m"));
            }
            out.push_str(&s.content);
        }
        out.into_bytes()
    }
}
