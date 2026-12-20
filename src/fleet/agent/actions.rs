//! What other machines' sessions may do here, and what this machine's sessions may send: the
//! policy for `fleet_fetch` and `fleet_show_app`, as pure functions (the command handlers in the
//! agent call them before touching a file).
//!
//! Serving a file ([`served_file`]) is limited to this machine's repos and repo roots plus
//! `[actions] fetch_roots`, and never reaches credentials. Receiving one ([`destination`]) only
//! ever writes into `.pooltime-fetched/` of a folder in a session's own places, so a compromised
//! machine can't plant hooks or settings into a repo. Sending an app to another machine
//! ([`sent_app`], [`sent_bundle`]) is limited to an `.apk` or an iOS simulator `.app` in a
//! session's own places.

use std::path::{Component, Path, PathBuf};

use super::config::AgentConfig;
use super::files;
use super::uploads::plain_name;
use crate::fleet::proto::{ACTION_FILE_MAX, APP_FILE_MAX};

/// The folder a fetched file lands in, inside the folder the session named.
pub const FETCHED_DIR: &str = ".pooltime-fetched";

/// The file at `path` on this machine (`~` meaning `home`) that a fetch may read, resolved.
///
/// The `[actions] fetch = false` check lives here, so no caller can forget it. The path must be
/// absolute, resolve (links followed) to a regular file of at most [`ACTION_FILE_MAX`] bytes
/// under a repo, a repo root or a `fetch_roots` folder, and be neither a credentials file
/// ([`files::sensitive`]) nor inside a Claude Code folder ([`in_claude_folder`]) or a never-shared hidden folder of home.
/// Errors start `not shared:`, `too big:` or `no such file:`.
pub fn served_file(cfg: &AgentConfig, path: &str, home: Option<&Path>) -> Result<PathBuf, String> {
    if !cfg.actions.fetch {
        return Err(
            "not shared: this machine doesn't serve fleet_fetch ([actions] fetch = false)".into(),
        );
    }
    if home.is_none() {
        return Err("not shared: this machine's home folder is unknown".into());
    }
    let given = files::expand_tilde(path, home);
    if !given.is_absolute() {
        return Err(format!("not shared: {path} is not an absolute path"));
    }
    if files::sensitive(&given) || hidden_private(&given, home) {
        return Err(format!(
            "not shared: {path} is a credentials or settings file"
        ));
    }
    let roots = served_roots(cfg, home);
    let Ok(real) = given.canonicalize() else {
        // Saying "no such file" outside the served folders would tell whether a file exists
        // there: only a path plainly in one (no `.` or `..`) is said to be missing.
        let plain = given
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
        let in_root = plain
            && (files::covered(&roots, &given, home)
                || files::covered(&files::resolved(&roots), &given, home));
        return Err(if in_root {
            format!("no such file: {path}")
        } else {
            not_in_roots(path)
        });
    };
    if files::sensitive(&real) || hidden_private(&real, home) {
        return Err(format!(
            "not shared: {path} is a credentials or settings file"
        ));
    }
    if !files::covered(&files::resolved(&roots), &real, home) {
        return Err(not_in_roots(path));
    }
    let meta = std::fs::metadata(&real).map_err(|_| format!("no such file: {path}"))?;
    if !meta.is_file() {
        return Err(format!("not shared: {path} is not a regular file"));
    }
    if meta.len() > ACTION_FILE_MAX {
        return Err(format!(
            "too big: {path} is {} MiB; the limit is {} MiB",
            meta.len().div_ceil(1 << 20),
            ACTION_FILE_MAX >> 20
        ));
    }
    Ok(real)
}

fn not_in_roots(path: &str) -> String {
    format!(
        "not shared: {path} is not in a repo, repo root or [actions] fetch_roots folder on this machine"
    )
}

/// The folders a fetch may read from: the repos and repo roots plus `[actions] fetch_roots`
/// (`~` meaning `home`). A root that isn't absolute (`.`, `Documents`, or `~/x` with no home)
/// would mean the agent's working folder: ignored.
fn served_roots(cfg: &AgentConfig, home: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = files::repo_roots(cfg);
    roots.extend(
        cfg.actions
            .fetch_roots
            .iter()
            .map(|r| files::expand_tilde(r, home)),
    );
    roots.retain(|r| r.is_absolute());
    roots
}

/// Whether the resolved `p` is in a Claude Code folder (settings, commands, hooks, profiles).
/// Case is ignored, as on macOS's file system.
///
/// - A `.claude*` folder directly in `home` (the `~/.claude*` profiles) always is. With no `home`
///   that can't be told apart from a repo's, so [`served_file`] and [`destination`] refuse
///   everything then.
/// - Anywhere else, only `.claude/worktrees/<name>/` is let through (`<name>` not itself
///   `.claude*`), where Claude Code keeps its git worktrees: those three components are skipped
///   and the rest of the path is checked in turn, so a worktree's own `.claude/commands` still is.
/// - Any other `.claude*` component is (`.claude/commands`, `.claude-x`, …).
fn in_claude_folder(p: &Path, home: Option<&Path>) -> bool {
    let top_is_claude = files::private_top(p, home)
        .and_then(|t| {
            t.file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
        })
        .is_some_and(|n| n.starts_with(".claude"));
    if top_is_claude {
        return true;
    }
    let names: Vec<String> = p
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    let mut i = 0;
    while i < names.len() {
        if names[i] == ".claude"
            && names.get(i + 1).is_some_and(|n| n == "worktrees")
            && names.get(i + 2).is_some_and(|n| !n.starts_with(".claude"))
        {
            i += 3;
            continue;
        }
        if names[i].starts_with(".claude") {
            return true;
        }
        i += 1;
    }
    false
}

/// Whether `p` is in a Claude Code folder ([`in_claude_folder`]), or in a never-shared hidden
/// folder directly in home (`.ssh`, `.config`, `.pooltime`, …), whatever the roots say.
fn hidden_private(p: &Path, home: Option<&Path>) -> bool {
    in_claude_folder(p, home)
        || files::private_top(p, home)
            .and_then(|t| t.file_name().map(|n| n.to_string_lossy().into_owned()))
            .is_some_and(|n| files::never_shared(&n))
}

/// Where a file fetched onto this machine goes: `<to>/.pooltime-fetched` (not created here) and
/// the file's name made plain ([`sanitize_name`]). `to` (`~` meaning `home`) must be an existing
/// folder that, once resolved, lies inside one of `places` (the session places, resolved) and
/// not inside `.git`, a Claude Code folder ([`in_claude_folder`]; a worktree under `.claude/worktrees/` is fine) or a [`files::sensitive`] path.
pub fn destination(
    to: &str,
    places: &[PathBuf],
    name: &str,
    home: Option<&Path>,
) -> Result<(PathBuf, String), String> {
    let name = sanitize_name(name);
    if name.is_empty() {
        return Err("the file has no usable name".into());
    }
    if home.is_none() {
        return Err("not allowed: this machine's home folder is unknown".into());
    }
    let given = files::expand_tilde(to, home);
    if !given.is_absolute() {
        return Err(format!("{to} is not an absolute folder path"));
    }
    let real = given
        .canonicalize()
        .map_err(|_| format!("no folder at {to}"))?;
    if !real.is_dir() {
        return Err(format!("{to} is not a folder"));
    }
    let in_git = real.components().any(|c| match c {
        Component::Normal(n) => n.to_string_lossy().eq_ignore_ascii_case(".git"),
        _ => false,
    });
    if in_git || in_claude_folder(&real, home) || files::sensitive(&real) {
        return Err(format!(
            "{to} is inside .git, a .claude folder or a credentials folder; fetched files never go there"
        ));
    }
    if !files::covered(places, &real, home) {
        return Err(format!(
            "{to} is not in one of this session's folders; fetched files only go into those"
        ));
    }
    // The folder may already be there (a repo can even commit one): only a plain folder is
    // written into, never a link to somewhere else.
    let fetched = real.join(FETCHED_DIR);
    match std::fs::symlink_metadata(&fetched) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => {
            return Err(format!(
                "not allowed: {to}/{FETCHED_DIR} is not a plain folder; fetched files only go into a real folder"
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("can't check {to}/{FETCHED_DIR}: {e}")),
    }
    Ok((fetched, name))
}

/// The app at `path` on this machine (`~` meaning `home`) that a session may send to another
/// machine's emulator (`fleet_show_app`), resolved.
///
/// The path must be absolute and resolve (links followed) to a regular `.apk` file of at most
/// [`APP_FILE_MAX`] bytes inside one of `places` (the session places, resolved), and be neither a
/// credentials file ([`files::sensitive`]) nor inside a Claude Code folder ([`in_claude_folder`])
/// or a never-shared hidden folder of home. Errors start `not sent:`, `too big:` or
/// `no such file:`.
pub fn sent_app(path: &str, places: &[PathBuf], home: Option<&Path>) -> Result<PathBuf, String> {
    if home.is_none() {
        return Err("not sent: this machine's home folder is unknown".into());
    }
    let given = files::expand_tilde(path, home);
    if !given.is_absolute() {
        return Err(format!("not sent: {path} is not an absolute path"));
    }
    if !is_apk(&given) {
        return Err(format!(
            "not sent: {path} is not an .apk (only Android apps can be shown on another machine)"
        ));
    }
    if files::sensitive(&given) || hidden_private(&given, home) {
        return Err(format!(
            "not sent: {path} is in a credentials or settings folder"
        ));
    }
    let not_in_places = || {
        format!("not sent: {path} is not in this session's repo or worktree; build or copy it there first")
    };
    let Ok(real) = given.canonicalize() else {
        // As for a fetch: only a path plainly in a place is said to be missing.
        let plain = given
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
        return Err(if plain && files::covered(places, &given, home) {
            format!("no such file: {path}")
        } else {
            not_in_places()
        });
    };
    if !is_apk(&real) || files::sensitive(&real) || hidden_private(&real, home) {
        return Err(format!(
            "not sent: {path} is not an .apk outside credentials and settings folders"
        ));
    }
    if !files::covered(places, &real, home) {
        return Err(not_in_places());
    }
    let meta = std::fs::metadata(&real).map_err(|_| format!("no such file: {path}"))?;
    if !meta.is_file() {
        return Err(format!("not sent: {path} is not a regular file"));
    }
    if meta.len() > APP_FILE_MAX {
        return Err(too_big_app(path, meta.len()));
    }
    Ok(real)
}

/// The iOS simulator app bundle (a `.app` folder) at `path` on this machine (`~` meaning `home`)
/// that a session may send to another machine's iOS Simulator (`fleet_show_app`), resolved.
///
/// As [`sent_app`] for an `.apk`, but the path must resolve to a folder named `*.app` with an
/// `Info.plist`, and every link inside it must resolve inside it ([`super::ios::check_tree`]), so
/// zipping it sends nothing else. Its size is checked once zipped. Errors start `not sent:` or
/// `no such file:`.
pub fn sent_bundle(path: &str, places: &[PathBuf], home: Option<&Path>) -> Result<PathBuf, String> {
    if home.is_none() {
        return Err("not sent: this machine's home folder is unknown".into());
    }
    let given = files::expand_tilde(path, home);
    if !given.is_absolute() {
        return Err(format!("not sent: {path} is not an absolute path"));
    }
    if !is_bundle(&given) {
        return Err(format!("not sent: {path} is not an .app bundle"));
    }
    if files::sensitive(&given) || hidden_private(&given, home) {
        return Err(format!(
            "not sent: {path} is in a credentials or settings folder"
        ));
    }
    let not_in_places = || {
        format!("not sent: {path} is not in this session's repo or worktree; build or copy it there first")
    };
    let Ok(real) = given.canonicalize() else {
        let plain = given
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
        return Err(if plain && files::covered(places, &given, home) {
            format!("no such file: {path}")
        } else {
            not_in_places()
        });
    };
    if !is_bundle(&real) || files::sensitive(&real) || hidden_private(&real, home) {
        return Err(format!(
            "not sent: {path} is not an .app bundle outside credentials and settings folders"
        ));
    }
    if !files::covered(places, &real, home) {
        return Err(not_in_places());
    }
    if !real.is_dir() {
        return Err(format!("not sent: {path} is not an app bundle (a folder)"));
    }
    if !std::fs::symlink_metadata(real.join("Info.plist")).is_ok_and(|m| m.is_file()) {
        return Err(format!(
            "not sent: {path} has no Info.plist; build the app for the simulator (-sdk iphonesimulator) and give its .app"
        ));
    }
    super::ios::check_tree(&real).map_err(|e| format!("not sent: {e}"))?;
    Ok(real)
}

/// Whether `p`'s name ends in `.app` (any case).
fn is_bundle(p: &Path) -> bool {
    p.extension()
        .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case("app"))
}

/// The refusal of an app of `len` bytes, over [`APP_FILE_MAX`].
pub fn too_big_app(path: &str, len: u64) -> String {
    format!(
        "too big: {path} is {} MiB; the limit is {} MiB",
        len.div_ceil(1 << 20),
        APP_FILE_MAX >> 20
    )
}

/// Whether `p`'s name ends in `.apk` (any case).
fn is_apk(p: &Path) -> bool {
    p.extension()
        .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case("apk"))
}

/// `name` as a plain file name: its last path component, no control characters, no leading dots.
/// Empty when nothing is left.
pub fn sanitize_name(name: &str) -> String {
    plain_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Setup {
        _dir: tempfile::TempDir,
        home: PathBuf,
        cfg: AgentConfig,
    }

    /// A home with `git/` as a repo root, and `git/app` a repo.
    fn setup() -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(home.join("git/app")).unwrap();
        let mut cfg = AgentConfig::new("s".into(), "t".into(), "mini-1".into(), "/c".into());
        cfg.repo_roots = vec![home.join("git").to_string_lossy().into_owned()];
        Setup {
            _dir: dir,
            home,
            cfg,
        }
    }

    fn write(path: &Path, text: &str) -> String {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn fetch(s: &Setup, path: &str) -> Result<PathBuf, String> {
        served_file(&s.cfg, path, Some(&s.home))
    }

    #[test]
    fn a_file_in_a_repo_or_fetch_root_is_served() {
        let mut s = setup();
        let p = write(&s.home.join("git/app/notes.txt"), "hi");
        assert_eq!(fetch(&s, &p).unwrap(), s.home.join("git/app/notes.txt"));
        let q = write(&s.home.join("Documents/spec.pdf"), "pdf");
        assert!(fetch(&s, &q).unwrap_err().starts_with("not shared:"));
        s.cfg.actions.fetch_roots = vec!["~/Documents".into()];
        assert_eq!(fetch(&s, &q).unwrap(), s.home.join("Documents/spec.pdf"));
        // `~` in the request means this machine's home too.
        assert_eq!(
            fetch(&s, "~/Documents/spec.pdf").unwrap(),
            s.home.join("Documents/spec.pdf")
        );
    }

    #[test]
    fn a_file_outside_shared_roots_is_not_shared() {
        let s = setup();
        let p = write(&s.home.join("other/x.txt"), "x");
        let err = fetch(&s, &p).unwrap_err();
        assert!(err.starts_with("not shared:"), "{err}");
        let err = fetch(&s, "git/app/notes.txt").unwrap_err();
        assert!(
            err.starts_with("not shared:") && err.contains("absolute"),
            "{err}"
        );
        // A folder is not a file.
        let err = fetch(&s, &s.home.join("git/app").to_string_lossy()).unwrap_err();
        assert!(err.starts_with("not shared:"), "{err}");
    }

    #[test]
    fn a_missing_file_is_named() {
        let s = setup();
        let p = s
            .home
            .join("git/app/gone.txt")
            .to_string_lossy()
            .into_owned();
        let err = fetch(&s, &p).unwrap_err();
        assert!(err.starts_with("no such file:"), "{err}");
    }

    #[test]
    fn a_missing_file_outside_the_roots_is_not_shared_like_one_that_exists() {
        let s = setup();
        write(&s.home.join("other/there.txt"), "x");
        for name in [
            "other/there.txt",
            "other/gone.txt",
            "git/app/../../other/gone.txt",
        ] {
            let p = s.home.join(name).to_string_lossy().into_owned();
            let err = fetch(&s, &p).unwrap_err();
            assert!(err.starts_with("not shared:"), "{name}: {err}");
        }
    }

    #[test]
    fn a_symlink_out_of_a_shared_root_is_refused() {
        let s = setup();
        let secret = write(&s.home.join("other/x.txt"), "x");
        let link = s.home.join("git/app/link.txt");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        let err = fetch(&s, &link.to_string_lossy()).unwrap_err();
        assert!(err.starts_with("not shared:"), "{err}");
        // A link that stays inside the root is fine.
        let inner = write(&s.home.join("git/app/inner.txt"), "i");
        let ok = s.home.join("git/app/ok.txt");
        std::os::unix::fs::symlink(&inner, &ok).unwrap();
        assert_eq!(fetch(&s, &ok.to_string_lossy()).unwrap(), Path::new(&inner));
    }

    #[test]
    fn credentials_in_a_repo_are_never_served() {
        let s = setup();
        for name in [".env", "id_rsa", "deploy/server.pem", ".ssh/config"] {
            let p = write(&s.home.join("git/app").join(name), "secret");
            let err = fetch(&s, &p).unwrap_err();
            assert!(err.starts_with("not shared:"), "{name}: {err}");
        }
        // Claude's own folders in a repo, and the never-shared hidden folders of home, even when
        // a fetch root names them.
        let c = write(&s.home.join("git/app/.claude/settings.json"), "{}");
        assert!(fetch(&s, &c).unwrap_err().starts_with("not shared:"));
        let mut s = s;
        s.cfg.actions.fetch_roots = vec!["~/.config/tool".into(), "~/.claude-work".into()];
        for p in [
            write(&s.home.join(".config/tool/a.toml"), "a"),
            write(&s.home.join(".claude-work/projects/a.jsonl"), "a"),
        ] {
            let err = fetch(&s, &p).unwrap_err();
            assert!(err.starts_with("not shared:"), "{err}");
        }
    }

    #[test]
    fn a_relative_fetch_root_is_ignored() {
        let mut s = setup();
        // The tests run in the crate's folder: a `.` or `src` root would serve it.
        let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        s.cfg.actions.fetch_roots = vec![".".into(), "src".into(), "~/Documents".into()];
        let err = fetch(&s, manifest).unwrap_err();
        assert!(err.contains("is not in a repo, repo root"), "{err}");
        // A relative repo root is ignored the same way.
        s.cfg.repo_roots = vec![".".into()];
        let err = fetch(&s, manifest).unwrap_err();
        assert!(err.contains("is not in a repo, repo root"), "{err}");
        // Which roots count, checked directly too.
        s.cfg.repo_roots = vec![
            s.home.join("git").to_string_lossy().into_owned(),
            "rel".into(),
        ];
        s.cfg.actions.fetch_roots = vec![".".into(), "Documents".into(), "~/Docs".into()];
        let with_home = served_roots(&s.cfg, Some(&s.home));
        assert!(with_home.iter().all(|r| r.is_absolute()), "{with_home:?}");
        assert!(
            with_home.contains(&s.home.join("git")) && with_home.contains(&s.home.join("Docs"))
        );
        let no_home = served_roots(&s.cfg, None);
        assert!(no_home.iter().all(|r| r.is_absolute()), "{no_home:?}");
        assert!(no_home.contains(&s.home.join("git")) && !no_home.contains(&s.home.join("Docs")));
    }

    #[test]
    fn a_file_over_25_mib_is_too_big() {
        let s = setup();
        let p = s.home.join("git/app/big.bin");
        let f = std::fs::File::create(&p).unwrap();
        f.set_len(ACTION_FILE_MAX).unwrap();
        assert!(fetch(&s, &p.to_string_lossy()).is_ok());
        f.set_len(ACTION_FILE_MAX + 1).unwrap();
        let err = fetch(&s, &p.to_string_lossy()).unwrap_err();
        assert!(err.starts_with("too big:"), "{err}");
        assert!(err.contains("is 26 MiB; the limit is 25 MiB"), "{err}");
    }

    /// The `fetch = false` check is in `served_file` itself, so a handler can't skip it.
    #[test]
    fn fetch_off_refuses_everything() {
        let mut s = setup();
        let p = write(&s.home.join("git/app/notes.txt"), "hi");
        assert!(fetch(&s, &p).is_ok());
        s.cfg.actions.fetch = false;
        let err = fetch(&s, &p).unwrap_err();
        assert_eq!(
            err,
            "not shared: this machine doesn't serve fleet_fetch ([actions] fetch = false)"
        );
    }

    fn folder(s: &Setup, rel: &str) -> String {
        let p = s.home.join(rel);
        std::fs::create_dir_all(&p).unwrap();
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn a_destination_in_a_session_place_is_the_fetched_folder() {
        let s = setup();
        let place = s.home.join("git/app");
        let to = folder(&s, "git/app/docs");
        let (dir, name) =
            destination(&to, std::slice::from_ref(&place), "a/b.txt", Some(&s.home)).unwrap();
        assert_eq!(dir, place.join("docs").join(FETCHED_DIR));
        assert_eq!(name, "b.txt");
        // The place itself, and `~` for home.
        let (dir, _) = destination(
            &place.to_string_lossy(),
            std::slice::from_ref(&place),
            "x",
            Some(&s.home),
        )
        .unwrap();
        assert_eq!(dir, place.join(FETCHED_DIR));
        let (dir, _) = destination(
            "~/git/app",
            std::slice::from_ref(&place),
            "x",
            Some(&s.home),
        )
        .unwrap();
        assert_eq!(dir, place.join(FETCHED_DIR));
    }

    #[test]
    fn a_destination_in_git_or_claude_or_outside_session_places_is_refused() {
        let s = setup();
        let place = s.home.join("git/app");
        let places = [place.clone()];
        let refused = |to: &str| destination(to, &places, "f.txt", Some(&s.home)).unwrap_err();
        for to in [
            folder(&s, "git/app/.git/hooks"),
            folder(&s, "git/app/.git"),
            folder(&s, "git/app/.claude"),
            folder(&s, "git/app/.claude/commands"),
            folder(&s, "git/app/.ssh"),
        ] {
            let err = refused(&to);
            assert!(err.contains("never go there"), "{to}: {err}");
        }
        for to in [folder(&s, "git/other"), folder(&s, "Documents")] {
            let err = refused(&to);
            assert!(err.contains("only go into those"), "{to}: {err}");
        }
        // A link from the place to somewhere else resolves outside.
        let out = folder(&s, "elsewhere");
        let link = s.home.join("git/app/out");
        std::os::unix::fs::symlink(&out, &link).unwrap();
        refused(&link.to_string_lossy());
        // `..` climbing out is judged after resolving.
        let sneaky = format!("{}/docs/../../other", place.display());
        std::fs::create_dir_all(place.join("docs")).unwrap();
        folder(&s, "git/other");
        refused(&sneaky);
        // Not there, not a folder, not absolute.
        refused(&place.join("nope").to_string_lossy());
        let file = write(&place.join("a.txt"), "a");
        refused(&file);
        refused("git/app");
        // Nothing left of the name.
        assert!(
            destination(&place.to_string_lossy(), &places, "..", Some(&s.home))
                .unwrap_err()
                .contains("name")
        );
    }

    #[test]
    fn a_fetched_folder_that_is_a_link_or_file_is_refused() {
        let s = setup();
        let place = s.home.join("git/app");
        let places = [place.clone()];
        let to = place.to_string_lossy().into_owned();
        // A real folder already there is fine.
        let fetched = place.join(FETCHED_DIR);
        std::fs::create_dir(&fetched).unwrap();
        assert!(destination(&to, &places, "f.txt", Some(&s.home)).is_ok());
        // A link (a repo can commit one) to the hooks, or a dangling one, is not.
        std::fs::remove_dir(&fetched).unwrap();
        folder(&s, "git/app/.git/hooks");
        for target in [place.join(".git/hooks"), place.join("nowhere")] {
            std::os::unix::fs::symlink(&target, &fetched).unwrap();
            let err = destination(&to, &places, "f.txt", Some(&s.home)).unwrap_err();
            assert!(
                err.starts_with("not allowed:") && err.contains("plain folder"),
                "{err}"
            );
            std::fs::remove_file(&fetched).unwrap();
        }
        // A file in its place is refused too.
        std::fs::write(&fetched, "x").unwrap();
        let err = destination(&to, &places, "f.txt", Some(&s.home)).unwrap_err();
        assert!(err.starts_with("not allowed:"), "{err}");
    }

    /// A worktree Claude Code made (`<repo>/.claude/worktrees/<name>/`) is an ordinary place.
    #[test]
    fn a_claude_worktree_is_allowed_but_claude_folders_in_it_are_not() {
        let s = setup();
        for wt in [".claude/worktrees/w", ".CLAUDE/Worktrees/w"] {
            let root = s.home.join("git/app").join(wt);
            std::fs::create_dir_all(root.join("sub")).unwrap();
            let place = root.canonicalize().unwrap();
            let places = [place.clone()];
            // Receiving into the worktree and a folder in it.
            for to in [root.clone(), root.join("sub")] {
                let (dir, _) =
                    destination(&to.to_string_lossy(), &places, "f.txt", Some(&s.home)).unwrap();
                assert_eq!(dir, to.canonicalize().unwrap().join(FETCHED_DIR));
            }
            // Serving from it.
            let p = write(&root.join("sub/notes.txt"), "hi");
            assert!(fetch(&s, &p).is_ok(), "{wt}");
            // But not its own `.claude` folders.
            for rel in [".claude/commands", ".Claude/commands", ".claude-x"] {
                let to = folder(&s, &format!("git/app/{wt}/{rel}"));
                let err = destination(&to, &places, "f.txt", Some(&s.home)).unwrap_err();
                assert!(err.contains("never go there"), "{to}: {err}");
                let p = write(&root.join(rel).join("settings.json"), "{}");
                let err = fetch(&s, &p).unwrap_err();
                assert!(err.starts_with("not shared:"), "{p}: {err}");
            }
        }
        // `.claude` of the repo itself, and `.claude/worktrees` without a worktree name.
        let place = s.home.join("git/app");
        let places = [place.clone()];
        for rel in [
            ".claude/commands",
            ".Claude/worktrees",
            ".claude/hooks/worktrees/w",
        ] {
            let to = folder(&s, &format!("git/app/{rel}"));
            let err = destination(&to, &places, "f.txt", Some(&s.home)).unwrap_err();
            assert!(err.contains("never go there"), "{to}: {err}");
        }
        // A `~/.claude*` profile never counts, worktrees folder or not.
        let to = folder(&s, ".claude-x/worktrees/w");
        let err =
            destination(&to, &[s.home.join(".claude-x")], "f.txt", Some(&s.home)).unwrap_err();
        assert!(err.contains("never go there"), "{to}: {err}");
        let mut s = s;
        s.cfg.actions.fetch_roots = vec!["~/.claude-x".into()];
        let p = write(&s.home.join(".claude-x/worktrees/w/a.txt"), "a");
        assert!(fetch(&s, &p).unwrap_err().starts_with("not shared:"));
    }

    /// Without a home folder the `~/.claude*` and never-shared rules can't be applied, so
    /// nothing is served or received.
    #[test]
    fn an_unknown_home_refuses_everything() {
        let s = setup();
        let p = write(&s.home.join("git/app/notes.txt"), "hi");
        let err = served_file(&s.cfg, &p, None).unwrap_err();
        assert_eq!(err, "not shared: this machine's home folder is unknown");
        let w = write(&s.home.join(".claude/worktrees/w/a.txt"), "a");
        assert!(served_file(&s.cfg, &w, None)
            .unwrap_err()
            .starts_with("not shared:"));
        let place = s.home.join("git/app");
        let places = [place.clone()];
        let err = destination(&place.to_string_lossy(), &places, "f.txt", None).unwrap_err();
        assert_eq!(err, "not allowed: this machine's home folder is unknown");
        let wt = folder(&s, ".claude/worktrees/w");
        let err =
            destination(&wt, &[s.home.join(".claude/worktrees/w")], "f.txt", None).unwrap_err();
        assert!(err.starts_with("not allowed:"), "{err}");
        // `served_roots` has nothing to say about home; relative roots are still dropped.
        let mut s = s;
        s.cfg.actions.fetch_roots = vec!["~/x".into()];
        assert!(served_roots(&s.cfg, None).iter().all(|r| r.is_absolute()));
    }

    #[test]
    fn a_worktree_name_may_not_be_a_claude_folder() {
        let s = setup();
        let places = [s.home.join("git/app")];
        for rel in [".claude/worktrees/.claude/x", ".claude/worktrees/.Claude-x"] {
            let to = folder(&s, &format!("git/app/{rel}"));
            let err = destination(&to, &places, "f.txt", Some(&s.home)).unwrap_err();
            assert!(err.contains("never go there"), "{to}: {err}");
        }
    }

    #[test]
    fn upper_case_variants_are_refused_too() {
        let mut s = setup();
        let place = s.home.join("git/app");
        let places = [place.clone()];
        for rel in ["git/app/.Claude/commands", "git/app/.GIT/hooks"] {
            let to = folder(&s, rel);
            let err = destination(&to, &places, "f.txt", Some(&s.home)).unwrap_err();
            assert!(err.contains("never go there"), "{rel}: {err}");
        }
        for name in [".ENV", ".Claude/settings.json", ".SSH/id_x"] {
            let p = write(&place.join(name), "secret");
            let err = fetch(&s, &p).unwrap_err();
            assert!(err.starts_with("not shared:"), "{name}: {err}");
        }
        s.cfg.actions.fetch_roots = vec!["~/.CONFIG/tool".into()];
        let p = write(&s.home.join(".config/tool/a.toml"), "a");
        assert!(fetch(&s, &p).unwrap_err().starts_with("not shared:"));
    }

    #[test]
    fn names_are_sanitised() {
        for (raw, want) in [
            ("../a", "a"),
            (".env", "env"),
            ("a/b.txt", "b.txt"),
            ("C:\\x\\movie.mov", "movie.mov"),
            ("bad\u{0}na\u{1b}me.txt", "badname.txt"),
            ("..", ""),
            ("/", ""),
            ("", ""),
        ] {
            assert_eq!(sanitize_name(raw), want, "{raw:?}");
        }
    }

    // sent_app.

    fn send(s: &Setup, path: &str) -> Result<PathBuf, String> {
        let places = files::resolved(&[s.home.join("git/app")]);
        sent_app(path, &places, Some(&s.home))
    }

    #[test]
    fn an_apk_in_a_session_place_is_sent() {
        let s = setup();
        let p = write(&s.home.join("git/app/build/app-debug.apk"), "apk");
        assert_eq!(
            send(&s, &p).unwrap(),
            s.home.join("git/app/build/app-debug.apk")
        );
        let upper = write(&s.home.join("git/app/build/App.APK"), "apk");
        assert!(send(&s, &upper).is_ok());
        assert!(send(&s, "~/git/app/build/app-debug.apk").is_ok());
    }

    #[test]
    fn only_an_apk_in_a_session_place_is_sent() {
        let s = setup();
        let refused = |p: &str, start: &str| {
            let e = send(&s, p).unwrap_err();
            assert!(e.starts_with(start), "{p}: {e}");
        };
        let txt = write(&s.home.join("git/app/notes.txt"), "x");
        refused(&txt, "not sent:");
        refused("git/app/a.apk", "not sent:");
        let outside = write(&s.home.join("Downloads/a.apk"), "x");
        refused(&outside, "not sent:");
        // A link in the place out of it, or to a file that isn't an .apk.
        let link = s.home.join("git/app/out.apk");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        refused(&link.to_string_lossy(), "not sent:");
        let key = write(&s.home.join("git/app/id_rsa"), "k");
        let disguised = s.home.join("git/app/key.apk");
        std::os::unix::fs::symlink(&key, &disguised).unwrap();
        refused(&disguised.to_string_lossy(), "not sent:");
        // Claude Code and credentials folders, wherever they are.
        let claude = write(&s.home.join("git/app/.claude/x.apk"), "x");
        refused(&claude, "not sent:");
        let ssh = write(&s.home.join("git/app/.ssh/x.apk"), "x");
        refused(&ssh, "not sent:");
        // A folder named like an app.
        std::fs::create_dir_all(s.home.join("git/app/dir.apk")).unwrap();
        refused(
            &s.home.join("git/app/dir.apk").to_string_lossy(),
            "not sent:",
        );
        // Missing: said so only plainly inside the place.
        refused(
            &s.home.join("git/app/gone.apk").to_string_lossy(),
            "no such file:",
        );
        refused(
            &s.home
                .join("git/app/../../other/gone.apk")
                .to_string_lossy(),
            "not sent:",
        );
        // No home: nothing is sent.
        let places = files::resolved(&[s.home.join("git/app")]);
        let p = write(&s.home.join("git/app/ok.apk"), "x");
        assert!(sent_app(&p, &places, None)
            .unwrap_err()
            .starts_with("not sent:"));
    }

    // sent_bundle.

    fn send_bundle(s: &Setup, path: &str) -> Result<PathBuf, String> {
        let places = files::resolved(&[s.home.join("git/app")]);
        sent_bundle(path, &places, Some(&s.home))
    }

    /// An app bundle at `rel` in home (its Info.plist and a link inside it).
    fn bundle(s: &Setup, rel: &str) -> PathBuf {
        let p = s.home.join(rel);
        write(&p.join("Info.plist"), "plist");
        write(&p.join("Frameworks/lib"), "lib");
        std::os::unix::fs::symlink("Frameworks/lib", p.join("lib")).unwrap();
        p
    }

    #[test]
    fn an_app_bundle_in_a_session_place_is_sent() {
        let s = setup();
        let app = bundle(
            &s,
            "git/app/Build/Products/Debug-iphonesimulator/My App.app",
        );
        let p = app.to_string_lossy().into_owned();
        assert_eq!(send_bundle(&s, &p).unwrap(), app);
        assert_eq!(send_bundle(&s, &format!("{p}/")).unwrap(), app);
        assert!(send_bundle(
            &s,
            "~/git/app/Build/Products/Debug-iphonesimulator/My App.app"
        )
        .is_ok());
        // A link in the place to a bundle in the place is fine too.
        let link = s.home.join("git/app/Latest.app");
        std::os::unix::fs::symlink(&app, &link).unwrap();
        assert_eq!(send_bundle(&s, &link.to_string_lossy()).unwrap(), app);
    }

    #[test]
    fn only_an_app_bundle_in_a_session_place_is_sent() {
        let s = setup();
        let refused = |p: &str, start: &str, has: &str| {
            let e = send_bundle(&s, p).unwrap_err();
            assert!(e.starts_with(start) && e.contains(has), "{p}: {e}");
        };
        let outside = bundle(&s, "Downloads/My.app");
        refused(&outside.to_string_lossy(), "not sent:", "repo or worktree");
        // A link in the place to a bundle outside it.
        let link = s.home.join("git/app/Out.app");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        refused(&link.to_string_lossy(), "not sent:", "repo or worktree");
        // Claude Code and credentials folders.
        let claude = bundle(&s, "git/app/.claude/My.app");
        refused(&claude.to_string_lossy(), "not sent:", "");
        let ssh = bundle(&s, "git/app/.ssh/My.app");
        refused(&ssh.to_string_lossy(), "not sent:", "");
        // No Info.plist: not an app bundle.
        let empty = s.home.join("git/app/Empty.app");
        std::fs::create_dir_all(&empty).unwrap();
        refused(&empty.to_string_lossy(), "not sent:", "Info.plist");
        // A file named like a bundle.
        let file = write(&s.home.join("git/app/File.app"), "x");
        refused(&file, "not sent:", "not an app bundle");
        // A link inside the bundle out of it (to a file of home's, or the repo's).
        let leaky = bundle(&s, "git/app/Leaky.app");
        let secret = write(&s.home.join("git/app/notes.txt"), "s");
        std::os::unix::fs::symlink(&secret, leaky.join("Frameworks/notes")).unwrap();
        refused(&leaky.to_string_lossy(), "not sent:", "link out of it");
        // A chain of links that are each inside the bundle as text but end outside it.
        let chained = bundle(&s, "git/app/Chained.app");
        std::os::unix::fs::symlink(".", chained.join("a")).unwrap();
        assert!(send_bundle(&s, &chained.to_string_lossy()).is_ok());
        std::os::unix::fs::symlink("a/..", chained.join("b")).unwrap();
        refused(&chained.to_string_lossy(), "not sent:", "link out of it");
        // Missing: said so only plainly inside the place.
        refused(
            &s.home.join("git/app/Gone.app").to_string_lossy(),
            "no such file:",
            "",
        );
        // Not absolute, and no home.
        refused("git/app/My.app", "not sent:", "absolute");
        let places = files::resolved(&[s.home.join("git/app")]);
        let ok = bundle(&s, "git/app/Ok.app");
        assert!(sent_bundle(&ok.to_string_lossy(), &places, None)
            .unwrap_err()
            .starts_with("not sent:"));
    }

    #[test]
    fn an_app_over_500_mib_is_too_big() {
        let s = setup();
        let p = s.home.join("git/app/big.apk");
        let f = std::fs::File::create(&p).unwrap();
        f.set_len(APP_FILE_MAX + 1).unwrap();
        let e = send(&s, &p.to_string_lossy()).unwrap_err();
        assert!(e.starts_with("too big:") && e.contains("501 MiB"), "{e}");
        f.set_len(APP_FILE_MAX).unwrap();
        assert!(send(&s, &p.to_string_lossy()).is_ok());
    }
}
