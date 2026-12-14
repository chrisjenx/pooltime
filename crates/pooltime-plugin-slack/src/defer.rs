//! Deferring to the pooltime app: when the fleet already pushes `needs_input` to one of the
//! owner's devices, a waiting session gets no Slack card (until it escalates, see
//! [`crate::cards`]). The answer comes from the host's `host.push`, cached for [`CACHE_MS`];
//! when the host can't tell (no fleet answer, an older host), Slack posts as before.

use pooltime_plugin::PushResult;

/// How long one `host.push` answer (or failure) is trusted.
pub const CACHE_MS: u64 = 60_000;
/// How long the plugin waits for `host.push` before posting anyway.
pub const ASK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// The push event a Slack card duplicates.
pub const NEEDS_INPUT: &str = "needs_input";

/// The last `host.push` reading: `None` inside = the host could not tell.
#[derive(Clone, Debug, Default)]
pub struct PushCache {
    last: Option<(u64, Option<PushResult>)>,
}

impl PushCache {
    /// The reading taken less than [`CACHE_MS`] before `now`, if any.
    pub fn get(&self, now: u64) -> Option<Option<PushResult>> {
        self.last
            .as_ref()
            .filter(|(at, _)| now.saturating_sub(*at) < CACHE_MS && *at <= now)
            .map(|(_, r)| r.clone())
    }

    pub fn put(&mut self, now: u64, reading: Option<PushResult>) {
        self.last = Some((now, reading));
    }
}

/// Whether the app's push covers `event`: on, for that event, to at least one device. A
/// failed reading never does (fail open: Slack posts).
pub fn covers(reading: Option<&PushResult>, event: &str) -> bool {
    reading.is_some_and(|r| r.reaches(event))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(devices: u64) -> PushResult {
        PushResult {
            enabled: true,
            events: vec!["needs_input".into(), "finished".into()],
            devices,
        }
    }

    #[test]
    fn covered_only_with_push_on_the_event_and_a_device() {
        assert!(covers(Some(&on(1)), NEEDS_INPUT));
        assert!(!covers(Some(&on(0)), NEEDS_INPUT), "no device registered");
        let off = PushResult {
            enabled: false,
            ..on(2)
        };
        assert!(!covers(Some(&off), NEEDS_INPUT), "push off");
        let finished_only = PushResult {
            events: vec!["finished".into()],
            ..on(2)
        };
        assert!(!covers(Some(&finished_only), NEEDS_INPUT), "event off");
        assert!(!covers(None, NEEDS_INPUT), "fleet unreachable");
    }

    #[test]
    fn the_cache_holds_a_reading_for_a_minute_failures_too() {
        let mut c = PushCache::default();
        assert_eq!(c.get(1_000), None);
        c.put(1_000, Some(on(1)));
        assert_eq!(c.get(1_000), Some(Some(on(1))));
        assert_eq!(c.get(1_000 + CACHE_MS - 1), Some(Some(on(1))));
        assert_eq!(c.get(1_000 + CACHE_MS), None, "stale after 60 s");
        c.put(70_000, None);
        assert_eq!(c.get(80_000), Some(None), "a failure is cached too");
        assert_eq!(c.get(69_000), None, "a clock that went back is not trusted");
    }
}
