use anyhow::{bail, Context};
use rusqlite::Connection;

pub const SCHEMA_VERSION: u32 = 6;

/// Schema v1. Timestamps are unix seconds. `utilization` is a 0-1 fraction.
/// `usage_samples.granularity` is `hourly` (raw) | `daily` | `weekly`.
const V1: &str = "
CREATE TABLE account_state (
    account TEXT PRIMARY KEY,
    json    TEXT
);
CREATE TABLE sessions (
    key_hash  TEXT PRIMARY KEY,
    account   TEXT,
    provider  TEXT,
    last_seen INTEGER
);
CREATE TABLE journal_requests (
    id            TEXT PRIMARY KEY,
    ts            INTEGER,
    model         TEXT,
    provider      TEXT,
    status        INTEGER,
    outcome       TEXT,
    ttfb_ms       INTEGER,
    total_ms      INTEGER,
    input_tokens  INTEGER,
    output_tokens INTEGER,
    cache_read    INTEGER,
    cache_write   INTEGER,
    session_hash  TEXT
);
CREATE INDEX journal_requests_ts ON journal_requests(ts);
CREATE TABLE journal_attempts (
    request_id          TEXT,
    n                   INTEGER,
    account             TEXT,
    provider            TEXT,
    outcome             TEXT,
    reason              TEXT,
    upstream_status     INTEGER,
    upstream_request_id TEXT,
    ms                  INTEGER
);
CREATE INDEX journal_attempts_request ON journal_attempts(request_id);
CREATE TABLE timeline (
    ts         INTEGER,
    account    TEXT,
    from_state TEXT,
    to_state   TEXT,
    reason     TEXT
);
CREATE INDEX timeline_ts ON timeline(ts);
CREATE TABLE usage_samples (
    ts          INTEGER,
    account     TEXT,
    window      TEXT,
    utilization REAL,
    reset       INTEGER,
    granularity TEXT
);
CREATE INDEX usage_samples_account_window_ts ON usage_samples(account, window, ts);
CREATE TABLE alerts_sent (
    key TEXT PRIMARY KEY,
    ts  INTEGER
);
";

/// Schema v2 (INV §10.9): raw `account_state` rows that failed to parse are copied here before the
/// account is reset, so a corrupt row is recoverable by hand. `ts` is unix seconds.
const V2: &str = "
CREATE TABLE account_state_quarantine (
    account TEXT,
    ts      INTEGER,
    json    TEXT
);
";

/// Schema v3 (spec §6/§16, Task F4): the request journal also keeps the inbound `path` (query
/// string stripped; set for unknown endpoints) and the request-level classified `reason`.
const V3: &str = "
ALTER TABLE journal_requests ADD COLUMN path TEXT;
ALTER TABLE journal_requests ADD COLUMN reason TEXT;
";

/// Schema v4 (spec §5/§6, Task F5): downsampled `usage_samples` rows (`daily`, `weekly`) keep
/// enough to total weekly burn exactly: `consumed` (high-water consumption between the samples
/// inside the bucket, resets handled), the bucket's first sample (`first_ts`, `first_util`,
/// `first_reset`), the time of its last (`last_ts`; the last value is `utilization`/`reset`), and
/// `seg_max`/`last_hw`/`resets` to re-base `consumed` on the carried-in high-water mark (see
/// `usage_history`). Raw rows (`hourly`) leave them NULL.
const V4: &str = "
ALTER TABLE usage_samples ADD COLUMN consumed REAL;
ALTER TABLE usage_samples ADD COLUMN first_ts INTEGER;
ALTER TABLE usage_samples ADD COLUMN first_util REAL;
ALTER TABLE usage_samples ADD COLUMN first_reset INTEGER;
ALTER TABLE usage_samples ADD COLUMN last_ts INTEGER;
ALTER TABLE usage_samples ADD COLUMN seg_max REAL;
ALTER TABLE usage_samples ADD COLUMN last_hw REAL;
ALTER TABLE usage_samples ADD COLUMN resets INTEGER;
";

/// Schema v5 (usage attribution): each request keeps `cwd_hash`, 16 hex chars of SHA-256 over
/// the working directory its body named (never the directory itself), and `cwd_projects` maps a
/// working directory to its project, resolved off the request path. `project` is the repository
/// or directory name only; `path_hash` is the same hash over the project's root path, so two
/// projects with the same name stay apart. `first_seen` is unix seconds; `resolved` is 1 when the
/// label came from a filesystem lookup (0: from the path alone, which a lookup may replace). A
/// row goes when the journal no longer holds a request with its `cwd_hash` (retention).
const V5: &str = "
ALTER TABLE journal_requests ADD COLUMN cwd_hash TEXT;
CREATE TABLE cwd_projects (
    cwd_hash   TEXT PRIMARY KEY,
    project    TEXT NOT NULL,
    path_hash  TEXT,
    first_seen INTEGER,
    resolved   INTEGER NOT NULL DEFAULT 0
);
";

const V6: &str = "
ALTER TABLE journal_requests ADD COLUMN client TEXT;
";

/// Bring the database to [`SCHEMA_VERSION`]. Each step runs in one transaction
/// together with its `user_version` bump.
pub(super) fn migrate(conn: &mut Connection) -> anyhow::Result<()> {
    let current: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if current > SCHEMA_VERSION {
        bail!("database schema v{current} is newer than this pooltime (v{SCHEMA_VERSION})");
    }
    if current < 1 {
        let tx = conn.transaction()?;
        tx.execute_batch(V1).context("apply schema v1")?;
        tx.pragma_update(None, "user_version", 1)?;
        tx.commit()?;
    }
    if current < 2 {
        let tx = conn.transaction()?;
        tx.execute_batch(V2).context("apply schema v2")?;
        tx.pragma_update(None, "user_version", 2)?;
        tx.commit()?;
    }
    if current < 3 {
        let tx = conn.transaction()?;
        tx.execute_batch(V3).context("apply schema v3")?;
        tx.pragma_update(None, "user_version", 3)?;
        tx.commit()?;
    }
    if current < 4 {
        let tx = conn.transaction()?;
        tx.execute_batch(V4).context("apply schema v4")?;
        tx.pragma_update(None, "user_version", 4)?;
        tx.commit()?;
    }
    if current < 5 {
        let tx = conn.transaction()?;
        tx.execute_batch(V5).context("apply schema v5")?;
        tx.pragma_update(None, "user_version", 5)?;
        tx.commit()?;
    }
    if current < 6 {
        let tx = conn.transaction()?;
        tx.execute_batch(V6).context("apply schema v6")?;
        tx.pragma_update(None, "user_version", 6)?;
        tx.commit()?;
    }
    Ok(())
}
