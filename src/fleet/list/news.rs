//! What an assistant is told of, and when. Worked out from how things are now, never from a log of what
//! happened: what is over before it was told is no news, and a restart of the server loses nothing.
//! Here is only the deciding; [`crate::fleet::server::lists`] keeps what was told and tells it.

use std::collections::{HashMap, HashSet};

use super::press::GRACE;
use super::{Source, Whole};

const SECOND: u64 = 1000;
const MINUTE: u64 = 60 * SECOND;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

/// How long a session did nothing before that is news.
pub const IDLE: u64 = 20 * MINUTE;
/// The assistant has so long to call `list_show` after it was told something.
pub const READS: u64 = 15 * MINUTE;
/// After this many times unread in a row it is told once in [`SELDOM`].
pub const UNREAD: u32 = 3;
const SELDOM: u64 = HOUR;
/// What the owner said waits so long at most for a turn to end.
const IN_TURN: u64 = 2 * MINUTE;
/// The same thing again, while it still is so: so long after the last time, by how often it was told.
const AGAIN: [u64; 4] = [4 * HOUR, 8 * HOUR, 16 * HOUR, DAY];
/// A pull request that nobody went on with, again: so long after the last time.
const STILL: u64 = 4 * DAY;
/// The next of its sort from the same session, by how often one was told within a day.
const NEXT: [u64; 5] = [0, 5 * MINUTE, 15 * MINUTE, HOUR, 4 * HOUR];
/// How often an assistant is told without its owner having said something.
const AN_HOUR: usize = 6;
const A_DAY: usize = 40;
/// And how often with that.
const OWNER_AN_HOUR: usize = 30;
/// What only follows up comes so long after other news at least: what is due then goes together.
const GATHER: u64 = 30 * MINUTE;
/// Lines in one piece of news.
const LINES: usize = 12;

/// A sort of news, the one that goes first first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// The owner said it to the assistant, in a view.
    Said,
    /// The owner's words from elsewhere, or words that may be theirs.
    Heard,
    Failed,
    /// It waits for the owner in its text.
    Waits,
    /// Nothing lists it any more.
    Gone,
    Done,
    Idle,
    /// A run of its schedule didn't happen.
    Missed,
    /// The next step of a request: the time that the assistant set has come, or what it waited for is over.
    Time,
    /// A request stands still.
    Due,
    /// Nobody goes on with an open pull request.
    Still,
    /// A sign that it left the one job it is for.
    Strays,
}

impl Kind {
    /// How long it has to be so.
    fn hold(self) -> u64 {
        match self {
            Kind::Said | Kind::Idle | Kind::Time | Kind::Due | Kind::Still => 0,
            Kind::Failed | Kind::Done => MINUTE,
            // A machine that is back runs what is overdue first.
            Kind::Missed => 10 * MINUTE,
            Kind::Heard | Kind::Waits | Kind::Gone | Kind::Strays => 3 * MINUTE,
        }
    }
}

impl Kind {
    /// Whether it can wait: until the night is over, and for more of it.
    pub fn follows_up(self) -> bool {
        matches!(self, Kind::Missed | Kind::Time | Kind::Due | Kind::Still)
    }
}

/// Something that is so now.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// What it is about: `M5`, or `ended:<session>`.
    pub about: String,
    /// Which one of those: another one is news of its own.
    pub which: String,
    pub kind: Kind,
    /// Since when, in Unix milliseconds.
    pub since: u64,
    /// In words, without the owner's.
    pub line: String,
}

/// What was told about something.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Told {
    pub which: String,
    pub at: u64,
    pub times: u32,
}

/// What was told to an assistant.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Desk {
    /// When it was last told something.
    pub told_at: u64,
    /// When it last looked at the whole list.
    pub shown_at: u64,
    /// How often in a row it was told something and didn't look.
    pub unread: u32,
    /// How often in a row it was told something and did nothing with its tools since.
    pub silent: u32,
    /// How often in a row it could not be told, and when that was last tried.
    pub failed: u32,
    pub tried_at: u64,
    /// By what it is about.
    pub told: HashMap<String, Told>,
    /// When it was told, for a day; and whether its owner had said something.
    pub times: Vec<(u64, bool)>,
}

impl Desk {
    /// Whether the last of it still waits to be looked at.
    pub fn unread_now(&self) -> bool {
        self.told_at > self.shown_at
    }
}

/// What the assistant is at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seat {
    /// It has no turn, or no process.
    Free,
    InTurn,
}

/// After `failed` tries in a row that did not reach it, when the next one is.
fn retry_after(failed: u32) -> u64 {
    match failed {
        0 => 0,
        1..UNREAD => 3 * MINUTE,
        _ => SELDOM,
    }
}

fn after(steps: &[u64], times: u32) -> u64 {
    steps[(times as usize).min(steps.len() - 1)]
}

/// Whether `item` is to be told now, for all that was told before.
fn due(item: &Item, desk: &Desk, now: u64) -> bool {
    let past = |at: u64| now.saturating_sub(at);
    let shown = matches!(item.kind, Kind::Said | Kind::Heard) && item.since <= desk.shown_at;
    match desk.told.get(&item.about) {
        // It didn't look at the last piece of news, so it may never have got it.
        Some(t) if t.at == desk.told_at && desk.unread_now() && t.which == item.which => true,
        // Said once: it may be meant to be so.
        Some(t) if t.which == item.which && item.kind == Kind::Strays => false,
        Some(t) if t.which == item.which && item.kind == Kind::Still => past(t.at) >= STILL,
        Some(t) if t.which == item.which => {
            let seen = if shown { desk.shown_at } else { 0 };
            past(t.at.max(seen)) >= after(&AGAIN, t.times.saturating_sub(1))
        }
        // Never sooner than it asked for itself.
        Some(_) if item.kind == Kind::Time => true,
        Some(t) if past(t.at) < DAY => past(t.at) >= after(&NEXT, t.times),
        _ if shown => past(desk.shown_at) >= AGAIN[0],
        _ => true,
    }
}

/// Which of `items` the assistant is told now, by their places: none where it isn't time.
pub fn pick(items: &[Item], desk: &Desk, seat: Seat, now: u64) -> Vec<usize> {
    let past = |at: u64| now.saturating_sub(at);
    if past(desk.tried_at) < retry_after(desk.failed) {
        return Vec::new();
    }
    let reads = if desk.unread >= UNREAD { SELDOM } else { READS };
    if desk.unread_now() && past(desk.told_at) < reads {
        return Vec::new();
    }
    let mut due: Vec<usize> = (0..items.len())
        .filter(|i| due(&items[*i], desk, now))
        .collect();
    let ripe = |i: &usize| past(items[*i].since) >= items[*i].kind.hold();
    let said = |i: &usize| items[*i].kind == Kind::Said;
    let lately = |for_: u64, owner: bool| {
        let its = |(at, o): &&(u64, bool)| *o == owner && past(*at) < for_;
        desk.times.iter().filter(its).count()
    };
    let for_owner = lately(HOUR, true) < OWNER_AN_HOUR
        && due
            .iter()
            .any(|i| said(i) && (seat == Seat::Free || past(items[*i].since) >= IN_TURN));
    let rests = |i: &usize| items[*i].kind.follows_up() && past(desk.told_at) < GATHER;
    let for_others = seat == Seat::Free
        && lately(HOUR, false) < AN_HOUR
        && lately(DAY, false) < A_DAY
        && due.iter().any(|i| !said(i) && ripe(i) && !rests(i));
    if !for_owner && !for_others {
        return Vec::new();
    }
    // Their words go along with other news at once; the rest only once it is sure.
    due.retain(|i| ripe(i) || items[*i].kind == Kind::Heard);
    due.sort_by_key(|i| (items[*i].kind, items[*i].since));
    due.truncate(LINES);
    due
}

/// What `t` becomes once `item` is told at `now`.
pub fn told(item: &Item, t: Option<&Told>, now: u64) -> Told {
    let times = match t {
        Some(t) if t.which == item.which || now.saturating_sub(t.at) < DAY => t.times + 1,
        _ => 1,
    };
    Told {
        which: item.which.clone(),
        at: now,
        times,
    }
}

/// What the owner said that nothing came of yet. `assistant` are the ids of its session.
pub fn of_the_owner(l: &Whole, assistant: impl Fn(&str) -> bool, now: u64) -> Vec<Item> {
    let mut out = Vec::new();
    let item = |about: String, which: String, kind, since, line| Item {
        about,
        which,
        kind,
        since,
        line,
    };
    for (n, m) in l.messages.iter().filter(|(_, m)| m.sorted_at.is_none()) {
        // An answer to a question of the assistant's is told as that.
        if m.to
            .is_some_and(|q| l.questions.get(&q).is_some_and(|q| q.taken_at.is_none()))
        {
            continue;
        }
        let (kind, line) = match (m.source, m.session.as_deref()) {
            (Source::Pressed, None) => {
                let says = |r: &super::Request| r.missing.as_ref().is_some_and(|x| x.message == *n);
                let missing = l.requests.values().any(says);
                let line = match m.about {
                    Some(r) if missing => format!("M{n}: your user says what is missing of R{r}"),
                    Some(r) => format!("M{n}: your user wrote to you about R{r}"),
                    None => format!("M{n}: your user wrote to you"),
                };
                (Kind::Said, line)
            }
            (Source::Start, _) => (
                Kind::Heard,
                format!("M{n}: a session was started with words that may be your user's"),
            ),
            (Source::Imported, _) => (
                Kind::Heard,
                format!("M{n}: something in the list before this one is not sorted yet"),
            ),
            (_, Some(s)) if assistant(s) => (
                Kind::Heard,
                format!("M{n}: what your user wrote in your chat is not sorted yet"),
            ),
            _ => (
                Kind::Heard,
                format!("M{n}: your user wrote in another session"),
            ),
        };
        out.push(item(format!("M{n}"), String::new(), kind, m.at, line));
    }
    for (n, q) in l.questions.iter().filter(|(_, q)| q.taken_at.is_none()) {
        let Some(a) = q.answer.as_ref().filter(|_| q.settled_at.is_none()) else {
            continue;
        };
        let line = format!("Q{n}: your user answered");
        out.push(item(
            format!("Q{n}"),
            a.at.to_string(),
            Kind::Said,
            a.at,
            line,
        ));
    }
    let answered = l.changes.iter().filter(|(_, c)| c.taken_at.is_none());
    for (n, c) in answered {
        // Their own words are a message, and told as that.
        let Some(v) = c.verdict.as_ref().filter(|v| v.message.is_none()) else {
            continue;
        };
        let line = format!("C{n}: your user answered what you proposed");
        out.push(item(format!("C{n}"), String::new(), Kind::Said, v.at, line));
    }
    let undone = l.decisions.iter().filter(|(_, d)| d.told_at.is_none());
    for (n, d) in undone {
        let Some(at) = d.undone_at else { continue };
        let line = format!("D{n}: your user took back what you decided");
        let about = format!("undone:{n}");
        out.push(item(about, String::new(), Kind::Said, at, line));
    }
    // Not while they can still take it back.
    let fine = l.requests.iter().filter_map(|(n, r)| {
        let f = r
            .fine
            .as_ref()
            .filter(|f| f.with.is_none() && f.told_at.is_none());
        f.filter(|f| now >= f.at + GRACE).map(|f| (n, r, f))
    });
    for (n, r, f) in fine {
        let line = match r.closed_at {
            Some(_) if f.closed(r) => format!("R{n}: your user is fine with it, and it is closed"),
            Some(_) => format!("R{n}: your user is fine with it"),
            None => format!("R{n}: your user is fine with it, and it goes on"),
        };
        out.push(item(
            format!("fine:{n}:{}", f.at),
            f.at.to_string(),
            Kind::Said,
            f.at + GRACE,
            line,
        ));
    }
    let dropped = |r: &super::Request| r.by_owner && r.told_at.is_none();
    for (n, r) in l.requests.iter().filter(|(_, r)| dropped(r)) {
        let line = format!("R{n}: your user doesn't want it any more");
        let at = r.closed_at.unwrap_or(r.asked_at);
        out.push(item(format!("D{n}"), String::new(), Kind::Said, at, line));
    }
    out
}

/// The sessions on open requests, each with those requests.
pub fn sessions_on(l: &Whole) -> Vec<(String, String, Vec<u64>)> {
    let mut out: Vec<(String, String, Vec<u64>)> = Vec::new();
    for (n, r) in l.requests.iter().filter(|(_, r)| r.closed_at.is_none()) {
        for w in &r.who {
            match out.iter_mut().find(|(id, ..)| *id == w.id) {
                Some((.., of)) => of.push(*n),
                None => out.push((w.id.clone(), w.name.clone(), vec![*n])),
            }
        }
    }
    out
}

/// Whether one of `links`, as an assistant wrote them, is the pull request at `url`: by its address or
/// a page of it, `owner/repo#7`, or `#7`.
pub fn links_to(links: &[String], url: &str) -> bool {
    let bare = |s: &str| {
        let s = s.to_ascii_lowercase();
        let s = s
            .trim_start_matches("https://")
            .trim_start_matches("http://");
        s.trim_start_matches("www.").to_owned()
    };
    let page = bare(url);
    let page = page.trim_end_matches('/');
    let Some((repo, number)) = page.split_once("/pull/") else {
        return links.iter().any(|l| bare(l).trim_end_matches('/') == page);
    };
    let repo = repo.split_once('/').map_or(repo, |(_, r)| r);
    let short = [format!("{repo}#{number}"), format!("#{number}")];
    let word = |w: &str| {
        let w = bare(w.trim_matches(|c: char| !c.is_alphanumeric() && c != '#'));
        let more = |rest: &str| !rest.starts_with(|c: char| c.is_ascii_digit());
        w.strip_prefix(page).is_some_and(more) || short.contains(&w)
    };
    links
        .iter()
        .any(|l| l.split([' ', ',', '(', ')']).any(word))
}

/// What each session named on the list is for: the request that names it, an open one first, then the
/// one closed last.
pub fn jobs(l: &Whole) -> HashMap<String, u64> {
    let mut out: HashMap<String, u64> = HashMap::new();
    let rank = |n: &u64| {
        l.requests[n]
            .closed_at
            .map_or((1, u64::MAX - n), |at| (0, at))
    };
    for (n, r) in &l.requests {
        for w in &r.who {
            let held = out.entry(w.id.clone()).or_insert(*n);
            if rank(n) > rank(held) {
                *held = *n;
            }
        }
    }
    out
}

/// Whether request `n` goes its way though its session does nothing: it waits for an answer or a press of
/// the owner's, or for its next step.
pub fn waits(l: &Whole, n: u64) -> bool {
    let asked = l
        .questions
        .values()
        .any(|q| q.request == Some(n) && q.open());
    asked || l.waits_for_press(n).is_some() || l.requests.get(&n).is_some_and(|r| r.next.is_some())
}

/// Since when each thing in `now` is so, as far as this server saw: kept while it is there.
#[derive(Debug, Default)]
pub struct Since(HashMap<String, u64>);

impl Since {
    /// Since when `key` is so, seen `now` too.
    pub fn of(&mut self, key: &str, now: u64) -> u64 {
        *self.0.entry(key.to_owned()).or_insert(now)
    }

    /// Only `keys` are so any more.
    pub fn only(&mut self, keys: &HashSet<String>) {
        self.0.retain(|k, _| keys.contains(k));
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const NOW: u64 = 1_800_000_000_000;

    fn item(about: &str, kind: Kind, since: u64) -> Item {
        Item {
            about: about.into(),
            which: "1".into(),
            kind,
            since,
            line: about.into(),
        }
    }

    /// Tell `items` what is due at `now`, and note it as the server does.
    fn tell(items: &[Item], desk: &mut Desk, now: u64) -> Vec<String> {
        let picked = pick(items, desk, Seat::Free, now);
        if picked.is_empty() {
            return Vec::new();
        }
        desk.unread = if desk.unread_now() {
            desk.unread + 1
        } else {
            0
        };
        for i in &picked {
            let t = told(&items[*i], desk.told.get(&items[*i].about), now);
            desk.told.insert(items[*i].about.clone(), t);
        }
        let owner = picked.iter().any(|i| items[*i].kind == Kind::Said);
        desk.times.push((now, owner));
        desk.told_at = now;
        picked.iter().map(|i| items[*i].about.clone()).collect()
    }

    /// How often it is told in `for_`, when it looks each time and `items` says what is so.
    fn times(for_: u64, items: impl Fn(u64) -> Vec<Item>) -> usize {
        let (mut desk, mut n) = (Desk::default(), 0);
        for now in (NOW..NOW + for_).step_by(MINUTE as usize) {
            if !tell(&items(now), &mut desk, now).is_empty() {
                desk.shown_at = now + 1;
                n += 1;
            }
        }
        n
    }

    #[test]
    fn each_sort_waits_for_its_time_and_all_go_together() {
        let all = [
            item("done", Kind::Done, NOW - MINUTE),
            item("fresh", Kind::Failed, NOW - 5 * SECOND),
            item("heard", Kind::Heard, NOW - 5 * SECOND),
            item("failed", Kind::Failed, NOW - MINUTE),
        ];
        let told = tell(&all, &mut Desk::default(), NOW);
        assert_eq!(told, ["heard", "failed", "done"]);
        for (kind, wait) in [
            (Kind::Said, 0),
            (Kind::Heard, 3 * MINUTE),
            (Kind::Failed, MINUTE),
            (Kind::Waits, 3 * MINUTE),
            (Kind::Gone, 3 * MINUTE),
            (Kind::Done, MINUTE),
            (Kind::Missed, 10 * MINUTE),
        ] {
            let at = |now| pick(&[item("x", kind, NOW)], &Desk::default(), Seat::Free, now);
            assert_eq!(at(NOW + wait).len(), 1, "{kind:?}");
            assert!(wait == 0 || at(NOW + wait - 1).is_empty(), "{kind:?}");
        }
    }

    #[test]
    fn in_a_turn_only_the_owners_words_go_in_and_only_after_a_while() {
        let desk = Desk::default();
        let said = [
            item("M1", Kind::Said, NOW),
            item("s", Kind::Done, NOW - HOUR),
        ];
        assert!(pick(&said, &desk, Seat::InTurn, NOW).is_empty());
        assert!(pick(&said[1..], &desk, Seat::InTurn, NOW + HOUR).is_empty());
        assert_eq!(pick(&said, &desk, Seat::InTurn, NOW + IN_TURN).len(), 2);
    }

    #[test]
    fn the_next_piece_waits_until_the_last_was_looked_at() {
        let mut desk = Desk::default();
        let one = [item("M1", Kind::Said, NOW)];
        assert_eq!(tell(&one, &mut desk, NOW).len(), 1);
        let two = [one[0].clone(), item("M2", Kind::Said, NOW + MINUTE)];
        assert!(pick(&two, &desk, Seat::Free, NOW + MINUTE).is_empty());
        let mut looked = desk.clone();
        looked.shown_at = NOW + SECOND;
        assert_eq!(tell(&two, &mut looked, NOW + MINUTE), ["M2"]);
        // Not looked at: all of it again, and after some tries only once an hour.
        let mut at = NOW;
        for wait in [READS, READS, READS, SELDOM, SELDOM] {
            assert!(
                pick(&two, &desk, Seat::Free, at + wait - 1).is_empty(),
                "{wait}"
            );
            at += wait;
            assert_eq!(tell(&two, &mut desk, at), ["M1", "M2"], "{wait}");
        }
        assert!(desk.unread >= UNREAD);
    }

    #[test]
    fn what_stays_as_it_is_is_told_ever_more_seldom() {
        for kind in [
            Kind::Done,
            Kind::Failed,
            Kind::Said,
            Kind::Heard,
            Kind::Gone,
        ] {
            let still = |_| vec![item("x", kind, NOW - HOUR)];
            assert_eq!(times(DAY, still), 3, "{kind:?}");
            assert_eq!(times(8 * DAY, still), 10, "{kind:?}");
        }
    }

    /// The assistant writes to a session that is done, which is done again a minute later, and so on.
    #[test]
    fn a_session_that_is_done_again_and_again_makes_no_loop() {
        let again = |now: u64| {
            let mut i = item("ended:s1", Kind::Done, now - MINUTE);
            i.which = now.to_string();
            vec![i]
        };
        let n = times(DAY, again);
        assert!((5..=10).contains(&n), "{n}");
        // Nor do many of them: never more than the most a day.
        let many = |now: u64| {
            let one = |s: u64| Item {
                about: format!("ended:s{}", (now / MINUTE + s) % 500),
                ..again(now)[0].clone()
            };
            (0..3).map(one).collect()
        };
        assert_eq!(times(HOUR, many), AN_HOUR);
        assert_eq!(times(DAY, many), A_DAY);
    }

    #[test]
    fn the_owners_words_come_on_top_of_the_most_an_hour() {
        let busy = Desk {
            times: vec![(NOW - MINUTE, false); A_DAY],
            ..Desk::default()
        };
        let done = item("s", Kind::Done, NOW - HOUR);
        assert!(pick(std::slice::from_ref(&done), &busy, Seat::Free, NOW).is_empty());
        let with = [done, item("M1", Kind::Said, NOW)];
        assert_eq!(pick(&with, &busy, Seat::Free, NOW), [1, 0]);
        // A program that writes as the owner doesn't run away either.
        let said = |now: u64| vec![item(&format!("M{now}"), Kind::Said, now)];
        assert_eq!(times(HOUR, said), OWNER_AN_HOUR);
    }

    #[test]
    fn what_the_list_showed_isnt_told_too_but_how_a_session_is() {
        let desk = Desk {
            shown_at: NOW,
            ..Desk::default()
        };
        let all = [
            item("M1", Kind::Said, NOW - SECOND),
            item("M2", Kind::Heard, NOW - HOUR),
            item("s", Kind::Failed, NOW - HOUR),
        ];
        assert_eq!(pick(&all, &desk, Seat::Free, NOW + SECOND), [2]);
        assert_eq!(pick(&all, &desk, Seat::Free, NOW + 4 * HOUR).len(), 3);
    }

    #[test]
    fn one_that_cant_be_told_is_tried_a_few_times_and_then_seldom() {
        let said = [item("M1", Kind::Said, NOW)];
        for (failed, wait) in [(1, 3 * MINUTE), (2, 3 * MINUTE), (3, HOUR), (9, HOUR)] {
            let desk = Desk {
                failed,
                tried_at: NOW,
                ..Desk::default()
            };
            assert!(pick(&said, &desk, Seat::Free, NOW + wait - 1).is_empty());
            assert_eq!(pick(&said, &desk, Seat::Free, NOW + wait), [0]);
        }
    }

    #[test]
    fn a_sign_that_a_session_strays_is_told_once() {
        let strays = |_| vec![item("pr:x", Kind::Strays, NOW - HOUR)];
        assert_eq!(times(8 * DAY, strays), 1);
    }

    #[test]
    fn a_pull_request_that_stands_still_is_told_every_four_days() {
        let still = |_| vec![item("pull:7", Kind::Still, NOW - HOUR)];
        assert_eq!(times(4 * DAY, still), 1);
        assert_eq!(times(9 * DAY, still), 3);
    }

    #[test]
    fn a_link_names_a_pull_request_in_many_ways() {
        let url = "https://github.com/acme/shop/pull/7";
        for (link, is) in [
            (url, true),
            ("https://github.com/Acme/Shop/pull/7/", true),
            ("https://github.com/acme/shop/pull/7/files", true),
            ("https://github.com/acme/shop/pull/7#issuecomment-1", true),
            ("github.com/acme/shop/pull/7", true),
            ("acme/shop#7", true),
            ("#7", true),
            ("the fix (#7), merged", true),
            ("https://github.com/acme/shop/pull/71", false),
            ("https://github.com/acme/shop/issues/7", false),
            ("https://github.com/acme/other/pull/7", false),
            ("acme/other#7", false),
            ("#71", false),
            ("7", false),
            ("", false),
        ] {
            assert_eq!(links_to(&[link.to_owned()], url), is, "{link}");
        }
        assert!(!links_to(&[], url));
    }

    #[test]
    fn a_sessions_job_is_its_open_request_or_the_last_closed() {
        let r = |who: &str, closed: Option<u64>| {
            let v = json!({"title": "x", "words": "x", "asked_at": 1, "closed_at": closed,
                "who": [{"id": who, "name": who}]});
            serde_json::from_value(v).unwrap()
        };
        let mut l = Whole::default();
        for (n, who, closed) in [
            (1, "a", Some(9)),
            (2, "a", None),
            (3, "a", Some(10)),
            (4, "b", Some(7)),
            (5, "b", Some(5)),
            (6, "c", None),
            (7, "c", None),
        ] {
            l.requests.insert(n, r(who, closed));
        }
        let want = [("a", 2), ("b", 4), ("c", 6)].map(|(s, n)| (s.to_owned(), n));
        assert_eq!(jobs(&l), HashMap::from(want));
    }

    fn list(messages: serde_json::Value) -> Whole {
        Whole {
            messages: serde_json::from_value(messages).unwrap(),
            ..Whole::default()
        }
    }

    #[test]
    fn what_the_owner_said_is_news_until_something_came_of_it() {
        let mut l = list(json!({
            "1": {"text": "a secret wish", "at": 1, "source": "pressed"},
            "2": {"text": "sorted", "at": 2, "source": "pressed", "sorted_at": 3},
            "3": {"text": "typed", "at": 3, "source": "typed", "session": "s1"},
            "4": {"text": "in its own chat", "at": 4, "source": "typed", "session": "me"},
            "5": {"text": "a start", "at": 5, "source": "start", "session": "s2"},
            "6": {"text": "in own words", "at": 6, "source": "pressed", "to": 1},
        }));
        let q = json!({"text": "Which?", "kind": "look", "at": 1,
            "answer": {"message": 6, "at": 6, "source": "pressed"}});
        l.questions.insert(1, serde_json::from_value(q).unwrap());
        let r =
            json!({"title": "x", "words": "x", "asked_at": 1, "closed_at": 7, "by_owner": true});
        l.requests.insert(2, serde_json::from_value(r).unwrap());
        let of = |l: &Whole| -> Vec<(String, Kind)> {
            let all = of_the_owner(l, |s| s == "me", NOW);
            assert!(all.iter().all(|i| !i.line.contains("secret")));
            all.into_iter().map(|i| (i.about, i.kind)).collect()
        };
        let want = [
            ("M1", Kind::Said),
            ("M3", Kind::Heard),
            ("M4", Kind::Heard),
            ("M5", Kind::Heard),
            ("Q1", Kind::Said),
            ("D2", Kind::Said),
        ];
        assert_eq!(of(&l), want.map(|(a, k)| (a.to_owned(), k)));
        l.tell(9);
        for m in l.messages.values_mut() {
            m.sorted_at = Some(9);
        }
        assert!(of(&l).is_empty());
    }

    /// What they answered to a proposal, or took back, is told until the assistant looked.
    #[test]
    fn an_answered_change_and_an_undone_decision_are_news() {
        let mut l = Whole::default();
        let what = json!({"kind": "check", "name": "a", "does": "b", "script": "c"});
        let v = json!({"said": "yes", "at": 5, "digest": "", "view": "desk"});
        let c = json!({"what": what, "at": 1, "verdict": v});
        l.changes.insert(2, serde_json::from_value(c).unwrap());
        let d = json!({"what": "a", "why": "b", "areas": {}, "at": 1, "gone_at": 1});
        l.decisions.insert(3, serde_json::from_value(d).unwrap());
        let about = |l: &Whole| -> Vec<String> {
            let all = of_the_owner(l, |_| false, NOW).into_iter();
            all.map(|i| i.about).collect()
        };
        assert_eq!(about(&l), ["C2"]);
        l.decisions.get_mut(&3).unwrap().undone_at = Some(6);
        assert_eq!(about(&l), ["C2", "undone:3"]);
        l.tell(7);
        assert!(about(&l).is_empty());
    }

    /// A press that something is fine is told only once it can't be taken back in passing; and words about a
    /// request say which.
    #[test]
    fn a_press_and_words_about_a_request_are_told_as_that() {
        let mut l = Whole::default();
        let r =
            json!({"title": "a", "words": "b", "asked_at": 1, "closed_at": 5, "fine": {"at": 5}});
        l.requests.insert(1, serde_json::from_value(r).unwrap());
        let of = |l: &Whole, now: u64| -> Vec<String> {
            let all = of_the_owner(l, |_| false, now).into_iter();
            all.map(|i| i.line).collect()
        };
        assert!(of(&l, 5 + GRACE - 1).is_empty());
        l.tell(5 + GRACE - 1);
        assert_eq!(
            of(&l, 5 + GRACE),
            ["R1: your user is fine with it, and it is closed"]
        );
        l.tell(5 + GRACE);
        assert!(of(&l, NOW).is_empty());

        let m = json!({"text": "x", "at": 9, "source": "pressed", "about": 1});
        l.messages.insert(1, serde_json::from_value(m).unwrap());
        assert_eq!(of(&l, NOW), ["M1: your user wrote to you about R1"]);
        let missing = json!({"message": 1, "at": 9, "stages": ["look"]});
        l.requests.get_mut(&1).unwrap().missing = serde_json::from_value(missing).unwrap();
        assert_eq!(of(&l, NOW), ["M1: your user says what is missing of R1"]);
    }

    /// Though the assistant looked at its list while the press could still be taken back.
    #[test]
    fn a_press_is_told_right_after_its_minute() {
        let mut l = Whole::default();
        let r = json!({"title": "a", "words": "b", "asked_at": 1, "fine": {"at": NOW}});
        l.requests.insert(1, serde_json::from_value(r).unwrap());
        let at = NOW + GRACE;
        let mut desk = Desk {
            told_at: NOW,
            shown_at: NOW + 30 * SECOND,
            ..Desk::default()
        };
        let items = of_the_owner(&l, |_| false, at);
        assert_eq!(tell(&items, &mut desk, at), [format!("fine:1:{NOW}")]);
    }

    /// A part waits with its whole.
    #[test]
    fn a_part_of_what_is_finished_waits_for_the_press_too() {
        let mut l = Whole::default();
        let stages = json!([{"name": "a", "group": "moving"}, {"name": "b", "group": "yours"}]);
        l.about.stages = serde_json::from_value(stages).unwrap();
        let passed = json!({"a": {"by": "session", "proof": "p", "at": 2}});
        let of = |parent: Option<u64>| {
            let r = json!({"title": "a", "words": "b", "asked_at": 1, "passed": passed, "parent": parent});
            serde_json::from_value(r).unwrap()
        };
        l.requests = [(1, of(None)), (2, of(Some(1)))].into();
        assert!(waits(&l, 1) && waits(&l, 2));
    }
}
