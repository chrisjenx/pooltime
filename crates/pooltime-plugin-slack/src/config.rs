//! The plugin's settings, from `[plugins.slack]` in pooltime's `config.toml` (passed in
//! `initialize.config`). Secrets are not settings: they come from `secrets.get`.

use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde_json::{Map, Value};

/// When new cards and reminders wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuietSetting {
    /// Follow the owner's Slack Do Not Disturb; 22:00-08:00 when it can't be read.
    Slack,
    /// A fixed local window, minutes of day (from, to).
    Fixed(u32, u32),
    Off,
}

/// Who the cards go to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Owner {
    UserId(String),
    Email(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub owner: Owner,
    /// Blocked this long before a card.
    pub grace: Duration,
    /// Re-post an unanswered card once after this long; `None` = never.
    pub remind_after: Option<Duration>,
    pub quiet: QuietSetting,
    /// Skip the card while the owner is in the session (spec D13).
    pub presence: bool,
    /// How often the self-check runs.
    pub self_check: Duration,
    pub linear_workspace: Option<String>,
    pub linear_prefix: Option<String>,
    /// The launch modal's model picker, first = default.
    pub models: Vec<String>,
    /// Slack Web API base (tests point it at a fake server).
    pub slack_api_url: String,
    /// Leave a waiting session to the pooltime app when the fleet pushes `needs_input` to at
    /// least one of the owner's devices: no card then (until escalation).
    pub defer_to_app: bool,
    /// A session the app was told about and that still waits this long after it began gets
    /// its card in Slack once; `None` = never.
    pub escalate_after: Option<Duration>,
}

pub const DEFAULT_API_URL: &str = "https://slack.com/api";

/// `"15s"`, `"3h"`, `"1h30m"`, `"500ms"`, `"0s"`, or a bare number of seconds.
pub fn parse_duration(s: &str) -> Result<Duration> {
    let s = s.trim();
    if s.is_empty() {
        bail!("empty duration");
    }
    if let Ok(n) = s.parse::<u64>() {
        return Ok(Duration::from_secs(n));
    }
    let mut total = Duration::ZERO;
    let mut rest = s;
    while !rest.is_empty() {
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        if digits == 0 {
            bail!("bad duration {s:?} (use e.g. \"15s\", \"3h\")");
        }
        let n: u64 = rest[..digits].parse()?;
        rest = &rest[digits..];
        let unit_len = rest.chars().take_while(char::is_ascii_alphabetic).count();
        let unit = &rest[..unit_len];
        rest = &rest[unit_len..];
        total += match unit {
            "ms" => Duration::from_millis(n),
            "s" => Duration::from_secs(n),
            "m" => Duration::from_secs(n * 60),
            "h" => Duration::from_secs(n * 3600),
            "d" => Duration::from_secs(n * 86_400),
            _ => bail!("bad duration unit in {s:?} (ms, s, m, h, d)"),
        };
    }
    Ok(total)
}

/// `"HH:MM"` → minute of day.
pub fn parse_hhmm(s: &str) -> Option<u32> {
    let (h, m) = s.trim().split_once(':')?;
    let (h, m) = (h.trim().parse::<u32>().ok()?, m.trim().parse::<u32>().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

pub fn parse_quiet(s: &str) -> Result<QuietSetting> {
    match s.trim() {
        "slack" => Ok(QuietSetting::Slack),
        "off" | "" => Ok(QuietSetting::Off),
        w => {
            let (a, b) = w
                .split_once('-')
                .ok_or_else(|| anyhow!("quiet_hours: use \"slack\", \"off\" or \"HH:MM-HH:MM\""))?;
            match (parse_hhmm(a), parse_hhmm(b)) {
                (Some(f), Some(t)) => Ok(QuietSetting::Fixed(f, t)),
                _ => bail!("quiet_hours: bad window {w:?} (use \"22:00-08:00\")"),
            }
        }
    }
}

fn string(cfg: &Map<String, Value>, key: &str) -> Result<Option<String>> {
    match cfg.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.trim().to_string())),
        Some(other) => bail!("{key}: expected a string, got {other}"),
    }
}

fn duration(cfg: &Map<String, Value>, key: &str, default: Duration) -> Result<Duration> {
    match cfg.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::String(s)) => parse_duration(s).map_err(|e| anyhow!("{key}: {e}")),
        Some(Value::Number(n)) => n
            .as_u64()
            .map(Duration::from_secs)
            .ok_or_else(|| anyhow!("{key}: expected seconds")),
        Some(other) => bail!("{key}: expected a duration like \"15s\", got {other}"),
    }
}

/// A duration that `"off"`, `false` or zero turns off.
fn optional_duration(
    cfg: &Map<String, Value>,
    key: &str,
    default: Duration,
) -> Result<Option<Duration>> {
    let d = match cfg.get(key) {
        Some(Value::String(s)) if s.trim() == "off" => return Ok(None),
        Some(Value::Bool(false)) => return Ok(None),
        _ => duration(cfg, key, default)?,
    };
    Ok((!d.is_zero()).then_some(d))
}

impl Settings {
    pub fn from_config(cfg: &Map<String, Value>) -> Result<Settings> {
        let owner = match (string(cfg, "user")?, string(cfg, "user_email")?) {
            (Some(u), _) => Owner::UserId(u),
            (None, Some(e)) => Owner::Email(e),
            (None, None) => bail!(
                "set `user = \"U…\"` (your Slack member id) or `user_email` under [plugins.slack]"
            ),
        };
        let remind = duration(cfg, "remind_after", Duration::from_secs(3 * 3600))?;
        let defer_to_app = match cfg.get("defer_to_app") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(b)) => *b,
            Some(other) => bail!("defer_to_app: expected true or false, got {other}"),
        };
        let quiet = match cfg.get("quiet_hours") {
            None | Some(Value::Null) => QuietSetting::Slack,
            Some(Value::String(s)) => parse_quiet(s)?,
            Some(Value::Bool(false)) => QuietSetting::Off,
            Some(other) => bail!("quiet_hours: expected a string, got {other}"),
        };
        let presence = match cfg.get("presence") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(b)) => *b,
            Some(other) => bail!("presence: expected true or false, got {other}"),
        };
        let models = match cfg.get("models") {
            None | Some(Value::Null) => vec!["opus".into(), "sonnet".into(), "haiku".into()],
            Some(Value::Array(a)) => {
                let m: Vec<String> = a
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
                if m.is_empty() {
                    bail!("models: list at least one model");
                }
                m
            }
            Some(other) => bail!("models: expected a list of strings, got {other}"),
        };
        Ok(Settings {
            owner,
            grace: duration(cfg, "grace", Duration::from_secs(15))?,
            remind_after: (!remind.is_zero()).then_some(remind),
            quiet,
            presence,
            self_check: duration(cfg, "self_check", Duration::from_secs(3600))?
                .max(Duration::from_secs(1)),
            linear_workspace: string(cfg, "linear_workspace")?,
            linear_prefix: string(cfg, "linear_prefix")?,
            models,
            slack_api_url: string(cfg, "slack_api_url")?
                .unwrap_or_else(|| DEFAULT_API_URL.into())
                .trim_end_matches('/')
                .to_string(),
            defer_to_app,
            escalate_after: optional_duration(cfg, "escalate_after", Duration::from_secs(15 * 60))?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cfg(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn defaults() {
        let s = Settings::from_config(&cfg(json!({"user": "U0123456789"}))).unwrap();
        assert_eq!(s.owner, Owner::UserId("U0123456789".into()));
        assert_eq!(s.grace, Duration::from_secs(15));
        assert_eq!(s.remind_after, Some(Duration::from_secs(10_800)));
        assert_eq!(s.quiet, QuietSetting::Slack);
        assert!(s.presence);
        assert_eq!(s.self_check, Duration::from_secs(3600));
        assert_eq!((s.linear_workspace, s.linear_prefix), (None, None));
        assert_eq!(s.models, ["opus", "sonnet", "haiku"]);
        assert_eq!(s.slack_api_url, "https://slack.com/api");
        assert!(s.defer_to_app);
        assert_eq!(s.escalate_after, Some(Duration::from_secs(900)));
    }

    #[test]
    fn deferring_to_the_app_and_escalation() {
        let s = |v: Value| Settings::from_config(&cfg(v)).unwrap();
        let x = s(json!({"user": "U1", "defer_to_app": false, "escalate_after": "5m"}));
        assert!(!x.defer_to_app);
        assert_eq!(x.escalate_after, Some(Duration::from_secs(300)));
        for off in [json!("off"), json!(false), json!("0s"), json!(0)] {
            let x = s(json!({"user": "U1", "escalate_after": off}));
            assert_eq!(x.escalate_after, None, "{off}");
        }
        for bad in [
            json!({"user": "U1", "defer_to_app": "yes"}),
            json!({"user": "U1", "escalate_after": "later"}),
            json!({"user": "U1", "escalate_after": true}),
        ] {
            assert!(Settings::from_config(&cfg(bad.clone())).is_err(), "{bad}");
        }
    }

    #[test]
    fn everything_set() {
        let s = Settings::from_config(&cfg(json!({
            "user_email": "user@example.com", "grace": "1m30s", "remind_after": "0s",
            "quiet_hours": "21:30-07:15", "presence": false, "self_check": "2h",
            "linear_workspace": "acme", "linear_prefix": "ACME", "models": ["sonnet"],
            "slack_api_url": "http://127.0.0.1:9/api/"
        })))
        .unwrap();
        assert_eq!(s.owner, Owner::Email("user@example.com".into()));
        assert_eq!(s.grace, Duration::from_secs(90));
        assert_eq!(s.remind_after, None);
        assert_eq!(s.quiet, QuietSetting::Fixed(21 * 60 + 30, 7 * 60 + 15));
        assert!(!s.presence);
        assert_eq!(s.linear_prefix.as_deref(), Some("ACME"));
        assert_eq!(s.models, ["sonnet"]);
        assert_eq!(s.slack_api_url, "http://127.0.0.1:9/api");
    }

    #[test]
    fn rejects_bad_values() {
        assert!(Settings::from_config(&cfg(json!({}))).is_err());
        for bad in [
            json!({"user": "U1", "grace": "soon"}),
            json!({"user": "U1", "quiet_hours": "25:00-08:00"}),
            json!({"user": "U1", "quiet_hours": "night"}),
            json!({"user": "U1", "presence": "yes"}),
            json!({"user": "U1", "models": []}),
            json!({"user": 5}),
        ] {
            assert!(Settings::from_config(&cfg(bad.clone())).is_err(), "{bad}");
        }
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("15s").unwrap(), Duration::from_secs(15));
        assert_eq!(parse_duration("3h").unwrap(), Duration::from_secs(10_800));
        assert_eq!(parse_duration("500ms").unwrap(), Duration::from_millis(500));
        assert_eq!(parse_duration("20").unwrap(), Duration::from_secs(20));
        assert_eq!(parse_duration("1d").unwrap(), Duration::from_secs(86_400));
        assert!(parse_duration("3y").is_err() && parse_duration("h").is_err());
    }

    #[test]
    fn quiet_values() {
        assert_eq!(parse_quiet("off").unwrap(), QuietSetting::Off);
        assert_eq!(parse_quiet("slack").unwrap(), QuietSetting::Slack);
        assert_eq!(
            parse_quiet("22:00-08:00").unwrap(),
            QuietSetting::Fixed(1320, 480)
        );
    }
}
