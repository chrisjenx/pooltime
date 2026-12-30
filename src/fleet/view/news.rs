//! What sessions told their owner ([`crate::fleet::proto::SessionInfo::news`]) as the view shows
//! it: bright until the owner saw it, in the list and on an open session's bottom row. Seen is what
//! was whole on the screen in use when a key was pressed there, [`READ`] or more after it came up,
//! and what is told by a session that is opened. The list and the open session share one
//! [`Board`]; [`tell`] says to the fleet server what was seen.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use unicode_width::UnicodeWidthStr;

use super::client::Client;
use super::escapes::{pieces, reply_kind, whole_len};
use super::model::{glyph, plain, ProfileFilter};
use super::ui::GREY;
use crate::fleet::proto::{FleetSession, SessionInfo, Snapshot};

/// How long news is up before a key says that it was read.
pub const READ: Duration = Duration::from_secs(5);
/// How long after the server was told that news was seen it is told again, while it lists it as
/// unseen.
const AGAIN: Duration = Duration::from_secs(10);
/// How long one telling may take.
const TELL_WAIT: Duration = Duration::from_secs(10);
/// The longest name on the bottom row.
const NAME_MAX: usize = 50;

/// The news of `s`, when it has some to show: its text on one line, when it was told, and whether
/// it was seen.
pub fn of(s: &SessionInfo) -> Option<(String, u64, bool)> {
    let n = s.news.as_ref()?;
    let text = plain(&n.text);
    (!text.is_empty()).then_some((text, n.at, n.seen))
}

/// Whether `s` told its owner something they have not seen.
pub fn unseen(s: &SessionInfo) -> bool {
    of(s).is_some_and(|(_, _, seen)| !seen)
}

/// What the owner saw of one session's news here.
#[derive(Default)]
struct Mark {
    /// Up to when.
    seen: u64,
    /// Up to when it was before them cut, on a session's bottom row or in the list: it doesn't come
    /// up on a bottom row again.
    passed: u64,
    /// When the server is to be told.
    due: Option<Instant>,
}

#[derive(Default)]
struct Inner {
    /// The sessions with unseen news in the fleet's newest list, the newest news first.
    listed: Vec<SessionInfo>,
    marks: HashMap<String, Mark>,
}

#[derive(Default)]
struct Shared {
    inner: Mutex<Inner>,
    /// Something is to be told to the server.
    due: tokio::sync::Notify,
}

/// The unseen news of the newest list, and what the owner saw of it here. One for the whole view,
/// as the list's loop stands still while a session is open.
#[derive(Clone, Default)]
pub struct Board(Arc<Shared>);

impl Board {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The fleet's list `snap` came.
    pub fn listed(&self, snap: &Snapshot, now: Instant) {
        let mut b = self.lock();
        let all = snap.sessions.iter().chain(&snap.offline_sessions);
        let mut listed = Vec::new();
        for s in all.map(|s| &s.info) {
            let Some((_, at, seen)) = of(s) else {
                continue;
            };
            if let Some(m) = b.marks.get_mut(&s.session_id).filter(|m| at <= m.seen) {
                match seen {
                    true => m.due = None,
                    false => m.due = m.due.or(Some(now + AGAIN)),
                }
            }
            if !seen {
                listed.push((at, s.clone()));
            }
        }
        listed.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        b.listed = listed.into_iter().map(|(_, s)| s).collect();
    }

    /// The owner saw the news of `id` up to that of `at`.
    pub fn see(&self, id: &str, at: u64, now: Instant) {
        let mut b = self.lock();
        let m = b.marks.entry(id.to_owned()).or_default();
        if at > m.seen {
            m.seen = at;
            m.due = Some(now);
            drop(b);
            self.0.due.notify_one();
        }
    }

    /// The owner had the news of `id` up to that of `at` before them, not whole.
    pub fn pass(&self, id: &str, at: u64) {
        let mut b = self.lock();
        let m = b.marks.entry(id.to_owned()).or_default();
        m.passed = m.passed.max(at);
    }

    /// Whether the news of `id` told at `at` was seen here.
    fn seen(&self, id: &str, at: u64) -> bool {
        self.lock().marks.get(id).is_some_and(|m| at <= m.seen)
    }

    /// Show what was seen here as seen in `sessions`, whatever the fleet's list says yet.
    pub fn mark(&self, sessions: &mut [FleetSession]) {
        for s in sessions {
            let id = &s.info.session_id;
            if let Some(n) = s.info.news.as_mut().filter(|n| !n.seen) {
                n.seen = self.seen(id, n.at);
            }
        }
    }

    /// What the server is to be told now (`all`: also what waits to be told again), until
    /// [`Board::told`] says that it was.
    fn due(&self, now: Instant, all: bool) -> Vec<(String, u64)> {
        let mut out = Vec::new();
        for (id, m) in &mut self.lock().marks {
            if m.due.is_some_and(|at| all || at <= now) {
                m.due = Some(now + AGAIN);
                out.push((id.clone(), m.seen));
            }
        }
        out
    }

    /// The server was told that the news of `id` was seen up to that of `at`.
    fn told(&self, id: &str, at: u64) {
        if let Some(m) = self.lock().marks.get_mut(id).filter(|m| m.seen == at) {
            m.due = None;
        }
    }

    /// The server was told all that was seen here.
    pub(super) fn all_told(&self) -> bool {
        self.lock().marks.values().all(|m| m.due.is_none())
    }

    /// What `line` shows next: the session's own news first, then the newest.
    fn next(&self, line: &Line) -> Option<SessionInfo> {
        let b = self.lock();
        let shows = |s: &&SessionInfo| {
            let own = s.session_id == line.own;
            let before = b
                .marks
                .get(&s.session_id)
                .map_or(0, |m| m.seen.max(m.passed));
            (own || line.profile.matches(s)) && of(s).is_some_and(|(_, at, _)| at > before)
        };
        let own = b
            .listed
            .iter()
            .find(|s| s.session_id == line.own && shows(s));
        own.or_else(|| b.listed.iter().find(shows)).cloned()
    }

    /// Session `id` was opened: what it told so far is seen, also what was cut elsewhere.
    fn opened(&self, id: &str, now: Instant) {
        let listed = |s: &&SessionInfo| s.session_id == id;
        let at = self.lock().listed.iter().find(listed).and_then(of);
        if let Some((_, at, _)) = at {
            self.see(id, at, now);
        }
    }

    /// The news of `id` as listed now, unless it was seen or had its turn.
    fn still(&self, id: &str) -> Option<SessionInfo> {
        let b = self.lock();
        let s = b.listed.iter().find(|s| s.session_id == id)?;
        let before = b.marks.get(id).map_or(0, |m| m.seen.max(m.passed));
        of(s)
            .is_some_and(|(_, at, _)| at > before)
            .then(|| s.clone())
    }
}

/// Tell the fleet server what of [`Board::due`] is. A refusal is final: it doesn't have the session.
async fn tell_due(board: &Board, client: &Client, all: bool) {
    let tell = |(id, at): (String, u64)| async move {
        let told = tokio::time::timeout(TELL_WAIT, client.news_seen(&id, at)).await;
        let refused = |e: &anyhow::Error| crate::fleet::retry::retryable(e).is_none();
        if told.is_ok_and(|r| r.as_ref().map_or_else(refused, |()| true)) {
            board.told(&id, at);
        }
    };
    let due = board.due(Instant::now(), all);
    futures_util::future::join_all(due.into_iter().map(tell)).await;
}

/// Tell the fleet server what was seen, for as long as the view runs.
pub async fn tell(board: Board, client: Client) {
    loop {
        tell_due(&board, &client, false).await;
        tokio::select! {
            () = board.0.due.notified() => {}
            () = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
    }
}

/// The view closes: what is not told yet goes now, within a moment.
pub async fn tell_last(board: &Board, client: &Client) {
    let _ = tokio::time::timeout(Duration::from_secs(3), tell_due(board, client, true)).await;
}

/// News on the screen: of session `id`, told at `at`; `whole` when none of it is cut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Up {
    pub id: String,
    pub at: u64,
    pub whole: bool,
}

/// What news the list shows, and since when.
#[derive(Default)]
pub struct Reading {
    up: Vec<(Up, Instant)>,
    /// Another window is in use.
    away: bool,
}

impl Reading {
    /// The frame drawn at `now` shows `up`. One shown twice is whole where either is.
    pub fn drawn(&mut self, up: &[Up], now: Instant) {
        let before = std::mem::take(&mut self.up);
        if self.away {
            return;
        }
        for u in up
            .iter()
            .filter(|u| u.whole)
            .chain(up.iter().filter(|u| !u.whole))
        {
            if self.up.iter().any(|(o, _)| o.id == u.id) {
                continue;
            }
            let since = before.iter().find(|(o, _)| o == u).map_or(now, |(_, t)| *t);
            self.up.push((u.clone(), since));
        }
    }

    /// The window is in use (again), or not. What it shows counts from now.
    pub fn focus(&mut self, on: bool) {
        self.up.clear();
        self.away = !on;
    }

    /// A key was pressed: what was up for long enough to be read.
    pub fn key(&mut self, now: Instant) -> Vec<Up> {
        let read = |(_, since): &(Up, Instant)| now.saturating_duration_since(*since) >= READ;
        self.up
            .iter()
            .filter(|u| read(u))
            .map(|(u, _)| u.clone())
            .collect()
    }
}

/// `text` in at most `width` columns, ended by `…` when cut.
pub fn cut(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut out = head(text, width.saturating_sub(1)).to_owned();
    if width > 0 {
        out.push('…');
    }
    out
}

/// The start of `text` that fits `width` columns, measured as the terminal does: what follows a
/// character can make it wider (`⚠️`) or join it to the one before.
fn head(text: &str, width: usize) -> &str {
    if text.is_ascii() {
        return &text[..text.len().min(width)];
    }
    let wide = |(i, c): &(usize, char)| text[..i + c.len_utf8()].width() > width;
    let end = text.char_indices().find(wide);
    &text[..end.map_or(text.len(), |(i, _)| i)]
}

/// `text` (one line, single spaces) in two lines of `width` columns, the first with `taken` columns
/// taken: broken between words, a longer word anywhere. Past the second it is cut with `…`.
/// Whether all of it is there.
pub fn two_lines(text: &str, taken: usize, width: usize) -> (String, String, bool) {
    let room = width.saturating_sub(taken);
    if text.width() <= room {
        return (text.to_owned(), String::new(), true);
    }
    let fits = head(text, room);
    let mut first = match fits.rfind(' ') {
        // The next word begins right after it.
        _ if text[fits.len()..].starts_with(' ') => fits,
        Some(i) => &fits[..i],
        None => "",
    };
    let word = text.split(' ').next().unwrap_or_default();
    if first.is_empty() && word.width() > width {
        first = fits;
    }
    let rest = text[first.len()..].trim_start();
    let whole = rest.width() <= width;
    (first.to_owned(), cut(rest, width), whole)
}

/// Whether the owner pressed a key in what was typed in, `data`: not only the terminal's replies,
/// its focus and mouse reports, or a key let go of.
pub fn pressed(data: &[u8]) -> bool {
    pieces(data).any(|p| match p.strip_prefix(b"\x1b[") {
        _ if p[0] == 0x1b && reply_kind(p).is_some() => false,
        Some(b"I" | b"O") => false,
        Some(rest) if rest.starts_with(b"<") => false,
        // Only replies and reports start so, also one that is cut short.
        Some(rest) if rest.starts_with(b"?") || rest.starts_with(b">") => false,
        Some(rest) => !rest.windows(2).any(|w| w == b":3"),
        None => true,
    })
}

/// The bottom row of the open session `own`, with the sessions of `profile`.
#[derive(Clone, Copy)]
pub struct Line<'a> {
    pub board: &'a Board,
    pub profile: &'a ProfileFilter,
    /// The open session's id.
    pub own: &'a str,
}

/// News on the bottom row.
struct OnRow {
    up: Up,
    text: String,
    since: Instant,
    drawn: Instant,
}

/// The news on an open session's bottom row, one at a time.
pub(super) struct Bottom<'a> {
    line: Line<'a>,
    on: Option<OnRow>,
    /// The session drew since: its row may be over the news.
    over: bool,
    /// Another window is in use, as the session's own focus reports say.
    away: bool,
    opened: bool,
    size: (u16, u16),
    /// When what was typed in last ended inside a sequence: the next read may be its rest.
    split: Option<Instant>,
}

/// How long after a read that ended inside a sequence the next one is taken for its rest.
const SPLIT: Duration = Duration::from_millis(100);

/// How often the news is drawn again over what the session draws.
const DRAW_EVERY: Duration = Duration::from_millis(100);

impl<'a> Bottom<'a> {
    pub fn new(line: Line<'a>) -> Bottom<'a> {
        Bottom {
            line,
            on: None,
            over: false,
            away: false,
            opened: false,
            size: (0, 0),
            split: None,
        }
    }

    /// The session, or something else of the view's, wrote to the screen.
    pub fn wrote(&mut self) {
        self.over = true;
    }

    /// Whether it waits to be drawn again.
    pub fn waits(&self) -> bool {
        self.on.is_some() && self.over
    }

    /// Something else has the row, or the session isn't shown: the news comes up anew after.
    pub fn hidden(&mut self) {
        self.on = None;
    }

    /// What to write now that the session is on the screen, `rows` x `cols`: the news, or (`Err`)
    /// the session's own bottom row again.
    pub fn turn(&mut self, now: Instant, (rows, cols): (u16, u16)) -> Option<Result<Vec<u8>, ()>> {
        let board = self.line.board;
        if !std::mem::replace(&mut self.opened, true) {
            board.opened(self.line.own, now);
        }
        let resized = std::mem::replace(&mut self.size, (rows, cols)) != (rows, cols);
        // One stays until it was seen, also when a newer comes.
        let on = self.on.as_ref();
        let still = on.and_then(|o| board.still(&o.up.id));
        let Some(s) = still.or_else(|| board.next(&self.line)) else {
            return self.on.take().map(|_| Err(()));
        };
        let (text, at, _) = of(&s)?;
        let same = on.filter(|o| (o.up.id == s.session_id, o.up.at, &o.text) == (true, at, &text));
        let due = |o: &OnRow| self.over && now.saturating_duration_since(o.drawn) >= DRAW_EVERY;
        if !resized && same.is_some_and(|o| !due(o)) {
            return None;
        }
        let since = same.filter(|_| !resized).map_or(now, |o| o.since);
        let (bytes, whole) = self.row(&s, &text, rows, cols);
        self.over = false;
        self.on = Some(OnRow {
            up: Up {
                id: s.session_id,
                at,
                whole,
            },
            text,
            since,
            drawn: now,
        });
        Some(Ok(bytes))
    }

    /// The news `text` of `s` over the bottom row, leaving the cursor and colours as they were, and
    /// whether it is whole. Another session's is named.
    fn row(&self, s: &SessionInfo, text: &str, rows: u16, cols: u16) -> (Vec<u8>, bool) {
        let mut room = usize::from(cols).saturating_sub(2);
        let mut out = format!("\x1b7\x1b[{rows};1H\x1b[0m\x1b[2K  ");
        if s.session_id != self.line.own {
            let name = cut(&plain(&s.name), NAME_MAX.min(room / 2));
            let glyph = glyph(s, 0);
            if let ratatui::style::Color::Rgb(r, g, b) = GREY {
                out.push_str(&format!("\x1b[38;2;{r};{g};{b}m"));
            }
            out.push_str(&format!("{glyph}\x1b[0m \x1b[1m{name}\x1b[0m  "));
            room = room.saturating_sub(name.width() + 4);
        }
        out.push_str(&cut(text, room));
        out.push_str("\x1b[0m\x1b8");
        (out.into_bytes(), text.width() <= room)
    }

    /// `data` was typed in while the session was on the screen.
    pub fn typed(&mut self, data: &[u8], now: Instant) {
        let rest = (self.split.take()).is_some_and(|t| now.saturating_duration_since(t) < SPLIT);
        if whole_len(data) < data.len() {
            self.split = Some(now);
        }
        for p in pieces(data).filter(|p| matches!(*p, b"\x1b[I" | b"\x1b[O")) {
            self.away = p == b"\x1b[O";
            if let Some(o) = &mut self.on {
                o.since = now;
            }
        }
        let read = |o: &&OnRow| now.saturating_duration_since(o.since) >= READ;
        // The rest of a terminal's long reply looks like text.
        if self.away || rest || !pressed(data) {
            return;
        }
        if let Some(o) = self.on.as_ref().filter(read) {
            // Its own is in the conversation above, too.
            match o.up.whole || o.up.id == self.line.own {
                true => self.line.board.see(&o.up.id, o.up.at, now),
                false => self.line.board.pass(&o.up.id, o.up.at),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{SessionNews, SessionState};

    const LONG: &str = "The test build is on both devices; page 3 of the checklist: sign in first";

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn session(id: &str, text: &str, at: u64, seen: bool) -> FleetSession {
        FleetSession {
            machine: "mini-1".into(),
            info: SessionInfo {
                session_id: id.into(),
                name: format!("name {id}"),
                state: SessionState::Working,
                status: Some(crate::fleet::proto::SessionStatus::Busy),
                news: Some(SessionNews {
                    text: text.into(),
                    at,
                    seen,
                }),
                ..Default::default()
            },
            offline_since: None,
            placement: None,
        }
    }

    fn list(sessions: Vec<FleetSession>) -> Snapshot {
        Snapshot {
            sessions,
            ..Default::default()
        }
    }

    #[test]
    fn news_wraps_on_words_to_two_lines_and_is_cut_after_them() {
        let cases = [
            // Text, columns taken on the first line, width, the lines, whole.
            ("one two", 0, 7, ("one two", ""), true),
            ("one two", 0, 6, ("one", "two"), true),
            ("one two", 0, 3, ("one", "two"), true),
            ("one two three", 0, 7, ("one two", "three"), true),
            ("one two three four", 0, 7, ("one two", "three …"), false),
            ("one two", 5, 9, ("one", "two"), true),
            ("one two", 8, 9, ("", "one two"), true),
            ("one two", 20, 9, ("", "one two"), true),
            // A word with no room on any line is broken.
            ("abcdefgh", 0, 5, ("abcde", "fgh"), true),
            ("abcdefgh", 2, 5, ("abc", "defgh"), true),
            // By columns, not characters.
            ("日本 語", 0, 4, ("日本", "語"), true),
            ("日本語", 0, 5, ("日本", "語"), true),
            ("one", 0, 0, ("", ""), false),
        ];
        for (text, taken, width, (first, second), whole) in cases {
            let got = two_lines(text, taken, width);
            let want = (first.to_owned(), second.to_owned(), whole);
            assert_eq!(got, want, "{text:?} after {taken} in {width}");
            assert!(second.width() <= width);
        }
        // A sign made an emoji by what follows it is two columns wide.
        assert_eq!(two_lines("⚠️ no", 0, 4), ("⚠️".into(), "no".into(), true));
        assert_eq!(cut("⚠️⚠️⚠️", 5), "⚠️⚠️…");
        assert_eq!(cut("👩‍💻👩‍💻", 3), "👩‍💻…");
        assert_eq!(cut("日本語", 5), "日本…");
        assert_eq!(cut("日本語", 4), "日…");
        assert_eq!(cut("abc", 3), "abc");
        assert_eq!(cut("abc", 0), "");
    }

    #[test]
    fn only_a_key_counts_as_pressed() {
        for key in [
            "a",
            "\r",
            "\x1b",
            "\x1b[A",
            "\x1b[13u",
            "\x1b[97;1:1u",
            "é",
            "\x1b[Ia",
            "\x1b[200~x\x1b[201~",
        ] {
            assert!(pressed(key.as_bytes()), "{key:?}");
        }
        for no in [
            "",
            "\x1b[I",
            "\x1b[O",
            "\x1b[<0;3;4M",
            "\x1b[<35;3;4M",
            "\x1b[?62;4c",
            "\x1b[12;40R",
            "\x1b[97;1:3u",
            "\x1b[?997;1n",
            "\x1b[?62;4",
            "\x1b]11;rgb:0000/0000/0000\x1b\\",
        ] {
            assert!(!pressed(no.as_bytes()), "{no:?}");
        }
    }

    #[test]
    fn it_is_read_when_a_key_comes_five_seconds_after_it_came_up_in_the_window_in_use() {
        let t = Instant::now();
        let up = |at, whole| Up {
            id: "a".into(),
            at,
            whole,
        };
        let mut r = Reading::default();
        r.drawn(&[up(1, true)], t);
        r.drawn(&[up(1, true)], t + secs(4));
        assert_eq!(r.key(t + secs(4)), []);
        assert_eq!(r.key(t + secs(5)), [up(1, true)]);
        // Newer news, and all of what was cut, count from when they came up.
        r.drawn(&[up(2, false)], t + secs(5));
        assert_eq!(r.key(t + secs(9)), []);
        r.drawn(&[up(2, true)], t + secs(9));
        assert_eq!(r.key(t + secs(13)), []);
        assert_eq!(r.key(t + secs(14)), [up(2, true)]);
        // Scrolled away and back.
        r.drawn(&[], t + secs(15));
        r.drawn(&[up(2, true)], t + secs(16));
        assert_eq!(r.key(t + secs(20)), []);
        // Another window was in use: nobody looked at this one.
        r.focus(false);
        r.drawn(&[up(2, true)], t + secs(21));
        assert_eq!(r.key(t + secs(60)), []);
        r.focus(true);
        r.drawn(&[up(2, true)], t + secs(60));
        assert_eq!(r.key(t + secs(64)), []);
        assert_eq!(r.key(t + secs(65)), [up(2, true)]);
        // In the list cut, in the peek whole.
        r.drawn(&[up(3, false), up(3, true)], t + secs(65));
        assert_eq!(r.key(t + secs(70)), [up(3, true)]);
    }

    #[test]
    fn what_was_seen_shows_so_at_once_and_is_told_until_the_server_lists_it_so() {
        let t = Instant::now();
        let b = Board::default();
        let unseen = list(vec![
            session("a", "x", 5, false),
            session("b", "y", 6, false),
        ]);
        b.listed(&unseen, t);
        assert_eq!(b.due(t, true), []);
        b.see("a", 5, t);
        let mut rows = unseen.sessions.clone();
        b.mark(&mut rows);
        let seen = |rows: &[FleetSession]| rows.iter().map(|s| !unseen_(s)).collect::<Vec<_>>();
        fn unseen_(s: &FleetSession) -> bool {
            super::unseen(&s.info)
        }
        assert_eq!(seen(&rows), [true, false]);
        assert_eq!(b.due(t, false), [("a".to_owned(), 5)]);
        // Nobody answered: later again, or as the view closes.
        assert_eq!(b.due(t + secs(9), false), []);
        assert_eq!(b.due(t + secs(9), true), [("a".to_owned(), 5)]);
        b.told("a", 5);
        assert_eq!(b.due(t + secs(60), true), []);
        // Listed as unseen still: told again unless a newer list has it.
        b.listed(&unseen, t + secs(60));
        assert_eq!(b.due(t + secs(61), false), []);
        b.listed(&list(vec![session("a", "x", 5, true)]), t + secs(62));
        assert_eq!(b.due(t + secs(90), true), []);
        b.listed(&unseen, t + secs(90));
        assert_eq!(b.due(t + secs(100), false), [("a".to_owned(), 5)]);
        // Something newer is unseen again; seeing it while the older is on its way is told too.
        let mut rows = vec![session("a", "z · x", 7, false)];
        b.mark(&mut rows);
        assert_eq!(seen(&rows), [false]);
        b.see("a", 7, t + secs(100));
        b.told("a", 5);
        assert_eq!(b.due(t + secs(100), false), [("a".to_owned(), 7)]);
    }

    /// What a session's bottom row shows of `bytes`.
    fn shown(got: Option<Result<Vec<u8>, ()>>, cols: u16) -> String {
        let bytes = got.expect("something to draw").expect("news");
        let size = |n: u16| std::num::NonZeroU16::new(n).unwrap();
        let mut p = vt100::Parser::new(size(4), size(cols), 0);
        p.process(b"one\x1b[4;1Hits own row\x1b[2;3H");
        p.process(&bytes);
        assert_eq!(p.screen().cursor_position(), (1, 2), "the cursor stays");
        let rows: Vec<String> = p.screen().rows(0, cols).collect();
        assert_eq!(rows[0].trim_end(), "one");
        rows[3].trim_end().to_owned()
    }

    fn line<'a>(b: &'a Board, all: &'a ProfileFilter) -> Bottom<'a> {
        Bottom::new(Line {
            board: b,
            profile: all,
            own: "own",
        })
    }

    #[test]
    fn an_open_session_shows_anothers_news_until_it_was_read() {
        let (t, all) = (Instant::now(), ProfileFilter::All);
        let b = Board::default();
        let mut row = line(&b, &all);
        assert!(row.turn(t, (4, 60)).is_none());
        b.listed(&list(vec![session("a", "It works", 5, false)]), t);
        let first = row.turn(t, (4, 60));
        let bytes = String::from_utf8(first.clone().unwrap().unwrap()).unwrap();
        assert!(
            bytes.contains("\x1b[1mname a\x1b[0m  It works"),
            "{bytes:?}"
        );
        assert!(
            bytes.contains("\x1b[38;2;153;153;153m✻\x1b[0m"),
            "{bytes:?}"
        );
        assert_eq!(shown(first, 60), "  ✻ name a  It works");
        // Drawn again only over what the session drew.
        assert!(row.turn(t + secs(1), (4, 60)).is_none());
        row.wrote();
        assert!(row.waits());
        assert_eq!(
            shown(row.turn(t + secs(1), (4, 60)), 60),
            "  ✻ name a  It works"
        );
        // One that is newer waits for its turn.
        let two = list(vec![
            session("c", "It broke", 6, false),
            session("a", "It works", 5, false),
        ]);
        b.listed(&two, t);
        assert!(row.turn(t + secs(2), (4, 60)).is_none());
        row.typed(b"x", t + secs(4));
        assert!(row.turn(t + secs(4), (4, 60)).is_none());
        row.typed(b"\x1b[<0;3;4M", t + secs(5));
        assert!(row.turn(t + secs(5), (4, 60)).is_none());
        row.typed(b"x", t + secs(5));
        assert_eq!(
            shown(row.turn(t + secs(5), (4, 60)), 60),
            "  ✻ name c  It broke"
        );
        assert_eq!(b.due(t + secs(5), true), [("a".to_owned(), 5)]);
        // Seen elsewhere: the session's own row again.
        b.listed(&list(vec![session("c", "It broke", 6, true)]), t);
        assert_eq!(row.turn(t + secs(6), (4, 60)), Some(Err(())));
        assert!(row.turn(t + secs(6), (4, 60)).is_none());
    }

    #[test]
    fn news_cut_on_the_bottom_row_leaves_it_and_stays_unseen() {
        let (t, all) = (Instant::now(), ProfileFilter::All);
        let b = Board::default();
        let snap = list(vec![session("a", LONG, 5, false)]);
        b.listed(&snap, t);
        let mut row = line(&b, &all);
        let got = shown(row.turn(t, (4, 40)), 40);
        assert_eq!(got, "  ✻ name a  The test build is on both d…");
        row.typed(b"x", t + secs(5));
        assert_eq!(row.turn(t + secs(5), (4, 40)), Some(Err(())));
        assert_eq!(b.due(t + secs(5), true), []);
        let mut rows = snap.sessions;
        b.mark(&mut rows);
        assert!(super::unseen(&rows[0].info));
        // Not in the next session that is opened, either. Its next news comes up.
        assert!(line(&b, &all).turn(t, (4, 40)).is_none());
        b.listed(&list(vec![session("a", "more", 6, false)]), t);
        assert!(row.turn(t + secs(6), (4, 40)).is_some());
        // Whole once the window is wide enough, which counts from then.
        b.listed(&list(vec![session("a", LONG, 7, false)]), t);
        row.turn(t + secs(10), (4, 40));
        assert!(row.turn(t + secs(14), (4, 120)).is_some());
        row.typed(b"x", t + secs(18));
        assert_eq!(b.due(t + secs(18), true), []);
        row.typed(b"x", t + secs(19));
        assert_eq!(b.due(t + secs(19), true), [("a".to_owned(), 7)]);
    }

    #[test]
    fn a_sessions_own_news_is_seen_by_opening_it_and_later_news_shows_without_its_name() {
        let (t, all) = (Instant::now(), ProfileFilter::All);
        let b = Board::default();
        b.listed(&list(vec![session("own", "before", 5, false)]), t);
        let mut row = line(&b, &all);
        assert!(row.turn(t, (4, 60)).is_none());
        assert_eq!(b.due(t, true), [("own".to_owned(), 5)]);
        let two = list(vec![
            session("a", "other", 7, false),
            session("own", "It works", 6, false),
        ]);
        b.listed(&two, t);
        let first = row.turn(t, (4, 60));
        assert_eq!(shown(first, 60), "  It works", "its own first");
    }

    #[test]
    fn opening_a_session_and_a_key_there_see_its_own_news_also_where_it_was_cut() {
        let (t, all) = (Instant::now(), ProfileFilter::All);
        let b = Board::default();
        b.listed(&list(vec![session("own", LONG, 5, false)]), t);
        // Cut on another session's bottom row before.
        b.pass("own", 5);
        let mut row = line(&b, &all);
        assert!(row.turn(t, (4, 40)).is_none());
        assert_eq!(b.due(t, true), [("own".to_owned(), 5)]);
        b.listed(&list(vec![session("own", LONG, 6, false)]), t);
        assert!(shown(row.turn(t, (4, 40)), 40).ends_with('…'));
        row.typed(b"x", t + secs(5));
        assert_eq!(b.due(t + secs(5), true), [("own".to_owned(), 6)]);
    }

    #[test]
    fn a_wide_name_leaves_the_news_its_room() {
        let (t, all) = (Instant::now(), ProfileFilter::All);
        let b = Board::default();
        let mut s = session("a", "It works", 5, false);
        s.info.name = "日本語日本語日本語日本語日本語".into();
        b.listed(&list(vec![s]), t);
        let got = shown(line(&b, &all).turn(t, (4, 40)), 40);
        assert_eq!(got, "  ✻ 日本語日本語日本語…  It works");
    }

    #[test]
    fn the_rest_of_a_reply_read_in_two_is_no_key() {
        let (t, all) = (Instant::now(), ProfileFilter::All);
        let b = Board::default();
        b.listed(&list(vec![session("a", "It works", 5, false)]), t);
        let mut row = line(&b, &all);
        row.turn(t, (4, 60));
        row.typed(b"\x1b]11;rgb:0000/", t + secs(6));
        row.typed(b"0000/0000\x1b\\", t + secs(6));
        assert_eq!(b.due(t + secs(6), true), []);
        // A lone Esc is one, and so is what is typed after it.
        row.typed(b"\x1b", t + secs(7));
        assert_eq!(b.due(t + secs(7), true), [("a".to_owned(), 5)]);
        b.listed(&list(vec![session("a", "more", 6, false)]), t);
        row.turn(t + secs(7), (4, 60));
        row.typed(b"\x1b", t + secs(8));
        row.typed(b"x", t + secs(13));
        assert_eq!(b.due(t + secs(13), true), [("a".to_owned(), 6)]);
    }

    #[test]
    fn the_bottom_row_goes_by_the_window_in_use_and_the_views_profile() {
        let t = Instant::now();
        let b = Board::default();
        let mut other = session("a", "x", 5, false);
        other.info.profile = Some("work".into());
        b.listed(&list(vec![other]), t);
        let mine = ProfileFilter::Only("default".into());
        assert!(line(&b, &mine).turn(t, (4, 60)).is_none());
        let theirs = ProfileFilter::Only("work".into());
        let mut row = line(&b, &theirs);
        assert!(row.turn(t, (4, 60)).is_some());
        // The session has the terminal say when its window is left.
        row.typed(b"\x1b[O", t + secs(3));
        row.typed(b"x", t + secs(9));
        assert_eq!(b.due(t + secs(9), true), []);
        row.typed(b"\x1b[I", t + secs(20));
        row.typed(b"x", t + secs(24));
        assert_eq!(b.due(t + secs(24), true), []);
        // Something else had the row meanwhile.
        row.hidden();
        assert!(row.turn(t + secs(30), (4, 60)).is_some());
        row.typed(b"x", t + secs(34));
        assert_eq!(b.due(t + secs(34), true), []);
        row.typed(b"x", t + secs(35));
        assert_eq!(b.due(t + secs(35), true), [("a".to_owned(), 5)]);
    }

    #[tokio::test]
    async fn the_server_is_told_and_an_answer_that_never_came_is_asked_for_again() {
        let ok = serde_json::json!({"machine": "mini-1", "result": {"ok": true}});
        let (c, seen) = super::super::client::tests::echo(200, ok).await;
        let b = Board::default();
        let task = tokio::spawn(tell(b.clone(), c));
        b.see("a", 5, Instant::now());
        tokio::time::timeout(secs(20), async {
            while b.lock().marks["a"].due.is_some() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("told");
        task.abort();
        let got = seen.lock().unwrap().clone();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1, "/fleet/v1/sessions/a/news");
        assert_eq!(got[0].2, r#"{"seen":5}"#);
        // Refused: it doesn't have the session. A server that fails is told again.
        for (status, again) in [(404, false), (500, true)] {
            let no = serde_json::json!({"error": {"message": "no"}});
            let (c, _) = super::super::client::tests::echo(status, no).await;
            b.see("a", 5 + u64::from(status), Instant::now());
            tell_last(&b, &c).await;
            assert_eq!(b.lock().marks["a"].due.is_some(), again, "{status}");
        }
    }
}
