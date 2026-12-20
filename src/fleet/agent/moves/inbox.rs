//! A target's inbox: where a source's rsync over fleet SSH ([`super::ship`]) puts a moved
//! session's files, `<agent folder>/moves/<move id>.in/`, in the pack's layout without its
//! manifest (`code.bundle`, `ignored/…`, `conversation/…`, `home/…`, `memory/…`, `rules/…`),
//! before the target hears of the move. `pooltime agent move-inbox` makes it ([`open`]). The
//! unpack checks it against the manifest the pack brought and takes it whole as its unpack folder
//! ([`take`]); a restart in between puts it back ([`put_back`]), so the unpack carries on as
//! after a pack's download. An inbox no move claims goes after a day ([`prune`]).

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{bail, Context, Result};

use super::pack::{allowed, carried_mode, Sent};
use super::{clean_rel, DIR};

/// The inbox's extension beside the move's record.
pub const EXT: &str = "in";
/// Written into an inbox once it is checked, just before it becomes the unpack folder.
const TAKEN: &str = ".taken";
/// The most an inbox may hold (twice what a source sends, [`super::ship::RSYNC_MAX`]: files may
/// grow after they were picked).
pub const INBOX_MAX: u64 = 2 * super::ship::RSYNC_MAX;
/// An inbox no move record names is removed once it is this old.
pub const ORPHAN_AFTER: Duration = Duration::from_secs(24 * 3600);

/// Move `id`'s inbox in the agent's folder `state_dir`.
pub fn path(state_dir: &Path, id: &str) -> PathBuf {
    state_dir.join(DIR).join(format!("{id}.{EXT}"))
}

/// Make move `id`'s inbox in the agent's folder `state_dir` (0700, empty: what an earlier send
/// left goes, as the files to send may have changed since; rsync tried again within one send
/// picks up where it was) and return its path. Refused for a move this agent has a record of:
/// it unpacks (or gave up) already, so files sent now would go nowhere.
pub fn open(state_dir: &Path, id: &str) -> Result<PathBuf> {
    if !crate::fleet::proto::valid_move_id(id) {
        bail!("not a move id");
    }
    let dir = state_dir.join(DIR);
    if dir.join(format!("{id}.json")).exists() {
        bail!("this machine has heard of move {id} already; its files can't come now");
    }
    crate::fleet::tls::create_private_dir(&dir)?;
    let inbox = path(state_dir, id);
    match std::fs::symlink_metadata(&inbox) {
        Ok(m) if m.is_dir() => {
            std::fs::remove_dir_all(&inbox).context("emptying the move's inbox")?
        }
        Ok(_) => bail!("the move's inbox is not a folder"),
        Err(_) => {}
    }
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&inbox)
        .context("making the move's inbox")?;
    crate::fsutil::ensure_mode(&inbox, 0o700).context("making the move's inbox")?;
    Ok(inbox)
}

/// A take cut off by a restart left the inbox as the unpack folder `dir` (marked taken):
/// put it back where it was, so it is taken again. Anything else in `dir` is left to the unpack
/// (which removes it).
pub fn put_back(dir: &Path, inbox: &Path) {
    if dir.join(TAKEN).is_file() && !inbox.exists() {
        if let Err(e) = std::fs::rename(dir, inbox) {
            tracing::warn!("putting a move's inbox back: {e}");
        }
    }
}

/// What [`check`] found in an inbox.
#[derive(Debug, Default, PartialEq, Eq)]
struct Found {
    files: u64,
    bytes: u64,
}

/// Check the inbox: every entry a folder or a plain file at one of the pack's places (no link,
/// no `..`, nothing outside them), within `max` bytes, and give each file the mode a pack
/// gives it: an ignored file and a home folder's, memory's or rules' file keeps its own (less
/// group/other write), the conversation and the bundle are 0600. Its own `manifest.json` and
/// mark are left out.
fn check(inbox: &Path, max: u64) -> Result<Found> {
    let mut found = Found::default();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let at = inbox.join(&rel);
        let entries = std::fs::read_dir(&at).context("reading the move's inbox")?;
        for e in entries {
            let e = e.context("reading the move's inbox")?;
            let name = rel.join(e.file_name());
            if rel.as_os_str().is_empty()
                && (name.as_os_str() == "manifest.json" || name.as_os_str() == TAKEN)
            {
                continue;
            }
            let meta = std::fs::symlink_metadata(e.path()).context("reading the move's inbox")?;
            if !clean_rel(&name) {
                bail!("the files sent over ssh have an odd name");
            }
            if meta.is_dir() {
                stack.push(name);
                continue;
            }
            if !meta.is_file() {
                bail!("the files sent over ssh have an entry that is not a plain file");
            }
            if !allowed(&name) {
                bail!("the files sent over ssh have an entry outside the pack's folders");
            }
            found.files += 1;
            found.bytes += meta.len();
            if found.bytes > max {
                bail!(
                    "the files sent over ssh come to more than {}",
                    super::ship::size_word(max)
                );
            }
            let keeps_mode = matches!(
                name.components()
                    .next()
                    .and_then(|c| c.as_os_str().to_str()),
                Some("ignored" | "home" | "memory" | "rules")
            );
            let mode = if keeps_mode {
                carried_mode(meta.permissions().mode())
            } else {
                0o600
            };
            if meta.permissions().mode() & 0o7777 != mode {
                std::fs::set_permissions(e.path(), std::fs::Permissions::from_mode(mode))
                    .context("taking the files sent over ssh")?;
            }
        }
    }
    Ok(found)
}

/// Take the inbox as the unpack folder `dir`, which holds the pack's manifest (and nothing
/// else): check it ([`check`]) against what the source says it sent, put the manifest in it,
/// then put it in `dir`'s place. A restart at any point leaves either the inbox or a `dir`
/// marked taken ([`put_back`]).
pub fn take(inbox: &Path, dir: &Path, sent: &Sent) -> Result<()> {
    take_capped(inbox, dir, sent, INBOX_MAX)
}

fn take_capped(inbox: &Path, dir: &Path, sent: &Sent, max: u64) -> Result<()> {
    match std::fs::symlink_metadata(inbox) {
        Ok(m) if m.is_dir() => {}
        _ => bail!("the files sent over ssh are not here (no inbox for the move)"),
    }
    let found = check(inbox, max)?;
    if found.files != sent.files {
        bail!(
            "the files sent over ssh are not all here ({} of {})",
            found.files,
            sent.files
        );
    }
    std::fs::copy(dir.join("manifest.json"), inbox.join("manifest.json"))
        .context("taking the files sent over ssh")?;
    crate::fsutil::atomic_write(&inbox.join(TAKEN), b"", 0o600)
        .context("taking the files sent over ssh")?;
    std::fs::remove_dir_all(dir).context("taking the files sent over ssh")?;
    std::fs::rename(inbox, dir).context("taking the files sent over ssh")
}

/// What a folder to remove is renamed to first ([`tomb`]): `<name>.dead-<n>`.
const TOMB: &str = ".dead-";

/// Rename the folder `p` out of the way (`<p>.dead-<n>`) and answer its new path, to remove
/// later (no lock held): a move that comes for the old name now gets a fresh one. `None` when it
/// is not there.
pub(super) fn tomb(p: &Path) -> Option<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    std::fs::symlink_metadata(p).ok()?;
    let mut name = p.file_name()?.to_os_string();
    name.push(format!(
        "{TOMB}{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let to = p.with_file_name(name);
    std::fs::rename(p, &to).ok().map(|()| to)
}

/// The inboxes in the agent's folder `state_dir` that no move held here names (`held`) and
/// that are older than [`ORPHAN_AFTER`] at `now` (a source that sent its files and then failed
/// before the target heard of the move), each renamed out of the way ([`tomb`]) for the caller
/// to remove once it holds no lock; and what an earlier removal left of its tombs.
pub fn orphans(state_dir: &Path, held: &dyn Fn(&str) -> bool, now: SystemTime) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(state_dir.join(DIR)) else {
        return out;
    };
    for e in entries.flatten() {
        let p = e.path();
        if e.file_name().to_string_lossy().contains(TOMB) {
            out.push(p);
            continue;
        }
        if p.extension().is_none_or(|x| x != EXT) {
            continue;
        }
        let Some(id) = p.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !crate::fleet::proto::valid_move_id(id) || held(id) {
            continue;
        }
        let old = std::fs::symlink_metadata(&p)
            .and_then(|m| m.modified())
            .is_ok_and(|t| now.duration_since(t).unwrap_or_default() > ORPHAN_AFTER);
        if old {
            out.extend(tomb(&p));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "m0123456789abcdef";

    fn put(p: &Path, body: &[u8], mode: u32) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    /// An inbox as an rsync leaves it, and the unpack folder with the pack's manifest.
    fn sent(state: &Path) -> (PathBuf, PathBuf) {
        let inbox = open(state, ID).unwrap();
        put(&inbox.join("code.bundle"), b"bundle", 0o644);
        put(&inbox.join("ignored/run.sh"), b"#!/bin/sh\n", 0o775);
        put(&inbox.join("ignored/notes/plan.md"), b"plan", 0o644);
        put(&inbox.join("conversation/projects/s.jsonl"), b"{}\n", 0o644);
        put(&inbox.join("home/.app/state.json"), b"{}", 0o640);
        let dir = state.join(DIR).join(format!("{ID}.d"));
        put(&dir.join("manifest.json"), b"{\"v\":1}", 0o600);
        (inbox, dir)
    }

    #[test]
    fn an_inbox_is_made_private_once_and_refused_for_a_known_move() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path();
        let inbox = open(state, ID).unwrap();
        assert_eq!(inbox, state.join("moves").join(format!("{ID}.in")));
        assert_eq!(mode(&inbox), 0o700);
        assert_eq!(mode(&state.join("moves")), 0o700);
        // Again (a send after an agent restart): the same folder, emptied.
        put(&inbox.join("home/.app/x"), b"x", 0o600);
        assert_eq!(open(state, ID).unwrap(), inbox);
        assert_eq!(std::fs::read_dir(&inbox).unwrap().count(), 0);
        assert_eq!(mode(&inbox), 0o700);
        for bad in ["", "../m0123456789abcdef", "m0123", "mABCDEF0123456789"] {
            assert!(open(state, bad).is_err(), "{bad:?}");
        }
        // Heard of here already: refused.
        let other = "m00000000000000ff";
        std::fs::write(state.join("moves").join(format!("{other}.json")), "{}").unwrap();
        let e = open(state, other).unwrap_err();
        assert!(e.to_string().contains("heard of"), "{e}");
        assert!(!path(state, other).exists());
    }

    #[test]
    fn a_checked_inbox_becomes_the_unpack_folder_with_pack_modes() {
        let tmp = tempfile::tempdir().unwrap();
        let (inbox, dir) = sent(tmp.path());
        take(&inbox, &dir, &Sent { files: 5, bytes: 0 }).unwrap();
        assert!(!inbox.exists());
        assert_eq!(
            std::fs::read(dir.join("manifest.json")).unwrap(),
            b"{\"v\":1}"
        );
        assert_eq!(std::fs::read(dir.join("code.bundle")).unwrap(), b"bundle");
        // As a pack gives them: ignored and home files keep theirs less group/other write, the
        // conversation and the bundle are 0600.
        assert_eq!(mode(&dir.join("ignored/run.sh")), 0o755);
        assert_eq!(mode(&dir.join("ignored/notes/plan.md")), 0o644);
        assert_eq!(mode(&dir.join("home/.app/state.json")), 0o640);
        assert_eq!(mode(&dir.join("conversation/projects/s.jsonl")), 0o600);
        assert_eq!(mode(&dir.join("code.bundle")), 0o600);
    }

    #[test]
    fn a_take_cut_off_is_put_back_and_taken_again() {
        let tmp = tempfile::tempdir().unwrap();
        let (inbox, dir) = sent(tmp.path());
        let s = Sent { files: 5, bytes: 0 };
        take(&inbox, &dir, &s).unwrap();
        // A restart before the manifest was kept: the unpack folder goes back to the inbox…
        put_back(&dir, &inbox);
        assert!(inbox.join("code.bundle").is_file() && !dir.exists());
        // …the pack is read again into a fresh folder, and the inbox taken again.
        put(&dir.join("manifest.json"), b"{\"v\":1}", 0o600);
        take(&inbox, &dir, &s).unwrap();
        assert!(dir.join("ignored/run.sh").is_file());
        // An unpack folder from a pack (not marked) is never moved.
        let plain = tmp.path().join("plain.d");
        put(&plain.join("manifest.json"), b"{}", 0o600);
        let other = tmp.path().join("other.in");
        put_back(&plain, &other);
        assert!(plain.is_dir() && !other.exists());
    }

    #[test]
    fn an_inbox_short_of_files_or_with_odd_entries_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let (inbox, dir) = sent(tmp.path());
        let e = take(&inbox, &dir, &Sent { files: 6, bytes: 0 }).unwrap_err();
        assert!(e.to_string().contains("5 of 6"), "{e}");
        assert!(inbox.is_dir() && dir.join("manifest.json").is_file());

        std::os::unix::fs::symlink("/etc/hosts", inbox.join("ignored/link")).unwrap();
        let e = take(&inbox, &dir, &Sent { files: 6, bytes: 0 }).unwrap_err();
        assert!(e.to_string().contains("not a plain file"), "{e}");
        std::fs::remove_file(inbox.join("ignored/link")).unwrap();

        put(&inbox.join("elsewhere/x"), b"x", 0o600);
        let e = take(&inbox, &dir, &Sent { files: 6, bytes: 0 }).unwrap_err();
        assert!(e.to_string().contains("outside"), "{e}");
        std::fs::remove_dir_all(inbox.join("elsewhere")).unwrap();

        // A key in a home folder never comes this way (secrets come from Deploy).
        put(&inbox.join("home/.app/id_ed25519"), b"k", 0o600);
        let e = take(&inbox, &dir, &Sent { files: 6, bytes: 0 }).unwrap_err();
        assert!(e.to_string().contains("outside"), "{e}");
        std::fs::remove_file(inbox.join("home/.app/id_ed25519")).unwrap();

        let e = take_capped(&inbox, &dir, &Sent { files: 5, bytes: 0 }, 8).unwrap_err();
        assert!(e.to_string().contains("more than"), "{e}");

        let e = take(&tmp.path().join("none.in"), &dir, &Sent::default()).unwrap_err();
        assert!(e.to_string().contains("not here"), "{e}");
    }

    #[test]
    fn orphan_inboxes_go_after_a_day() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path();
        let held = "m00000000000000aa";
        let orphan = "m00000000000000bb";
        for id in [held, orphan] {
            open(state, id).unwrap();
        }
        let now = SystemTime::now();
        assert!(
            orphans(state, &|id| id == held, now).is_empty(),
            "a fresh one stays"
        );
        let later = orphans(state, &|id| id == held, now + ORPHAN_AFTER * 2);
        // Renamed out of the way at once: a move coming for it now gets a fresh inbox.
        assert_eq!(later.len(), 1);
        assert!(!path(state, orphan).exists() && later[0].is_dir());
        assert!(later[0]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(&format!("{orphan}.in.dead-")));
        let fresh = open(state, orphan).unwrap();
        assert!(fresh.is_dir() && fresh != later[0]);
        assert!(path(state, held).is_dir());
        // A tomb an earlier removal left (the agent stopped first) is found again.
        assert_eq!(orphans(state, &|_| true, now), later);
    }
}
