//! What an open request needs next: it has somebody on it, a question to the owner, or a next step with a
//! time. One that has none of these is due ([`Whole::due`]), and its assistant is told so by day.

use std::fmt;

use super::{Request, Whole};

const HOUR: u64 = 3600 * 1000;
const DAY: u64 = 24 * HOUR;

/// Why a request is due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// Everything passed, and it is still open.
    Close,
    /// It is at a stage of the owner's, and nothing asks them.
    Yours,
    /// Nobody is on it, and it has no next step.
    Nobody,
    /// It is at a step of the owner's that their page shows, and no question tells them.
    Step,
    /// All that its next step waited for is over.
    Happened,
    /// The time of its next step has come.
    Time,
    /// Its session has others too, and nothing was noted on it for a day.
    Beside,
}

/// What is to do about a request.
#[derive(Clone, Debug, PartialEq)]
pub struct Due {
    pub why: Why,
    /// In words for the assistant's list, with the assistant's own among them.
    pub text: String,
    /// Since when, by the list alone, so that a restart of the server changes nothing.
    pub since: u64,
}

impl fmt::Display for Due {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl Why {
    /// Whether [`Due::since`] says which one it is: another time is another one.
    pub fn timed(self) -> bool {
        matches!(self, Why::Happened | Why::Time | Why::Beside)
    }

    /// How long the assistant has for it by itself before it is told. `on`: a session is on the request.
    pub fn grace(self, on: bool) -> u64 {
        match self {
            // It may change what they said no to.
            Why::Yours if on => DAY,
            Why::Close | Why::Yours | Why::Step | Why::Nobody => HOUR,
            Why::Happened | Why::Time | Why::Beside => 0,
        }
    }

    /// In words for a notice: none of the list's own.
    pub fn line(self) -> &'static str {
        match self {
            Why::Close => "everything passed, and it is still open",
            Why::Yours | Why::Step => "it waits for your user, and no question asks them",
            Why::Nobody => "no session is on it, and it has no next step",
            Why::Happened => "what it waited for is over",
            Why::Time => "it is time to look at it again",
            Why::Beside => "its session has others too, and nothing was noted on it for a day",
        }
    }
}

impl Whole {
    /// Since when request `n` stands still beside others of its sessions, once that is a day.
    pub(super) fn beside(&self, n: u64, now: u64, alive: impl Fn(&str) -> bool) -> Option<u64> {
        let r = &self.requests[&n];
        let other = |(m, x): (&u64, &Request), id: &str| {
            let its = x.who.iter().any(|w| w.id == id);
            its && *m != n && Some(*m) != r.parent && x.closed_at.is_none()
        };
        let its_own = |id: &str| alive(id) && !self.requests.iter().any(|(m, x)| other((m, x), id));
        if r.who.iter().any(|w| its_own(&w.id)) {
            return None;
        }
        let noted = self.got_on(n).max(r.line_at.unwrap_or(0));
        (now.saturating_sub(noted) >= DAY).then_some(noted + DAY)
    }

    /// When request `n` last got on, or was answered about: not when its line was last said.
    pub(super) fn got_on(&self, n: u64) -> u64 {
        let r = &self.requests[&n];
        let answered = |(_, q): (u64, &super::Question)| q.answer.as_ref().map(|a| a.at);
        (r.passed.values().map(|p| p.at))
            .chain(r.begun_at)
            .chain(r.missing.as_ref().map(|m| m.at))
            .chain(self.asked_about(n).into_iter().filter_map(answered))
            .fold(r.asked_at, u64::max)
    }
}

/// Whether it is night at `now` where the time is `offset` seconds from UTC; `night` is from and to which
/// hour.
pub fn is_night(now: u64, offset: i32, night: Option<(u8, u8)>) -> bool {
    let Some((from, to)) = night else {
        return false;
    };
    let hour = ((now / 1000) as i64 + i64::from(offset)).rem_euclid(24 * 3600) / 3600;
    let (from, to) = (i64::from(from), i64::from(to));
    match from <= to {
        true => (from..to).contains(&hour),
        false => hour >= from || hour < to,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_night_is_the_owners() {
        // 1 January 2027, 21:30 UTC.
        let at = 1_798_839_000_000;
        let night = Some((22, 8));
        for (offset, night, is) in [
            (0, night, false),
            (3600, night, true),
            (-3600, night, false),
            (10 * 3600, night, true),
            (11 * 3600, night, false),
            (0, Some((1, 5)), false),
            (4 * 3600, Some((1, 5)), true),
            (8 * 3600, Some((1, 5)), false),
            (3600, None, false),
            (0, Some((21, 21)), false),
        ] {
            assert_eq!(is_night(at, offset, night), is, "{offset} {night:?}");
        }
    }
}
