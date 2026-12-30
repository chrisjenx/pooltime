//! Config file, `POOLTIME_*` env overlay and on-disk paths.
//!
//! Precedence: built-in defaults < `config.toml` < `POOLTIME_*` env. Generic
//! `PORT`/`HOST` are deliberately ignored. After merging, durations are clamped
//! to their floors (see [`Config::normalize`]). Durations are humantime strings
//! in TOML (`"15m"`, `"2500ms"`).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, Context};
use serde::{Deserialize, Serialize};

use crate::fleet::proto::{CleanupTimes, StartOn};

const SECS: fn(u64) -> Duration = Duration::from_secs;

/// Locations under the pooltime data directory (`~/.pooltime`, mode 0700).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub home: PathBuf,
    /// `config.toml`
    pub config: PathBuf,
    pub accounts: PathBuf,
    /// `pooltime.db`
    pub db: PathBuf,
    pub logs: PathBuf,
    /// pid file, `mgmt.key`
    pub run: PathBuf,
}

thread_local! {
    static THREAD_HOME: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Tests only: make [`home_dir`] answer `home` on this thread (`None`: `$HOME` again), so an
/// in-process agent of an end-to-end test (`tests/it/move_e2e`), whose runtime threads all set
/// it, derives every path of its own from a temporary home instead of the real one. Child
/// processes still get the real `$HOME`.
#[doc(hidden)]
pub fn set_thread_home(home: Option<PathBuf>) {
    THREAD_HOME.with(|h| *h.borrow_mut() = home);
}

/// `$HOME`, unless unset or empty (or this thread's [`set_thread_home`]).
pub fn home_dir() -> Option<PathBuf> {
    if let Some(h) = THREAD_HOME.with(|h| h.borrow().clone()) {
        return Some(h);
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

impl Paths {
    /// `POOLTIME_HOME` if set (and non-empty), else `$HOME/.pooltime`.
    pub fn resolve() -> Paths {
        Self::resolve_with(|k| std::env::var(k).ok())
    }

    pub(crate) fn resolve_with(get: impl Fn(&str) -> Option<String>) -> Paths {
        let non_empty = |k: &str| get(k).filter(|v| !v.is_empty());
        let home = match non_empty("POOLTIME_HOME") {
            Some(h) => PathBuf::from(h),
            None => {
                PathBuf::from(non_empty("HOME").unwrap_or_else(|| ".".into())).join(".pooltime")
            }
        };
        Self::under(&home)
    }

    pub fn under(home: &Path) -> Paths {
        Paths {
            home: home.to_path_buf(),
            config: home.join("config.toml"),
            accounts: home.join("accounts"),
            db: home.join("pooltime.db"),
            logs: home.join("logs"),
            run: home.join("run"),
        }
    }

    /// Fleet state directory. Never created by `ensure`; only fleet commands make it.
    pub fn fleet_dir(&self) -> PathBuf {
        self.home.join("fleet")
    }

    /// Create the directory tree with mode 0700 (also tightens existing dirs).
    pub fn ensure(&self) -> io::Result<()> {
        for d in [&self.home, &self.accounts, &self.logs, &self.run] {
            crate::fsutil::create_private_dir(d)?;
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub host: IpAddr,
    pub port: u16,
    /// Optional shared secret clients must present to the proxy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_key: Option<String>,
    pub timeouts: Timeouts,
    pub routing: RoutingCfg,
    pub retention: RetentionCfg,
    pub profiles: Vec<ProfileRef>,
    pub anthropic: AnthropicCfg,
    pub openai: OpenAiCfg,
    pub alerts: AlertsCfg,
    pub fleet: FleetCfg,
    /// `[plugins]`: written only when something is configured.
    #[serde(skip_serializing_if = "crate::plugins::config::PluginsCfg::is_empty")]
    pub plugins: crate::plugins::config::PluginsCfg,
}

/// Hand-written so `proxy_key` (a secret) never reaches logs.
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("proxy_key", &self.proxy_key.as_ref().map(|_| "<redacted>"))
            .field("timeouts", &self.timeouts)
            .field("routing", &self.routing)
            .field("retention", &self.retention)
            .field("profiles", &self.profiles)
            .field("anthropic", &self.anthropic)
            .field("openai", &self.openai)
            .field("alerts", &self.alerts)
            .field("fleet", &self.fleet)
            .field("plugins", &self.plugins)
            .finish()
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: 3460,
            proxy_key: None,
            timeouts: Timeouts::default(),
            routing: RoutingCfg::default(),
            retention: RetentionCfg::default(),
            profiles: Vec::new(),
            anthropic: AnthropicCfg::default(),
            openai: OpenAiCfg::default(),
            alerts: AlertsCfg::default(),
            fleet: FleetCfg::default(),
            plugins: Default::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Timeouts {
    /// Whole-request deadline.
    #[serde(with = "humantime_serde")]
    pub request_timeout: Duration,
    /// Max silence on an Anthropic stream (floor 30 s, <= request_timeout).
    #[serde(with = "humantime_serde")]
    pub anthropic_idle: Duration,
    /// Max silence on a Codex stream (floor 30 s).
    #[serde(with = "humantime_serde")]
    pub codex_idle: Duration,
    /// Refresh an access token this long before it expires.
    #[serde(with = "humantime_serde")]
    pub token_refresh_skew: Duration,
    #[serde(with = "humantime_serde")]
    pub token_refresh_timeout: Duration,
    /// How long a request waits on an in-flight refresh/probe of the same account.
    #[serde(with = "humantime_serde")]
    pub inflight_wait: Duration,
    /// SSE keepalive cadence before the first upstream byte (floor 100 ms).
    #[serde(with = "humantime_serde")]
    pub stream_keepalive: Duration,
    /// Rolling usage window (Anthropic five-hour window).
    #[serde(with = "humantime_serde")]
    pub usage_window: Duration,
    #[serde(with = "humantime_serde")]
    pub rate_limit_cooldown: Duration,
    #[serde(with = "humantime_serde")]
    pub access_denied_cooldown: Duration,
    /// Max retries on upstream overload (529).
    pub overload_retry_max: u32,
    #[serde(with = "humantime_serde")]
    pub overload_retry_base: Duration,
    #[serde(with = "humantime_serde")]
    pub overload_retry_cap: Duration,
    /// Session stickiness expiry (floor 60 s).
    #[serde(with = "humantime_serde")]
    pub session_idle: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Timeouts {
            request_timeout: SECS(900),
            anthropic_idle: SECS(600),
            codex_idle: SECS(300),
            token_refresh_skew: SECS(300),
            token_refresh_timeout: SECS(30),
            inflight_wait: SECS(90),
            stream_keepalive: SECS(1),
            usage_window: SECS(5 * 3600),
            rate_limit_cooldown: SECS(3600),
            access_denied_cooldown: SECS(3600),
            overload_retry_max: 4,
            overload_retry_base: Duration::from_millis(500),
            overload_retry_cap: SECS(8),
            session_idle: SECS(30 * 60),
        }
    }
}

/// Account selection tuning. Defaults mirror bro's `DEFAULT_TUNING_EXP`
/// (`fiveHourExp` 1, `headroomTaperStart` 0.20) and `routingMinHeadroom` 0.1.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoutingCfg {
    /// Minimum gate headroom (0-1 fraction) for an account to stay viable.
    pub min_headroom: f64,
    /// Exponent on the five-hour headroom factor, in [0, 5].
    pub five_hour_exp: f64,
    /// Five-hour headroom below which placement shares taper, in (0, 1].
    pub headroom_taper_start: f64,
    /// 0 = unlimited.
    pub anthropic_max_inflight: u32,
    pub codex_max_inflight: u32,
    /// Where Claude Code's auto-mode safety classifier is served (bro `CLASSIFIER_ROUTE`):
    /// `anthropic` (default) starts it on Claude accounts even when its family is mapped;
    /// `default` routes it like any other request.
    pub classifier_route: ClassifierRoute,
}

/// See [`RoutingCfg::classifier_route`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClassifierRoute {
    #[default]
    Anthropic,
    Default,
}

impl Default for RoutingCfg {
    fn default() -> Self {
        RoutingCfg {
            min_headroom: 0.1,
            five_hour_exp: 1.0,
            headroom_taper_start: 0.20,
            anthropic_max_inflight: 0,
            codex_max_inflight: 4,
            classifier_route: ClassifierRoute::Anthropic,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetentionCfg {
    pub logs_days: u32,
    pub logs_max_mb: u32,
    /// Request journal: rows older than this are pruned (hourly)...
    pub journal_days: u32,
    /// ...and the oldest rows go first while the database holds more live data than this...
    pub journal_max_mb: u32,
    /// ...or the journal holds more requests than this (~100k requests is a few weeks of heavy
    /// use, tens of MB). 0 means no row ceiling.
    pub journal_max_requests: u32,
    /// Usage history: hourly rows kept this long, then rolled up to daily...
    pub history_hourly_days: u32,
    /// ...kept this long, then rolled up to weekly...
    pub history_daily_days: u32,
    /// ...kept this long.
    pub history_weekly_days: u32,
}

impl Default for RetentionCfg {
    fn default() -> Self {
        RetentionCfg {
            logs_days: 7,
            logs_max_mb: 50,
            journal_days: 30,
            journal_max_mb: 200,
            journal_max_requests: 100_000,
            history_hourly_days: 30,
            history_daily_days: 365,
            history_weekly_days: 730,
        }
    }
}

/// A Claude Code profile pooltime may point at the proxy. `settings_dir` is the
/// profile directory (`~/.claude`, `~/.claude-personal`, ...).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileRef {
    pub id: String,
    pub settings_dir: PathBuf,
}

/// Anthropic upstream. URLs, UA and client id are config because they drift
/// across Claude Code versions (docs/spikes.md, S1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnthropicCfg {
    pub api_base: String,
    pub token_url: String,
    pub authorize_url: String,
    pub manual_redirect_url: String,
    pub profile_url: String,
    pub client_id: String,
    /// Authorize scope for the claude.ai login (space separated).
    pub scope: String,
    /// UA for profile/usage calls (Claude Code version string).
    pub user_agent: String,
    pub usage_refresh: bool,
    #[serde(with = "humantime_serde")]
    pub usage_ttl: Duration,
    /// Floor 250 ms.
    #[serde(with = "humantime_serde")]
    pub usage_fetch_timeout: Duration,
    /// gzip request bodies of 1 KiB and up (see [`crate::compress`]).
    pub compress_requests: bool,
}

impl Default for AnthropicCfg {
    fn default() -> Self {
        AnthropicCfg {
            api_base: "https://api.anthropic.com".into(),
            token_url: "https://platform.claude.com/v1/oauth/token".into(),
            authorize_url: "https://claude.com/cai/oauth/authorize".into(),
            manual_redirect_url: "https://platform.claude.com/oauth/code/callback".into(),
            profile_url: "https://api.anthropic.com/api/oauth/profile".into(),
            client_id: "9d1c250a-e61b-44d9-88ed-5944d1962f5e".into(),
            scope: "org:create_api_key user:profile user:inference user:sessions:claude_code \
                    user:mcp_servers user:file_upload user:plugins"
                .into(),
            user_agent: "claude-code/2.1.319".into(),
            usage_refresh: true,
            usage_ttl: SECS(120),
            usage_fetch_timeout: Duration::from_millis(2500),
            compress_requests: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenAiCfg {
    pub api_base: String,
    pub usage_url: String,
    pub token_url: String,
    /// Browser sign-in (Codex CLI `build_authorize_url`).
    pub authorize_url: String,
    pub client_id: String,
    /// Scope of the JSON refresh grant (INV §4).
    pub scope: String,
    /// Scope requested at sign-in (Codex CLI, incl. the connector scopes).
    pub login_scope: String,
    /// `originator` sent on the authorize URL (and later on Codex requests).
    pub originator: String,
    /// Localhost ports tried in order for the sign-in redirect listener. The redirect URI
    /// `http://localhost:<port>/auth/callback` is registered for the Codex client id on these
    /// ports only, so change them only for tests (`0` = any free port).
    pub callback_ports: Vec<u16>,
    pub user_agent: String,
    /// zstd request bodies of 1 KiB and up, like the Codex CLI (see [`crate::compress`]).
    pub compress_requests: bool,
}

impl Default for OpenAiCfg {
    fn default() -> Self {
        OpenAiCfg {
            api_base: "https://chatgpt.com/backend-api/codex".into(),
            usage_url: "https://chatgpt.com/backend-api/wham/usage".into(),
            token_url: "https://auth.openai.com/oauth/token".into(),
            authorize_url: "https://auth.openai.com/oauth/authorize".into(),
            client_id: "app_EMoamEEZ73f0CkXaXp7hrann".into(),
            scope: "openid profile email".into(),
            login_scope: "openid profile email offline_access api.connectors.read \
                          api.connectors.invoke"
                .into(),
            originator: "codex_cli_rs".into(),
            callback_ports: vec![1455, 1457],
            user_agent: "codex-cli".into(),
            compress_requests: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertsCfg {
    /// Warn this many days before a credential/subscription expires.
    pub warn_days: Vec<u32>,
    /// Desktop notifications for alert events (the daemon only). Off: events are still recorded
    /// and logged, nothing is shown.
    pub notify: bool,
    /// Warn when the runway forecast has the pool out of 7-day quota at least this many hours
    /// before capacity comes back (`0`: never).
    pub runway_warn_hours: u32,
}

impl Default for AlertsCfg {
    fn default() -> Self {
        AlertsCfg {
            warn_days: vec![3, 1],
            notify: true,
            runway_warn_hours: crate::analytics::runway::DEFAULT_WARN_HOURS,
        }
    }
}

/// `[fleet] pool_mcp`: which of the pool's MCP tools machines reach through the fleet server
/// (`/fleet/v1/pool-mcp`). `"read"` (the default): the read-only ones; `"full"`: those and
/// `set_weight`; `false`: none. `start_relogin` never: its sign-in callback is the pool host's
/// loopback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PoolMcp {
    Off,
    #[default]
    Read,
    Full,
}

impl PoolMcp {
    pub fn is_default(&self) -> bool {
        *self == PoolMcp::Read
    }
}

impl Serialize for PoolMcp {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            PoolMcp::Off => s.serialize_bool(false),
            PoolMcp::Read => s.serialize_str("read"),
            PoolMcp::Full => s.serialize_str("full"),
        }
    }
}

impl<'de> Deserialize<'de> for PoolMcp {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Bool(bool),
            Str(String),
        }
        match Raw::deserialize(d)? {
            Raw::Bool(true) => Ok(PoolMcp::Read),
            Raw::Bool(false) => Ok(PoolMcp::Off),
            Raw::Str(s) => match s.as_str() {
                "read" => Ok(PoolMcp::Read),
                "full" => Ok(PoolMcp::Full),
                "off" => Ok(PoolMcp::Off),
                other => Err(serde::de::Error::custom(format!(
                    "pool_mcp = {other:?}: \"read\", \"full\" or false"
                ))),
            },
        }
    }
}

/// The fleet server inside the daemon (`docs/fleet.md`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetCfg {
    pub enabled: bool,
    pub bind: IpAddr,
    pub port: u16,
    /// Host names or addresses agents reach the server by (put in its certificate).
    pub advertise: Vec<String>,
    /// This pool's inference URL as machines reach it. Set: a joining machine gets its own proxy
    /// key and its Claude Code is pointed here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inference_url: Option<String>,
    /// Proxy this pool's own MCP (`pool_health`, `pool_usage`, …) to machines, so their
    /// sessions have it too (`/fleet/v1/pool-mcp`, machine tokens only): see [`PoolMcp`].
    #[serde(skip_serializing_if = "PoolMcp::is_default")]
    pub pool_mcp: PoolMcp,
    /// `[fleet.push]`: remote push notifications to the phone app (`docs/fleet.md`).
    #[serde(skip_serializing_if = "PushCfg::is_default")]
    pub push: PushCfg,
    /// `[fleet.assistant]`: the old Assistant, which was removed. Read and written back, but of
    /// it only `retention` still counts, for what it stored.
    #[serde(skip_serializing_if = "AssistantCfg::is_default")]
    pub assistant: AssistantCfg,
    /// `[fleet.weights]`: what a session of each project costs a machine, by repo name or
    /// GitHub project: `heavy` (3), `medium` (2), `light` (1) or a number. A project without one
    /// is medium.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub weights: BTreeMap<String, ProjectWeight>,
    /// Where a new session that names no machine goes: `remote` (the default), `local` or `any`.
    #[serde(skip_serializing_if = "StartOn::is_default")]
    pub start_on: StartOn,
    /// Profile ids no machine may hand MCP sign-ins of to the broker (other accounts'
    /// profiles), besides `claude-work`, which is always refused.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mcp_adopt_refuse: Vec<String>,
    /// `[fleet.machines."NAME"]`: what the server sets for one machine.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub machines: BTreeMap<String, MachineCfg>,
}

/// `[fleet.machines."NAME"]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MachineCfg {
    /// `[fleet.machines."NAME".cleanup]`: its cleanup times.
    #[serde(skip_serializing_if = "CleanupTimes::is_empty")]
    pub cleanup: CleanupTimes,
}

/// A project's weight in `[fleet.weights]`: `heavy`, `medium`, `light`, or a number of weight
/// units (above 0, at most 10). Written back as its class name when it is 3, 2 or 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectWeight(pub f64);

impl ProjectWeight {
    pub const MAX: f64 = 10.0;

    /// `heavy`, `medium`, `light` or a number.
    pub fn parse(s: &str) -> Result<ProjectWeight, String> {
        let v = match s.trim() {
            "heavy" => 3.0,
            "medium" => 2.0,
            "light" => 1.0,
            other => other
                .parse::<f64>()
                .map_err(|_| format!("{other:?} is not heavy, medium, light or a number"))?,
        };
        Self::checked(v)
    }

    pub fn checked(v: f64) -> Result<ProjectWeight, String> {
        if v.is_finite() && v > 0.0 && v <= Self::MAX {
            Ok(ProjectWeight(v))
        } else {
            Err(format!(
                "a weight must be above 0 and at most {}, got {v}",
                Self::MAX
            ))
        }
    }

    /// `heavy`/`medium`/`light` for 3/2/1, else the number.
    pub fn label(self) -> String {
        if self.0 == 3.0 {
            "heavy".into()
        } else if self.0 == 2.0 {
            "medium".into()
        } else if self.0 == 1.0 {
            "light".into()
        } else {
            format!("{}", self.0)
        }
    }
}

impl Serialize for ProjectWeight {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        if [1.0, 2.0, 3.0].contains(&self.0) {
            ser.serialize_str(&self.label())
        } else {
            ser.serialize_f64(self.0)
        }
    }
}

impl<'de> Deserialize<'de> for ProjectWeight {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Num(f64),
            Text(String),
        }
        match Raw::deserialize(de)? {
            Raw::Num(v) => ProjectWeight::checked(v),
            Raw::Text(s) => ProjectWeight::parse(&s),
        }
        .map_err(serde::de::Error::custom)
    }
}

/// The weights placement uses, from `[fleet.weights]`.
pub fn weight_map(w: &BTreeMap<String, ProjectWeight>) -> BTreeMap<String, f64> {
    w.iter().map(|(k, v)| (k.clone(), v.0)).collect()
}

impl Default for FleetCfg {
    fn default() -> Self {
        FleetCfg {
            enabled: false,
            bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: 3470,
            advertise: Vec::new(),
            inference_url: None,
            pool_mcp: PoolMcp::Read,
            push: PushCfg::default(),
            assistant: AssistantCfg::default(),
            weights: BTreeMap::new(),
            start_on: StartOn::default(),
            mcp_adopt_refuse: Vec::new(),
            machines: BTreeMap::new(),
        }
    }
}

/// How much the assistant may do in a project or session. Ordered: each level allows what the
/// ones below it do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// Fleet state only: no transcript text read or stored, no judging, no sends.
    Off,
    /// Notices stalls and lists them; no model runs.
    Watch,
    /// Judges stalls and shows what it would have said; sends nothing.
    Shadow,
    /// Sends only low-risk steps; the rest is held.
    Safe,
    /// Sends everything the acting rules allow.
    Autopilot,
}

impl Level {
    /// Reads the session (a peek): `watch` and above.
    pub fn peeks(self) -> bool {
        self >= Level::Watch
    }

    /// Runs the judge: `shadow` and above.
    pub fn judges(self) -> bool {
        self >= Level::Shadow
    }

    /// May send a reply: `safe` and above.
    pub fn sends(self) -> bool {
        self >= Level::Safe
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Level::Off => "off",
            Level::Watch => "watch",
            Level::Shadow => "shadow",
            Level::Safe => "safe",
            Level::Autopilot => "autopilot",
        }
    }
}

/// How sure the assistant must be before it acts, whatever the level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Care {
    Strict,
    Normal,
    Relaxed,
}

impl Care {
    pub fn as_str(self) -> &'static str {
        match self {
            Care::Strict => "strict",
            Care::Normal => "normal",
            Care::Relaxed => "relaxed",
        }
    }
}

/// `[fleet.assistant]`: defaults for the supervising assistant and the policy of each Claude
/// Code profile. Per-project and per-session levels are not config; they live on the server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AssistantCfg {
    pub enabled: bool,
    pub default_level: Level,
    pub default_care: Care,
    /// How long a stall must last before the assistant looks at it.
    #[serde(with = "humantime_serde")]
    pub grace: Duration,
    /// How long the owner must have been quiet in a session before the assistant replies in it.
    #[serde(with = "humantime_serde")]
    pub owner_quiet: Duration,
    /// Share of the pool's 7-day usage the assistant may spend (pooled profile).
    pub allowance: f64,
    /// Judge and compare runs per profile per day.
    pub daily_judge_cap: u32,
    /// Project summaries per profile per day, counted apart from the judge's runs. 0: none.
    pub daily_summary_cap: u32,
    /// Model for routine stalls (care `strict` uses the profile's default model instead).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub routine_model: Option<String>,
    #[serde(with = "humantime_serde")]
    pub judge_timeout: Duration,
    #[serde(with = "humantime_serde")]
    pub buried_scan_every: Duration,
    /// How long decisions and stored session text are kept.
    #[serde(with = "humantime_serde")]
    pub retention: Duration,
    /// Per-profile policy, keyed by the profile id (`claude-work`).
    pub profiles: BTreeMap<String, ProfileCfg>,
}

impl Default for AssistantCfg {
    fn default() -> Self {
        AssistantCfg {
            enabled: false,
            default_level: Level::Watch,
            default_care: Care::Normal,
            grace: SECS(90),
            owner_quiet: SECS(600),
            allowance: 0.15,
            daily_judge_cap: 500,
            daily_summary_cap: 200,
            routine_model: Some("sonnet".into()),
            judge_timeout: SECS(600),
            buried_scan_every: SECS(300),
            retention: SECS(30 * 86400),
            profiles: BTreeMap::new(),
        }
    }
}

/// `[fleet.assistant.profiles.NAME]`: overrides of the defaults for one Claude Code profile.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileCfg {
    /// The highest level any project or session of this profile may have.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_level: Option<Level>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_level: Option<Level>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_care: Option<Care>,
    /// Keep session-derived text in `fleet.db` for this profile.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_text: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daily_judge_cap: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daily_summary_cap: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub routine_model: Option<String>,
}

/// One profile's resolved policy: its [`ProfileCfg`] over the [`AssistantCfg`] defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfilePolicy {
    pub profile: String,
    /// Whether the profile runs on the pool.
    pub pooled: bool,
    pub max_level: Level,
    pub default_level: Level,
    pub default_care: Care,
    pub store_text: bool,
    pub daily_judge_cap: u32,
    pub daily_summary_cap: u32,
    pub routine_model: Option<String>,
}

impl ProfilePolicy {
    /// The model a judge run at this care uses: `None` is the profile's own default model
    /// (`strict`), else the routine model.
    pub fn model_for(&self, care: Care) -> Option<&str> {
        match care {
            Care::Strict => None,
            Care::Normal | Care::Relaxed => self.routine_model.as_deref(),
        }
    }
}

impl AssistantCfg {
    /// The policy of `profile` (`None`: an older agent that reports no profile, which is
    /// `default`). A pooled or unknown profile is open (`autopilot` cap, text stored); any other
    /// profile is capped at `off` and stores no text until its config says otherwise.
    pub fn policy(&self, profile: Option<&str>, pooled: bool) -> ProfilePolicy {
        let name = profile.unwrap_or("default");
        let own = self.profiles.get(name);
        let open = pooled || profile.is_none();
        ProfilePolicy {
            profile: name.to_string(),
            pooled,
            max_level: own.and_then(|p| p.max_level).unwrap_or(if open {
                Level::Autopilot
            } else {
                Level::Off
            }),
            default_level: own
                .and_then(|p| p.default_level)
                .unwrap_or(self.default_level),
            default_care: own
                .and_then(|p| p.default_care)
                .unwrap_or(self.default_care),
            store_text: own.and_then(|p| p.store_text).unwrap_or(open),
            daily_judge_cap: own
                .and_then(|p| p.daily_judge_cap)
                .unwrap_or(self.daily_judge_cap),
            daily_summary_cap: own
                .and_then(|p| p.daily_summary_cap)
                .unwrap_or(self.daily_summary_cap),
            routine_model: own
                .and_then(|p| p.routine_model.clone())
                .or_else(|| self.routine_model.clone()),
        }
    }

    fn is_default(&self) -> bool {
        *self == AssistantCfg::default()
    }

    /// Kept within what the assistant can use: `allowance` a share from 0 to 1 (a value that is
    /// not a number spends nothing), `judge_timeout` from 30 s to 30 min (what an agent allows).
    pub fn bounded(mut self) -> AssistantCfg {
        self.allowance = if self.allowance.is_finite() {
            self.allowance.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.judge_timeout = self.judge_timeout.clamp(SECS(30), SECS(1800));
        self
    }
}

/// What a push notification announces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushEvent {
    /// A session became blocked (waiting for an answer or an approval).
    NeedsInput,
    /// A working session ended done or failed.
    Finished,
    /// The removed Assistant held an item for the owner. In a config's list it counts as
    /// `needs_input` (`Push::from_cfg`).
    Held,
    /// A session still needs input some minutes after it first asked (sent only to devices whose
    /// notification settings ask for reminders; not an `events` entry: it follows `needs_input`).
    Reminder,
}

impl PushEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            PushEvent::NeedsInput => "needs_input",
            PushEvent::Finished => "finished",
            PushEvent::Held => "held",
            PushEvent::Reminder => "reminder",
        }
    }
}

/// The FCM HTTP v1 API.
pub const FCM_ENDPOINT: &str = "https://fcm.googleapis.com";

/// `[fleet.push]`: the fleet server sends Firebase Cloud Messaging pushes to the phones of
/// views. Off by default; each owner uses their own Firebase project.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PushCfg {
    pub enabled: bool,
    /// Path of the Firebase service account JSON (never its contents).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_account: Option<PathBuf>,
    pub events: Vec<PushEvent>,
    /// Put the session name in the notification (default: generic, lock-screen-safe wording).
    pub include_names: bool,
    /// At most one push per device, session and event this often.
    #[serde(with = "humantime_serde")]
    pub min_interval: Duration,
    /// Pushes are held while the owner used a pooltime view less than this long ago, and sent
    /// (what still matters) once they have been away this long. `"0s"`: never held.
    #[serde(with = "humantime_serde")]
    pub idle_after: Duration,
    /// Public Firebase client identifiers for Android, served to views.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub android: Option<AndroidPushCfg>,
    /// FCM base URL (tests point it at a fake).
    #[serde(skip_serializing_if = "PushCfg::is_default_endpoint")]
    pub endpoint: String,
}

impl Default for PushCfg {
    fn default() -> Self {
        PushCfg {
            enabled: false,
            service_account: None,
            events: vec![PushEvent::NeedsInput, PushEvent::Finished],
            include_names: false,
            min_interval: SECS(60),
            idle_after: SECS(300),
            android: None,
            endpoint: FCM_ENDPOINT.into(),
        }
    }
}

impl PushCfg {
    fn is_default(&self) -> bool {
        *self == PushCfg::default()
    }

    fn is_default_endpoint(e: &str) -> bool {
        e == FCM_ENDPOINT
    }
}

/// `[fleet.push.android]`: the Firebase app's public client identifiers (not secrets: they ship
/// inside every Android app), so a prebuilt app can start Firebase without google-services.json.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AndroidPushCfg {
    pub app_id: String,
    pub api_key: String,
    pub project_id: String,
    pub sender_id: String,
}

impl Config {
    /// Runtime path: `config.toml` (missing file = defaults, corrupt = error),
    /// then the `POOLTIME_*` env overlay, then clamping. Do NOT use this for
    /// load-mutate-save flows (it would persist env values such as the proxy
    /// key, and baked clamps); use [`Config::load_file`] for those.
    pub fn load(p: &Paths) -> anyhow::Result<Config> {
        Self::load_with_env(p, |k| std::env::var(k).ok())
    }

    pub(crate) fn load_with_env(
        p: &Paths,
        get: impl Fn(&str) -> Option<String>,
    ) -> anyhow::Result<Config> {
        let mut cfg = Self::load_file(p)?;
        cfg.apply_env(get)?;
        cfg.validate()?;
        cfg.normalize();
        Ok(cfg)
    }

    /// File-only loader for mutate-and-save callers: defaults + `config.toml`,
    /// validated, but no env overlay and no clamping.
    pub fn load_file(p: &Paths) -> anyhow::Result<Config> {
        let cfg = match fs::read_to_string(&p.config) {
            Ok(s) => toml::from_str::<Config>(&s)
                .with_context(|| format!("parsing {}", p.config.display()))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Config::default(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", p.config.display())),
        };
        // The bind/key pairing is checked on the runtime config only: the key may come from
        // `POOLTIME_PROXY_KEY`.
        cfg.validate_values()
            .with_context(|| format!("invalid {}", p.config.display()))?;
        Ok(cfg)
    }

    /// Reject out-of-range values (unlike `normalize`, which clamps durations
    /// up to their floors), and a non-loopback bind without a proxy key: the proxy would
    /// spend the pool's subscriptions for anyone on the network.
    pub fn validate(&self) -> anyhow::Result<()> {
        self.validate_values()?;
        let keyed = self.proxy_key.as_deref().is_some_and(|k| !k.is_empty());
        if !self.host.is_loopback() && !keyed {
            return Err(anyhow!(
                "host {} is not a loopback address: set proxy_key (or POOLTIME_PROXY_KEY) so the \
                 proxy is not open to the network",
                self.host
            ));
        }
        Ok(())
    }

    fn validate_values(&self) -> anyhow::Result<()> {
        let r = &self.routing;
        if self.port == 0 {
            return Err(anyhow!("port must not be 0"));
        }
        if self.fleet.enabled && self.fleet.port == 0 {
            return Err(anyhow!("fleet.port must not be 0"));
        }
        if !(0.0..=5.0).contains(&r.five_hour_exp) {
            return Err(anyhow!(
                "routing.five_hour_exp must be between 0 and 5, got {}",
                r.five_hour_exp
            ));
        }
        if !(0.0..=1.0).contains(&r.min_headroom) {
            return Err(anyhow!(
                "routing.min_headroom must be between 0 and 1, got {}",
                r.min_headroom
            ));
        }
        if !(r.headroom_taper_start > 0.0 && r.headroom_taper_start <= 1.0) {
            return Err(anyhow!(
                "routing.headroom_taper_start must be greater than 0 and at most 1, got {}",
                r.headroom_taper_start
            ));
        }
        let t = &self.timeouts;
        if t.overload_retry_base > t.overload_retry_cap {
            return Err(anyhow!(
                "timeouts.overload_retry_base must not exceed timeouts.overload_retry_cap"
            ));
        }
        Ok(())
    }

    /// Overlay `POOLTIME_*` variables. Only the `POOLTIME_` prefix is read.
    pub(crate) fn apply_env(&mut self, get: impl Fn(&str) -> Option<String>) -> anyhow::Result<()> {
        let var = |k: &str| get(k).filter(|v| !v.is_empty());
        if let Some(v) = var("POOLTIME_HOST") {
            self.host = v
                .parse()
                .map_err(|_| anyhow!("POOLTIME_HOST is not an IP address"))?;
        }
        if let Some(v) = var("POOLTIME_PORT") {
            self.port = v
                .parse()
                .map_err(|_| anyhow!("POOLTIME_PORT is not a valid port"))?;
        }
        if let Some(v) = var("POOLTIME_PROXY_KEY") {
            self.proxy_key = Some(v);
        }
        if let Some(v) = var("POOLTIME_ALERTS_NOTIFY") {
            self.alerts.notify = match v.to_ascii_lowercase().as_str() {
                "1" | "true" | "on" => true,
                "0" | "false" | "off" => false,
                _ => return Err(anyhow!("POOLTIME_ALERTS_NOTIFY must be true or false")),
            };
        }
        Ok(())
    }

    /// Enforce duration floors and `anthropic_idle <= request_timeout`.
    pub fn normalize(&mut self) {
        let t = &mut self.timeouts;
        t.anthropic_idle = t
            .anthropic_idle
            .max(SECS(30))
            .min(t.request_timeout.max(SECS(30)));
        t.codex_idle = t.codex_idle.max(SECS(30));
        t.stream_keepalive = t.stream_keepalive.max(Duration::from_millis(100));
        t.session_idle = t.session_idle.max(SECS(60));
        self.anthropic.usage_fetch_timeout = self
            .anthropic
            .usage_fetch_timeout
            .max(Duration::from_millis(250));
        self.fleet.assistant = std::mem::take(&mut self.fleet.assistant).bounded();
    }

    /// Atomically write `config.toml` with mode 0600. A read-modify-write holds
    /// [`config_write_lock`] around the load and this save.
    pub fn save(&self, p: &Paths) -> anyhow::Result<()> {
        p.ensure()?;
        let s = toml::to_string_pretty(self).context("serializing config")?;
        crate::fsutil::atomic_write(&p.config, s.as_bytes(), 0o600)
            .with_context(|| format!("writing {}", p.config.display()))
    }
}

/// Held around every read-modify-write of `config.toml` in this process, so two writers (a
/// weight Apply, a tuning change, a profile connect) never lose each other's edits.
pub fn config_write_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    #[test]
    fn a_thread_home_holds_only_on_its_thread() {
        let h = std::thread::spawn(|| {
            set_thread_home(Some(PathBuf::from("/tmp/e2e-home")));
            let set = home_dir();
            set_thread_home(None);
            (set, home_dir())
        })
        .join()
        .unwrap();
        assert_eq!(h.0, Some(PathBuf::from("/tmp/e2e-home")));
        assert_eq!(
            h.1,
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        );
        assert_ne!(home_dir(), Some(PathBuf::from("/tmp/e2e-home")));
    }

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| m.get(k).cloned()
    }

    #[test]
    fn fleet_dir_is_under_home_and_not_created() {
        let dir = tempfile::tempdir().unwrap();
        let p = Paths::under(dir.path());
        p.ensure().unwrap();
        assert_eq!(p.fleet_dir(), dir.path().join("fleet"));
        assert!(!p.fleet_dir().exists());
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn defaults_match_spec() {
        let dir = tempfile::tempdir().unwrap();
        let p = Paths::under(dir.path());
        // Missing config file -> defaults, not an error.
        let c = Config::load_with_env(&p, no_env).unwrap();
        assert_eq!(c.host.to_string(), "127.0.0.1");
        assert_eq!(c.port, 3460);
        assert_eq!(c.timeouts.request_timeout, Duration::from_secs(900));
        assert_eq!(c.timeouts.anthropic_idle, Duration::from_secs(600));
        assert_eq!(c.timeouts.codex_idle, Duration::from_secs(300));
        assert_eq!(c.routing.codex_max_inflight, 4);
        assert_eq!(c.routing.anthropic_max_inflight, 0);
        assert_eq!(c.retention.journal_days, 30);
        assert_eq!(c.alerts.warn_days, vec![3, 1]);
        assert!(c.alerts.notify);
        assert_eq!(c.anthropic.user_agent, "claude-code/2.1.319");
        assert_eq!(c.openai.client_id, "app_EMoamEEZ73f0CkXaXp7hrann");
    }

    #[test]
    fn partial_toml_loads_with_humantime_durations() {
        let dir = tempfile::tempdir().unwrap();
        let p = Paths::under(dir.path());
        std::fs::write(
            &p.config,
            "port = 4001\n[timeouts]\ninflight_wait = \"2m\"\n[[profiles]]\nid = \"main\"\nsettings_dir = \"/x/.claude\"\n",
        )
        .unwrap();
        let c = Config::load_with_env(&p, no_env).unwrap();
        assert_eq!(c.port, 4001);
        assert_eq!(c.timeouts.inflight_wait, Duration::from_secs(120));
        assert_eq!(c.timeouts.request_timeout, Duration::from_secs(900));
        assert_eq!(c.profiles[0].id, "main");
        // Corrupt file is an error.
        std::fs::write(&p.config, "port = [").unwrap();
        assert!(Config::load_with_env(&p, no_env).is_err());
    }

    #[test]
    fn env_overrides_win() {
        let dir = tempfile::tempdir().unwrap();
        let p = Paths::under(dir.path());
        std::fs::write(&p.config, "port = 3999\n").unwrap();
        let env = env_of(&[
            ("POOLTIME_PORT", "4000"),
            ("PORT", "5000"),
            ("HOST", "0.0.0.0"),
        ]);
        let c = Config::load_with_env(&p, env).unwrap();
        assert_eq!(c.port, 4000);
        assert_eq!(c.host.to_string(), "127.0.0.1");
        let c = Config::load_with_env(
            &p,
            env_of(&[("POOLTIME_HOST", "0.0.0.0"), ("POOLTIME_PROXY_KEY", "k")]),
        )
        .unwrap();
        assert_eq!(c.host.to_string(), "0.0.0.0");
        assert!(Config::load_with_env(&p, env_of(&[("POOLTIME_PORT", "nope")])).is_err());
    }

    #[test]
    fn paths_resolve_from_env() {
        let p = Paths::resolve_with(env_of(&[("POOLTIME_HOME", "/h/pt"), ("HOME", "/h/u")]));
        assert_eq!(p.home, std::path::PathBuf::from("/h/pt"));
        let p = Paths::resolve_with(env_of(&[("HOME", "/h/u")]));
        assert_eq!(p.home, std::path::PathBuf::from("/h/u/.pooltime"));
        assert_eq!(p.config, p.home.join("config.toml"));
        assert_eq!(p.db, p.home.join("pooltime.db"));
    }

    #[test]
    fn ensure_creates_0700_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let p = Paths::under(&dir.path().join("pt"));
        p.ensure().unwrap();
        for d in [&p.home, &p.accounts, &p.logs, &p.run] {
            let mode = std::fs::metadata(d).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{}", d.display());
        }
    }

    #[test]
    fn idle_is_clamped() {
        let dir = tempfile::tempdir().unwrap();
        let p = Paths::under(dir.path());
        std::fs::write(&p.config, "[timeouts]\nanthropic_idle = \"10s\"\ncodex_idle = \"1s\"\nstream_keepalive = \"1ms\"\nsession_idle = \"1s\"\n").unwrap();
        let c = Config::load_with_env(&p, no_env).unwrap();
        assert_eq!(c.timeouts.anthropic_idle, Duration::from_secs(30));
        assert_eq!(c.timeouts.codex_idle, Duration::from_secs(30));
        assert_eq!(c.timeouts.stream_keepalive, Duration::from_millis(100));
        assert_eq!(c.timeouts.session_idle, Duration::from_secs(60));

        std::fs::write(
            &p.config,
            "[timeouts]\nrequest_timeout = \"100s\"\nanthropic_idle = \"1h\"\n[anthropic]\nusage_fetch_timeout = \"10ms\"\n",
        )
        .unwrap();
        let c = Config::load_with_env(&p, no_env).unwrap();
        assert_eq!(c.timeouts.anthropic_idle, Duration::from_secs(100));
        assert_eq!(c.anthropic.usage_fetch_timeout, Duration::from_millis(250));
    }

    #[test]
    fn fleet_weights_save_as_class_names_or_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let p = Paths::under(dir.path());
        let mut cfg = Config::default();
        cfg.fleet
            .weights
            .insert("mobile-app".into(), ProjectWeight::parse("heavy").unwrap());
        cfg.fleet
            .weights
            .insert("acme/odd".into(), ProjectWeight::checked(1.5).unwrap());
        cfg.save(&p).unwrap();
        let text = std::fs::read_to_string(&p.config).unwrap();
        assert!(text.contains("[fleet.weights]"), "{text}");
        assert!(text.contains("mobile-app = \"heavy\""), "{text}");
        assert!(text.contains("\"acme/odd\" = 1.5"), "{text}");
        assert_eq!(
            Config::load_file(&p).unwrap().fleet.weights,
            cfg.fleet.weights
        );
        assert_eq!(ProjectWeight(2.0).label(), "medium");
        assert!(ProjectWeight::parse("-1").is_err());
        let empty = toml::to_string(&Config::default()).unwrap();
        assert!(!empty.contains("weights"), "left out when empty");
    }

    #[test]
    fn save_then_load_roundtrips_and_file_is_0600() {
        let dir = tempfile::tempdir().unwrap();
        let p = Paths::under(&dir.path().join("pt"));
        let mut c = Config {
            port: 4321,
            proxy_key: Some("k".into()),
            profiles: vec![ProfileRef {
                id: "work".into(),
                settings_dir: "/tmp/x/.claude-work".into(),
            }],
            ..Config::default()
        };
        c.timeouts.inflight_wait = Duration::from_secs(45);
        c.save(&p).unwrap();
        let mode = std::fs::metadata(&p.config).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let back = Config::load_with_env(&p, no_env).unwrap();
        assert_eq!(back, c);
        // No temp files left behind.
        let leftovers: Vec<_> = std::fs::read_dir(&p.home)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        // Overwrite stays 0600.
        c.port = 4322;
        c.save(&p).unwrap();
        let mode = std::fs::metadata(&p.config).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn load_file_ignores_env_and_does_not_bake_clamps() {
        let dir = tempfile::tempdir().unwrap();
        let p = Paths::under(dir.path());
        std::fs::write(&p.config, "[timeouts]\nanthropic_idle = \"10s\"\n").unwrap();
        // Runtime load: env applied, clamp applied.
        let env = env_of(&[("POOLTIME_PROXY_KEY", "sekrit"), ("POOLTIME_PORT", "4000")]);
        let c = Config::load_with_env(&p, env).unwrap();
        assert_eq!(c.proxy_key.as_deref(), Some("sekrit"));
        assert_eq!(c.timeouts.anthropic_idle, Duration::from_secs(30));
        // File-only load then save: neither env nor clamp is persisted.
        let mut f = Config::load_file(&p).unwrap();
        assert_eq!(f.proxy_key, None);
        assert_eq!(f.port, 3460);
        assert_eq!(f.timeouts.anthropic_idle, Duration::from_secs(10));
        f.alerts.warn_days = vec![7];
        f.save(&p).unwrap();
        let text = std::fs::read_to_string(&p.config).unwrap();
        assert!(
            !text.contains("proxy_key") && !text.contains("sekrit"),
            "{text}"
        );
        assert!(text.contains("port = 3460"), "{text}");
        let again = Config::load_file(&p).unwrap();
        assert_eq!(again.timeouts.anthropic_idle, Duration::from_secs(10));
        assert_eq!(again.alerts.warn_days, vec![7]);
    }

    #[test]
    fn alerts_notify_env_override() {
        let dir = tempfile::tempdir().unwrap();
        let p = Paths::under(dir.path());
        let off = Config::load_with_env(&p, env_of(&[("POOLTIME_ALERTS_NOTIFY", "0")])).unwrap();
        assert!(!off.alerts.notify);
        let on = Config::load_with_env(&p, env_of(&[("POOLTIME_ALERTS_NOTIFY", "true")])).unwrap();
        assert!(on.alerts.notify);
        assert!(Config::load_with_env(&p, env_of(&[("POOLTIME_ALERTS_NOTIFY", "maybe")])).is_err());
    }

    #[test]
    fn non_loopback_host_requires_proxy_key() {
        let open = Config {
            host: "0.0.0.0".parse().unwrap(),
            ..Config::default()
        };
        let err = open.validate().unwrap_err().to_string();
        assert!(err.contains("proxy_key"), "{err}");
        let empty = Config {
            proxy_key: Some(String::new()),
            ..open.clone()
        };
        assert!(empty.validate().is_err());
        let keyed = Config {
            proxy_key: Some("k".into()),
            ..open.clone()
        };
        keyed.validate().unwrap();
        for host in ["127.0.0.1", "::1"] {
            let local = Config {
                host: host.parse().unwrap(),
                ..Config::default()
            };
            local.validate().unwrap();
        }
        // The key may come from the environment: a file-only load does not refuse the bind.
        let dir = tempfile::tempdir().unwrap();
        let p = Paths::under(dir.path());
        std::fs::write(&p.config, "host = \"0.0.0.0\"\n").unwrap();
        Config::load_file(&p).unwrap();
        assert!(Config::load_with_env(&p, no_env).is_err());
        let c = Config::load_with_env(&p, env_of(&[("POOLTIME_PROXY_KEY", "k")])).unwrap();
        assert_eq!(c.host.to_string(), "0.0.0.0");
    }

    #[test]
    fn fleet_pool_mcp_is_read_unless_set_full_or_false() {
        let of = |t: &str| toml::from_str::<Config>(t).map(|c| c.fleet.pool_mcp);
        assert_eq!(of("").unwrap(), PoolMcp::Read);
        assert_eq!(of("[fleet]\npool_mcp = \"read\"").unwrap(), PoolMcp::Read);
        assert_eq!(of("[fleet]\npool_mcp = \"full\"").unwrap(), PoolMcp::Full);
        assert_eq!(of("[fleet]\npool_mcp = false").unwrap(), PoolMcp::Off);
        assert_eq!(of("[fleet]\npool_mcp = true").unwrap(), PoolMcp::Read);
        assert!(of("[fleet]\npool_mcp = \"all\"").is_err());
        let saved = |m| {
            let mut c: Config = toml::from_str("").unwrap();
            c.fleet.pool_mcp = m;
            toml::to_string(&c).unwrap()
        };
        assert!(!saved(PoolMcp::Read).contains("pool_mcp"));
        assert!(saved(PoolMcp::Full).contains("pool_mcp = \"full\""));
        assert!(saved(PoolMcp::Off).contains("pool_mcp = false"));
    }

    #[test]
    fn fleet_push_parses_and_stays_out_of_a_saved_config_by_default() {
        let cfg: Config = toml::from_str(
            r#"
            [fleet.push]
            enabled = true
            service_account = "/etc/sa.json"
            events = ["needs_input"]
            include_names = true
            min_interval = "5m"
            idle_after = "2m"
            [fleet.push.android]
            app_id = "1:123:android:abc"
            api_key = "AIza-example"
            project_id = "my-project"
            sender_id = "123"
            "#,
        )
        .unwrap();
        let p = &cfg.fleet.push;
        assert!(p.enabled && p.include_names);
        assert_eq!(
            p.service_account.as_deref(),
            Some(Path::new("/etc/sa.json"))
        );
        assert_eq!(p.events, [PushEvent::NeedsInput]);
        assert_eq!(p.min_interval, SECS(300));
        assert_eq!(p.idle_after, SECS(120));
        assert_eq!(p.android.as_ref().unwrap().sender_id, "123");
        assert_eq!(p.endpoint, FCM_ENDPOINT);
        let d = PushCfg::default();
        assert!(!d.enabled && !d.include_names);
        assert_eq!(d.events, [PushEvent::NeedsInput, PushEvent::Finished]);
        assert!(
            !d.events.contains(&PushEvent::Held),
            "held is opt-in by name"
        );
        assert_eq!(PushEvent::Held.as_str(), "held");
        let held: Config = toml::from_str("[fleet.push]\nevents = [\"held\"]\n").unwrap();
        assert_eq!(held.fleet.push.events, [PushEvent::Held]);
        assert_eq!(d.min_interval, SECS(60));
        assert_eq!(d.idle_after, SECS(300));
        let off: Config = toml::from_str("[fleet.push]\nidle_after = \"0s\"\n").unwrap();
        assert!(off.fleet.push.idle_after.is_zero());
        let saved = toml::to_string(&Config::default()).unwrap();
        assert!(!saved.contains("push"), "{saved}");
    }

    #[test]
    fn assistant_defaults_off_and_watching() {
        let c = AssistantCfg::default();
        assert!(!c.enabled);
        assert_eq!(
            (c.default_level, c.default_care),
            (Level::Watch, Care::Normal)
        );
        assert_eq!(c.grace, Duration::from_secs(90));
        assert_eq!(c.owner_quiet, Duration::from_secs(600));
        assert_eq!(c.allowance, 0.15);
        assert_eq!(c.daily_judge_cap, 500);
        assert_eq!(c.daily_summary_cap, 200);
        assert_eq!(c.routine_model.as_deref(), Some("sonnet"));
        assert_eq!(c.judge_timeout, Duration::from_secs(600));
        assert_eq!(c.buried_scan_every, Duration::from_secs(300));
        assert_eq!(c.retention, Duration::from_secs(30 * 86400));
    }

    #[test]
    fn assistant_values_are_kept_in_bounds() {
        let b = |allowance: f64, judge_timeout: u64| {
            let c = AssistantCfg {
                allowance,
                judge_timeout: Duration::from_secs(judge_timeout),
                ..AssistantCfg::default()
            }
            .bounded();
            (c.allowance, c.judge_timeout.as_secs())
        };
        assert_eq!(b(0.15, 600), (0.15, 600));
        assert_eq!(b(-1.0, 5), (0.0, 30));
        assert_eq!(b(3.0, 100_000), (1.0, 1800));
        assert_eq!(b(f64::NAN, 30), (0.0, 30));
        assert_eq!(b(f64::INFINITY, 1800), (0.0, 1800));
        // The runtime config is bounded on load.
        let mut cfg = Config::default();
        cfg.fleet.assistant.allowance = 2.0;
        cfg.fleet.assistant.judge_timeout = Duration::ZERO;
        cfg.normalize();
        assert_eq!(cfg.fleet.assistant.allowance, 1.0);
        assert_eq!(cfg.fleet.assistant.judge_timeout, Duration::from_secs(30));
    }

    #[test]
    fn levels_are_ordered_and_say_what_they_allow() {
        assert!(
            Level::Off < Level::Watch
                && Level::Watch < Level::Shadow
                && Level::Shadow < Level::Safe
                && Level::Safe < Level::Autopilot
        );
        assert!(!Level::Off.peeks() && Level::Watch.peeks());
        assert!(!Level::Watch.judges() && Level::Shadow.judges());
        assert!(!Level::Shadow.sends() && Level::Safe.sends() && Level::Autopilot.sends());
        assert_eq!(Level::Autopilot.as_str(), "autopilot");
        assert_eq!(Care::Relaxed.as_str(), "relaxed");
    }

    #[test]
    fn assistant_parses_from_toml() {
        let f: FleetCfg = toml::from_str(
            r#"
            [assistant]
            enabled = true
            default_level = "shadow"
            default_care = "strict"
            grace = "2m"
            [assistant.profiles.claude-work]
            max_level = "autopilot"
            default_care = "strict"
            daily_judge_cap = 300
            daily_summary_cap = 5
        "#,
        )
        .unwrap();
        assert!(f.assistant.enabled);
        assert_eq!(
            (f.assistant.default_level, f.assistant.default_care),
            (Level::Shadow, Care::Strict)
        );
        assert_eq!(f.assistant.grace, Duration::from_secs(120));
        let w = f.assistant.policy(Some("claude-work"), false);
        assert_eq!(
            (w.max_level, w.default_care, w.daily_judge_cap),
            (Level::Autopilot, Care::Strict, 300)
        );
        assert_eq!(w.daily_summary_cap, 5);
        let p = f.assistant.policy(Some("default"), true);
        assert_eq!((p.daily_judge_cap, p.daily_summary_cap), (500, 200));
        assert!(!w.store_text); // not set: off for a profile outside the pool
    }

    #[test]
    fn profile_policy_defaults_pooled_open_others_off_and_private() {
        let c = AssistantCfg::default();
        let p = c.policy(Some("default"), true);
        assert_eq!(
            (
                p.max_level,
                p.default_level,
                p.store_text,
                p.daily_judge_cap
            ),
            (Level::Autopilot, Level::Watch, true, 500)
        );
        let w = c.policy(Some("claude-work"), false);
        assert_eq!((w.max_level, w.store_text), (Level::Off, false));
        assert_eq!(c.policy(None, true).profile, "default"); // older agent
    }

    #[test]
    fn strict_care_uses_the_profile_default_model() {
        let p = AssistantCfg::default().policy(Some("default"), true);
        assert_eq!(p.model_for(Care::Strict), None);
        assert_eq!(p.model_for(Care::Normal), Some("sonnet"));
        assert_eq!(p.model_for(Care::Relaxed), Some("sonnet"));
    }

    /// The Assistant was removed: a config that had it on still loads, and keeps all of it.
    #[test]
    fn a_config_of_the_old_assistant_loads_and_is_saved_whole() {
        let text = r#"
            [fleet.push]
            events = ["held"]
            [fleet.assistant]
            enabled = true
            default_level = "safe"
            retention = "7d"
            [fleet.assistant.profiles.claude-work]
            max_level = "shadow"
            store_text = false
        "#;
        let cfg: Config = toml::from_str(text).unwrap();
        assert_eq!(cfg.fleet.push.events, [PushEvent::Held]);
        assert!(cfg.fleet.assistant.enabled);
        let saved = toml::to_string(&cfg).unwrap();
        let again: Config = toml::from_str(&saved).unwrap();
        assert_eq!(again.fleet.assistant, cfg.fleet.assistant);
        assert_eq!(again.fleet.push, cfg.fleet.push);
        for kept in ["enabled = true", "safe", "7d", "claude-work", "shadow"] {
            assert!(saved.contains(kept), "{kept}: {saved}");
        }
    }

    #[test]
    fn default_assistant_is_not_written() {
        assert!(!toml::to_string(&FleetCfg::default())
            .unwrap()
            .contains("assistant"));
        let saved = toml::to_string(&Config::default()).unwrap();
        assert!(!saved.contains("assistant"), "{saved}");
    }

    #[test]
    fn levels_and_care_serialize_snake_case() {
        assert_eq!(
            serde_json::to_string(&Level::Autopilot).unwrap(),
            "\"autopilot\""
        );
        assert_eq!(
            serde_json::to_string(&Care::Relaxed).unwrap(),
            "\"relaxed\""
        );
    }

    #[test]
    fn debug_redacts_proxy_key() {
        let c = Config {
            proxy_key: Some("sekrit-value".into()),
            ..Config::default()
        };
        let d = format!("{c:?}");
        assert!(!d.contains("sekrit-value"), "{d}");
        assert!(d.contains("Some(\"<redacted>\")"), "{d}");
        assert!(!format!("{c:#?}").contains("sekrit-value"));
        let d = format!("{:?}", Config::default());
        assert!(d.contains("proxy_key: None"), "{d}");
    }

    #[test]
    fn out_of_range_values_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let p = Paths::under(dir.path());
        let cases = [
            ("port = 0\n", "port must not be 0"),
            ("[routing]\nfive_hour_exp = 5.5\n", "five_hour_exp"),
            ("[routing]\nfive_hour_exp = -1.0\n", "five_hour_exp"),
            ("[routing]\nmin_headroom = 1.5\n", "min_headroom"),
            ("[routing]\nmin_headroom = -0.1\n", "min_headroom"),
            (
                "[routing]\nheadroom_taper_start = 0.0\n",
                "headroom_taper_start",
            ),
            (
                "[routing]\nheadroom_taper_start = 1.1\n",
                "headroom_taper_start",
            ),
            (
                "[timeouts]\noverload_retry_base = \"10s\"\noverload_retry_cap = \"1s\"\n",
                "overload_retry_base",
            ),
        ];
        for (toml, needle) in cases {
            std::fs::write(&p.config, toml).unwrap();
            for err in [
                Config::load_with_env(&p, no_env).unwrap_err(),
                Config::load_file(&p).unwrap_err(),
            ] {
                let msg = format!("{err:#}");
                assert!(msg.contains(needle), "{toml:?} -> {msg}");
            }
        }
        // Boundary values are accepted.
        std::fs::write(
            &p.config,
            "[routing]\nfive_hour_exp = 5.0\nmin_headroom = 0.0\nheadroom_taper_start = 1.0\n",
        )
        .unwrap();
        assert!(Config::load_file(&p).is_ok());
        // Env can't smuggle in port 0 either.
        std::fs::remove_file(&p.config).unwrap();
        let err = Config::load_with_env(&p, env_of(&[("POOLTIME_PORT", "0")])).unwrap_err();
        assert!(format!("{err:#}").contains("port"), "{err:#}");
    }
}
