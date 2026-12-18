//! Config bundles and secrets the server keeps for its agents (`sync.db` beside `fleet.db`).
//!
//! A bundle is a profile's Claude Code config as files (`config/settings.json`, `memory/…`). Every
//! accepted write gets the next value of one counter (`seq`), so an agent asks for what changed
//! since the last write it saw. A write made from an older copy than the server's is a conflict:
//! the newer edit wins and the loser is kept as a file under `sync-conflicts/`. Secrets are
//! environment values handed to every machine; nothing here logs a body or a secret value.

use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use rusqlite::{params, Connection, OptionalExtension};

use crate::fleet::proto::{SyncChange, SyncFile, SyncIndex, SyncOutcome};
use crate::fleet::sync::{self as rules, MAX_FILE_BYTES};

pub const DB_FILE: &str = "sync.db";
pub const CONFLICTS_DIR: &str = "sync-conflicts";

/// Cheap to clone.
#[derive(Clone)]
pub struct SyncStore {
    conn: Arc<Mutex<Connection>>,
    conflicts: PathBuf,
}

/// A secret's name and when it was last set (never its value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretRow {
    pub name: String,
    pub updated_ms: u64,
}

/// A profile's bundle in numbers, for `pooltime server sync`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileSummary {
    pub profile: String,
    pub files: u64,
    pub deleted: u64,
    pub last_ms: u64,
    pub last_machine: String,
}

impl SyncStore {
    /// Open (or make) `sync.db` in `fleet_dir`, 0600, conflict copies beside it.
    pub fn open(fleet_dir: &Path) -> anyhow::Result<SyncStore> {
        crate::fsutil::create_private_dir(fleet_dir)
            .with_context(|| format!("create {}", fleet_dir.display()))?;
        let db = fleet_dir.join(DB_FILE);
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&db)
            .with_context(|| format!("create {}", db.display()))?;
        let conn = Connection::open(&db).with_context(|| format!("open {}", db.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sync_files (
                 profile TEXT NOT NULL,
                 path TEXT NOT NULL,
                 seq INTEGER NOT NULL,
                 sha256 TEXT NOT NULL,
                 edited_ms INTEGER NOT NULL,
                 machine TEXT NOT NULL,
                 exec INTEGER NOT NULL,
                 deleted INTEGER NOT NULL,
                 body BLOB NOT NULL,
                 PRIMARY KEY (profile, path)
             );
             CREATE INDEX IF NOT EXISTS sync_files_seq ON sync_files (profile, seq);
             CREATE TABLE IF NOT EXISTS sync_meta (k TEXT PRIMARY KEY, v INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS secrets (
                 name TEXT PRIMARY KEY,
                 value TEXT NOT NULL,
                 updated_ms INTEGER NOT NULL
             );",
        )?;
        Ok(SyncStore {
            conn: Arc::new(Mutex::new(conn)),
            conflicts: fleet_dir.join(CONFLICTS_DIR),
        })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Every file of `profile` written after `since`, bodies included.
    pub fn since(&self, profile: &str, since: u64) -> anyhow::Result<SyncIndex> {
        let conn = self.conn();
        let seq = current_seq(&conn)?;
        let mut stmt = conn.prepare(
            "SELECT path, seq, sha256, edited_ms, machine, exec, deleted, body FROM sync_files
             WHERE profile = ?1 AND seq > ?2 ORDER BY seq",
        )?;
        let files = stmt
            .query_map(params![profile, since as i64], row_file)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(SyncIndex { seq, files })
    }

    /// Apply `changes` from `machine` in one transaction, one outcome each.
    pub fn push(
        &self,
        profile: &str,
        machine: &str,
        changes: &[SyncChange],
        now_ms: u64,
    ) -> anyhow::Result<Vec<SyncOutcome>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut out = Vec::with_capacity(changes.len());
        let mut copies: Vec<(String, Vec<u8>)> = Vec::new();
        for c in changes {
            out.push(self.push_one(&tx, profile, machine, c, now_ms, &mut copies)?);
        }
        // Conflict copies first: a lost write is on disk before the answer says it was kept.
        for (rel, body) in &copies {
            let at = self.conflicts.join(profile).join(rel);
            if let Some(p) = at.parent() {
                crate::fsutil::create_private_dir(p)?;
            }
            crate::fsutil::atomic_write(&at, body, 0o600)?;
        }
        tx.commit()?;
        Ok(out)
    }

    fn push_one(
        &self,
        tx: &rusqlite::Transaction<'_>,
        profile: &str,
        machine: &str,
        c: &SyncChange,
        now_ms: u64,
        copies: &mut Vec<(String, Vec<u8>)>,
    ) -> anyhow::Result<SyncOutcome> {
        let refuse = |reason: &str| SyncOutcome::Refused {
            path: c.path.clone(),
            reason: reason.to_owned(),
        };
        if !rules::valid_path(&c.path) {
            return Ok(refuse("not a bundle path"));
        }
        if rules::machine_of(&c.path).is_some_and(|m| m != machine) {
            return Ok(refuse("another machine's folder"));
        }
        let body = if c.deleted {
            Vec::new()
        } else {
            match rules::decode(&c.body) {
                Ok(b) => b,
                Err(_) => return Ok(refuse("body is not base64")),
            }
        };
        if body.len() > MAX_FILE_BYTES {
            return Ok(refuse("over 1 MiB"));
        }
        if !c.deleted && rules::sha256_hex(&body) != c.sha256 {
            return Ok(refuse("sha256 does not match the body"));
        }
        let current: Option<(SyncFile, Vec<u8>)> = tx
            .query_row(
                "SELECT path, seq, sha256, edited_ms, machine, exec, deleted, body FROM sync_files
                 WHERE profile = ?1 AND path = ?2",
                params![profile, c.path],
                |r| {
                    let f = row_file(r)?;
                    let raw: Vec<u8> = r.get(7)?;
                    Ok((f, raw))
                },
            )
            .optional()?;
        let cur_seq = current.as_ref().map_or(0, |(f, _)| f.seq);
        let same = current.as_ref().is_some_and(|(f, _)| {
            f.deleted == c.deleted && (c.deleted || (f.sha256 == c.sha256 && f.exec == c.exec))
        });
        if same {
            return Ok(SyncOutcome::Accepted {
                path: c.path.clone(),
                seq: cur_seq,
            });
        }
        // A deletion of a file the server never had (or already deleted) stores nothing.
        if c.deleted && current.as_ref().is_none_or(|(f, _)| f.deleted) {
            return Ok(SyncOutcome::Accepted {
                path: c.path.clone(),
                seq: cur_seq,
            });
        }
        let write = |tx: &rusqlite::Transaction<'_>| -> anyhow::Result<u64> {
            let seq = current_seq(tx)? + 1;
            tx.execute(
                "INSERT INTO sync_meta (k, v) VALUES ('seq', ?1)
                 ON CONFLICT (k) DO UPDATE SET v = excluded.v",
                params![seq as i64],
            )?;
            // A tombstone keeps the last body, so a deletion can be undone from the store.
            let (sha, stored): (String, Vec<u8>) = if c.deleted {
                current
                    .as_ref()
                    .map(|(f, raw)| (f.sha256.clone(), raw.clone()))
                    .unwrap_or_default()
            } else {
                (c.sha256.clone(), body.clone())
            };
            tx.execute(
                "INSERT INTO sync_files
                   (profile, path, seq, sha256, edited_ms, machine, exec, deleted, body)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT (profile, path) DO UPDATE SET
                   seq = excluded.seq, sha256 = excluded.sha256, edited_ms = excluded.edited_ms,
                   machine = excluded.machine, exec = excluded.exec, deleted = excluded.deleted,
                   body = excluded.body",
                params![
                    profile,
                    c.path,
                    seq as i64,
                    sha,
                    c.edited_ms as i64,
                    machine,
                    c.exec,
                    c.deleted,
                    stored
                ],
            )?;
            Ok(seq)
        };
        let Some((cur, cur_body)) = current.as_ref().filter(|_| c.base_seq != cur_seq) else {
            // Made from the server's current copy (or the first copy of a new file).
            let seq = write(tx)?;
            return Ok(SyncOutcome::Accepted {
                path: c.path.clone(),
                seq,
            });
        };
        // Concurrent writes: the newer edit wins (a tie keeps the server's copy) unless forced.
        let incoming_wins = c.force || c.edited_ms > cur.edited_ms;
        let copy_name = |who: &str| {
            format!(
                "{}.{}.{}{}",
                c.path,
                who,
                now_ms,
                if c.deleted && who == machine {
                    ".deleted"
                } else {
                    ""
                }
            )
        };
        if incoming_wins {
            let kept = copy_name(&cur.machine);
            if !cur.deleted {
                copies.push((kept.clone(), cur_body.clone()));
            }
            let seq = write(tx)?;
            Ok(SyncOutcome::Won {
                path: c.path.clone(),
                seq,
                conflict: kept,
            })
        } else {
            let kept = copy_name(machine);
            if !c.deleted {
                copies.push((kept.clone(), body.clone()));
            }
            let mut current = cur.clone();
            current.body = if cur.deleted {
                String::new()
            } else {
                rules::encode(cur_body)
            };
            Ok(SyncOutcome::Lost {
                path: c.path.clone(),
                conflict: kept,
                current,
            })
        }
    }

    /// Profiles with a bundle, in numbers.
    pub fn summary(&self) -> anyhow::Result<Vec<ProfileSummary>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT profile, SUM(deleted = 0), SUM(deleted = 1), MAX(edited_ms),
                    (SELECT machine FROM sync_files f2 WHERE f2.profile = f.profile
                     ORDER BY seq DESC LIMIT 1)
             FROM sync_files f GROUP BY profile ORDER BY profile",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(ProfileSummary {
                    profile: r.get(0)?,
                    files: r.get::<_, i64>(1)? as u64,
                    deleted: r.get::<_, i64>(2)? as u64,
                    last_ms: r.get::<_, i64>(3)? as u64,
                    last_machine: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Conflict copies of `profile` (paths relative to its conflicts folder), oldest first by
    /// name.
    pub fn conflicts(&self, profile: &str) -> Vec<String> {
        let root = self.conflicts.join(profile);
        let mut out = Vec::new();
        walk(&root, &root, &mut out);
        out.sort();
        out
    }

    pub fn conflicts_dir(&self) -> &Path {
        &self.conflicts
    }

    pub fn set_secret(&self, name: &str, value: &str, now_ms: u64) -> anyhow::Result<()> {
        anyhow::ensure!(
            rules::valid_secret_name(name),
            "a secret name is an environment variable name (A-Z, 0-9, _) and not the pool's own key or endpoint"
        );
        anyhow::ensure!(!value.is_empty(), "the value is empty");
        self.conn().execute(
            "INSERT INTO secrets (name, value, updated_ms) VALUES (?1, ?2, ?3)
             ON CONFLICT (name) DO UPDATE SET value = excluded.value,
                                              updated_ms = excluded.updated_ms",
            params![name, value, now_ms as i64],
        )?;
        Ok(())
    }

    pub fn remove_secret(&self, name: &str) -> anyhow::Result<bool> {
        Ok(self
            .conn()
            .execute("DELETE FROM secrets WHERE name = ?1", params![name])?
            > 0)
    }

    pub fn secret_names(&self) -> anyhow::Result<Vec<SecretRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT name, updated_ms FROM secrets ORDER BY name")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(SecretRow {
                    name: r.get(0)?,
                    updated_ms: r.get::<_, i64>(1)? as u64,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Every secret, values included: only for the authenticated machine route.
    pub fn secrets(&self) -> anyhow::Result<std::collections::BTreeMap<String, String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT name, value FROM secrets")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }
}

fn current_seq(conn: &Connection) -> rusqlite::Result<u64> {
    conn.query_row("SELECT v FROM sync_meta WHERE k = 'seq'", [], |r| {
        r.get::<_, i64>(0)
    })
    .optional()
    .map(|v| v.unwrap_or(0) as u64)
}

fn row_file(r: &rusqlite::Row<'_>) -> rusqlite::Result<SyncFile> {
    let deleted: bool = r.get(6)?;
    let body: Vec<u8> = r.get(7)?;
    Ok(SyncFile {
        path: r.get(0)?,
        seq: r.get::<_, i64>(1)? as u64,
        sha256: r.get(2)?,
        edited_ms: r.get::<_, i64>(3)? as u64,
        machine: r.get(4)?,
        exec: r.get(5)?,
        deleted,
        body: if deleted {
            String::new()
        } else {
            rules::encode(&body)
        },
    })
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(root, &p, out);
        } else if let Ok(rel) = p.strip_prefix(root) {
            out.push(rel.to_string_lossy().into_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(path: &str, base: u64, body: &str, edited: u64) -> SyncChange {
        SyncChange {
            path: path.into(),
            base_seq: base,
            sha256: rules::sha256_hex(body.as_bytes()),
            edited_ms: edited,
            body: rules::encode(body.as_bytes()),
            ..Default::default()
        }
    }

    fn seq_of(o: &SyncOutcome) -> u64 {
        match o {
            SyncOutcome::Accepted { seq, .. } | SyncOutcome::Won { seq, .. } => *seq,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn writes_from_the_current_copy_are_accepted_and_listed_since() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::open(dir.path()).unwrap();
        let o = s
            .push("p", "lap", &[change("config/CLAUDE.md", 0, "v1", 10)], 1)
            .unwrap();
        let s1 = seq_of(&o[0]);
        let o = s
            .push("p", "mini", &[change("config/CLAUDE.md", s1, "v2", 20)], 2)
            .unwrap();
        let s2 = seq_of(&o[0]);
        assert!(s2 > s1);
        let idx = s.since("p", s1).unwrap();
        assert_eq!(idx.seq, s2);
        assert_eq!(idx.files.len(), 1);
        assert_eq!(rules::decode(&idx.files[0].body).unwrap(), b"v2");
        assert_eq!(idx.files[0].machine, "mini");
        // Other profiles are apart.
        assert!(s.since("q", 0).unwrap().files.is_empty());
        // The same content again writes nothing.
        let o = s
            .push("p", "lap", &[change("config/CLAUDE.md", s1, "v2", 30)], 3)
            .unwrap();
        assert_eq!(seq_of(&o[0]), s2);
    }

    #[test]
    fn a_concurrent_write_keeps_the_loser_as_a_conflict_copy() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::open(dir.path()).unwrap();
        let o = s
            .push("p", "lap", &[change("config/CLAUDE.md", 0, "v1", 10)], 1)
            .unwrap();
        let base = seq_of(&o[0]);
        s.push(
            "p",
            "mini",
            &[change("config/CLAUDE.md", base, "mini", 30)],
            2,
        )
        .unwrap();
        // The laptop edited earlier than the mini, from the same base: it loses.
        let o = s
            .push(
                "p",
                "lap",
                &[change("config/CLAUDE.md", base, "lap", 20)],
                3,
            )
            .unwrap();
        let SyncOutcome::Lost {
            conflict, current, ..
        } = &o[0]
        else {
            panic!("{o:?}")
        };
        assert_eq!(rules::decode(&current.body).unwrap(), b"mini");
        let kept = dir.path().join(CONFLICTS_DIR).join("p").join(conflict);
        assert_eq!(std::fs::read_to_string(kept).unwrap(), "lap");
        // A newer edit from a stale base wins, and the server's copy is kept.
        let o = s
            .push(
                "p",
                "lap",
                &[change("config/CLAUDE.md", base, "lap2", 40)],
                4,
            )
            .unwrap();
        let SyncOutcome::Won { conflict, .. } = &o[0] else {
            panic!("{o:?}")
        };
        let kept = dir.path().join(CONFLICTS_DIR).join("p").join(conflict);
        assert_eq!(std::fs::read_to_string(kept).unwrap(), "mini");
        assert_eq!(s.conflicts("p").len(), 2);
        // Forced (a seed's first contact): wins even when older.
        let mut c = change("config/CLAUDE.md", 0, "seed", 1);
        c.force = true;
        assert!(matches!(
            s.push("p", "lap", &[c], 5).unwrap()[0],
            SyncOutcome::Won { .. }
        ));
    }

    #[test]
    fn bad_paths_and_other_machines_folders_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::open(dir.path()).unwrap();
        let mut bad_sha = change("config/a", 0, "x", 1);
        bad_sha.sha256 = "00".into();
        let o = s
            .push(
                "p",
                "mini",
                &[
                    change("../etc/passwd", 0, "x", 1),
                    change("machines/lap/marketplaces.json", 0, "{}", 1),
                    change("machines/mini/marketplaces.json", 0, "{}", 1),
                    bad_sha,
                ],
                1,
            )
            .unwrap();
        assert!(matches!(o[0], SyncOutcome::Refused { .. }));
        assert!(matches!(o[1], SyncOutcome::Refused { .. }));
        assert!(matches!(o[2], SyncOutcome::Accepted { .. }));
        assert!(matches!(o[3], SyncOutcome::Refused { .. }));
    }

    #[test]
    fn a_deletion_is_a_tombstone_that_keeps_the_body() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::open(dir.path()).unwrap();
        let base = seq_of(
            &s.push("p", "lap", &[change("memory/k/a.md", 0, "note", 1)], 1)
                .unwrap()[0],
        );
        let del = SyncChange {
            path: "memory/k/a.md".into(),
            base_seq: base,
            deleted: true,
            edited_ms: 2,
            ..Default::default()
        };
        seq_of(&s.push("p", "mini", &[del], 2).unwrap()[0]);
        let f = &s.since("p", base).unwrap().files[0];
        assert!(f.deleted && f.body.is_empty());
        let raw: Vec<u8> = s
            .conn()
            .query_row("SELECT body FROM sync_files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(raw, b"note");
        let s2 = s.summary().unwrap();
        assert_eq!((s2[0].files, s2[0].deleted), (0, 1));
    }

    #[test]
    fn secrets_are_listed_by_name_only() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::open(dir.path()).unwrap();
        s.set_secret("GH_TOKEN", "value-1", 5).unwrap();
        assert!(s.set_secret("ANTHROPIC_AUTH_TOKEN", "x", 5).is_err());
        assert!(s.set_secret("lower", "x", 5).is_err());
        assert!(s.set_secret("EMPTY", "", 5).is_err());
        let names = s.secret_names().unwrap();
        assert_eq!(
            names,
            [SecretRow {
                name: "GH_TOKEN".into(),
                updated_ms: 5
            }]
        );
        assert_eq!(s.secrets().unwrap()["GH_TOKEN"], "value-1");
        assert!(s.remove_secret("GH_TOKEN").unwrap());
        assert!(!s.remove_secret("GH_TOKEN").unwrap());
        // The database file is the owner's alone.
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join(DB_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
