//! `claude agents --json --all` → `SessionInfo`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;

use super::{activity, keep, state, ClaudeCli};
use crate::fleet::proto::{
    Activity, ActivityKind, SessionInfo, SessionState, SessionStatus, ASKED_MAX,
};
use crate::fleet::server::covers;

impl ClaudeCli {
    /// Every session Claude Code knows about, newest information first-class: documented fields
    /// from the CLI, enriched from `state.json` where readable.
    pub async fn list(&self) -> Result<Vec<SessionInfo>> {
        let out = self.run(&["agents", "--json", "--all"], None).await?;
        let config_dir = self.resolved_config_dir();
        let scanner = self.prs.clone();
        let boards = self.boards.clone();
        let dialogs = self.dialogs.clone();
        let kept = self.kept.clone();
        *self.everyone.lock().unwrap_or_else(|e| e.into_inner()) = everyone(&out);
        // Job files are read per session and a transcript's first scan can read tens of MB:
        // keep both off the async workers.
        let rows = tokio::task::spawn_blocking(move || {
            let mut rows = parse_rows(&out, &config_dir)?;
            boards.apply(&config_dir, rows.iter_mut().map(|r| &mut r.info));
            let mut rows: Vec<_> = rows.into_iter().map(Row::by_its_board).collect();
            scanner.apply(&config_dir, &mut rows);
            dialogs.apply(&config_dir, &mut rows);
            kept.look(&config_dir, rows.iter().map(|(s, _)| s), now_ms());
            anyhow::Ok(rows)
        })
        .await
        .context("scanning transcripts")??;
        Ok(rows.into_iter().map(|(info, _)| info).collect())
    }

    /// Every session of the last [`ClaudeCli::list`], those tied to a terminal too.
    pub fn listed(&self) -> Vec<Listed> {
        self.everyone
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Every session `claude agents` lists on this machine, as [`ClaudeCli::list`] but without
    /// the PR scan.
    pub async fn list_without_prs(&self) -> Result<Vec<SessionInfo>> {
        let out = self.run(&["agents", "--json", "--all"], None).await?;
        let config_dir = self.resolved_config_dir();
        Ok(
            tokio::task::spawn_blocking(move || parse_rows(&out, &config_dir))
                .await
                .context("reading job files")??
                .into_iter()
                .map(|r| r.info)
                .collect(),
        )
    }

    /// Session id for a job id, per `claude agents` on this machine. Skips the PR scan.
    pub(crate) async fn session_for_job(&self, job_id: &str) -> Result<Option<String>> {
        let out = self.run(&["agents", "--json", "--all"], None).await?;
        let config_dir = self.resolved_config_dir();
        Ok(
            tokio::task::spawn_blocking(move || parse_rows(&out, &config_dir))
                .await
                .context("reading job files")??
                .into_iter()
                .find(|r| r.info.job_id == job_id)
                .map(|r| r.info.session_id),
        )
    }

    /// The session's row (without PRs) and whether its job has a live process now, per
    /// `claude agents` on this machine. Either id of a resumed session finds it.
    pub(crate) async fn session_row(&self, session_id: &str) -> Result<(SessionInfo, bool)> {
        let out = self.run(&["agents", "--json", "--all"], None).await?;
        let config_dir = self.resolved_config_dir();
        let sid = session_id.to_owned();
        tokio::task::spawn_blocking(move || {
            let row = parse_rows(&out, &config_dir)?
                .into_iter()
                .find(|r| r.is(&sid))
                .with_context(|| format!("no session {sid} on this machine"))?;
            anyhow::Ok((row.info, row.running))
        })
        .await
        .context("reading job files")?
    }

    /// Job id for a session id (either id of a resumed session), per `claude agents` on this
    /// machine. Skips the PR scan.
    pub async fn job_id_for_session(&self, session_id: &str) -> Result<String> {
        let out = self.run(&["agents", "--json", "--all"], None).await?;
        let config_dir = self.resolved_config_dir();
        tokio::task::spawn_blocking(move || parse_rows(&out, &config_dir))
            .await
            .context("reading job files")??
            .into_iter()
            .find(|r| r.is(session_id))
            .map(|r| r.info.job_id)
            .with_context(|| format!("no session {session_id} on this machine"))
    }
}

/// The row `claude agents` will list for a job `claude --bg` just started, read from the job's
/// `state.json` (which `--bg` writes before it returns), so a new session is known without a
/// listing. `None` while that file does not name the session. PRs and `project` are not filled
/// in.
pub fn started_row(config_dir: &Path, job_id: &str) -> Option<SessionInfo> {
    let job = state::read(config_dir, job_id)?;
    let item = serde_json::json!({
        "id": job_id,
        "sessionId": job.session_id?,
        "kind": "background",
        "cwd": job.cwd,
        "name": job.name,
        "state": job.state.as_deref().unwrap_or("working"),
        "status": "busy",
        "startedAt": job.created_at,
    });
    entry(&item, config_dir, &keep::pinned_by_user(config_dir)).map(|r| r.info)
}

/// Entries without a session id are skipped (they cannot be keyed), and so are interactive
/// sessions, which agent view does not list either. PRs are not filled in here
/// (they need the transcript scan in [`ClaudeCli::list`]).
pub fn parse_agents(json: &str, config_dir: &Path) -> Result<Vec<SessionInfo>> {
    Ok(parse_rows(json, config_dir)?
        .into_iter()
        .map(|r| r.info)
        .collect())
}

/// One session of the listing.
struct Row {
    info: SessionInfo,
    /// The transcript path its job file names.
    transcript: Option<PathBuf>,
    /// Other ids the session answers to: the one `claude agents` listed and the transcript the
    /// job runs now, when they differ from [`SessionInfo::session_id`].
    aliases: Vec<String>,
    /// Whether its job has a live process now.
    running: bool,
    /// The id `claude agents` listed it under.
    listed: String,
    /// What it does while it is blocked, if that is only a guess.
    otherwise: Option<Activity>,
}

impl Row {
    /// The session and its transcript, once its board is known: blocked only by a guess, it says
    /// what it does otherwise ([`covers::guessed`]).
    fn by_its_board(mut self) -> (SessionInfo, Option<PathBuf>) {
        if covers::guessed(&self.info) {
            self.info.activity = self.otherwise;
        }
        (self.info, self.transcript)
    }

    /// Whether `id` is this session's id or one of its aliases.
    fn is(&self, id: &str) -> bool {
        self.info.session_id == id || self.aliases.iter().any(|a| a == id)
    }
}

/// A session as `claude agents` lists it, whatever kind it is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listed {
    /// Empty when the listing gave none.
    pub id: String,
    pub cwd: String,
    /// Tied to a terminal: `claude` in a shell, or a `claude -p` run.
    pub terminal: bool,
}

fn everyone(json: &str) -> Vec<Listed> {
    let v: Value = serde_json::from_str(json).unwrap_or_default();
    v.as_array()
        .into_iter()
        .flatten()
        .map(|i| {
            let text = |k: &str| i.get(k).and_then(Value::as_str);
            Listed {
                id: text("sessionId").unwrap_or_default().to_owned(),
                cwd: text("cwd").unwrap_or_default().to_owned(),
                terminal: text("kind") == Some("interactive"),
            }
        })
        .collect()
}

/// Each session of `claude agents --json` output.
fn parse_rows(json: &str, config_dir: &Path) -> Result<Vec<Row>> {
    let pinned = keep::pinned_by_user(config_dir);
    let v: Value = serde_json::from_str(json).context("claude agents output is not JSON")?;
    let items = v
        .as_array()
        .context("claude agents output is not an array")?;
    let mut rows: Vec<Row> = items
        .iter()
        .filter_map(|item| entry(item, config_dir, &pinned))
        .collect();
    one_row_per_id(&mut rows);
    Ok(rows)
}

/// Two jobs whose files name the same `sessionId` (a copied or forked job) would be reported
/// under one id: it stays with the job it belongs to ([`state::owner`], as the job-files lookup
/// decides), and the other is reported under the id `claude agents` lists it by.
fn one_row_per_id(rows: &mut [Row]) {
    let mut by_id: std::collections::HashMap<String, Vec<usize>> = Default::default();
    for (i, r) in rows.iter().enumerate() {
        by_id.entry(r.info.session_id.clone()).or_default().push(i);
    }
    for (sid, idx) in by_id {
        if idx.len() < 2 {
            continue;
        }
        let owner = state::owner(&sid, idx.iter().map(|&i| rows[i].info.job_id.as_str()))
            .map(str::to_owned);
        for i in idx {
            let r = &mut rows[i];
            if Some(&r.info.job_id) == owner.as_ref() || r.listed == sid {
                continue;
            }
            r.info.session_id = r.listed.clone();
            r.aliases.retain(|a| *a != sid && *a != r.listed);
            r.info.other_ids = r.aliases.clone();
        }
    }
}

fn entry(item: &Value, config_dir: &Path, pinned: &[String]) -> Option<Row> {
    let obj = item.as_object()?;
    let text = |k: &str| obj.get(k).and_then(Value::as_str).map(str::to_owned);
    // Agent view lists background sessions only. `--json` also lists sessions tied to a terminal
    // (`claude` in a shell, `claude -p` runs a script started): no job id, nothing to attach to.
    if text("kind").as_deref() == Some("interactive") {
        return None;
    }
    let listed_id = text("sessionId").filter(|s| !s.is_empty())?;
    let job_id = text("id").unwrap_or_default();
    let job = state::read(config_dir, &job_id);
    // One id per job, however it is found: `claude agents` lists a running job under the
    // transcript it runs now (`resumeSessionId`, which a resume or compaction changes) and an
    // idle one under its first id, so a reply that wakes a job would change its id. The job
    // file's `sessionId` never changes: report that, and answer to the others too.
    let session_id = job
        .as_ref()
        .and_then(|j| j.session_id.clone())
        .unwrap_or_else(|| listed_id.clone());
    let former = job.iter().flat_map(|j| j.former_ids.iter().cloned());
    let aliases: Vec<String> = [
        Some(listed_id.clone()),
        job.as_ref().and_then(|j| j.resume_session_id.clone()),
    ]
    .into_iter()
    .flatten()
    .chain(former)
    .filter(|a| *a != session_id)
    .fold(Vec::new(), |mut v, a| {
        if !v.contains(&a) {
            v.push(a);
        }
        v
    });

    let status = text("status").map(|s| status_of(&s));
    let state = text("state")
        .or_else(|| job.as_ref().and_then(|j| j.state.clone()))
        .map(|s| state_of(&s))
        .unwrap_or(SessionState::Unknown);
    let state = activity::seen_state(state, status, job.as_ref());
    let job_field =
        |f: fn(&state::JobState) -> &Option<String>| job.as_ref().and_then(|j| f(j).clone());

    let transcript = job.as_ref().and_then(|j| j.transcript.clone());
    let pin_order = pinned.iter().position(|p| *p == job_id);
    let finished = matches!(
        state,
        SessionState::Done | SessionState::Failed | SessionState::Stopped
    );
    let finished_at = finished
        .then(|| {
            state::read_finished_at(config_dir, &job_id)
                .or_else(|| job.as_ref().and_then(|j| j.updated_at))
        })
        .flatten();
    let name = job_field(|j| &j.name)
        .or_else(|| text("name"))
        .unwrap_or_default();
    let started_at = obj.get("startedAt").and_then(Value::as_u64);
    let transcript_ms = transcript.as_deref().and_then(modified_ms);
    let derive = |state| {
        activity::derive(activity::Signals {
            state: Some(state),
            status,
            job: job.as_ref(),
            transcript_ms,
            started_ms: started_at,
            now_ms: now_ms(),
        })
    };
    let activity = derive(state);
    let otherwise = (state == SessionState::Blocked).then(|| match status {
        Some(SessionStatus::Busy) => activity::plain(ActivityKind::Active, "working", None),
        // Its turn is over.
        _ => derive(SessionState::Done)
            .unwrap_or_else(|| activity::plain(ActivityKind::Idle, "idle", transcript_ms)),
    });
    // A pooltime peer stand-in for the session (moved to another machine, its job not yet
    // removed here) shares its ids, so Claude Code may list the stand-in's pid on the job:
    // that is not the session running here.
    let pid = obj
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|p| u32::try_from(p).ok())
        .filter(|p| !crate::fleet::peers::entry::is_standin(&config_dir.join("sessions"), *p));
    let flags = (job.as_ref())
        .map(|j| j.respawn_flags.as_slice())
        .unwrap_or_default();
    let model_info = Some(super::model::info(
        &session_id,
        job.as_ref(),
        transcript.as_deref(),
        super::tune::current(config_dir, &job_id, flags, pid),
        super::tune::pick(config_dir, &job_id, flags),
    ));
    // A process that has ended leaves its shells in the job file.
    let background = job
        .as_ref()
        .zip(status)
        .map(|(j, s)| j.background(s))
        .unwrap_or_default();
    let info = SessionInfo {
        background,
        claude: super::refresh::info(config_dir, pid, &job_id),
        automated: None,
        dialog_hook: None,
        plan: None,
        question: None,
        prompt_hooks: Vec::new(),
        board: None,
        dialog: None,
        dialog_ended: false,
        dialogs: false,
        asked: None,
        result: (job.as_ref().and_then(|j| j.result.as_deref()))
            .filter(|_| matches!(state, SessionState::Done | SessionState::Failed))
            .map(|r| r.chars().take(ASKED_MAX).collect()),
        guessed: false,
        with: None,
        needs_you: None,
        news: None,
        shell_waits: Vec::new(),
        only_shell: false,
        handed_over: false,
        own_again: false,
        // Whether it has none, its transcript says ([`super::prs::PrScanner::apply`]).
        scheduled: (job.as_ref().and_then(|j| j.in_flight.as_ref()))
            .is_some_and(|f| f.kinds.iter().any(|k| activity::is_wake_kind(k)))
            .then_some(true),
        compacted: 0,
        compacted_at: None,
        runs_at: None,
        job: None,
        alerts_with: None,
        session_id,
        other_ids: Vec::new(),
        pinned: pin_order.is_some(),
        pin_order: pin_order.map(|i| i as u32),
        order: state::read_order(config_dir, &job_id),
        finished_at,
        job_id,
        name,
        project_dir: job_field(|j| &j.cwd)
            .or_else(|| text("cwd"))
            .unwrap_or_default(),
        project: String::new(),
        cwd: text("cwd").unwrap_or_default(),
        kind: text("kind").unwrap_or_default(),
        state,
        status,
        waiting_for: text("waitingFor"),
        started_at,
        detail: job_field(|j| &j.detail),
        needs: job_field(|j| &j.needs),
        pr: None,
        prs: Vec::new(),
        created_at: job.as_ref().and_then(|j| j.created_at),
        color: job_field(|j| &j.color),
        worktree_branch: job_field(|j| &j.worktree_branch),
        degraded: job.is_none(),
        read_only: (job.as_ref()).is_some_and(|j| super::read_only::is_on(&j.respawn_flags)),
        activity,
        client_ref: None,
        profile: None,
        profile_label: None,
        attach_cmd: None,
        ports: Vec::new(),
        moving: None,
        moved_from: None,
        turn_origin: None,
        user_wrote_at: None,
        folder_bytes: None,
        cleaned: None,
        model_info,
        pid,
        extra: serde_json::Map::new(),
    };
    let info = SessionInfo {
        other_ids: aliases.clone(),
        ..info
    };
    Some(Row {
        running: info.pid.is_some(),
        info,
        transcript,
        aliases,
        listed: listed_id,
        otherwise,
    })
}

/// When a file was last written, in unix milliseconds.
fn modified_ms(path: &Path) -> Option<u64> {
    let t = std::fs::metadata(path).ok()?.modified().ok()?;
    u64::try_from(t.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis()).ok()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn state_of(s: &str) -> SessionState {
    serde_json::from_value(Value::String(s.to_owned())).unwrap_or(SessionState::Unknown)
}

fn status_of(s: &str) -> SessionStatus {
    serde_json::from_value(Value::String(s.to_owned())).unwrap_or(SessionStatus::Unknown)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REAL: &str = r#"[
      {"pid":65667,"id":"37278fab","cwd":"/Users/x/repo","kind":"background","startedAt":1796073776760,
       "sessionId":"37278fab-6544-44f4-a1e2-d4f49131c001","name":"fleet-test","status":"idle","state":"done"},
      {"id":"aaaa1111","cwd":"/Users/x/other","kind":"background","startedAt":1796073776999,
       "sessionId":"aaaa1111-0000-0000-0000-000000000002","name":"waiter","state":"blocked",
       "status":"waiting","waitingFor":"approval","extra":1}
    ]"#;

    fn config_with_job(id: &str, body: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let job = dir.path().join("jobs").join(id);
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(job.join("state.json"), body).unwrap();
        dir
    }

    #[test]
    fn only_a_running_session_has_shells() {
        let dir = config_with_job(
            "aaaa1111",
            r#"{"fan":[{"id":"b1","kind":"shell","label":"./wait.sh","startedAt":1}]}"#,
        );
        let shells = |more: &str| {
            let json = format!(r#"[{{"id":"aaaa1111","sessionId":"s1"{more}}}]"#);
            let rows = parse_agents(&json, dir.path()).unwrap();
            rows[0].background.shells.len()
        };
        assert_eq!(shells(r#","status":"idle""#), 1);
        assert_eq!(shells(""), 0, "its process has ended");
    }

    /// Terminal sessions aren't rows, but they are there: what they started isn't left behind.
    #[test]
    fn everyone_holds_terminal_sessions_too() {
        let json = r#"[{"sessionId":"a","kind":"interactive","cwd":"/w"},{"sessionId":"b","id":"j"},{"id":"k"}]"#;
        let got = everyone(json);
        assert_eq!(
            got.iter().map(|l| l.id.as_str()).collect::<Vec<_>>(),
            ["a", "b", ""]
        );
        assert!(got[0].terminal && got[0].cwd == "/w" && !got[1].terminal);
        assert!(everyone("nothing").is_empty());
        let dir = tempfile::tempdir().unwrap();
        let rows = parse_agents(json, dir.path()).unwrap();
        assert_eq!(
            rows.iter()
                .map(|r| r.session_id.as_str())
                .collect::<Vec<_>>(),
            ["b"]
        );
    }

    #[test]
    fn maps_documented_fields_and_marks_missing_state_degraded() {
        let dir = tempfile::tempdir().unwrap();
        let list = parse_agents(REAL, dir.path()).unwrap();
        assert_eq!(list.len(), 2);
        let a = &list[0];
        assert_eq!(a.job_id, "37278fab");
        assert_eq!(a.session_id, "37278fab-6544-44f4-a1e2-d4f49131c001");
        assert_eq!(a.state, SessionState::Done);
        assert_eq!(a.status, Some(SessionStatus::Idle));
        assert_eq!(a.started_at, Some(1796073776760));
        assert_eq!(a.waiting_for, None);
        assert!(a.degraded);
        assert!(a.pr.is_none());
        let b = &list[1];
        assert_eq!(b.state, SessionState::Blocked);
        assert_eq!(b.waiting_for.as_deref(), Some("approval"));
    }

    #[test]
    fn interactive_sessions_are_not_listed_as_agent_view_does() {
        // `claude agents --json` also lists sessions tied to a terminal (`claude`, `claude -p`
        // runs a script started); agent view shows only background sessions. No `kind` (an older
        // Claude Code) still counts as background.
        let json = r#"[
          {"pid":59080,"cwd":"/Users/x/wt","kind":"interactive","startedAt":1,
           "sessionId":"11111111-0000-0000-0000-000000000001","name":"review-pr1-worktree-25",
           "status":"busy"},
          {"id":"37278fab","cwd":"/Users/x/repo","kind":"background","startedAt":2,
           "sessionId":"37278fab-6544-44f4-a1e2-d4f49131c001","name":"bg","state":"working"},
          {"id":"aaaa1111","cwd":"/Users/x/old","startedAt":3,
           "sessionId":"aaaa1111-0000-0000-0000-000000000002","name":"old-cc","state":"working"}
        ]"#;
        let dir = tempfile::tempdir().unwrap();
        let names: Vec<String> = parse_agents(json, dir.path())
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(names, ["bg", "old-cc"]);
    }

    #[test]
    fn enriches_from_state_json() {
        let dir = config_with_job(
            "37278fab",
            r#"{"detail":"Running tests","needs":"ok?","color":"red","worktreeBranch":"b"}"#,
        );
        let list = parse_agents(REAL, dir.path()).unwrap();
        let a = &list[0];
        assert!(!a.degraded);
        assert_eq!(a.detail.as_deref(), Some("Running tests"));
        assert_eq!(a.needs.as_deref(), Some("ok?"));
        assert_eq!(a.color.as_deref(), Some("red"));
        assert_eq!(a.worktree_branch.as_deref(), Some("b"));
    }

    #[test]
    fn created_at_and_pins_come_from_the_config_dir() {
        let dir = config_with_job("37278fab", r#"{"createdAt":"2026-11-30T21:42:11.123Z"}"#);
        std::fs::write(dir.path().join("jobs/pins.json"), r#"["other","37278fab"]"#).unwrap();
        let list = parse_agents(REAL, dir.path()).unwrap();
        assert_eq!(list[0].created_at, Some(1_796_074_931_123));
        assert!(list[0].pinned);
        assert!(!list[1].pinned);
        assert_eq!(list[1].created_at, None);
    }

    #[test]
    fn garbage_state_json_degrades_without_failing() {
        let dir = config_with_job("37278fab", "}{");
        let list = parse_agents(REAL, dir.path()).unwrap();
        assert!(list[0].degraded);
        assert_eq!(list[0].detail, None);
        assert_eq!(list[0].name, "fleet-test");
    }

    #[test]
    fn state_falls_back_to_job_file_and_unknown_values_are_tolerated() {
        let dir = config_with_job("x1", r#"{"state":"working"}"#);
        let json = r#"[{"id":"x1","sessionId":"s1"},{"id":"x2","sessionId":"s2","state":"napping","status":"zzz"}]"#;
        let list = parse_agents(json, dir.path()).unwrap();
        assert_eq!(list[0].state, SessionState::Working);
        assert_eq!(list[1].state, SessionState::Unknown);
        assert_eq!(list[1].status, Some(SessionStatus::Unknown));
    }

    #[test]
    fn entries_without_session_id_or_non_objects_are_skipped() {
        let json = r#"[{"id":"a"},{"id":"b","sessionId":""},7,{"id":"c","sessionId":"s"}]"#;
        let list = parse_agents(json, Path::new("/nonexistent")).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].session_id, "s");
    }

    #[test]
    fn non_array_output_is_an_error() {
        assert!(parse_agents("{}", Path::new("/x")).is_err());
        assert!(parse_agents("nope", Path::new("/x")).is_err());
        assert!(parse_agents("[]", Path::new("/x")).unwrap().is_empty());
    }

    #[test]
    fn state_json_name_wins_and_order_and_pin_position_are_read() {
        let dir = config_with_job("37278fab", r#"{"name":"renamed"}"#);
        std::fs::write(dir.path().join("jobs/37278fab/stateOrder"), "42").unwrap();
        std::fs::write(
            dir.path().join("jobs/pins.json"),
            r#"["x","aaaa1111","37278fab"]"#,
        )
        .unwrap();
        let list = parse_agents(REAL, dir.path()).unwrap();
        assert_eq!(list[0].name, "renamed");
        assert_eq!(list[0].order, Some(42));
        assert_eq!(list[0].pin_order, Some(2));
        assert_eq!(list[1].name, "waiter");
        assert_eq!(list[1].pin_order, Some(1));
        assert_eq!(list[1].order, None);
    }

    #[test]
    fn a_peer_stand_in_is_not_the_jobs_process() {
        // After a move the source keeps the job until cleanup, and its peer manager may stand
        // in for the session (now on the target) with the same session and job ids: Claude
        // Code then lists the stand-in's pid on the job. It is not the session running here.
        let json = r#"[
          {"pid":4242,"id":"moved001","cwd":"/Users/me/a","kind":"background","startedAt":1,
           "sessionId":"s-moved","name":"moved","status":"idle","state":"working"},
          {"pid":4343,"id":"real0001","cwd":"/Users/me/b","kind":"background","startedAt":2,
           "sessionId":"s-real","name":"real","status":"idle","state":"working"}
        ]"#;
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::write(
            sessions.join("4242.json"),
            r#"{"pid":4242,"sessionId":"s-moved","jobId":"moved001","pooltimePeer":{"machine":"mini-2","v":1}}"#,
        )
        .unwrap();
        std::fs::write(
            sessions.join("4343.json"),
            r#"{"pid":4343,"sessionId":"s-real","jobId":"real0001"}"#,
        )
        .unwrap();
        let rows = parse_rows(json, dir.path()).unwrap();
        let moved = rows
            .iter()
            .find(|r| r.info.session_id == "s-moved")
            .unwrap();
        assert!(!moved.running);
        assert_eq!(moved.info.pid, None);
        let real = rows.iter().find(|r| r.info.session_id == "s-real").unwrap();
        assert!(real.running);
        assert_eq!(real.info.pid, Some(4343));
    }

    #[test]
    fn activity_comes_from_status_tempo_in_flight_and_the_transcript() {
        // Shapes of real `claude agents --json` rows and `state.json` files (sanitised).
        let json = r#"[
          {"pid":1,"id":"cron0001","cwd":"/Users/me/a","kind":"background","startedAt":1,
           "sessionId":"s-cron","name":"nightly check","status":"idle","state":"working"},
          {"pid":2,"id":"agent001","cwd":"/Users/me/b","kind":"background","startedAt":2,
           "sessionId":"s-agents","name":"fan out","status":"idle","state":"working"},
          {"pid":3,"id":"idle0001","cwd":"/Users/me/c","kind":"background","startedAt":3,
           "sessionId":"s-idle","name":"stalled","status":"idle","state":"working"},
          {"pid":4,"id":"busy0001","cwd":"/Users/me/d","kind":"background","startedAt":4,
           "sessionId":"s-busy","name":"running","status":"busy","state":"working"},
          {"id":"block001","cwd":"/Users/me/e","kind":"background","startedAt":5,
           "sessionId":"s-block","name":"asks","state":"blocked"}
        ]"#;
        let dir = tempfile::tempdir().unwrap();
        let old_transcript = dir.path().join("old.jsonl");
        std::fs::write(&old_transcript, "{}\n").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(600);
        std::fs::File::options()
            .write(true)
            .open(&old_transcript)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let job = |id: &str, tempo: &str, tasks: u32, kinds: &str| {
            let d = dir.path().join("jobs").join(id);
            std::fs::create_dir_all(&d).unwrap();
            let body = format!(
                r#"{{"state":"working","tempo":"{tempo}","linkScanPath":"{}",
                    "updatedAt":"2026-12-12T10:00:00.000Z",
                    "inFlight":{{"tasks":{tasks},"queued":0,"kinds":[{kinds}],"drainableMonitors":0}}}}"#,
                old_transcript.display()
            );
            std::fs::write(d.join("state.json"), body).unwrap();
        };
        job("cron0001", "idle", 1, r#""session_cron""#);
        job("agent001", "idle", 2, r#""local_agent""#);
        job("idle0001", "idle", 0, "");
        job("busy0001", "active", 0, "");
        let list = parse_agents(json, dir.path()).unwrap();
        let got: Vec<(String, Option<ActivityKind>, String)> = list
            .iter()
            .map(|s| {
                let a = s.activity.as_ref();
                (
                    s.name.clone(),
                    a.map(|a| a.kind),
                    a.map(|a| a.label.clone()).unwrap_or_default(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (
                    "nightly check".into(),
                    Some(ActivityKind::Scheduled),
                    "next wake-up scheduled".into()
                ),
                (
                    "fan out".into(),
                    Some(ActivityKind::Background),
                    "waiting on 2 subagents".into()
                ),
                ("stalled".into(), Some(ActivityKind::Idle), "idle".into()),
                (
                    "running".into(),
                    Some(ActivityKind::Active),
                    "working".into()
                ),
                ("asks".into(), None, String::new()),
            ]
        );
        // Not active: the last transcript write is reported for the view's age column.
        let since = list[2].activity.as_ref().unwrap().since.unwrap();
        assert!(since <= now_ms() - 590_000);
        assert_eq!(list[3].activity.as_ref().unwrap().since, None);
    }

    #[test]
    fn a_cron_watcher_awaiting_answers_elsewhere_is_scheduled_not_needs_input() {
        // Shapes of a real watcher on a 10-minute cron between ticks (sanitised): Claude Code
        // says blocked because the tick ended "awaiting answers" on a thread elsewhere.
        let json = r#"[
          {"pid":1,"id":"watch001","cwd":"/Users/me/a","kind":"background","startedAt":1,
           "sessionId":"s-watch","name":"feedback watcher","status":"idle","state":"blocked"},
          {"pid":2,"id":"asks0001","cwd":"/Users/me/b","kind":"background","startedAt":2,
           "sessionId":"s-asks","name":"asks","status":"waiting","waitingFor":"input needed",
           "state":"blocked"}
        ]"#;
        let dir = config_with_job(
            "watch001",
            r#"{"state":"blocked","tempo":"blocked","selfWake":true,
                "needs":"answer the open questions on item 1",
                "inFlight":{"tasks":1,"queued":0,"kinds":["session_cron"],"drainableMonitors":0}}"#,
        );
        let d = dir.path().join("jobs/asks0001");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("state.json"),
            r#"{"state":"blocked","tempo":"blocked","needs":"which region?",
                "inFlight":{"tasks":0,"queued":0,"kinds":[],"drainableMonitors":0}}"#,
        )
        .unwrap();
        let list = parse_agents(json, dir.path()).unwrap();
        let watcher = &list[0];
        assert_eq!(watcher.state, SessionState::Done);
        assert_eq!(
            watcher.activity.as_ref().map(|a| a.kind),
            Some(ActivityKind::Scheduled)
        );
        // What it is waiting on is still reported.
        assert_eq!(
            watcher.needs.as_deref(),
            Some("answer the open questions on item 1")
        );
        let asks = &list[1];
        assert_eq!(asks.state, SessionState::Blocked);
        assert_eq!(asks.activity, None);
    }

    #[test]
    fn a_wait_guessed_beside_a_live_board_says_what_it_does() {
        use crate::fleet::proto::SessionBoard;
        let of = |status: &str, kinds: &str, live: bool| {
            let json = format!(
                r#"[{{"pid":1,"id":"lead0001","cwd":"/Users/me/a","kind":"background","startedAt":1,
                    "sessionId":"s-lead","name":"lead","status":"{status}","state":"blocked"}}]"#
            );
            let dir = config_with_job(
                "lead0001",
                &format!(
                    r#"{{"state":"blocked","tempo":"blocked","needs":"answer the question there",
                        "inFlight":{{"tasks":1,"queued":0,"kinds":[{kinds}],"drainableMonitors":0}}}}"#
                ),
            );
            let mut row = parse_rows(&json, dir.path()).unwrap().remove(0);
            row.info.board = Some(SessionBoard {
                live,
                ..Default::default()
            });
            let (s, _) = row.by_its_board();
            assert_eq!(s.state, SessionState::Blocked);
            s.activity.map(|a| a.kind)
        };
        let both = r#""session_cron","shell""#;
        assert_eq!(of("busy", "", true), Some(ActivityKind::Active));
        assert_eq!(of("idle", both, true), Some(ActivityKind::Background));
        assert_eq!(of("idle", both, false), None);
        assert_eq!(of("waiting", both, true), None);
    }

    #[test]
    fn two_jobs_naming_one_session_id_are_reported_apart() {
        // A copied job: its file names the first job's `sessionId`, and it runs a transcript of
        // its own. The id stays with the job named after it; the copy keeps its listed id.
        let first = "ae219ff6-0000-0000-0000-000000000001";
        let copy_now = "c0bb1e55-0000-0000-0000-000000000002";
        let dir = config_with_job("ae219ff6", &format!(r#"{{"sessionId":"{first}"}}"#));
        let copy = dir.path().join("jobs/c0bb1e55");
        std::fs::create_dir_all(&copy).unwrap();
        std::fs::write(
            copy.join("state.json"),
            format!(r#"{{"sessionId":"{first}","resumeSessionId":"{copy_now}"}}"#),
        )
        .unwrap();
        let json = format!(
            r#"[{{"pid":2,"id":"c0bb1e55","sessionId":"{copy_now}","kind":"background","state":"working"}},
               {{"id":"ae219ff6","sessionId":"{first}","kind":"background","state":"idle"}}]"#
        );
        let rows = parse_rows(&json, dir.path()).unwrap();
        let ids: Vec<(&str, &str)> = rows
            .iter()
            .map(|r| (r.info.job_id.as_str(), r.info.session_id.as_str()))
            .collect();
        assert_eq!(ids, [("c0bb1e55", copy_now), ("ae219ff6", first)]);
        assert!(!rows[0].is(first), "the first id finds only its own job");
        // The job files agree: each id finds its own job and is reported as listed.
        assert_eq!(
            super::super::peek::canonical_session(dir.path(), first).as_deref(),
            Some(first)
        );
        assert_eq!(
            super::super::peek::job_for_session(dir.path(), first).as_deref(),
            Some("ae219ff6")
        );
        assert_eq!(
            super::super::peek::canonical_session(dir.path(), copy_now).as_deref(),
            Some(copy_now)
        );
        assert_eq!(
            super::super::peek::job_for_session(dir.path(), copy_now).as_deref(),
            Some("c0bb1e55")
        );
    }

    #[test]
    fn finished_sessions_get_their_finish_time_with_updated_at_as_fallback() {
        let dir = config_with_job("37278fab", r#"{"updatedAt":"1970-01-01T00:00:09Z"}"#);
        let job = dir.path().join("jobs/37278fab");
        let list = parse_agents(REAL, dir.path()).unwrap();
        assert_eq!(list[0].finished_at, Some(9000));
        std::fs::write(
            job.join("timeline.jsonl"),
            "{\"at\":\"1970-01-01T00:00:04Z\",\"state\":\"done\"}\n",
        )
        .unwrap();
        let list = parse_agents(REAL, dir.path()).unwrap();
        assert_eq!(list[0].finished_at, Some(4000));
        // A blocked session has not finished.
        assert_eq!(list[1].finished_at, None);
    }
}
