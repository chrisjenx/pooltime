//! The pool line in the view's header: accounts by state, this week's usage beside the rolling
//! headroom (as `pooltime status` shows them, see [`crate::cli::status::PoolUse`]), 5-hour usage
//! and the runway forecast, from the same `GET /api/v1/status` and `GET /api/v1/analytics/burn` that
//! `pooltime status` and the MCP `pool_health` / `pool_usage` tools read.
//!
//! The pool is the fleet server's (`/fleet/v1/pool/…`, which takes an admin view token and a
//! server running inside a pool), else the daemon on this machine (its management API, with the
//! key in the pooltime home), else none and the line is left out. Whichever answers first is
//! kept: a later failure keeps the last value on screen rather than switching pools.

use std::time::Duration;

use ratatui::style::{Color, Style};
use ratatui::text::Span;
use serde_json::Value;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use crate::analytics::runway::{fmt_span, fmt_when};
use crate::cli::client::Client;
use crate::config::Paths;

/// Whether `view.toml` in `fleet_dir` leaves the pool line on (`pool_status = false` turns it
/// off); on when the file has no say.
pub fn enabled(fleet_dir: &std::path::Path) -> bool {
    #[derive(serde::Deserialize)]
    struct Prefs {
        pool_status: Option<bool>,
    }
    std::fs::read_to_string(super::client::ViewConfig::path(fleet_dir))
        .ok()
        .and_then(|t| toml::from_str::<Prefs>(&t).ok())
        .and_then(|p| p.pool_status)
        .unwrap_or(true)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Source {
    Fleet,
    Local,
}

/// Where the pool line is read from.
pub struct Sources {
    /// The fleet server's pool, reached with the view's token.
    pub fleet: Option<Client>,
    /// The pooltime home of a daemon on this machine.
    pub local: Option<Paths>,
    chosen: Option<Source>,
}

impl Sources {
    pub fn new(fleet: Option<Client>, local: Option<Paths>) -> Sources {
        Sources {
            fleet,
            local,
            chosen: None,
        }
    }

    /// The pool as it is now; `None` when no source answers (or it has no accounts).
    pub async fn read(&mut self) -> Option<Pool> {
        let order: &[Source] = match self.chosen {
            Some(Source::Fleet) => &[Source::Fleet],
            Some(Source::Local) => &[Source::Local],
            None => &[Source::Fleet, Source::Local],
        };
        for src in order {
            let local;
            let client = match src {
                Source::Fleet => self.fleet.as_ref(),
                Source::Local => {
                    local = match &self.local {
                        Some(paths) => crate::cli::client::find(paths).await.ok().flatten(),
                        None => None,
                    };
                    local.as_ref()
                }
            };
            let Some(c) = client else { continue };
            let Ok(status) = c.get("/api/v1/status").await else {
                continue;
            };
            // Optional, as in `pooltime status`: without it the runway is left out.
            let burn = c
                .get_authed_opt("/api/v1/analytics/burn?weeks=1")
                .await
                .ok()
                .flatten();
            self.chosen = Some(*src);
            return summarize(&status, burn.as_ref(), OffsetDateTime::now_utc());
        }
        None
    }
}

/// Read the pool now and every [`REFRESH`], handing each answer to `show`; a failed read
/// shows nothing new, so the last value stays.
pub async fn follow(mut sources: Sources, show: impl Fn(Pool)) {
    loop {
        if let Some(p) = sources.read().await {
            show(p);
        }
        tokio::time::sleep(REFRESH).await;
    }
}

/// How often the pool is asked again.
pub const REFRESH: Duration = Duration::from_secs(30);

/// Weekly usage from which the line warns.
const LOW_CAPACITY: f64 = 0.9;

/// What the pool line shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pool {
    pub accounts: u64,
    /// Accounts per state word (`ok`, `limited`, `login`, …), most severe first; only states
    /// some account is in.
    pub states: Vec<(&'static str, u64)>,
    /// Mean 5-hour usage of the accounts that report a 5-hour window.
    pub five_hour: Option<f64>,
    /// The pool's rolling 7-day usage, 0..1 (the accounts' windows summed over their number):
    /// what warns of low headroom, and the usage shown without a burn report.
    pub week: Option<f64>,
    /// This week's consumption, its pace and the rolling headroom, in subscriptions.
    pub usage: crate::cli::status::PoolUse,
    pub runway: Runway,
    /// An account needs signing in again.
    pub login: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Runway {
    /// Too little history, or no burn report.
    #[default]
    Unknown,
    Lasts,
    /// Runs out in this long at the current rate; `at_risk` per the forecast's warning.
    Short {
        in_secs: i64,
        at_risk: bool,
    },
    /// Out of 7-day quota now, until a reset (`Thu 09:00`) if one is known.
    Out {
        until: Option<String>,
    },
}

impl Pool {
    /// Capacity is low: weekly usage high, no account ready, or the runway short of the reset.
    pub fn low(&self) -> bool {
        self.week.is_some_and(|w| w >= LOW_CAPACITY)
            || (self.accounts > 0 && !self.states.iter().any(|(s, n)| *s == "ok" && *n > 0))
            || matches!(
                self.runway,
                Runway::Out { .. } | Runway::Short { at_risk: true, .. }
            )
    }
}

/// The state word an account's status counts under, with its severity (lower first).
fn state_word(status: &str) -> (&'static str, u8) {
    match status {
        "needs_login" => ("login", 0),
        "billing" => ("billing", 1),
        "access_denied" => ("denied", 2),
        "erroring" => ("erroring", 3),
        "rate_limited" => ("limited", 4),
        // Still serving; `pooltime status` warns of the expiry separately.
        "ready" | "expiring" => ("ok", 6),
        _ => ("other", 7),
    }
}

/// The pool line from a status document (and the burn report when it could be read), at
/// `now`; `None` for a pool without accounts.
pub fn summarize(status: &Value, burn: Option<&Value>, now: OffsetDateTime) -> Option<Pool> {
    let accounts = status["accounts"].as_array()?;
    if accounts.is_empty() {
        return None;
    }
    let mut states: Vec<(&'static str, u8, u64)> = Vec::new();
    let mut five = Vec::new();
    for a in accounts {
        let (word, rank) = state_word(a["status"].as_str().unwrap_or_default());
        match states.iter_mut().find(|(w, _, _)| *w == word) {
            Some((_, _, n)) => *n += 1,
            None => states.push((word, rank, 1)),
        }
        if let Some(u) = a["windows"].as_array().and_then(|ws| {
            ws.iter()
                .find(|w| w["key"] == "5h")
                .and_then(|w| w["utilization"].as_f64())
        }) {
            five.push(u);
        }
    }
    states.sort_by_key(|(_, rank, _)| *rank);
    let offset = crate::analytics::local_offset(now);
    Some(Pool {
        accounts: accounts.len() as u64,
        login: states.iter().any(|(w, _, _)| *w == "login"),
        states: states.into_iter().map(|(w, _, n)| (w, n)).collect(),
        five_hour: (!five.is_empty()).then(|| five.iter().sum::<f64>() / five.len() as f64),
        week: crate::cli::status::pool_seven_day_used(status),
        usage: crate::cli::status::pool_use(status, burn),
        runway: burn.map_or(Runway::Unknown, |b| runway_of(&b["runway"], now, offset)),
    })
}

fn runway_of(r: &Value, now: OffsetDateTime, offset: time::UtcOffset) -> Runway {
    let t = |k: &str| {
        r[k].as_str()
            .and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok())
    };
    match r["state"].as_str() {
        Some("lasts") => Runway::Lasts,
        Some("short") => match t("exhausts_at") {
            Some(ex) => Runway::Short {
                in_secs: (ex - now).whole_seconds().max(0),
                at_risk: r["at_risk"].as_bool() == Some(true),
            },
            None => Runway::Unknown,
        },
        Some("out") => Runway::Out {
            until: t("next_reset").map(|n| fmt_when(n, now, offset)),
        },
        _ => Runway::Unknown,
    }
}

fn pct(f: f64) -> String {
    format!("{:.0}%", (f * 100.0).clamp(0.0, 100.0))
}

/// One part of the line: its full and short texts (the short one used when the full one does
/// not fit; none to drop the part), and its colour.
struct Part {
    full: String,
    short: Option<String>,
    color: Color,
}

/// The pool line as spans at most `room` characters wide, never wrapped: the least important
/// parts shorten, then go, first (5-hour usage, then weekly, then the runway; the accounts
/// last). Weekly usage is this week's consumption (it never drops within a week) beside the
/// rolling headroom (which jumps up when an account's window resets): `week 3.7 subs used (on
/// pace 3.7) · 5.0 left now`, short `wk 3.7 used · 5.0 left`; without a burn report the rolling
/// share, `7d 16% used · 5.0 left now`. Grey, with the accounts in rose when one needs signing
/// in and a part in amber when capacity is low.
pub fn spans(p: &Pool, room: usize, grey: Color, amber: Color, rose: Color) -> Vec<Span<'static>> {
    let words: Vec<String> = p.states.iter().map(|(w, n)| format!("{n} {w}")).collect();
    let ok = p
        .states
        .iter()
        .find(|(w, _)| *w == "ok")
        .map_or(0, |(_, n)| *n);
    let accounts_color = if p.login {
        rose
    } else if ok == 0 {
        amber
    } else {
        grey
    };
    let mut parts = vec![Part {
        full: format!(
            "{} sub{}: {}",
            p.accounts,
            if p.accounts == 1 { "" } else { "s" },
            words.join(" · ")
        ),
        short: Some(format!("{ok}/{} ok", p.accounts)),
        color: accounts_color,
    }];
    let runway = match &p.runway {
        Runway::Unknown => None,
        Runway::Lasts => Some(("runway ok".to_owned(), None, grey)),
        Runway::Short { in_secs, at_risk } => Some((
            format!("empty in {}", fmt_span(*in_secs)),
            Some(format!("empty {}", fmt_span(*in_secs))),
            if *at_risk { amber } else { grey },
        )),
        Runway::Out { until } => Some((
            match until {
                Some(u) => format!("out until {u}"),
                None => "out of quota".to_owned(),
            },
            Some("out".to_owned()),
            amber,
        )),
    };
    if let Some((full, short, color)) = runway {
        parts.push(Part { full, short, color });
    }
    let color = if p.week.is_some_and(|w| w >= LOW_CAPACITY) {
        amber
    } else {
        grey
    };
    let u = &p.usage;
    let left = u.left_now.map(|l| format!("{l:.1} left"));
    let join = |a: String, b: Option<String>| match b {
        Some(b) => format!("{a} · {b}"),
        None => a,
    };
    let usage = match (crate::cli::status::week_text(u), u.week_used, p.week) {
        (Some(full), Some(used), _) => Some((
            join(full, crate::cli::status::left_text(u)),
            join(format!("wk {used:.1} used"), left),
        )),
        (_, _, Some(w)) => Some((
            join(
                format!("7d {} used", pct(w)),
                crate::cli::status::left_text(u),
            ),
            format!("7d {}", pct(w)),
        )),
        _ => None,
    };
    if let Some((full, short)) = usage {
        parts.push(Part {
            full,
            short: Some(short),
            color,
        });
    }
    if let Some(f) = p.five_hour {
        let color = if f >= LOW_CAPACITY { amber } else { grey };
        parts.push(Part {
            full: format!("5h {}", pct(f)),
            short: None,
            color,
        });
    }
    let lead = if p.low() { amber } else { grey };
    fit(parts, room, lead)
}

const SEP: &str = " · ";
const LEAD: &str = "pool ";

/// The parts that fit `room`: from the last (least important) to the first, each shortens (or
/// goes, when it has no short form) until the rest fits; then they go from the last.
fn fit(mut parts: Vec<Part>, room: usize, lead: Color) -> Vec<Span<'static>> {
    let width = |parts: &[Part]| {
        LEAD.chars().count()
            + parts.iter().map(|p| p.full.chars().count()).sum::<usize>()
            + SEP.chars().count() * parts.len().saturating_sub(1)
    };
    for i in (0..parts.len()).rev() {
        if width(&parts) <= room {
            break;
        }
        match parts[i].short.take() {
            Some(short) => parts[i].full = short,
            None => {
                parts.remove(i);
            }
        }
    }
    while !parts.is_empty() && width(&parts) > room {
        parts.pop();
    }
    let mut out = Vec::new();
    if parts.is_empty() {
        return out;
    }
    out.push(Span::styled(LEAD, Style::new().fg(lead)));
    for (i, p) in parts.into_iter().enumerate() {
        if i > 0 {
            out.push(Span::styled(SEP, Style::new().fg(lead)));
        }
        out.push(Span::styled(p.full, Style::new().fg(p.color)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const G: Color = Color::Gray;
    const A: Color = Color::Yellow;
    const R: Color = Color::Red;

    fn now() -> OffsetDateTime {
        OffsetDateTime::parse("2026-11-10T12:00:00Z", &Rfc3339).unwrap()
    }

    fn account(status: &str, five: Option<f64>) -> Value {
        let mut windows = vec![json!({"key": "7d", "utilization": 0.3})];
        if let Some(u) = five {
            windows.push(json!({"key": "5h", "utilization": u}));
        }
        json!({"id": "acct", "status": status, "windows": windows})
    }

    /// A status document like `GET /api/v1/status`'s: three accounts, one rate-limited.
    fn status() -> Value {
        json!({
            "pool": {"accounts": 3, "available": 2, "seven_day_used_total": 1.83},
            "accounts": [
                account("ready", Some(0.4)),
                account("rate_limited", None),
                account("expiring", Some(0.2)),
            ],
        })
    }

    fn burn(runway: Value) -> Value {
        json!({"forecast": {"accounts": 3, "subs_used_so_far": 2.44, "projected": 3.12},
            "runway": runway})
    }

    fn text(spans: &[Span]) -> String {
        spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn a_status_document_sums_up_by_state_usage_and_runway() {
        let short = burn(json!({
            "state": "short", "exhausts_at": "2026-11-11T02:00:00Z",
            "next_reset": "2026-11-12T09:00:00Z", "at_risk": true,
        }));
        let p = summarize(&status(), Some(&short), now()).unwrap();
        assert_eq!(p.accounts, 3);
        assert_eq!(p.states, [("limited", 1), ("ok", 2)]);
        assert!((p.five_hour.unwrap() - 0.3).abs() < 1e-9);
        assert!((p.week.unwrap() - 0.61).abs() < 1e-9);
        assert_eq!(
            p.runway,
            Runway::Short {
                in_secs: 14 * 3600,
                at_risk: true
            }
        );
        assert!(p.low() && !p.login);
        let s = spans(&p, 200, G, A, R);
        assert_eq!(
            text(&s),
            "pool 3 subs: 1 limited · 2 ok · empty in ~14h · week 2.4 subs used (on pace 3.1) \
             · 1.2 left now · 5h 30%"
        );
        // The runway at risk is amber, the rest grey.
        let empty = s.iter().find(|s| s.content.starts_with("empty")).unwrap();
        assert_eq!(empty.style.fg, Some(A));

        let lasts = burn(json!({"state": "lasts"}));
        let p = summarize(&status(), Some(&lasts), now()).unwrap();
        assert_eq!(p.runway, Runway::Lasts);
        assert!(!p.low());
        // No burn report (no management key, an older daemon): no runway.
        assert_eq!(
            summarize(&status(), None, now()).unwrap().runway,
            Runway::Unknown
        );
        // Without it, the rolling share beside the headroom (3 - 1.83 left).
        let p = summarize(&status(), None, now()).unwrap();
        assert_eq!(
            text(&spans(&p, 200, G, A, R)),
            "pool 3 subs: 1 limited · 2 ok · 7d 61% used · 1.2 left now · 5h 30%"
        );
        assert_eq!(text(&spans(&p, 30, G, A, R)), "pool 2/3 ok · 7d 61%");
        assert!(summarize(&json!({"accounts": []}), None, now()).is_none());
        assert!(summarize(&json!({}), None, now()).is_none());
    }

    #[test]
    fn a_sign_in_or_no_capacity_warns() {
        let s = json!({
            "pool": {"accounts": 2, "available": 0, "seven_day_used_total": 1.9},
            "accounts": [account("needs_login", None), account("rate_limited", None)],
        });
        let out = burn(json!({"state": "out", "next_reset": "2026-11-12T09:00:00Z"}));
        let p = summarize(&s, Some(&out), now()).unwrap();
        assert!(p.login && p.low());
        assert_eq!(p.states, [("login", 1), ("limited", 1)]);
        let spans = spans(&p, 200, G, A, R);
        assert!(text(&spans).starts_with("pool 2 subs: 1 login · 1 limited · out until"));
        assert_eq!(
            spans[0].style.fg,
            Some(A),
            "low capacity: the lead is amber"
        );
        assert_eq!(
            spans[1].style.fg,
            Some(R),
            "a sign-in needed: the accounts are rose"
        );
    }

    #[test]
    fn a_narrow_line_shortens_then_drops_the_least_important_parts() {
        let short = burn(json!({"state": "short", "exhausts_at": "2026-11-11T02:00:00Z"}));
        let p = summarize(&status(), Some(&short), now()).unwrap();
        let at = |room| text(&spans(&p, room, G, A, R));
        let full = at(200);
        assert_eq!(at(full.chars().count()), full);
        let widths: Vec<String> = [100, 80, 60, 50, 42, 30, 20, 12, 8]
            .into_iter()
            .map(|w| {
                let t = at(w);
                assert!(t.chars().count() <= w, "{w}: {t}");
                t
            })
            .collect();
        assert_eq!(
            widths,
            [
                "pool 3 subs: 1 limited · 2 ok · empty in ~14h · week 2.4 subs used (on pace 3.1) \
                 · 1.2 left now",
                "pool 3 subs: 1 limited · 2 ok · empty in ~14h · wk 2.4 used · 1.2 left",
                "pool 2/3 ok · empty ~14h · wk 2.4 used · 1.2 left",
                "pool 2/3 ok · empty ~14h · wk 2.4 used · 1.2 left",
                "pool 2/3 ok · empty ~14h",
                "pool 2/3 ok · empty ~14h",
                "pool 2/3 ok",
                "pool 2/3 ok",
                "",
            ]
        );
    }

    #[test]
    fn view_toml_can_turn_the_line_off() {
        let dir = tempfile::tempdir().unwrap();
        assert!(enabled(dir.path()));
        let file = super::super::client::ViewConfig::path(dir.path());
        std::fs::write(&file, "server = \"https://fleet.example\"\n").unwrap();
        assert!(enabled(dir.path()));
        std::fs::write(&file, "server = \"x\"\npool_status = false\n").unwrap();
        assert!(!enabled(dir.path()));
    }

    #[tokio::test]
    async fn the_fleet_pool_is_read_and_kept_through_failures() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        let up = Arc::new(AtomicBool::new(true));
        let doc = status();
        let route = {
            let up = up.clone();
            move || {
                let (up, doc) = (up.clone(), doc.clone());
                async move {
                    if up.load(Ordering::SeqCst) {
                        Ok(axum::Json(doc))
                    } else {
                        Err(axum::http::StatusCode::BAD_GATEWAY)
                    }
                }
            }
        };
        let app = axum::Router::new()
            .route("/fleet/v1/pool/api/v1/status", axum::routing::get(route))
            .route(
                "/fleet/v1/pool/api/v1/analytics/burn",
                axum::routing::get(|| async { axum::Json(burn(json!({"state": "lasts"}))) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let fleet = Client::via_fleet(
            &format!("http://{addr}"),
            reqwest::Client::new(),
            "view-token".into(),
        );
        // No local daemon to fall back to in this test.
        let mut s = Sources::new(Some(fleet), None);
        let p = s.read().await.unwrap();
        assert_eq!((p.accounts, p.runway.clone()), (3, Runway::Lasts));
        assert_eq!(s.chosen, Some(Source::Fleet));
        // The pool stops answering: nothing new (the view keeps the last line), same source.
        up.store(false, Ordering::SeqCst);
        assert!(s.read().await.is_none());
        assert_eq!(s.chosen, Some(Source::Fleet));
        assert!(Sources::new(None, None).read().await.is_none());
    }
}
