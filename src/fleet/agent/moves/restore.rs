//! The target's side of what a move does not copy but restores: the keys of the env files in the
//! session's checkout, from Bitwarden's Deploy collection (never copied over the fleet). They are
//! checked before they are written: one missing from Deploy fails the move before its commit,
//! naming what is missing (never a value) and the one command that adds it from the source
//! machine. Nothing outside the checkout is written.
//!
//! Every change is written to a [`Journal`] before it is made, so an abort, or an agent restart
//! in the middle, undoes exactly what was done ([`undo_journal`]): files made, files replaced
//! (back with their mode and time), keys merged into env files (out again, the file's mode back),
//! folders made. The work tree's files that go over a checkout that was there already use the
//! same journal ([`super::tree::place`]).

use std::collections::BTreeMap;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::clean_rel;
use super::secrets::EnvNeed;
use crate::secrets::{envfile, valid_name, Entries, Secret, DEPLOY};

/// What restoring did, for the resume note (what it changed is in the [`Journal`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Written {
    /// Files replaced by the session's newer copy (each kept for an abort).
    #[serde(default)]
    pub replaced: usize,
    /// Env files in the session's checkout (relative to it) whose keys were restored, when its
    /// whole work tree moved ([`super::tree`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checkout_env: Vec<(PathBuf, Vec<String>)>,
}

/// One change a restore makes, journaled before it is made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Step {
    /// A folder about to be made.
    Dir { path: PathBuf },
    /// A file about to be made (none was there).
    Created { path: PathBuf },
    /// A file about to be replaced; its old copy (mode and time kept) is at `keep`.
    Replaced { path: PathBuf, keep: PathBuf },
    /// An env file about to get keys merged in (a block marked with the move's id); its mode
    /// before.
    EnvMerged { path: PathBuf, mode: u32 },
    /// A file about to get `text` appended, its length before: only in an older version's
    /// journal (memory index lines), to undo what it did.
    Appended {
        path: PathBuf,
        len: u64,
        text: String,
    },
}

/// The temporary file a write to `to` goes through (fixed, so an undo or the next try removes
/// one a crash left).
fn temp_of(to: &Path) -> PathBuf {
    let name = to
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    to.with_file_name(format!(".{name}.pooltime-move"))
}

/// Write `bytes` to `to` (mode `mode`) through [`temp_of`], synced before the rename.
fn write_file(to: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = temp_of(to);
    let _ = std::fs::remove_file(&tmp);
    let res = (|| -> Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        f.sync_all()?;
        std::fs::rename(&tmp, to)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res.with_context(|| format!("writing {}", to.display()))
}

/// The changes a restore made, one JSON line each, each written (and synced) before its change.
pub struct Journal {
    file: std::fs::File,
}

impl Journal {
    /// The journal at `path` (0600), appended to.
    pub fn open(path: &Path) -> Result<Journal> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(path)
            .context("opening the move's journal")?;
        Ok(Journal { file })
    }

    fn log(&mut self, step: &Step) -> Result<()> {
        let mut line = serde_json::to_vec(step)?;
        line.push(b'\n');
        self.file
            .write_all(&line)
            .and_then(|()| self.file.sync_data())
            .context("writing the move's journal")
    }
}

/// Undo what the journal at `path` says was done (`tag`: the move's id), last change first,
/// then delete it. Nothing there: nothing to do, `true`. When a replaced file could not be put
/// back the journal is kept (and `false` said), so its old copy is not lost.
pub fn undo_journal(path: &Path, tag: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return true;
    };
    let steps: Vec<Step> = text
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let mut ok = true;
    for step in steps.iter().rev() {
        match step {
            Step::Dir { path } => {
                // Only when empty: something else may have put files in it since.
                let _ = std::fs::remove_dir(path);
            }
            Step::Created { path } => {
                let _ = std::fs::remove_file(temp_of(path));
                if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
                    let _ = std::fs::remove_file(path);
                }
            }
            Step::Replaced { path, keep } => {
                let _ = std::fs::remove_file(temp_of(path));
                let _ = std::fs::remove_file(temp_of(keep));
                if keep.is_file() && std::fs::rename(keep, path).is_err() {
                    ok = false;
                }
            }
            Step::EnvMerged { path, mode } => {
                let _ = std::fs::remove_file(temp_of(path));
                match std::fs::read_to_string(path)
                    .ok()
                    .and_then(|t| envfile::unmerge(&t, tag))
                {
                    Some(text) => {
                        if write_file(path, text.as_bytes(), *mode).is_err() {
                            ok = false;
                        }
                    }
                    None => {
                        let _ =
                            std::fs::set_permissions(path, std::fs::Permissions::from_mode(*mode));
                    }
                }
            }
            Step::Appended { path, len, text } => {
                // Only its own lines come out: whatever was added after them stays.
                if let Ok(now) = std::fs::read_to_string(path) {
                    let at = usize::try_from(*len).unwrap_or(usize::MAX);
                    let cut = if now.get(at..).is_some_and(|t| t.starts_with(text.as_str())) {
                        Some(at)
                    } else {
                        now.rfind(text.as_str())
                    };
                    if let Some(at) = cut {
                        let mode = std::fs::metadata(path)
                            .map(|m| m.permissions().mode() & 0o7777)
                            .unwrap_or(0o644);
                        let rest = format!("{}{}", &now[..at], &now[at + text.len()..]);
                        if write_file(path, rest.as_bytes(), mode).is_err() {
                            ok = false;
                        }
                    }
                }
            }
        }
    }
    if ok {
        let _ = std::fs::remove_file(path);
    }
    ok
}

/// What a restore works with.
pub struct Run<'a> {
    pub journal: &'a mut Journal,
    /// Set by an abort: the restore stops before its next file.
    pub cancel: &'a AtomicBool,
    pub written: &'a mut Written,
    /// Where replaced files are kept until the move is done.
    pub backup: &'a Path,
}

impl Run<'_> {
    fn go_on(&self) -> Result<()> {
        if self.cancel.load(Ordering::SeqCst) {
            bail!("the move was aborted");
        }
        Ok(())
    }

    /// Make `dir` and its missing parents (0700), each journaled first.
    fn make_dirs(&mut self, dir: &Path) -> Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        let mut missing = Vec::new();
        let mut at = Some(dir);
        while let Some(d) = at.filter(|d| std::fs::symlink_metadata(d).is_err()) {
            missing.push(d.to_path_buf());
            at = d.parent();
        }
        for d in missing.iter().rev() {
            self.journal.log(&Step::Dir { path: d.clone() })?;
            match std::fs::DirBuilder::new().mode(0o700).create(d) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e).with_context(|| format!("creating {}", d.display())),
            }
        }
        Ok(())
    }

    /// Make the file `to` (none is there) as a copy of `from`, mode `mode`.
    pub(super) fn create_copy(&mut self, from: &Path, to: &Path, mode: u32) -> Result<()> {
        if let Some(parent) = to.parent() {
            self.make_dirs(parent)?;
        }
        self.journal.log(&Step::Created {
            path: to.to_path_buf(),
        })?;
        copy_file(from, to, mode).context("writing a carried file")
    }

    /// Replace the file `to` (its metadata `tm`) with a copy of `from` (mode `mode`), its old
    /// copy kept with its own mode and time.
    pub(super) fn replace(
        &mut self,
        from: &Path,
        to: &Path,
        tm: &std::fs::Metadata,
        mode: u32,
    ) -> Result<()> {
        crate::fsutil::create_private_dir(self.backup).context("keeping a replaced file")?;
        let keep = self.backup.join(self.written.replaced.to_string());
        self.written.replaced += 1;
        self.journal.log(&Step::Replaced {
            path: to.to_path_buf(),
            keep: keep.clone(),
        })?;
        copy_file(to, &keep, tm.permissions().mode() & 0o7777)
            .context("keeping a replaced file")?;
        copy_file(from, to, mode).context("writing a carried file")
    }

    /// Make the file `to` (none is there) with `bytes`, mode `mode`.
    fn create_with(&mut self, to: &Path, bytes: &[u8], mode: u32) -> Result<()> {
        if let Some(parent) = to.parent() {
            self.make_dirs(parent)?;
        }
        self.journal.log(&Step::Created {
            path: to.to_path_buf(),
        })?;
        write_file(to, bytes, mode)
    }
}

/// The path `rel` under `root`, refused when it leaves it, names a `.git` folder, or goes
/// through a link here (which could point anywhere).
pub fn safe_dest(root: &Path, rel: &Path) -> Result<PathBuf> {
    if !clean_rel(rel) || rel.components().any(|c| c.as_os_str() == ".git") {
        bail!("a carried file has a bad path");
    }
    let mut at = root.to_path_buf();
    let n = rel.components().count();
    for (i, c) in rel.components().enumerate() {
        at.push(c);
        match std::fs::symlink_metadata(&at) {
            Ok(m) if m.is_symlink() => bail!("{} is a link here; not written", at.display()),
            Ok(m) if i + 1 < n && !m.is_dir() => bail!("{} is not a folder here", at.display()),
            _ => {}
        }
    }
    Ok(at)
}

/// Copy `from` to `to` (mode `mode`, its modification time kept) through a temporary file
/// beside it.
fn copy_file(from: &Path, to: &Path, mode: u32) -> Result<()> {
    let tmp = temp_of(to);
    let _ = std::fs::remove_file(&tmp);
    let res = (|| -> Result<()> {
        std::fs::copy(from, &tmp)?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
        let f = std::fs::File::options().write(true).open(&tmp)?;
        if let Ok(t) = std::fs::metadata(from).and_then(|m| m.modified()) {
            f.set_modified(t)?;
        }
        f.sync_all()?;
        std::fs::rename(&tmp, to)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// `s` as one shell word (single-quoted when it needs to be).
fn shell_word(s: &str) -> String {
    let plain = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_./:@%+=,-".contains(c));
    if plain {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// The env files of a moved checkout to write ([`plan_checkout_env`]).
#[derive(Default)]
pub struct CheckoutEnv {
    /// Relative to the checkout, where it is, the keys to merge in.
    env: Vec<(PathBuf, PathBuf, BTreeMap<String, Secret>)>,
    /// Env files to make, empty (this machine's copy has every key, or none was named).
    empty: Vec<PathBuf>,
}

impl CheckoutEnv {
    pub fn is_empty(&self) -> bool {
        self.env.is_empty() && self.empty.is_empty()
    }
}

/// Plan the env files of the session's checkout `wt` (`envs`, relative to it; never copied
/// with its work tree): the keys each lacks here, read from Deploy (with `read`, only when one
/// is lacking). A key Deploy doesn't have fails the move, naming it and the one command that adds
/// it from the source machine `from`; nothing is written here.
pub fn plan_checkout_env(
    wt: &Path,
    envs: &[EnvNeed],
    from: &str,
    read: &dyn Fn() -> Result<Entries>,
) -> Result<CheckoutEnv> {
    let mut plan = CheckoutEnv::default();
    let mut need = Vec::new();
    for e in envs {
        if let Some(k) = e.keys.iter().find(|k| !valid_name(k)) {
            tracing::warn!(key = %k, "an env file's key is not a variable name; its keys are not restored");
            continue;
        }
        let to = safe_dest(wt, &e.path)
            .context("an env file of the session's checkout has no place here")?;
        let have = std::fs::read_to_string(&to)
            .map(|t| envfile::names(&t))
            .unwrap_or_default();
        let lacking: Vec<String> = e
            .keys
            .iter()
            .filter(|k| !have.contains(k))
            .cloned()
            .collect();
        if !lacking.is_empty() {
            need.push((e.path.clone(), to, lacking));
        } else if std::fs::symlink_metadata(&to).is_err() {
            plan.empty.push(to);
        }
    }
    if need.is_empty() {
        return Ok(plan);
    }
    let entries = read().map_err(|e| {
        anyhow!(
            "the session's checkout has env files whose keys come from Bitwarden's {DEPLOY} \
             collection, and reading it here failed: {e:#}. Nothing was kept, and the session \
             stays on {from}"
        )
    })?;
    let mut missing = Vec::new();
    for (rel, to, names) in need {
        let (got, lack): (Vec<String>, Vec<String>) = names
            .into_iter()
            .partition(|n| entries.keys.get(n).is_some());
        if !lack.is_empty() {
            missing.push((rel.clone(), lack));
        }
        let values: BTreeMap<String, Secret> = got
            .into_iter()
            .filter_map(|n| entries.keys.get(&n).cloned().map(|v| (n, v)))
            .collect();
        plan.env.push((rel, to, values));
    }
    if !missing.is_empty() {
        let mut what = Vec::new();
        let mut cmd = format!("pooltime secrets add {DEPLOY}");
        for (rel, names) in &missing {
            what.push(format!(
                "{} (from {} in its checkout)",
                names.join(", "),
                rel.display()
            ));
            cmd.push_str(&format!(
                " --env {}",
                shell_word(&format!("{}:{}", rel.display(), names.join(",")))
            ));
        }
        bail!(
            "the session's checkout needs keys that are not in Bitwarden's {DEPLOY} collection: \
             {}. Nothing was kept, and the session stays on {from}. On {from}, unlock your \
             Bitwarden (export BW_SESSION=\"$(bw unlock --raw)\") and run, in the session's \
             checkout: {cmd} ; then move the session again",
            what.join("; ")
        );
    }
    Ok(plan)
}

/// Write the planned env files of the checkout (keys merged in, 0600; or made empty), each
/// change journaled first. No value is ever logged.
pub fn write_checkout_env(plan: CheckoutEnv, tag: &str, run: &mut Run<'_>) -> Result<()> {
    for (rel, to, values) in plan.env {
        run.go_on()?;
        let existing = std::fs::read_to_string(&to).ok();
        let (added, text) = envfile::merge(existing.as_deref(), &values, tag);
        let Some(text) = text else { continue };
        match existing {
            Some(_) => {
                let mode = std::fs::metadata(&to)
                    .map(|m| m.permissions().mode() & 0o7777)
                    .unwrap_or(0o600);
                run.journal.log(&Step::EnvMerged {
                    path: to.clone(),
                    mode,
                })?;
                write_file(&to, text.as_bytes(), 0o600)
                    .with_context(|| format!("restoring keys into {}", rel.display()))?;
            }
            None => run
                .create_with(&to, text.as_bytes(), 0o600)
                .with_context(|| format!("restoring keys into {}", rel.display()))?,
        }
        run.written.checkout_env.push((rel, added));
    }
    for to in plan.empty {
        if std::fs::symlink_metadata(&to).is_err() {
            run.create_with(&to, b"", 0o600)
                .context("making an env file")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(p: &Path, body: &[u8]) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    fn env(path: &str, keys: &[&str]) -> EnvNeed {
        EnvNeed {
            path: path.into(),
            keys: keys.iter().map(|k| (*k).to_owned()).collect(),
        }
    }

    /// A restore's run in `tmp` (its journal at `tmp/j`).
    struct Fixture {
        journal: Journal,
        cancel: AtomicBool,
        written: Written,
        backup: PathBuf,
    }

    impl Fixture {
        fn new(tmp: &Path) -> Fixture {
            let jpath = tmp.join("j");
            Fixture {
                journal: Journal::open(&jpath).unwrap(),
                cancel: AtomicBool::new(false),
                written: Written::default(),
                backup: tmp.join("replaced"),
            }
        }

        fn run(&mut self) -> Run<'_> {
            Run {
                journal: &mut self.journal,
                cancel: &self.cancel,
                written: &mut self.written,
                backup: &self.backup,
            }
        }
    }

    #[test]
    fn missing_keys_stop_the_move_naming_only_names() {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path();
        put(&wt.join("my app/.env"), b"export A=here\nexport OTHER=x\n");
        let read = || {
            Ok(Entries {
                keys: crate::secrets::Keys::from(BTreeMap::from([(
                    "UNRELATED".to_owned(),
                    Secret::new("VALUE-FAKE"),
                )])),
                files: BTreeMap::new(),
            })
        };
        let envs = [env("my app/.env", &["A", "B"])];
        let err = match plan_checkout_env(wt, &envs, "laptop", &read) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("planned with a key missing"),
        };
        assert!(
            err.contains("B (from my app/.env in its checkout)"),
            "{err}"
        );
        assert!(
            err.contains("pooltime secrets add Deploy --env 'my app/.env:B'"),
            "{err}"
        );
        assert!(err.contains("stays on laptop"), "{err}");
        assert!(!err.contains("VALUE-FAKE") && !err.contains("here"));
        // All there already: Deploy is not even read.
        let never = || -> Result<Entries> { panic!("read") };
        let envs = [env("my app/.env", &["A"])];
        assert!(plan_checkout_env(wt, &envs, "laptop", &never)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn a_path_is_quoted_for_the_shell() {
        assert_eq!(shell_word("a/.env:B"), "a/.env:B");
        assert_eq!(shell_word("it's/.env:B"), r"'it'\''s/.env:B'");
    }

    fn fake_bw(
        items: serde_json::Value,
    ) -> (crate::secrets::bw::tests::Stub, crate::secrets::BwSource) {
        use crate::secrets::{bw::tests::Stub, BwSource, Creds};
        let stub = Stub::new();
        stub.put("items.json", &items.to_string());
        let src = BwSource::with_program(
            stub.bw(),
            stub.state(),
            Creds {
                client_id: Secret::new("user.ID-FAKE"),
                client_secret: Secret::new("SECRET-FAKE"),
                password: Secret::new("PW-FAKE"),
            },
        );
        (stub, src)
    }

    #[test]
    fn keys_are_restored_from_a_fake_bw_and_an_undo_puts_back_exactly_what_was_there() {
        use crate::secrets::SecretSource;
        let (_stub, src) = fake_bw(serde_json::json!([
            {"name": "B", "type": 1, "collectionIds": ["c-deploy"], "login": {"password": "VALUE-B-FAKE"}},
        ]));
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path().join("wt");
        // No line end at its end, and readable by others: both come back as they were.
        let before = "export A=here\nexport OTHER=x";
        put(&wt.join(".env"), before.as_bytes());
        std::fs::set_permissions(wt.join(".env"), std::fs::Permissions::from_mode(0o644)).unwrap();
        let envs = [env(".env", &["A", "B"]), env("sub/.env", &["B"])];
        let read = || src.entries(DEPLOY);
        let plan = plan_checkout_env(&wt, &envs, "laptop", &read).unwrap();
        let mut fx = Fixture::new(tmp.path());
        write_checkout_env(plan, "m1", &mut fx.run()).unwrap();
        let text = std::fs::read_to_string(wt.join(".env")).unwrap();
        assert!(
            text.starts_with("export A=here\nexport OTHER=x\n"),
            "{text}"
        );
        assert!(text.contains("export B=VALUE-B-FAKE\n"), "{text}");
        assert_eq!(mode(&wt.join(".env")), 0o600);
        assert_eq!(mode(&wt.join("sub/.env")), 0o600);
        assert_eq!(
            fx.written.checkout_env,
            [
                (PathBuf::from(".env"), vec!["B".to_owned()]),
                (PathBuf::from("sub/.env"), vec!["B".to_owned()])
            ]
        );
        // The journal alone (the record lost, as after a crash) takes it all back out.
        drop(fx);
        let j = tmp.path().join("j");
        assert!(!std::fs::read_to_string(&j).unwrap().contains("VALUE"));
        assert!(undo_journal(&j, "m1"));
        assert_eq!(std::fs::read_to_string(wt.join(".env")).unwrap(), before);
        assert_eq!(mode(&wt.join(".env")), 0o644);
        assert!(!wt.join("sub").exists(), "the folder it made goes too");
        assert!(!j.exists());
    }

    #[test]
    fn an_abort_stops_a_restore_between_files() {
        let tmp = tempfile::tempdir().unwrap();
        let plan = CheckoutEnv {
            env: vec![(
                ".env".into(),
                tmp.path().join(".env"),
                BTreeMap::from([("A".to_owned(), Secret::new("VALUE-A-FAKE"))]),
            )],
            empty: Vec::new(),
        };
        let mut fx = Fixture::new(tmp.path());
        fx.cancel.store(true, Ordering::SeqCst);
        let err = write_checkout_env(plan, "m1", &mut fx.run()).unwrap_err();
        assert!(err.to_string().contains("aborted"), "{err}");
        assert!(!tmp.path().join(".env").exists());
    }

    #[test]
    fn an_undo_cleans_what_a_crash_left_and_keeps_what_it_cannot_put_back() {
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        // A crash mid-write: the journal says the file was to be made, and its temporary file
        // (with the secret's bytes) is there.
        let to = t.join(".st/signing");
        put(&temp_of(&to), b"SECRET-BYTES-FAKE");
        let j = t.join("j");
        let mut journal = Journal::open(&j).unwrap();
        journal.log(&Step::Created { path: to.clone() }).unwrap();
        assert!(undo_journal(&j, "m1"));
        assert!(!temp_of(&to).exists());
        // Lines an older version appended come out, and only them: a line added after them stays.
        let index = t.join("MEMORY.md");
        put(&index, b"- mine\n- carried\n");
        let mut journal = Journal::open(&j).unwrap();
        journal
            .log(&Step::Appended {
                path: index.clone(),
                len: 7,
                text: "- carried\n".into(),
            })
            .unwrap();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&index)
            .unwrap()
            .write_all(b"- added later\n")
            .unwrap();
        assert!(undo_journal(&j, "m1"));
        assert_eq!(
            std::fs::read_to_string(&index).unwrap(),
            "- mine\n- added later\n"
        );
        // A replaced file that can't go back (its folder is gone): the journal and the old copy
        // stay.
        let keep = t.join("replaced/0");
        put(&keep, b"old");
        let mut journal = Journal::open(&j).unwrap();
        journal
            .log(&Step::Replaced {
                path: t.join("gone/x"),
                keep: keep.clone(),
            })
            .unwrap();
        assert!(!undo_journal(&j, "m1"));
        assert!(j.exists() && keep.exists());
    }

    #[test]
    fn nothing_is_written_outside_the_root_or_through_links() {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path().join("wt");
        std::fs::create_dir_all(wt.join("sub")).unwrap();
        for bad in ["../x", "/etc/x", "", "sub/.git/hooks/x"] {
            assert!(safe_dest(&wt, Path::new(bad)).is_err(), "{bad}");
        }
        assert!(safe_dest(&wt, Path::new("sub/new/a")).is_ok());
        std::os::unix::fs::symlink(tmp.path(), wt.join("out")).unwrap();
        assert!(safe_dest(&wt, Path::new("out/a")).is_err());
        let never = || -> Result<Entries> { panic!("read") };
        let envs = [env("out/.env", &["A"])];
        assert!(plan_checkout_env(&wt, &envs, "laptop", &never).is_err());
    }
}
