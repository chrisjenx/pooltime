//! Renaming a machine (`pooltime fleet rename-machine`): it keeps its token, its pool key, its
//! sessions and what is known of them.
//!
//! A machine is who its token says it is, so the name changes in `fleet.db` first, in one
//! transaction ([`FleetAuth::rename_machine`]). What else holds it follows ([`FleetState::follow_rename`]),
//! which a server that stopped in between does when it starts. The agent goes on reporting under
//! its old name, which the server takes as the new one ([`FleetAuth::was_named`]), until it reads
//! the new one in an answer and writes it into its `agent.toml`.
//!
//! [`FleetAuth::rename_machine`]: super::auth::FleetAuth::rename_machine
//! [`FleetAuth::was_named`]: super::auth::FleetAuth::was_named

use std::time::Instant;

use rusqlite::{params, Connection};

use super::weights;
use super::FleetState;

/// Why a machine isn't renamed.
#[derive(Debug)]
pub enum RenameError {
    /// No machine of that name has joined.
    Unknown(String),
    /// Another machine has the name.
    Taken(String),
    /// Not a machine's name.
    Bad(String),
    /// A session moves to or from it.
    Moving(String),
    Failed(anyhow::Error),
}

impl std::fmt::Display for RenameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RenameError::Unknown(m) => write!(f, "no machine {m} has joined this fleet"),
            RenameError::Taken(m) => write!(f, "another machine is called {m}"),
            RenameError::Bad(why) => f.write_str(why),
            RenameError::Moving(m) => write!(
                f,
                "a session is moving to or from {m}: rename it once that is done"
            ),
            RenameError::Failed(e) => write!(f, "{e:#}"),
        }
    }
}

impl<E: Into<anyhow::Error>> From<E> for RenameError {
    fn from(e: E) -> RenameError {
        RenameError::Failed(e.into())
    }
}

/// Change `old` to `new` in every table of `conn` with a `machine` column. What a machine that
/// had the name `new` before left there goes where both can't be.
pub(super) fn rename_rows(conn: &Connection, old: &str, new: &str) -> rusqlite::Result<()> {
    let tables: Vec<String> = conn
        .prepare(
            "SELECT m.name FROM sqlite_master m, pragma_table_info(m.name) c
             WHERE m.type = 'table' AND c.name = 'machine'",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for t in tables {
        conn.execute(
            &format!("UPDATE OR REPLACE \"{t}\" SET machine = ?2 WHERE machine = ?1"),
            params![old, new],
        )?;
    }
    Ok(())
}

impl FleetState {
    /// Call machine `old` `new` from now on. What the owner has left to do, a line each.
    pub fn rename_machine(&self, old: &str, new: &str) -> Result<Vec<String>, RenameError> {
        {
            let mut moves = self.moves();
            let mut removals = self.removals();
            // Its agent would report between the two, under a name the registry doesn't have.
            let mut registry = self.registry();
            // The other machine's agent knows it by its name until the move is done.
            if moves.moving(old) {
                return Err(RenameError::Moving(old.into()));
            }
            self.auth.rename_machine(old, new)?;
            registry.rename_machine(old, new);
            // Written again below, where a failure is told.
            let _ = moves.rename_machine(old, new);
            let _ = removals.rename_machine(old, new);
            registry.set_moves(moves.overlay(std::time::SystemTime::now()));
            // Last: whose session is whose goes by the moves.
            registry.sweep_peers(Instant::now());
        }
        let mut left = self.follow_rename(old, new);
        for m in self.registry().shells_only_from(old) {
            left.push(format!(
                "{m} takes shells from {old} by name: put {new} into [shell] allow_from in its agent.toml"
            ));
        }
        Ok(left)
    }

    /// Finish the renames a server that stopped was at.
    pub(super) fn finish_renames(&self) {
        match self.auth.unfinished_renames() {
            Ok(names) => {
                let live = self.auth.active_names(super::auth::Role::Machine);
                for (old, new) in names {
                    // What goes by the old name now may be another machine's.
                    if !live.as_ref().is_ok_and(|l| !l.contains(&old)) {
                        tracing::warn!(
                            old,
                            new,
                            "not all took the new name, and the old one is in use again"
                        );
                        if live.is_ok() {
                            // Nor at a later start, once that machine is gone.
                            let _ = self.auth.rename_finished(&old, &new);
                        }
                        continue;
                    }
                    self.registry().rename_machine(&old, &new);
                    self.follow_rename(&old, &new);
                }
            }
            Err(e) => tracing::warn!("reading unfinished machine renames failed: {e:#}"),
        }
    }

    /// Bring everything but the registry from `old` to `new`; may run again. What didn't work.
    fn follow_rename(&self, old: &str, new: &str) -> Vec<String> {
        let mut failed = Vec::new();
        let mut did = |what: &str, r: anyhow::Result<()>| {
            if let Err(e) = r {
                tracing::warn!(old, new, "renaming a machine: {what}: {e:#}");
                failed.push(format!("{what} still has the name {old}: {e:#}"));
            }
        };
        self.settings.pairings.lock().rename_machine(old, new);
        {
            let mut moves = self.moves();
            did("the record of moves", moves.rename_machine(old, new));
            let overlay = moves.overlay(std::time::SystemTime::now());
            self.registry().set_moves(overlay);
        }
        let removals = self.removals().rename_machine(old, new);
        did("removals.json", removals);
        if let Some(s) = &self.sync {
            did("sync.db", s.rename_machine(old, new));
        }
        if let Some(m) = &self.mcp {
            did("mcp.db", m.rename_machine(old, new));
        }
        if let Some(paths) = &self.settings.config {
            did(
                "config.toml",
                weights::rename_machine(paths, old, new).map(|changed| {
                    if changed {
                        self.reread_config();
                    }
                }),
            );
        }
        self.versions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rename_machine(old, new);
        self.rollout().rename_machine(old, new);
        if let Some(u) = &self.uploads {
            u.rename_machine(old, new);
        }
        if let Some(dir) = &self.settings.known_dir {
            // Or a machine that is offline now would be gone after a restart in the next seconds.
            let known = self.registry().known(Instant::now());
            let saved = serde_json::to_vec(&known)
                .map_err(anyhow::Error::from)
                .and_then(|b| {
                    let path = dir.join(super::KNOWN_FILE);
                    Ok(crate::fsutil::atomic_write_relaxed(&path, &b, 0o600)?)
                });
            did("sessions.json", saved);
        }
        // Tried again at the next start.
        if failed.is_empty() {
            if let Err(e) = self.auth.rename_finished(old, new) {
                tracing::warn!("noting a machine's rename as finished failed: {e:#}");
            }
        }
        self.bump();
        failed
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::SystemTime;

    use super::super::auth::{CodeTrust, FleetAuth, JoinCode, Role, JOIN_TTL};
    use super::super::moves::MoveRecord;
    use super::super::Settings;
    use super::*;
    use crate::config::Paths;
    use crate::fleet::proto::{
        Activity, ActivityKind, Automated, FleetSession, MachineReport, MoveStep, SessionInfo,
    };

    fn server(dir: &Path) -> Arc<FleetState> {
        let paths = Paths::under(dir);
        let on = || Some(dir.to_path_buf());
        let settings = Settings {
            fleet_db: Some(dir.join("fleet.db")),
            config: Some(paths),
            sync_dir: on(),
            mcp_dir: on(),
            update_dir: on(),
            moves_dir: on(),
            known_dir: on(),
            ..Settings::default()
        };
        FleetState::new(FleetAuth::open(&dir.join("fleet.db")).unwrap(), settings)
    }

    fn join(st: &FleetState, name: &str) -> String {
        let code = st
            .auth
            .create_join_code(
                Role::Machine,
                name,
                JOIN_TTL,
                "https://x",
                CodeTrust::System,
            )
            .unwrap();
        let code = JoinCode::decode(&code).unwrap().code;
        st.auth.redeem(&code).unwrap().0
    }

    /// `name` lists a pinned session and one that sleeps until its schedule wakes it.
    fn report(st: &FleetState, name: &str) {
        let scheduled = SessionInfo {
            session_id: "s-cron".into(),
            activity: Some(Activity {
                kind: ActivityKind::Scheduled,
                label: "next wake-up daily 08:17".into(),
                wake: Some("17 8 * * *".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let pinned = SessionInfo {
            session_id: "s-pin".into(),
            pinned: true,
            ..Default::default()
        };
        let r = MachineReport {
            machine: name.into(),
            pooltime_version: Some("1.0.0".into()),
            capabilities: vec![crate::fleet::proto::capability::STOP.into()],
            sessions: vec![scheduled, pinned],
            ..Default::default()
        };
        st.record_versions(name, &r);
        st.registry().report(name, r, Instant::now());
        st.settle_pins().unwrap();
    }

    fn moved(id: &str, from: &str, to: &str, step: MoveStep) -> MoveRecord {
        let now = SystemTime::now();
        let mut r = MoveRecord::new(
            id.into(),
            format!("s-{id}"),
            from.into(),
            to.into(),
            false,
            "n".into(),
            None,
            None,
            None,
            now,
        );
        r.state = step;
        r.committed_at = (step == MoveStep::Done).then_some(now);
        r
    }

    fn row(st: &FleetState, id: &str) -> FleetSession {
        let snap = st.snapshot();
        let mut all = snap.sessions.into_iter().chain(snap.offline_sessions);
        all.find(|s| s.info.session_id == id).unwrap()
    }

    fn check_all_is_renamed(st: &FleetState, dir: &Path) {
        let sync = st.sync.as_ref().unwrap();
        assert!(sync.may_adopt_secrets("mac-1").unwrap());
        assert!(!sync.may_adopt_secrets("mini-1").unwrap());
        assert!(sync.secrets_for("mac-1").unwrap().contains_key("ONLY_IT"));
        assert!(sync.secrets_for("mini-11").unwrap().contains_key("ONLY_IT"));
        assert!(!sync.secrets_for("mini-1").unwrap().contains_key("ONLY_IT"));
        let mcp = &st.mcp.as_ref().unwrap().store;
        assert!(mcp.may_adopt("mac-1", "p").unwrap());
        assert!(!mcp.may_adopt("mini-1", "p").unwrap());
        let m = st.moves().get("m1").unwrap().clone();
        assert_eq!((m.from.as_str(), m.to.as_str()), ("mac-1", "other"));
        let versions = super::super::update::read_versions(dir);
        assert!(versions.contains_key("mac-1") && !versions.contains_key("mini-1"));
        let config = std::fs::read_to_string(dir.join("config.toml")).unwrap();
        assert!(config.contains("[fleet.machines.mac-1.cleanup]\nold_days = 1"));
        assert!(config.contains("[fleet.machines.mini-11.cleanup]"));
        assert!(!config.contains("mini-1."), "{config}");
        let tag = row(st, "s-cron").info.automated.unwrap();
        assert!(tag.repeats);
    }

    /// A server that keeps something of machine `mini-1` in each of its files.
    fn known(dir: &Path) -> (Arc<FleetState>, String) {
        let config = "# mine\n[fleet.machines.mini-1.cleanup]\nold_days = 1\n\n\
                      [fleet.machines.mini-11.cleanup]\nold_days = 9\n";
        std::fs::write(dir.join("config.toml"), config).unwrap();
        let st = server(dir);
        let token = join(&st, "mini-1");
        report(&st, "mini-1");
        let tag = Automated {
            repeats: true,
            ..Default::default()
        };
        st.tag("s-cron", Some(tag)).unwrap();
        let sync = st.sync.as_ref().unwrap();
        sync.allow_secret_adopter("mini-1", true, 1).unwrap();
        let only = ["mini-1".to_owned(), "mini-11".to_owned()];
        sync.set_secret("ONLY_IT", "v", &only, 1).unwrap();
        let mcp = &st.mcp.as_ref().unwrap().store;
        mcp.allow_adopter("mini-1", Some("p"), true).unwrap();
        let done = moved("m1", "mini-1", "other", MoveStep::Done);
        st.moves().put(done).unwrap();
        (st, token)
    }

    #[tokio::test]
    async fn a_renamed_machine_keeps_its_cleanup_times() {
        let d = tempfile::tempdir().unwrap();
        let (st, token) = known(d.path());
        let says = |m: &str| st.cleanup_times(m).map(|t| t.to_string());
        // Left by a machine that had the new name before.
        let paths = Paths::under(d.path());
        let left = [("unclaimed_hours".to_owned(), Some(7))];
        super::super::machines::write_cleanup(&paths, "mac-1", &left).unwrap();
        st.reread_config();
        assert_eq!(says("mini-1").as_deref(), Some("old_days=1"));
        st.auth.rename_machine("mini-1", "mac-1").unwrap();
        // The file still has the old name: the machine keeps what it last heard.
        assert_eq!(says("mac-1"), None);
        assert_eq!(says("other").as_deref(), Some(""));
        // Moved, but something else still has to follow: they can be cleared all the same.
        assert!(weights::rename_machine(&paths, "mini-1", "mac-1").unwrap());
        st.reread_config();
        assert_eq!(says("mac-1").as_deref(), Some("old_days=1"));
        let set = |v| {
            let change = [("old_days".to_owned(), v)];
            super::super::machines::write_cleanup(&paths, "mac-1", &change).unwrap();
            st.reread_config();
        };
        set(None);
        assert_eq!(says("mac-1").as_deref(), Some(""));
        set(Some(1));
        assert!(st.follow_rename("mini-1", "mac-1").is_empty());
        assert_eq!(says("mac-1").as_deref(), Some("old_days=1"));
        assert_eq!(says("mini-11").as_deref(), Some("old_days=9"));
        // Its agent goes by the old name until it has read the new one.
        let r = MachineReport {
            machine: "mini-1".into(),
            ..Default::default()
        };
        let req = axum::http::Request::post("/fleet/v1/report")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .header(
                crate::fleet::proto::VERSION_HEADER,
                crate::fleet::proto::PROTOCOL_VERSION,
            )
            .body(axum::body::Body::from(serde_json::to_vec(&r).unwrap()))
            .unwrap();
        let app = super::super::router(st.clone());
        let resp = tower::ServiceExt::oneshot(app, req).await.unwrap();
        let body = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        let answer: crate::fleet::proto::ReportAnswer = serde_json::from_slice(&body).unwrap();
        assert_eq!(answer.machine.as_deref(), Some("mac-1"));
        assert_eq!(answer.cleanup.unwrap().to_string(), "old_days=1");
    }

    #[test]
    fn everything_known_of_a_machine_goes_with_its_new_name() {
        let d = tempfile::tempdir().unwrap();
        let (st, token) = known(d.path());
        let key = st.auth.issue_proxy_key("mini-1").unwrap();
        let pins = st.registry().pin_order().to_vec();
        assert_eq!(pins, ["s-pin"]);

        assert_eq!(
            st.rename_machine("mini-1", "mac-1").unwrap(),
            [""; 0],
            "nothing is left to do"
        );
        // At once, before its agent has said a word.
        for id in ["s-cron", "s-pin"] {
            assert_eq!(row(&st, id).machine, "mac-1");
        }
        assert_eq!(st.auth.verify(&token).unwrap().name, "mac-1");
        assert_eq!(st.auth.proxy_key_owner(&key).as_deref(), Some("mac-1"));
        check_all_is_renamed(&st, d.path());

        // After a restart, with the machine offline.
        drop(st);
        let st = server(d.path());
        assert_eq!(st.registry().pin_order(), pins);
        let s = row(&st, "s-cron");
        assert_eq!(s.machine, "mac-1");
        assert_eq!(s.info.activity.unwrap().wake.as_deref(), Some("17 8 * * *"));
        assert!(!st.forget_revoked(), "it is a live machine");
        check_all_is_renamed(&st, d.path());
    }

    #[test]
    fn a_rename_cut_short_is_finished_at_the_next_start() {
        let d = tempfile::tempdir().unwrap();
        let (st, _) = known(d.path());
        let known = serde_json::to_vec(&st.registry().known(Instant::now())).unwrap();
        std::fs::write(d.path().join(super::super::KNOWN_FILE), known).unwrap();
        // The server stops right after the name changed in fleet.db.
        st.auth.rename_machine("mini-1", "mac-1").unwrap();
        drop(st);
        let st = server(d.path());
        assert_eq!(row(&st, "s-pin").machine, "mac-1");
        check_all_is_renamed(&st, d.path());
        assert!(st.auth.unfinished_renames().unwrap().is_empty());
    }

    #[test]
    fn a_rename_that_cannot_be_is_refused_and_changes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let (st, token) = known(d.path());
        join(&st, "mini-2");
        let no = |old: &str, new: &str| st.rename_machine(old, new).unwrap_err();
        assert!(matches!(no("mini-1", "mini-2"), RenameError::Taken(_)));
        assert!(matches!(no("nobody", "mac-1"), RenameError::Unknown(_)));
        for bad in ["mini-1", "", "a b", "../x", "x.pooltime"] {
            assert!(matches!(no("mini-1", bad), RenameError::Bad(_)), "{bad}");
        }
        for (from, to) in [("mini-1", "mini-2"), ("mini-2", "mini-1")] {
            let on_its_way = moved("m2", from, to, MoveStep::Requested);
            st.moves().put(on_its_way).unwrap();
            assert!(matches!(no("mini-1", "mac-1"), RenameError::Moving(_)));
        }
        assert_eq!(st.auth.verify(&token).unwrap().name, "mini-1");
        assert_eq!(row(&st, "s-pin").machine, "mini-1");
        // A machine that left gives its name free.
        st.moves()
            .put(moved("m2", "mini-1", "mini-2", MoveStep::Failed))
            .unwrap();
        st.auth.revoke("mini-2").unwrap();
        st.rename_machine("mini-1", "mini-2").unwrap();
        assert_eq!(st.auth.verify(&token).unwrap().name, "mini-2");
    }

    #[test]
    fn a_machine_is_known_by_each_name_it_had_and_no_other_machine_by_them() {
        let d = tempfile::tempdir().unwrap();
        let st = server(d.path());
        join(&st, "a");
        st.rename_machine("a", "b").unwrap();
        st.rename_machine("b", "c").unwrap();
        // Its agent was off all the time and still says `a`.
        assert!(st.auth.was_named("c", "a") && st.auth.was_named("c", "b"));
        // Another gets the name that came free, and then one of its own.
        join(&st, "a");
        assert!(!st.auth.was_named("a", "c"));
        st.rename_machine("a", "z").unwrap();
        assert!(st.auth.was_named("z", "a") && st.auth.was_named("c", "a"));
        assert!(!st.auth.was_named("z", "b"));
        // And back again.
        st.rename_machine("c", "a").unwrap();
        assert!(st.auth.was_named("a", "b") && !st.auth.was_named("a", "a"));
    }

    #[test]
    fn a_machine_that_takes_shells_by_the_old_name_is_named() {
        let d = tempfile::tempdir().unwrap();
        let st = server(d.path());
        join(&st, "mini-1");
        join(&st, "mini-2");
        let r = MachineReport {
            ssh_allow_from: vec!["mini-1".into()],
            ..Default::default()
        };
        st.registry().report("mini-2", r, Instant::now());
        let left = st.rename_machine("mini-1", "mac-1").unwrap();
        assert!(
            left.len() == 1 && left[0].starts_with("mini-2 "),
            "{left:?}"
        );
    }

    #[test]
    fn open_connections_outlast_a_rename_also_in_a_pool_that_handed_over() {
        use super::super::tunnel::{Kind, Pairings};
        let d = tempfile::tempdir().unwrap();
        let st = server(d.path());
        join(&st, "mini-1");
        join(&st, "laptop");
        let now = Instant::now();
        // The pool before this one: nobody tells it of the rename.
        let before = Pairings::default();
        for p in [&before, &st.settings.pairings] {
            let mut t = p.lock();
            t.grant("machine laptop", "mini-1", Kind::Ssh, now).unwrap();
            t.grant("machine mini-1", "laptop", Kind::Ssh, now).unwrap();
        }
        st.rename_machine("mini-1", "mac-1").unwrap();
        assert_eq!(before.close_revoked(&st.auth), 0);
        assert_eq!(st.close_revoked_pairings(), 0);
        let mut t = st.settings.pairings.lock();
        let id = t.grant("machine laptop", "mac-1", Kind::Ssh, now).unwrap();
        t.remove(&id);
        drop(t);
        // The machine leaves.
        st.auth.revoke("mac-1").unwrap();
        assert_eq!(before.close_revoked(&st.auth), 2);
        assert_eq!(st.close_revoked_pairings(), 2);
        // A name in use again, and revoked, keeps nothing open.
        join(&st, "a");
        st.rename_machine("a", "b").unwrap();
        assert_eq!(st.auth.former_names().unwrap(), ["a"]);
        join(&st, "a");
        st.auth.revoke("a").unwrap();
        assert!(st.auth.former_names().unwrap().is_empty());
        // Also when it got the name by a rename itself.
        for m in ["c", "e"] {
            join(&st, m);
        }
        st.rename_machine("c", "d").unwrap();
        st.rename_machine("e", "c").unwrap();
        st.auth.revoke("c").unwrap();
        assert_eq!(st.auth.former_names().unwrap(), [""; 0]);
    }

    #[test]
    fn an_unfinished_rename_never_takes_from_the_machine_that_has_the_name_now() {
        let d = tempfile::tempdir().unwrap();
        let (st, _) = known(d.path());
        st.auth.rename_machine("mini-1", "mac-1").unwrap();
        join(&st, "mini-1");
        drop(st);
        let st = server(d.path());
        let only = |m: &str| st.sync.as_ref().unwrap().secrets_for(m).unwrap();
        assert!(only("mini-1").contains_key("ONLY_IT"));
        assert!(!only("mac-1").contains_key("ONLY_IT"));
        // Nor once that machine has left.
        st.auth.revoke("mini-1").unwrap();
        drop(st);
        let st = server(d.path());
        let its = st.sync.as_ref().unwrap().secrets_for("mac-1").unwrap();
        assert!(!its.contains_key("ONLY_IT"));
    }

    #[test]
    fn a_rename_that_could_not_be_written_is_told_and_tried_again() {
        let d = tempfile::tempdir().unwrap();
        let (st, _) = known(d.path());
        // A folder where the file goes: nothing can be written there.
        let file = d.path().join("moves.json");
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        let left = st.rename_machine("mini-1", "mac-1").unwrap();
        assert!(left.len() == 1 && left[0].contains("moves"), "{left:?}");
        assert_eq!(st.moves().get("m1").unwrap().from, "mac-1");
        let unfinished = st.auth.unfinished_renames().unwrap();
        assert_eq!(unfinished, [("mini-1".to_owned(), "mac-1".to_owned())]);
        std::fs::remove_dir(&file).unwrap();
        st.finish_renames();
        assert!(st.auth.unfinished_renames().unwrap().is_empty());
        let kept = std::fs::read_to_string(&file).unwrap();
        assert!(kept.contains("mac-1") && !kept.contains("mini-1"));
    }

    #[test]
    fn the_folder_a_machine_syncs_goes_from_the_others_with_its_old_name() {
        use crate::fleet::sync::{encode, sha256_hex};
        let d = tempfile::tempdir().unwrap();
        let st = server(d.path());
        join(&st, "mini-1");
        join(&st, "mini-11");
        let sync = st.sync.as_ref().unwrap();
        for m in ["mini-1", "mini-11"] {
            let change = crate::fleet::proto::SyncChange {
                path: format!("machines/{m}/marketplaces.json"),
                sha256: sha256_hex(b"{}"),
                body: encode(b"{}"),
                ..Default::default()
            };
            sync.push("p", m, &[change], 1).unwrap();
        }
        let since = sync.since("p", 0, 100).unwrap().seq;
        st.rename_machine("mini-1", "mac-1").unwrap();
        let now = sync.since("p", since, 100).unwrap().files;
        let gone: Vec<_> = now.iter().map(|f| (f.path.as_str(), f.deleted)).collect();
        assert_eq!(gone, [("machines/mini-1/marketplaces.json", true)]);
    }

    #[test]
    fn what_waits_for_the_machine_goes_on_waiting() {
        let d = tempfile::tempdir().unwrap();
        let st = server(d.path());
        join(&st, "mini-1");
        report(&st, "mini-1");
        let command = crate::fleet::proto::Command::Stop {
            session_id: "s-pin".into(),
        };
        let (id, mut rx) = st
            .registry()
            .enqueue("mini-1", command, Instant::now())
            .unwrap();
        st.rename_machine("mini-1", "mac-1").unwrap();
        let mut reg = st.registry();
        assert_eq!(reg.take_commands("mac-1").len(), 1);
        drop(reg);
        assert!(st.complete("mac-1", &id, Default::default()));
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn a_session_removed_while_its_machine_was_away_is_still_removed_there() {
        let d = tempfile::tempdir().unwrap();
        let (st, _) = known(d.path());
        let away = Instant::now() + std::time::Duration::from_secs(3600);
        st.remove_unreachable("s-pin", away).unwrap().unwrap();
        st.rename_machine("mini-1", "mac-1").unwrap();
        let kept = std::fs::read_to_string(d.path().join("removals.json")).unwrap();
        assert!(kept.contains("mac-1") && !kept.contains("mini-1"), "{kept}");
        assert!(st.removals().ids().contains("s-pin"));
    }
}
