//! `←` goes a step back with each tap, and held down only once. A terminal sends a held key as the same key
//! again and again: after a while first, and then fast. When the second of them comes, it can be a tap too;
//! what follows it says which.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::super::app::App;
use super::HELD_DOWN;

/// A second one between these is a tap: no keyboard begins to repeat so soon, and what comes sooner was
/// held up on its way.
const TAPS: std::ops::Range<Duration> = Duration::from_millis(40)..Duration::from_millis(150);
/// A held key comes again within this long, and nobody taps so fast. At the usual settings a keyboard repeats every
/// 20 to 90 ms.
const AGAIN: Duration = Duration::from_millis(110);

/// The last `←` that was for a step back.
#[derive(Clone, Copy, Debug)]
pub(super) struct Back {
    at: Instant,
    /// Since when what it did is on the screen: a slow terminal holds up the keys after it.
    shown: Option<Instant>,
    was: Was,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Was {
    /// It went a step back.
    Step,
    /// It came out of a session to this page, and may be held down still.
    Out,
    /// A tap, or the same one held down: that is known once the next one comes, or doesn't.
    Open,
    /// The same one, held down.
    Held,
}

/// What to do with a `←` that is for a step back.
enum Does {
    Goes,
    Is(Was),
}

impl Back {
    fn new(at: Instant, was: Was) -> Back {
        Back {
            at,
            shown: None,
            was,
        }
    }

    pub(super) fn on_screen(&mut self, now: Instant) {
        self.shown.get_or_insert(now);
    }

    /// How long this one stands there with nothing after it.
    fn stood(&self, now: Instant) -> Duration {
        let since = self.shown.unwrap_or(now);
        now.saturating_duration_since(since)
    }

    /// What the next one is, which comes `now`.
    fn then(&self, now: Instant) -> Does {
        let stood = self.stood(now);
        let gap = now.saturating_duration_since(self.at);
        match self.was {
            _ if stood >= HELD_DOWN => Does::Goes,
            Was::Step if TAPS.contains(&gap) => Does::Goes,
            Was::Open | Was::Held if stood <= AGAIN => Does::Is(Was::Held),
            _ => Does::Is(Was::Open),
        }
    }
}

/// Whether `key` is `←` by itself.
fn is_left(key: &KeyEvent) -> bool {
    let with = KeyModifiers::CONTROL | KeyModifiers::ALT;
    key.code == KeyCode::Left && !key.modifiers.intersects(with)
}

impl App {
    /// Before any key: a tap on `←` that waits goes first, unless this may be the same one. Whether the key
    /// is dealt with.
    pub(in crate::fleet::view) fn left_before(&mut self, key: &KeyEvent, now: Instant) -> bool {
        if !self.on_page() {
            return false;
        }
        if !is_left(key) {
            self.left_waiting_goes(now);
            if let Some(p) = &mut self.lists.page {
                p.back = None;
            }
            return false;
        }
        if self.left_is_for_text() {
            return false;
        }
        if self.left_waits(now).is_some_and(|t| t.is_zero()) {
            // It was a tap, and this is another.
            self.left_waiting_goes(now);
            if !self.on_page() {
                return false;
            }
        }
        match self.page().back.map_or(Does::Goes, |b| b.then(now)) {
            Does::Goes => self.left_goes(now, now),
            Does::Is(was) => self.page().back = Some(Back::new(now, was)),
        }
        true
    }

    /// The `←` that came at `at` goes a step back.
    fn left_goes(&mut self, at: Instant, now: Instant) {
        self.page_key(KeyEvent::from(KeyCode::Left), now);
        if let Some(p) = &mut self.lists.page {
            p.back = Some(Back::new(at, Was::Step));
        }
    }

    /// The tap that waits to be told from a held key goes now. Whether there was one.
    pub(in crate::fleet::view) fn left_waiting_goes(&mut self, now: Instant) -> bool {
        let back = self.lists.page.as_ref().and_then(|p| p.back);
        let Some(back) = back.filter(|b| b.was == Was::Open) else {
            return false;
        };
        if self.left_is_for_text() {
            self.page().back = None;
            return false;
        }
        self.left_goes(back.at, now);
        if let Some(Back { shown, .. }) = self.lists.page.as_mut().and_then(|p| p.back.as_mut()) {
            // For the next one it counts from when it came.
            *shown = back.shown;
        }
        true
    }

    /// Nothing is typed any more: a `←` that nothing came after was a tap. Whether it went a step back.
    pub(in crate::fleet::view) fn left_due(&mut self, now: Instant) -> bool {
        self.left_waits(now).is_some_and(|t| t.is_zero()) && self.left_waiting_goes(now)
    }

    /// How long until [`Self::left_due`] has something to do.
    pub(in crate::fleet::view) fn left_waits(&self, now: Instant) -> Option<Duration> {
        let back = self.lists.page.as_ref()?.back?;
        // Just past it, as one that comes at the very end is the same still.
        let most = AGAIN + Duration::from_millis(1);
        (back.was == Was::Open).then(|| most.saturating_sub(back.stood(now)))
    }

    /// A `←` led out of a session to this page.
    pub(in crate::fleet::view) fn left_led_here(&mut self, now: Instant) {
        if let Some(p) = &mut self.lists.page {
            p.back = Some(Back::new(now, Was::Out));
        }
    }

    /// Whether something is typed where the cursor is, in which `←` moves.
    fn left_is_for_text(&self) -> bool {
        let p = self.lists.page.as_ref().expect("a page is open");
        match (self.reads_script(), p.setting_up().is_some()) {
            (true, _) => false,
            (_, true) => p.writes_wrong() && !p.wrong().is_empty(),
            _ => p.typed().is_some(),
        }
    }
}
