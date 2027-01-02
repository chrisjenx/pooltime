//! A busy fleet server: its answers as typed errors (so a 429 and its `Retry-After` can be seen),
//! and which failed calls are worth making again.
//!
//! pooltime doesn't limit how often a signed-in caller asks: such a 429 comes from a reverse proxy
//! in front of the server. Its own say that too many shells, tunnels or terminals are open at once.

use std::time::Duration;

use reqwest::StatusCode;

/// The longest `Retry-After` taken from a server.
const RETRY_AFTER_MAX: Duration = Duration::from_secs(3600);

/// A non-success answer from the fleet server.
#[derive(Debug)]
pub struct Refused {
    pub status: StatusCode,
    /// The server's `Retry-After`, in seconds, when it gave one.
    pub retry_after: Option<Duration>,
    /// What to say about it.
    pub message: String,
    /// The server's word for why, when it gave one.
    pub code: Option<String>,
}

impl Refused {
    /// Whether the fleet server itself said this. A proxy before it gives up on what takes long, and then
    /// nobody knows whether it was done.
    pub fn is_an_answer(&self) -> bool {
        !self.status.is_server_error() || self.message != self.status.to_string()
    }

    /// The answer `resp` gave, with `message` to say about it.
    pub fn of(resp: &reqwest::Response, message: String) -> Refused {
        Refused {
            status: resp.status(),
            retry_after: retry_after(resp.headers()),
            message,
            code: None,
        }
    }
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Refused {}

/// A `Retry-After` given in seconds (the HTTP-date form is not used by the proxies in front of a
/// fleet server, and is ignored).
pub fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|s| Duration::from_secs(s).min(RETRY_AFTER_MAX))
}

/// The server's answer in `e`, when it is one.
pub fn refused(e: &anyhow::Error) -> Option<&Refused> {
    e.chain().find_map(|c| c.downcast_ref::<Refused>())
}

/// `Some` when `e` is a 429 (rate limited), with the server's `Retry-After` when it gave one.
pub fn rate_limited(e: &anyhow::Error) -> Option<Option<Duration>> {
    refused(e)
        .filter(|r| r.status == StatusCode::TOO_MANY_REQUESTS)
        .map(|r| r.retry_after)
}

/// Whether a failed call is worth making again: rate limited, trouble at the server (5xx) or no
/// connection. `Some(wait)` carries the server's `Retry-After` when it gave one. Any other answer
/// (404, 410, 400, ...) is final.
pub fn retryable(e: &anyhow::Error) -> Option<Option<Duration>> {
    if let Some(r) = refused(e) {
        return (r.status == StatusCode::TOO_MANY_REQUESTS || r.status.is_server_error())
            .then_some(r.retry_after);
    }
    super::route::transport(e)
        .any(|e| e.is_connect() || e.is_timeout() || e.is_request())
        .then_some(None)
}

/// Said when the server (its proxy) rate limits the view.
pub const BUSY: &str = "the fleet server is busy (rate limited); try again in a moment";

#[cfg(test)]
pub(crate) fn refusal(status: u16, retry_after: Option<u64>) -> anyhow::Error {
    Refused {
        status: StatusCode::from_u16(status).unwrap(),
        retry_after: retry_after.map(Duration::from_secs),
        message: format!("server answered {status}"),
        code: None,
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A gateway gives up on what takes long: it may be done all the same.
    #[test]
    fn a_gateways_error_is_no_answer() {
        let refused = |status: u16, message: Option<&str>| {
            let status = StatusCode::from_u16(status).unwrap();
            Refused {
                status,
                retry_after: None,
                message: message.map_or(status.to_string(), str::to_owned),
                code: None,
            }
        };
        for status in [502, 504, 524] {
            assert!(!refused(status, None).is_an_answer(), "{status}");
        }
        assert!(refused(502, Some("no room")).is_an_answer());
        assert!(refused(409, None).is_an_answer());
    }

    #[test]
    fn a_429_or_5xx_is_retried_other_answers_are_final() {
        assert_eq!(retryable(&refusal(429, None)), Some(None));
        assert_eq!(
            retryable(&refusal(429, Some(3))),
            Some(Some(Duration::from_secs(3)))
        );
        assert_eq!(retryable(&refusal(503, None)), Some(None));
        for final_ in [400, 401, 404, 409, 410] {
            assert_eq!(retryable(&refusal(final_, None)), None, "{final_}");
        }
        assert_eq!(retryable(&anyhow::anyhow!("decode commands")), None);
        // Seen through added context too.
        let e = refusal(429, Some(1)).context("send the result");
        assert_eq!(rate_limited(&e), Some(Some(Duration::from_secs(1))));
        assert_eq!(rate_limited(&refusal(503, None)), None);
    }

    #[test]
    fn retry_after_takes_seconds_only() {
        let mut h = reqwest::header::HeaderMap::new();
        assert_eq!(retry_after(&h), None);
        h.insert("retry-after", " 2 ".parse().unwrap());
        assert_eq!(retry_after(&h), Some(Duration::from_secs(2)));
        h.insert(
            "retry-after",
            "Wed, 21 Oct 2015 07:28:00 GMT".parse().unwrap(),
        );
        assert_eq!(retry_after(&h), None);
        h.insert("retry-after", "999999".parse().unwrap());
        assert_eq!(retry_after(&h), Some(RETRY_AFTER_MAX));
    }
}
