//! The target's side of a moved session's dependencies ([`super::deps`]): the carried home
//! folders, project memory and rules merged in (a newer copy here is kept; one replaced is
//! backed up for an abort), the session's secrets restored from Bitwarden's Deploy collection
//! where it expects them (never copied over the fleet), and what is missing here (build output,
//! toolchains) said in the resume note.
//!
//! Secrets are checked before anything is unpacked: one missing from Deploy fails the move
//! before its commit, naming what is missing (never a value) and the one command that adds it
//! from the source machine.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use super::deps::{folder_of, Deps};
use super::{clean_rel, create_dirs};
use crate::fleet::agent::files::sensitive;
use crate::secrets::{envfile, file_item_name, Entries, Secret, DEPLOY};

/// What restoring wrote here, so an abort undoes it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Written {
    /// Files made by the move (none was there).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub created: Vec<PathBuf>,
    /// Files replaced by the session's newer copy, and where the old one is kept.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replaced: Vec<(PathBuf, PathBuf)>,
    /// Env files the move added keys to (in a block marked with the move's id).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_merged: Vec<PathBuf>,
    /// Carried files left because this machine's copy is newer.
    #[serde(default)]
    pub kept_newer: usize,
    /// Secret files restored, keys restored (by file), for the note.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_files: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_keys: Vec<(PathBuf, Vec<String>)>,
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

/// A home-relative path a move may write: a file in a folder [`folder_of`] carries (or, for a
/// `secret`, an env file directly in the home folder), not [`sensitive`] unless `secret`.
fn home_dest(home: &Path, rel: &Path, secret: bool) -> Result<PathBuf> {
    let single = rel.components().count() == 1;
    let top_env = single
        && secret
        && rel
            .file_name()
            .is_some_and(|n| envfile::env_name(&n.to_string_lossy()));
    if !top_env && (single || folder_of(rel).is_err()) {
        bail!("~/{} is not a place a move writes", rel.display());
    }
    if !secret && sensitive(rel) {
        bail!(
            "~/{} is a sensitive file; a move never carries it",
            rel.display()
        );
    }
    safe_dest(home, rel)
}

/// Copy `from` to `to` (mode `mode`, its modification time kept) through a temporary file
/// beside it.
fn copy_file(from: &Path, to: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let name = to.file_name().context("a file without a name")?;
    let tmp = to.with_file_name(format!(".{}.pooltime-move", name.to_string_lossy()));
    let _ = std::fs::remove_file(&tmp);
    let res = (|| -> Result<()> {
        std::fs::copy(from, &tmp)?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
        if let Ok(t) = std::fs::metadata(from).and_then(|m| m.modified()) {
            std::fs::File::options()
                .write(true)
                .open(&tmp)?
                .set_modified(t)?;
        }
        std::fs::rename(&tmp, to)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Merge the files `rels` from `src` into `dest` (each made with [`safe_dest`] or `place`): a
/// missing one is written, the same one left, one older here replaced (the old copy kept in
/// `backup`), one newer here kept. Recorded in `w` as it goes.
fn merge_files(
    src: &Path,
    rels: &[PathBuf],
    place: &dyn Fn(&Path) -> Result<PathBuf>,
    backup: &Path,
    w: &mut Written,
) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for rel in rels {
        let from = src.join(rel);
        let Ok(fm) = std::fs::metadata(&from) else {
            continue;
        };
        let to = place(rel)?;
        let mode = super::pack::carried_mode(fm.permissions().mode());
        match std::fs::symlink_metadata(&to) {
            Ok(tm) if tm.is_file() => {
                if std::fs::read(&to).ok() == std::fs::read(&from).ok() {
                    continue;
                }
                let newer_here = match (tm.modified(), fm.modified()) {
                    (Ok(t), Ok(f)) => t >= f,
                    _ => true,
                };
                if newer_here {
                    w.kept_newer += 1;
                    continue;
                }
                crate::fsutil::create_private_dir(backup).context("keeping a replaced file")?;
                let keep = backup.join(w.replaced.len().to_string());
                copy_file(&to, &keep, 0o600).context("keeping a replaced file")?;
                copy_file(&from, &to, mode).context("writing a carried file")?;
                w.replaced.push((to, keep));
            }
            Ok(_) => bail!("{} is not a file here; not replaced", to.display()),
            Err(_) => {
                if let Some(parent) = to.parent() {
                    create_dirs(parent)?;
                }
                copy_file(&from, &to, mode).context("writing a carried file")?;
                w.created.push(to);
            }
        }
    }
    Ok(())
}

/// Where the carried parts go.
pub struct Dests<'a> {
    pub home: &'a Path,
    /// The project memory folder here.
    pub memory: &'a Path,
    /// The profile's folder here.
    pub cfg: &'a Path,
}

/// Merge the pack's `home/`, `memory/` and `rules/` (unpacked in `dir`) in.
pub fn merge_carried(
    deps: &Deps,
    dir: &Path,
    to: &Dests<'_>,
    backup: &Path,
    w: &mut Written,
) -> Result<()> {
    merge_files(
        &dir.join("home"),
        &deps.home_files,
        &|rel| home_dest(to.home, rel, false),
        backup,
        w,
    )?;
    merge_files(
        &dir.join("memory"),
        &deps.memory,
        &|rel| safe_dest(to.memory, rel),
        backup,
        w,
    )?;
    let rules = to.cfg.join("rules");
    merge_files(
        &dir.join("rules"),
        &deps.rules,
        &|rel| safe_dest(&rules, rel),
        backup,
        w,
    )
}

/// The secrets to write here, read from Deploy (held in memory only).
#[derive(Default)]
pub struct SecretPlan {
    files: Vec<(PathBuf, PathBuf, Secret)>,
    env: Vec<(PathBuf, PathBuf, BTreeMap<String, Secret>)>,
    /// Env files to make, empty, so sourcing them works (the session needs none of their keys
    /// that this machine lacks).
    empty_env: Vec<PathBuf>,
}

/// What a move says when the Deploy collection lacks what the session needs, and the command
/// that adds it on the source.
fn missing_message(files: &[PathBuf], keys: &[(PathBuf, Vec<String>)], from: &str) -> String {
    let mut what = Vec::new();
    let mut cmd = format!("pooltime secrets add {DEPLOY}");
    for (path, names) in keys {
        what.push(format!("{} (from ~/{})", names.join(", "), path.display()));
        cmd.push_str(&format!(
            " --env '~/{}:{}'",
            path.display(),
            names.join(",")
        ));
    }
    for f in files {
        what.push(format!("file ~/{}", f.display()));
        cmd.push_str(&format!(" --file '~/{}'", f.display()));
    }
    format!(
        "the session needs secrets that are not in Bitwarden's {DEPLOY} collection: {}. \
         Nothing was copied, and the session stays on {from}. On {from}, unlock your Bitwarden \
         (export BW_SESSION=\"$(bw unlock --raw)\") and run: {cmd} ; then move the session \
         again",
        what.join("; ")
    )
}

/// Check that every secret the session needs is here already or in Deploy (read with `read`,
/// only when one is needed), and hold the ones to write. Missing ones fail with
/// [`missing_message`].
pub fn plan_secrets(
    deps: &Deps,
    home: &Path,
    from: &str,
    read: &dyn Fn() -> Result<Entries>,
) -> Result<SecretPlan> {
    let mut need_files = Vec::new();
    for rel in &deps.secret_files {
        let to = home_dest(home, rel, true)?;
        if std::fs::symlink_metadata(&to).is_err() {
            need_files.push((rel.clone(), to));
        }
    }
    let mut need_keys = Vec::new();
    let mut empty_env = Vec::new();
    for e in &deps.env_files {
        let to = home_dest(home, &e.path, true)?;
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
            need_keys.push((e.path.clone(), to, lacking));
        } else if std::fs::symlink_metadata(&to).is_err() {
            empty_env.push(to);
        }
    }
    let mut plan = SecretPlan {
        empty_env,
        ..SecretPlan::default()
    };
    if need_files.is_empty() && need_keys.is_empty() {
        return Ok(plan);
    }
    let entries = read().map_err(|e| {
        anyhow!(
            "the session needs secrets from Bitwarden's {DEPLOY} collection, and reading it here \
             failed: {e:#}. Nothing was copied, and the session stays on {from}"
        )
    })?;
    let mut miss_files = Vec::new();
    for (rel, to) in need_files {
        match entries.files.get(&file_item_name(&rel)) {
            Some(v) => plan.files.push((rel, to, v.clone())),
            None => miss_files.push(rel),
        }
    }
    let mut miss_keys = Vec::new();
    for (rel, to, names) in need_keys {
        let (got, lack): (Vec<String>, Vec<String>) = names
            .into_iter()
            .partition(|n| entries.keys.get(n).is_some());
        if !lack.is_empty() {
            miss_keys.push((rel.clone(), lack));
        }
        let values: BTreeMap<String, Secret> = got
            .into_iter()
            .filter_map(|n| entries.keys.get(&n).cloned().map(|v| (n, v)))
            .collect();
        plan.env.push((rel, to, values));
    }
    if !miss_files.is_empty() || !miss_keys.is_empty() {
        bail!("{}", missing_message(&miss_files, &miss_keys, from));
    }
    Ok(plan)
}

/// Write the planned secrets (files 0600, env keys merged into their file, 0600), recorded in
/// `w`. No value is ever logged.
pub fn write_secrets(plan: SecretPlan, tag: &str, w: &mut Written) -> Result<()> {
    for (rel, to, b64) in plan.files {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64.expose().trim())
            .map_err(|_| anyhow!("Deploy's item for ~/{} is not base64", rel.display()))?;
        if let Some(parent) = to.parent() {
            create_dirs(parent)?;
        }
        crate::fsutil::atomic_write(&to, &bytes, 0o600)
            .with_context(|| format!("restoring ~/{}", rel.display()))?;
        w.created.push(to);
        w.secret_files.push(rel);
    }
    for (rel, to, values) in plan.env {
        let existing = std::fs::read_to_string(&to).ok();
        let (added, text) = envfile::merge(existing.as_deref(), &values, tag);
        let Some(text) = text else { continue };
        if let Some(parent) = to.parent() {
            create_dirs(parent)?;
        }
        crate::fsutil::atomic_write(&to, text.as_bytes(), 0o600)
            .with_context(|| format!("restoring keys into ~/{}", rel.display()))?;
        if existing.is_some() {
            w.env_merged.push(to);
        } else {
            w.created.push(to);
        }
        w.env_keys.push((rel, added));
    }
    for to in plan.empty_env {
        if let Some(parent) = to.parent() {
            create_dirs(parent)?;
        }
        crate::fsutil::atomic_write(&to, b"", 0o600).context("making an env file")?;
        w.created.push(to);
    }
    Ok(())
}

/// Undo what `w` says the move wrote here (`tag`: the move's id).
pub fn undo(w: &Written, tag: &str) {
    for f in &w.created {
        let _ = std::fs::remove_file(f);
    }
    for (to, keep) in &w.replaced {
        let _ = std::fs::rename(keep, to);
    }
    for f in &w.env_merged {
        if let Some(text) = std::fs::read_to_string(f)
            .ok()
            .and_then(|t| envfile::unmerge(&t, tag))
        {
            let _ = crate::fsutil::atomic_write(f, text.as_bytes(), 0o600);
        }
    }
}

/// Whether the toolchain `name` ([`super::deps::TOOLCHAINS`]) is installed here, looking for
/// its programs on `PATH` and where Homebrew and SDK managers put them. On macOS `/usr/bin`'s
/// `java` and `python3` are stand-ins that need a JDK or the command line tools.
pub fn toolchain_here(name: &str) -> bool {
    let Some((_, _, programs)) = super::deps::TOOLCHAINS.iter().find(|(n, _, _)| *n == name) else {
        return true;
    };
    let home = crate::config::home_dir().unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    dirs.extend(
        [
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/usr/bin",
            "/bin",
            "/opt/homebrew/opt/openjdk/bin",
            "/usr/local/opt/openjdk/bin",
        ]
        .map(PathBuf::from),
    );
    dirs.push(home.join(".sdkman/candidates/java/current/bin"));
    dirs.push(home.join(".local/bin"));
    let mac = cfg!(target_os = "macos");
    programs.iter().any(|p| {
        if *p == "java" {
            if std::env::var_os("JAVA_HOME")
                .is_some_and(|j| Path::new(&j).join("bin/java").is_file())
            {
                return true;
            }
            if mac
                && Path::new("/Library/Java/JavaVirtualMachines")
                    .read_dir()
                    .is_ok_and(|mut d| d.next().is_some())
            {
                return true;
            }
        }
        dirs.iter().any(|d| {
            let f = d.join(p);
            let stand_in = mac && d == Path::new("/usr/bin") && (*p == "java" || *p == "python3");
            if stand_in && *p == "python3" {
                return f.is_file()
                    && Path::new("/Library/Developer/CommandLineTools/usr/bin/python3").is_file();
            }
            !stand_in && f.is_file()
        })
    })
}

/// What the resume note says about the session's dependencies: what came with it, what was
/// restored from Deploy, and what is missing here.
pub fn note(
    deps: &Deps,
    w: &Written,
    from: &str,
    missing_tools: &[PathBuf],
    missing_toolchains: &[String],
) -> String {
    let mut s = String::new();
    let mut carried: Vec<String> = deps
        .folders
        .iter()
        .map(|f| format!("`~/{}/` ({} files)", f.path.display(), f.files))
        .collect();
    if !deps.memory.is_empty() {
        carried.push("your project memory".into());
    }
    if !deps.rules.is_empty() {
        carried.push("the profile's rules".into());
    }
    if !carried.is_empty() {
        s.push_str(&format!(
            " These came with you from {from}, at the same paths: {}.",
            carried.join(", ")
        ));
        if w.kept_newer > 0 {
            s.push_str(&format!(
                " {} file{} newer on this machine {} kept.",
                w.kept_newer,
                if w.kept_newer == 1 { "" } else { "s" },
                if w.kept_newer == 1 { "was" } else { "were" }
            ));
        }
    }
    let mut restored: Vec<String> = w
        .secret_files
        .iter()
        .map(|f| format!("`~/{}`", f.display()))
        .collect();
    restored.extend(
        w.env_keys
            .iter()
            .filter(|(_, k)| !k.is_empty())
            .map(|(f, k)| format!("{} in `~/{}`", k.join(", "), f.display())),
    );
    if !restored.is_empty() {
        s.push_str(&format!(
            " Restored from Bitwarden's {DEPLOY} collection, where you had them: {}.",
            restored.join("; ")
        ));
    }
    if !deps.not_carried.is_empty() {
        let list: Vec<String> = deps
            .not_carried
            .iter()
            .take(5)
            .map(|k| format!("`{}` ({})", k.path, k.why))
            .collect();
        s.push_str(&format!(
            " Not carried, still on {from}: {}.",
            list.join(", ")
        ));
    }
    if !missing_tools.is_empty() {
        let list: Vec<String> = missing_tools
            .iter()
            .map(|t| format!("`{}`", t.display()))
            .collect();
        s.push_str(&format!(
            " Build output you ran is not here yet (rebuild it before you use it): {}.",
            list.join(", ")
        ));
    }
    if !missing_toolchains.is_empty() {
        s.push_str(&format!(
            " Not installed on this machine, and needed by your commands: {} (ask the owner to \
             install it).",
            missing_toolchains.join(", ")
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::agent::moves::deps::EnvNeed;
    use std::os::unix::fs::PermissionsExt;

    fn put(p: &Path, body: &[u8]) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    fn deps() -> Deps {
        Deps {
            secret_files: vec![".st/signing".into()],
            env_files: vec![EnvNeed {
                path: ".infra.env".into(),
                keys: vec!["A".into(), "B".into()],
            }],
            ..Deps::default()
        }
    }

    #[test]
    fn missing_secrets_stop_the_move_naming_only_names() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        put(&home.join(".infra.env"), b"export A=here\nexport OTHER=x\n");
        let read = || {
            Ok(Entries {
                keys: crate::secrets::Keys::from(BTreeMap::from([(
                    "UNRELATED".to_owned(),
                    Secret::new("VALUE-FAKE"),
                )])),
                files: BTreeMap::new(),
            })
        };
        let err = match plan_secrets(&deps(), home, "laptop", &read) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("planned with secrets missing"),
        };
        assert!(
            err.contains("B (from ~/.infra.env); file ~/.st/signing"),
            "{err}"
        );
        assert!(
            err.contains(
                "pooltime secrets add Deploy --env '~/.infra.env:B' --file '~/.st/signing'"
            ),
            "{err}"
        );
        assert!(err.contains("stays on laptop"), "{err}");
        assert!(!err.contains("A,") && !err.contains("VALUE-FAKE") && !err.contains("here"));
        assert!(!home.join(".st/signing").exists());
        // All there already: Deploy is not even read.
        let mut d = deps();
        d.env_files[0].keys = vec!["A".into()];
        d.secret_files.clear();
        let never = || -> Result<Entries> { panic!("read") };
        assert!(plan_secrets(&d, home, "laptop", &never).is_ok());
    }

    #[test]
    fn a_file_secret_is_restored_from_a_fake_bw_and_env_keys_merged() {
        use crate::secrets::{bw::tests::Stub, BwSource, Creds, SecretSource};
        let stub = Stub::new();
        let key = [9u8, 0, 255, 1];
        let b64 = base64::engine::general_purpose::STANDARD.encode(key);
        stub.put(
            "items.json",
            &serde_json::json!([
                {"name": "B", "type": 1, "collectionIds": ["c-deploy"], "login": {"password": "VALUE-B-FAKE"}},
                {"name": "file:~/.st/signing", "type": 2, "collectionIds": ["c-deploy"], "notes": b64},
            ])
            .to_string(),
        );
        let src = BwSource::with_program(
            stub.bw(),
            stub.state(),
            Creds {
                client_id: Secret::new("user.ID-FAKE"),
                client_secret: Secret::new("SECRET-FAKE"),
                password: Secret::new("PW-FAKE"),
            },
        );
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        put(&home.join(".infra.env"), b"export A=here\nexport OTHER=x\n");
        std::fs::set_permissions(
            home.join(".infra.env"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        let read = || src.entries(DEPLOY);
        let plan = plan_secrets(&deps(), home, "laptop", &read).unwrap();
        let mut w = Written::default();
        write_secrets(plan, "m1", &mut w).unwrap();
        let f = home.join(".st/signing");
        assert_eq!(std::fs::read(&f).unwrap(), key);
        assert_eq!(mode(&f), 0o600);
        let env = std::fs::read_to_string(home.join(".infra.env")).unwrap();
        assert!(env.starts_with("export A=here\nexport OTHER=x\n"), "{env}");
        assert!(env.contains("export B=VALUE-B-FAKE\n"), "{env}");
        assert_eq!(mode(&home.join(".infra.env")), 0o600);
        assert_eq!(
            w.env_keys,
            [(PathBuf::from(".infra.env"), vec!["B".to_owned()])]
        );
        let n = note(&deps(), &w, "laptop", &[], &[]);
        assert!(n.contains("`~/.st/signing`; B in `~/.infra.env`"), "{n}");
        assert!(!n.contains("VALUE"));
        // An abort takes it all back out.
        undo(&w, "m1");
        assert!(!f.exists());
        assert_eq!(
            std::fs::read_to_string(home.join(".infra.env")).unwrap(),
            "export A=here\nexport OTHER=x\n"
        );
    }

    #[test]
    fn carried_files_merge_and_never_clobber_newer_ones() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, home) = (tmp.path().join("d"), tmp.path().join("home"));
        let cfg = home.join(".claude-x");
        let mem = cfg.join("projects/-new-path/memory");
        put(&dir.join("home/.st/new.json"), b"new");
        put(&dir.join("home/.st/old-here.json"), b"from source");
        put(&dir.join("home/.st/newer-here.json"), b"from source");
        put(&dir.join("memory/MEMORY.md"), b"- moved note");
        put(&dir.join("rules/r.md"), b"rule");
        put(&home.join(".st/old-here.json"), b"stale");
        put(&home.join(".st/newer-here.json"), b"edited here");
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(home.join(".st/old-here.json"))
            .unwrap()
            .set_modified(past)
            .unwrap();
        std::fs::File::options()
            .write(true)
            .open(dir.join("home/.st/newer-here.json"))
            .unwrap()
            .set_modified(past)
            .unwrap();
        let d = Deps {
            home_files: vec![
                ".st/new.json".into(),
                ".st/old-here.json".into(),
                ".st/newer-here.json".into(),
            ],
            memory: vec!["MEMORY.md".into()],
            rules: vec!["r.md".into()],
            ..Deps::default()
        };
        let mut w = Written::default();
        let backup = tmp.path().join("replaced");
        merge_carried(
            &d,
            &dir,
            &Dests {
                home: &home,
                memory: &mem,
                cfg: &cfg,
            },
            &backup,
            &mut w,
        )
        .unwrap();
        assert_eq!(std::fs::read(home.join(".st/new.json")).unwrap(), b"new");
        assert_eq!(
            std::fs::read(home.join(".st/old-here.json")).unwrap(),
            b"from source"
        );
        assert_eq!(
            std::fs::read(home.join(".st/newer-here.json")).unwrap(),
            b"edited here"
        );
        assert_eq!(
            std::fs::read(mem.join("MEMORY.md")).unwrap(),
            b"- moved note"
        );
        assert_eq!(std::fs::read(cfg.join("rules/r.md")).unwrap(), b"rule");
        assert_eq!(w.kept_newer, 1);
        assert_eq!(w.replaced.len(), 1);
        undo(&w, "m1");
        assert!(!home.join(".st/new.json").exists());
        assert_eq!(
            std::fs::read(home.join(".st/old-here.json")).unwrap(),
            b"stale"
        );
        assert!(!mem.join("MEMORY.md").exists());
    }

    #[test]
    fn nothing_is_written_outside_carried_places_or_through_links() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        for bad in [
            ".ssh/authorized_keys",
            ".zshrc",
            ".claude/settings.json",
            ".pooltime/x",
            "../x",
            ".st/.git/hooks/x",
        ] {
            assert!(home_dest(home, Path::new(bad), false).is_err(), "{bad}");
        }
        assert!(
            home_dest(home, Path::new(".st/id_rsa"), false).is_err(),
            "sensitive, not as a file"
        );
        assert!(home_dest(home, Path::new(".st/id_rsa"), true).is_ok());
        std::fs::create_dir_all(home.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(home.join("elsewhere"), home.join(".st")).unwrap();
        assert!(
            home_dest(home, Path::new(".st/a"), false).is_err(),
            "through a link"
        );
    }
}
