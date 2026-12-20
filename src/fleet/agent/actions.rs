//! What other machines' sessions may do here, and what this machine's sessions may send: the
//! policy for `fleet_fetch` and `fleet_show_app`, as pure functions (the command handlers in the
//! agent call them before touching a file).
//!
//! Serving a file ([`served_file`]) is limited to this machine's repos and repo roots plus
//! `[actions] fetch_roots`, and never reaches credentials. Receiving one ([`destination`]) only
//! ever writes into `.pooltime-fetched/` of a folder in a session's own places, so a compromised
//! machine can't plant hooks or settings into a repo. Sending an app to another machine
//! ([`sent_app`]) is limited to an `.apk` in a session's own places.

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

/// The file at `path` that the owner may be asked to let a fetch have ([`served_file`] having
/// refused it `not shared:`), resolved, and why it isn't shared without asking.
///
/// Looked at only with `[actions] fetch` and `fetch_approvals` on. The path must be absolute and
/// resolve (links followed) to a regular file of at most [`ACTION_FILE_MAX`] bytes, and neither
/// the path given nor the resolved one may be refused outright ([`never_approvable`], with
/// pooltime's own data folder): those are never sent whatever the owner would say, and are
/// refused before anything is looked at. A path that doesn't resolve, isn't a regular file or is
/// too big gets the same refusal as any path outside the served folders, so asking can't tell what
/// exists there, nor how big it is. Only the file's metadata is read here, never its content.
pub fn approvable_file(
    cfg: &AgentConfig,
    path: &str,
    home: Option<&Path>,
) -> Result<(PathBuf, String), String> {
    let pooltime_home = crate::config::Paths::resolve().home;
    approvable_file_in(cfg, path, home, &pooltime_home)
}

/// [`approvable_file`] with pooltime's data folder (`POOLTIME_HOME`) given.
pub(crate) fn approvable_file_in(
    cfg: &AgentConfig,
    path: &str,
    home: Option<&Path>,
    pooltime_home: &Path,
) -> Result<(PathBuf, String), String> {
    if !cfg.actions.fetch || !cfg.actions.fetch_approvals {
        return Err(format!(
            "not shared: {path} is not in a folder this machine shares"
        ));
    }
    let Some(home) = home else {
        return Err("not shared: this machine's home folder is unknown".into());
    };
    let given = files::expand_tilde(path, Some(home));
    if !given.is_absolute() {
        return Err(format!("not shared: {path} is not an absolute path"));
    }
    let never = || {
        format!(
            "not shared: {path} is a credentials file or in a credentials folder; those are never sent, not even with the owner's approval"
        )
    };
    let not_inert = || {
        format!(
            "not shared: {path} is in a hidden folder of home and is not a plain text, Markdown, JSON, CSV or log file; only those are ever asked about there"
        )
    };
    let check = |p: &Path| {
        if never_approvable(p, home, pooltime_home) {
            Err(never())
        } else if !inert_where_hidden(p, home) {
            Err(not_inert())
        } else {
            Ok(())
        }
    };
    check(&given)?;
    let real = given.canonicalize().map_err(|_| not_in_roots(path))?;
    check(&real)?;
    let meta = std::fs::metadata(&real).map_err(|_| not_in_roots(path))?;
    if !meta.is_file() || meta.len() > ACTION_FILE_MAX {
        return Err(not_in_roots(path));
    }
    let reason = if in_claude_folder(&real, Some(home)) {
        "it is in a Claude Code folder"
    } else if hidden_private(&real, Some(home)) {
        "it is in a private hidden folder of home"
    } else {
        "it is outside the folders this machine shares"
    };
    Ok((real, reason.into()))
}

/// Folders of home (relative, lowercase) whose files are credentials or tokens: never sent, not
/// even with the owner's approval.
const NEVER_APPROVABLE_UNDER: [&str; 39] = [
    ".pooltime",
    ".config/gh",
    ".config/hub",
    ".config/gcloud",
    ".config/op",
    ".config/rclone",
    ".config/github-copilot",
    ".config/configstore",
    ".config/sops",
    ".config/.wrangler",
    ".config/netlify",
    ".config/google-chrome",
    ".config/chromium",
    ".config/bravesoftware",
    ".config/microsoft-edge",
    ".config/discord",
    ".config/slack",
    ".mozilla",
    ".local/share/keyrings",
    ".android",
    ".cloudflared",
    ".gemini",
    ".supabase",
    ".wrangler",
    ".fly",
    ".netlify",
    ".vercel",
    ".terraform.d",
    "library/keychains",
    "library/cookies",
    "library/application support/google/chrome",
    "library/application support/bravesoftware",
    "library/application support/microsoft edge",
    "library/application support/firefox",
    "library/application support/arc",
    "library/application support/claude",
    "library/application support/discord",
    "library/application support/slack",
    "library/containers/com.apple.safari",
];

/// Folder names (lowercase) never sent from, wherever they are: browser and Electron app storage
/// (session tokens live there).
const NEVER_APPROVABLE_DIRS: [&str; 4] =
    ["local storage", "session storage", "indexeddb", "cookies"];

/// Starts of folder or file names (lowercase) never sent from: password managers.
const NEVER_APPROVABLE_PREFIXES: [&str; 4] = ["bitwarden", "1password", ".1password", "keepassxc"];

/// File names (lowercase, backup suffixes taken off: [`without_backup`]) that hold credentials,
/// or run code at every shell start, wherever they are.
const NEVER_APPROVABLE_NAMES: [&str; 28] = [
    ".claude.json",
    "auth.json",
    "hosts.yml",
    "hosts.json",
    "adbkey",
    "firebase-tools.json",
    "claude_desktop_config.json",
    "oauth_creds.json",
    "access-token",
    ".yarnrc",
    ".yarnrc.yml",
    "settings-security.xml",
    ".envrc",
    ".zshrc",
    ".zshenv",
    ".zprofile",
    ".zlogin",
    ".zlogout",
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".bash_logout",
    ".profile",
    ".kshrc",
    ".cshrc",
    ".tcshrc",
    "config.fish",
    ".inputrc",
];

/// File names (lowercase, backup suffixes off) that hold credentials in a folder of a given
/// name: (folder, file).
const NEVER_APPROVABLE_IN: [(&str, &str); 3] = [
    (".gradle", "gradle.properties"),
    (".m2", "settings.xml"),
    ("sops", "keys.txt"),
];

/// Backup endings taken off a name before it is checked ([`without_backup`]).
const BACKUP_SUFFIXES: [&str; 7] = [".bak", ".old", ".orig", ".save", ".prev", ".swp", ".tmp"];

/// `name` (lowercase) without the endings backups and editors add: `~`, `.bak`, `.old`, `.orig`,
/// `.save`, `.prev`, `.swp`, `.tmp`, everything from `.backup` on, and a trailing `.<digits>` or
/// `-<digits>` (a timestamp), as often as they repeat (`.netrc.bak.1` is `.netrc`).
pub(crate) fn without_backup(name: &str) -> String {
    let mut n = name.to_ascii_lowercase();
    loop {
        let before = n.clone();
        if let Some(i) = n.find(".backup").filter(|i| *i > 0) {
            n.truncate(i);
        }
        while n.len() > 1 && n.ends_with('~') {
            n.pop();
        }
        for s in BACKUP_SUFFIXES {
            if let Some(x) = n.strip_suffix(s).filter(|x| !x.is_empty()) {
                n = x.to_owned();
            }
        }
        if let Some(i) = n.rfind(['.', '-']).filter(|i| *i > 0) {
            let tail = &n[i + 1..];
            if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
                n.truncate(i);
            }
        }
        if n == before {
            return n;
        }
    }
}

/// Whether `p` must never be sent, whatever the owner approves. Every name in `p` is checked as
/// it is and with its backup endings off ([`without_backup`]: `.netrc.bak`, `.kube.bak/config`,
/// `.claude.json.backup.<ts>`). Refused: a credentials path ([`files::sensitive`]); a kernel or
/// device file; pooltime's data folder (`pooltime_home`, `POOLTIME_HOME`); a folder of home that
/// holds credentials or tokens ([`NEVER_APPROVABLE_UNDER`], all of `~/.pooltime` among them);
/// browser and app storage ([`NEVER_APPROVABLE_DIRS`]); a password manager's folder or file
/// ([`NEVER_APPROVABLE_PREFIXES`]); a tool's credentials file or a shell start-up file
/// ([`NEVER_APPROVABLE_NAMES`], [`NEVER_APPROVABLE_IN`]); and a Claude Code folder's
/// `settings.json` or `settings.local.json` (their `env` and `apiKeyHelper` can hold keys). Case
/// is ignored.
pub fn never_approvable(p: &Path, home: &Path, pooltime_home: &Path) -> bool {
    let names: Vec<String> = p
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    let plain: Vec<String> = names.iter().map(|n| without_backup(n)).collect();
    let rebuilt = |names: &[String]| {
        let mut b = PathBuf::from("/");
        b.extend(names);
        b
    };
    let normalized = rebuilt(&plain);
    if files::sensitive(p)
        || files::sensitive(&normalized)
        || ["/dev", "/proc", "/sys"].iter().any(|s| p.starts_with(s))
    {
        return true;
    }
    let pooltime = [
        pooltime_home.to_path_buf(),
        pooltime_home
            .canonicalize()
            .unwrap_or_else(|_| pooltime_home.to_path_buf()),
    ];
    if pooltime.iter().any(|h| p.starts_with(h)) {
        return true;
    }
    let dirs = &plain[..plain.len().saturating_sub(1)];
    if names.iter().chain(plain.iter()).any(|n| {
        NEVER_APPROVABLE_PREFIXES
            .iter()
            .any(|pre| n.starts_with(pre))
    }) || dirs
        .iter()
        .any(|d| NEVER_APPROVABLE_DIRS.contains(&d.as_str()))
    {
        return true;
    }
    let Some(name) = plain.last() else {
        return false;
    };
    if NEVER_APPROVABLE_NAMES.contains(&name.as_str())
        || NEVER_APPROVABLE_IN
            .iter()
            .any(|(dir, file)| name == file && dirs.iter().any(|d| d == dir))
    {
        return true;
    }
    let settings = name == "settings.json" || name == "settings.local.json";
    if settings && in_claude_folder(p, Some(home)) {
        return true;
    }
    let homes = [
        home.to_path_buf(),
        home.canonicalize().unwrap_or_else(|_| home.to_path_buf()),
    ];
    homes.iter().any(|h| {
        let Ok(rel) = p.strip_prefix(h) else {
            return false;
        };
        // The part in home, its names with backup endings off too (`.gemini.bak/…`).
        let plain_rel: Vec<String> = rel
            .components()
            .map(|c| without_backup(&c.as_os_str().to_string_lossy()))
            .collect();
        under_listed(&rel.to_string_lossy()) || under_listed(&plain_rel.join("/"))
    })
}

/// Whether `rel` (relative to home) is in one of [`NEVER_APPROVABLE_UNDER`].
fn under_listed(rel: &str) -> bool {
    let rel = rel.to_ascii_lowercase();
    NEVER_APPROVABLE_UNDER
        .iter()
        .any(|d| rel == *d || rel.starts_with(&format!("{d}/")))
}

/// Extensions of files a hidden folder of home may be asked about: plain text, Markdown, JSON,
/// CSV and logs.
const INERT: [&str; 8] = [
    "md", "markdown", "txt", "json", "jsonl", "ndjson", "csv", "log",
];

/// Whether `p` may be asked about for where it is: anywhere outside the hidden folders of home
/// (and `~/Library`), any file; inside one, only a file whose extension is in [`INERT`], or `.yml`,
/// `.yaml` or `.toml` inside a `~/.claude*` profile (elsewhere those are tools' config, which
/// holds tokens). The rest of a hidden folder (keys without an extension, databases, scripts,
/// config) is never asked about.
fn inert_where_hidden(p: &Path, home: &Path) -> bool {
    let Some(top) = files::private_top(p, Some(home)) else {
        return true;
    };
    let ext = p
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if INERT.contains(&ext.as_str()) {
        return true;
    }
    let profile = top.file_name().is_some_and(|n| {
        n.to_string_lossy()
            .to_ascii_lowercase()
            .starts_with(".claude")
    });
    profile && ["yml", "yaml", "toml"].contains(&ext.as_str())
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

    fn ask(s: &Setup, path: &str) -> Result<(PathBuf, String), String> {
        approvable_file(&s.cfg, path, Some(&s.home))
    }

    #[test]
    fn a_profile_file_or_one_outside_the_roots_may_be_asked_about() {
        let s = setup();
        let notes = write(&s.home.join(".claude-work/product-feedback/notes.md"), "n");
        assert!(fetch(&s, &notes)
            .unwrap_err()
            .contains("credentials or settings file"));
        let (real, why) = ask(&s, "~/.claude-work/product-feedback/notes.md").unwrap();
        assert_eq!(real, PathBuf::from(&notes));
        assert_eq!(why, "it is in a Claude Code folder");
        let docs = write(&s.home.join("Documents/plan.md"), "p");
        assert!(fetch(&s, &docs).unwrap_err().starts_with("not shared:"));
        assert_eq!(
            ask(&s, &docs).unwrap().1,
            "it is outside the folders this machine shares"
        );
        let tool = write(&s.home.join(".config/tool/state.json"), "{}");
        assert_eq!(
            ask(&s, &tool).unwrap().1,
            "it is in a private hidden folder of home"
        );
        // Missing: said as for any path outside the roots, nothing more.
        let e = ask(&s, "~/Documents/none.md").unwrap_err();
        assert!(e.contains("is not in a repo, repo root"), "{e}");
        // Off: never asked.
        let mut off = setup();
        off.cfg.actions.fetch_approvals = false;
        let notes = write(&off.home.join(".claude-x/a.md"), "n");
        assert!(ask(&off, &notes).is_err());
        off.cfg.actions.fetch_approvals = true;
        off.cfg.actions.fetch = false;
        assert!(ask(&off, &notes).is_err());
    }

    #[test]
    fn credentials_are_never_asked_about_even_through_a_link() {
        let s = setup();
        for f in [
            ".claude-work/.credentials.json",
            ".claude.json",
            ".claude-work/.claude.json",
            ".claude-work/settings.json",
            ".claude/settings.local.json",
            ".codex/auth.json",
            ".pooltime/fleet/agent.toml",
            ".pooltime/accounts/a.json",
            ".config/gh/hosts.yml",
            ".config/gcloud/configurations/config_default",
            ".config/op/config",
            ".local/share/keyrings/login.keyring",
            ".ssh/config",
            ".aws/config",
            ".docker/config.json",
            "Library/Keychains/login.keychain-db",
            "Library/Application Support/Google/Chrome/Default/Preferences",
            "Documents/.env",
            "Documents/release.jks",
            "git/app/.git/config",
        ] {
            let p = write(&s.home.join(f), "x");
            let e = ask(&s, &p).unwrap_err();
            assert!(
                e.contains("never sent, not even with the owner's approval"),
                "{f}: {e}"
            );
        }
        // A link to one, from a plain-looking name.
        std::os::unix::fs::symlink(
            s.home.join(".claude-work/.credentials.json"),
            s.home.join("Documents/notes.md"),
        )
        .unwrap();
        let e = ask(&s, "~/Documents/notes.md").unwrap_err();
        assert!(e.contains("never sent"), "{e}");
        // A profile's other files are not credentials.
        let plain = write(&s.home.join(".claude-work/projects/x/memory.md"), "m");
        assert!(ask(&s, &plain).is_ok());
        assert!(fetch(&s, "/dev/null").is_err());
        assert!(ask(&s, "/dev/null").unwrap_err().contains("never sent"));
    }

    #[test]
    fn an_asked_file_is_a_plain_file_under_the_limit_and_asking_tells_nothing_else() {
        let s = setup();
        std::fs::create_dir_all(s.home.join(".claude-x/dir.md")).unwrap();
        let big = s.home.join(".claude-x/big.md");
        std::fs::write(&big, vec![0u8; (ACTION_FILE_MAX + 1) as usize]).unwrap();
        // A folder, a file over the limit and a missing file all get one refusal, so asking
        // can't tell what exists or how big it is.
        for (f, shown) in [
            (s.home.join(".claude-x/dir.md"), "~/.claude-x/dir.md"),
            (big.clone(), "~/.claude-x/big.md"),
            (s.home.join(".claude-x/none.md"), "~/.claude-x/none.md"),
        ] {
            assert!(!f.is_file() || f == big);
            assert_eq!(ask(&s, shown).unwrap_err(), not_in_roots(shown), "{shown}");
        }
        assert!(ask(&s, "relative/x")
            .unwrap_err()
            .contains("not an absolute path"));
    }

    #[test]
    fn credentials_backups_tokens_and_shell_files_are_never_asked_about() {
        let s = setup();
        for f in [
            "Library/Application Support/Bitwarden CLI/data.json",
            "Library/Application Support/Bitwarden/data.json",
            ".config/Bitwarden CLI/data.json",
            "Documents/bitwarden_export.json",
            ".claude.json.backup",
            ".claude.json.bak",
            ".claude-work/backups/.claude.json.backup.1700000000000",
            ".claude-work/.claude.json.backup.1700000000000",
            ".claude-work/settings.json.bak",
            "git/app/.claude/settings.local.json.old",
            ".claude/settings.json~",
            ".android/adbkey",
            ".android/adbkey.pub",
            ".gradle/gradle.properties",
            ".m2/settings.xml",
            ".m2/settings-security.xml",
            ".config/configstore/firebase-tools.json",
            "Library/Application Support/Claude/claude_desktop_config.json",
            "Library/Application Support/Claude/notes.md",
            ".config/sops/age/keys.txt",
            "Library/Application Support/sops/age/keys.txt",
            ".cloudflared/0123-tunnel.json",
            ".cloudflared/cert.pem",
            ".gemini/oauth_creds.json",
            ".gemini/settings.json",
            ".supabase/access-token",
            ".wrangler/config/default.toml",
            ".config/.wrangler/config/default.toml",
            ".fly/config.yml",
            ".yarnrc.yml",
            "git/app/.yarnrc.yml",
            "Library/Application Support/discord/Local Storage/leveldb/000003.log",
            "Library/Application Support/Slack/Local Storage/leveldb/000003.log",
            "Library/Application Support/Some App/Local Storage/leveldb/000003.log",
            "Library/Application Support/Some App/IndexedDB/x/data.json",
            ".config/Some App/Session Storage/000003.log",
            ".netrc.bak",
            ".netrc.bak.1",
            ".npmrc.old",
            ".git-credentials.bak",
            ".kube.bak/config",
            ".aws.old/credentials",
            ".ssh/id_ed25519.orig",
            ".zshrc",
            ".zshrc.bak",
            ".zshrc~",
            ".zshenv",
            ".bashrc",
            ".bash_profile",
            ".profile",
            ".config/fish/config.fish",
            "Documents/prod.env",
            "Documents/prod.env.bak",
            "git/app/.env.local",
            "git/app/.envrc",
            ".pooltime/view.md",
        ] {
            let p = write(&s.home.join(f), "x");
            let e = ask(&s, &p).unwrap_err();
            assert!(
                e.contains("never sent, not even with the owner's approval"),
                "{f}: {e}"
            );
        }
    }

    #[test]
    fn backup_endings_come_off_before_names_are_checked() {
        for (name, plain) in [
            (".netrc.bak", ".netrc"),
            (".netrc.bak.1", ".netrc"),
            (".npmrc.old", ".npmrc"),
            (".claude.json.backup", ".claude.json"),
            (".claude.json.backup.1700000000000", ".claude.json"),
            ("settings.json~", "settings.json"),
            ("config.ORIG", "config"),
            ("id_rsa-20240101", "id_rsa"),
            (".kube.bak", ".kube"),
            ("notes.md", "notes.md"),
            ("report-v2.pdf", "report-v2.pdf"),
            (".bak", ".bak"),
            ("~", "~"),
        ] {
            assert_eq!(without_backup(name), plain, "{name}");
        }
    }

    #[test]
    fn pooltimes_own_folder_is_never_asked_about_wherever_it_is() {
        let s = setup();
        let data = s.home.join("Documents/pooltime-data");
        let p = write(&data.join("fleet/view.md"), "x");
        assert!(ask(&s, &p).is_ok(), "only as POOLTIME_HOME");
        let e = approvable_file_in(&s.cfg, &p, Some(&s.home), &data).unwrap_err();
        assert!(e.contains("never sent"), "{e}");
        // Through a link to it, too.
        std::os::unix::fs::symlink(data.join("fleet/view.md"), s.home.join("Documents/v.md"))
            .unwrap();
        let link = s.home.join("Documents/v.md").to_string_lossy().into_owned();
        let e = approvable_file_in(&s.cfg, &link, Some(&s.home), &data).unwrap_err();
        assert!(e.contains("never sent"), "{e}");
    }

    #[test]
    fn a_hidden_folder_of_home_is_asked_about_only_for_inert_files() {
        let s = setup();
        for f in [
            ".config/tool/state.json",
            ".config/tool/notes.md",
            ".local/state/tool/run.log",
            ".cache/tool/list.csv",
            ".claude-work/agents/reviewer.md",
            ".claude-work/hooks.yml",
            ".claude-work/plugins/x/plugin.toml",
            "Documents/config.yml",
            "Documents/tool",
        ] {
            let p = write(&s.home.join(f), "x");
            assert!(ask(&s, &p).is_ok(), "{f}: {:?}", ask(&s, &p));
        }
        for f in [
            ".config/tool/config.yml",
            ".config/tool/config.yaml",
            ".config/tool/config.toml",
            ".config/tool/token",
            ".config/tool/run.sh",
            ".local/share/tool/data.db",
            ".tool/key",
        ] {
            let p = write(&s.home.join(f), "x");
            let e = ask(&s, &p).unwrap_err();
            assert!(
                e.contains("only those are ever asked about there"),
                "{f}: {e}"
            );
        }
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
