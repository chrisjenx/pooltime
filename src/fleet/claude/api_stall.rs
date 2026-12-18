//! A session stuck retrying the model API: Claude Code keeps a turn `working` while it retries a
//! request it cannot get through (the pool or the network is down), writing a `system` entry
//! with subtype `api_error` (`retryAttempt`, `retryInMs`, `maxRetries`) per retry, and an
//! assistant entry with `isApiErrorMessage` when it gives up. Nothing else on the row says so,
//! so the agent reads those entries and calls the session stalled until real output resumes.
//! These are internal entries, read defensively: a missed one only means no stall shown.

use serde_json::Value;

use crate::fleet::proto::{Activity, ActivityKind};

/// API errors in a row, with no model output between them, before the session counts as stalled.
pub const MIN_ERRORS: u32 = 2;
/// How long since the first of those errors before the session counts as stalled.
pub const STALL_AFTER_MS: u64 = 60_000;
/// An error this old with nothing after it is history, not a stall in progress.
pub const STALE_AFTER_MS: u64 = 5 * 60_000;
/// What the row says while the session is stalled.
pub const LABEL: &str = "can't reach the model API, retrying";
/// What it says when the latest error was a rate limit.
pub const LABEL_RATE_LIMITED: &str = "model API rate limited, retrying";

/// API errors since the session's last model output, fed one transcript line at a time.
#[derive(Debug, Default)]
pub struct ApiStall {
    errors: u32,
    first_ms: Option<u64>,
    last_ms: Option<u64>,
    rate_limited: bool,
}

impl ApiStall {
    /// Read one transcript line; `now_ms` stands in for an entry without a timestamp.
    pub fn feed(&mut self, line: &[u8], now_ms: u64) {
        let has = |m: &[u8]| line.windows(m.len()).any(|w| w == m);
        let error =
            has(b"\"isApiErrorMessage\":true") || has(b"\"api_error\"") || has(b"\"retryAttempt\"");
        if !error && !has(b"\"assistant\"") && !has(b"\"user\"") {
            return;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            return;
        }
        let kind = v.get("type").and_then(Value::as_str);
        if is_api_error(&v) {
            let at = v
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(parse_ms)
                .unwrap_or(now_ms);
            self.errors += 1;
            self.first_ms.get_or_insert(at);
            self.last_ms = Some(at);
            self.rate_limited = rate_limited(&v);
        } else if matches!(kind, Some("assistant" | "user")) {
            // Model output, or a new prompt (a tool result always follows output): a later run
            // of errors starts the clock afresh.
            *self = ApiStall::default();
        }
    }

    /// Since when the session has been stalled, if it is at `now_ms`.
    pub fn stalled_since(&self, now_ms: u64) -> Option<u64> {
        let (first, last) = (self.first_ms?, self.last_ms?);
        (self.errors >= MIN_ERRORS
            && now_ms.saturating_sub(first) >= STALL_AFTER_MS
            && now_ms.saturating_sub(last) < STALE_AFTER_MS)
            .then_some(first)
    }
}

/// A retry entry, or the message Claude Code writes in place of a reply when it gives up.
fn is_api_error(v: &Value) -> bool {
    if v.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    v.get("type").and_then(Value::as_str) == Some("system")
        && (v.get("subtype").and_then(Value::as_str) == Some("api_error")
            || v.get("retryAttempt").is_some())
}

/// A retry Claude Code says is for a rate limit (`error.rateLimits`, or a 429).
fn rate_limited(v: &Value) -> bool {
    let e = v.get("error");
    e.and_then(|e| e.get("rateLimits"))
        .is_some_and(|r| !r.is_null())
        || e.and_then(|e| e.get("status")).and_then(Value::as_u64) == Some(429)
        || v.get("apiErrorStatus").and_then(Value::as_u64) == Some(429)
}

fn parse_ms(s: &str) -> Option<u64> {
    let t = time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok()?;
    u64::try_from(t.unix_timestamp_nanos() / 1_000_000).ok()
}

impl ApiStall {
    /// The row's activity while stalled since `since`.
    pub fn activity(&self, since: u64) -> Activity {
        Activity {
            kind: ActivityKind::Stalled,
            label: if self.rate_limited {
                LABEL_RATE_LIMITED
            } else {
                LABEL
            }
            .to_owned(),
            since: Some(since),
            ..Activity::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unix ms of `2026-12-01T10:MM:SSZ`.
    fn at(min: u64, sec: u64) -> u64 {
        parse_ms("2026-12-01T10:00:00Z").unwrap() + (min * 60 + sec) * 1000
    }

    fn ts(min: u64, sec: u64) -> String {
        format!("2026-12-01T10:{min:02}:{sec:02}.000Z")
    }

    /// A retry entry as Claude Code writes it (fields this reader doesn't use trimmed).
    fn retry(min: u64, sec: u64, attempt: u32) -> String {
        format!(
            r#"{{"parentUuid":"p","isSidechain":false,"type":"system","subtype":"api_error","level":"error","error":{{"message":"Connection error.","formatted":"Connection error.","connection":null,"isNetworkDown":false,"rateLimits":null,"noResponse":null}},"retryInMs":{},"retryAttempt":{attempt},"maxRetries":10,"source":"request_retry","timestamp":"{}","uuid":"r{attempt}"}}"#,
            500 * 2u64.pow(attempt),
            ts(min, sec)
        )
    }

    fn reply(min: u64, sec: u64) -> String {
        format!(
            r#"{{"parentUuid":"p","isSidechain":false,"type":"assistant","message":{{"role":"assistant","model":"claude-x","content":[{{"type":"text","text":"done"}}]}},"timestamp":"{}","uuid":"a"}}"#,
            ts(min, sec)
        )
    }

    fn gave_up(min: u64, sec: u64) -> String {
        format!(
            r#"{{"parentUuid":"p","isSidechain":false,"type":"assistant","message":{{"role":"assistant","model":"<synthetic>","content":[{{"type":"text","text":"API Error: 502"}}]}},"error":"server_error","isApiErrorMessage":true,"apiErrorStatus":502,"timestamp":"{}","uuid":"e"}}"#,
            ts(min, sec)
        )
    }

    fn user(min: u64, sec: u64) -> String {
        format!(
            r#"{{"type":"user","message":{{"role":"user","content":"go"}},"timestamp":"{}"}}"#,
            ts(min, sec)
        )
    }

    fn fed(lines: &[String]) -> ApiStall {
        let mut s = ApiStall::default();
        for l in lines {
            s.feed(l.as_bytes(), 0);
        }
        s
    }

    #[test]
    fn repeated_retries_with_no_output_stall_after_a_minute() {
        let s = fed(&[user(0, 0), reply(0, 5), retry(0, 10, 1), retry(0, 20, 2)]);
        assert_eq!(s.stalled_since(at(0, 30)), None, "too soon");
        assert_eq!(s.stalled_since(at(1, 10)), Some(at(0, 10)));
        assert_eq!(s.stalled_since(at(5, 30)), None, "nothing new for minutes");
    }

    #[test]
    fn one_retry_is_not_a_stall() {
        let s = fed(&[retry(0, 10, 1)]);
        assert_eq!(s.stalled_since(at(2, 0)), None);
    }

    #[test]
    fn output_after_the_retries_clears_it() {
        let mut lines = vec![retry(0, 0, 1), retry(0, 30, 2), retry(1, 0, 3)];
        assert!(fed(&lines).stalled_since(at(1, 10)).is_some());
        lines.push(reply(1, 5));
        assert_eq!(fed(&lines).stalled_since(at(1, 10)), None);
        // A new run of errors starts the clock again.
        lines.push(retry(2, 0, 1));
        lines.push(retry(2, 30, 2));
        let s = fed(&lines);
        assert_eq!(s.stalled_since(at(2, 40)), None);
        assert_eq!(s.stalled_since(at(3, 0)), Some(at(2, 0)));
    }

    #[test]
    fn the_give_up_message_counts_and_lookalikes_do_not() {
        let s = fed(&[retry(0, 0, 1), gave_up(0, 40)]);
        assert_eq!(s.stalled_since(at(1, 0)), Some(at(0, 0)));
        // A user or tool line merely mentioning the words is not an error.
        let s = fed(&[
            r#"{"type":"user","message":{"content":"\"subtype\":\"api_error\" retryAttempt"},"timestamp":"2026-12-01T10:00:00Z"}"#.to_owned(),
            r#"{"type":"user","message":{"content":"isApiErrorMessage"},"timestamp":"2026-12-01T10:00:10Z"}"#.to_owned(),
            "not json \"api_error\"".to_owned(),
        ]);
        assert_eq!(s.stalled_since(at(2, 0)), None);
        // A subagent's entries are its own.
        let side = retry(0, 0, 1).replace("\"isSidechain\":false", "\"isSidechain\":true");
        assert_eq!(fed(&[side.clone(), side]).stalled_since(at(2, 0)), None);
    }

    #[test]
    fn a_new_prompt_after_a_given_up_turn_starts_clean() {
        let s = fed(&[retry(0, 0, 1), retry(0, 30, 2), gave_up(0, 50), user(1, 0)]);
        assert_eq!(s.stalled_since(at(1, 30)), None);
        assert_eq!(s.stalled_since(at(2, 0)), None);
    }

    #[test]
    fn a_rate_limit_says_so() {
        let limited = retry(0, 30, 2).replace("\"rateLimits\":null", "\"rateLimits\":{\"x\":1}");
        let s = fed(&[retry(0, 0, 1), limited]);
        let since = s.stalled_since(at(1, 0)).unwrap();
        let a = s.activity(since);
        assert_eq!(a.label, LABEL_RATE_LIMITED);
        assert_eq!(a.kind, ActivityKind::Stalled);
        let s = fed(&[retry(0, 0, 1), retry(0, 30, 2)]);
        assert_eq!(s.activity(since).label, LABEL);
    }

    #[test]
    fn an_entry_without_a_timestamp_uses_the_read_time() {
        let mut s = ApiStall::default();
        let bare = r#"{"type":"system","subtype":"api_error","retryAttempt":1}"#;
        s.feed(bare.as_bytes(), at(0, 0));
        s.feed(bare.as_bytes(), at(0, 30));
        assert_eq!(s.stalled_since(at(1, 0)), Some(at(0, 0)));
    }
}
