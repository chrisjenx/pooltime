//! Files a view asks for (a screenshot or mock a session points at): only from under the
//! machine's repos, repo roots, temp dirs, its sessions' own job folders and the git work trees
//! its running sessions work in, plus, for a view that says which session it reads, the files that
//! session's transcript names (and the assets of the HTML pages it names) in the home folder;
//! never its home, hidden folders or Claude config dir at large, and never a credentials file
//! (keys, `.env`, `.ssh/`, …) wherever it is.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use super::config::{expand_home, AgentConfig};
use crate::fleet::claude::jobfiles::job_path;

/// The largest file sent back whole.
pub const MAX_FILE: u64 = 25 << 20;
/// The largest file sent back in parts ([`Span`]): a video, recording or picture a
/// browser shows. Only for those types ([`SPAN_EXT`]); an Android app has [`MAX_APK`], and
/// any other file read in parts is held to [`MAX_FILE`].
pub const MAX_SPANNED_FILE: u64 = 8 << 30;
/// The types a file may be up to [`MAX_SPANNED_FILE`] for, in parts: audio, video and pictures.
const SPAN_EXT: &[&str] = &[
    "mp4", "m4v", "mov", "webm", "ogv", "mp3", "m4a", "aac", "wav", "aif", "aiff", "flac", "ogg",
    "oga", "opus", "weba", "png", "jpg", "jpeg", "gif", "webp", "avif", "heic", "heif", "tif",
    "tiff", "bmp",
];
/// The largest Android app (`apk`) sent back in parts, for the phone app to install: a debug build
/// is about 50 MiB, and one with every architecture's libraries a few times that.
pub const MAX_APK: u64 = 200 << 20;
/// The most bytes one part of a file holds.
pub const MAX_SPAN: u64 = 8 << 20;

/// A part of a file to read: from `offset`, at most `len` bytes (and at most [`MAX_SPAN`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub offset: u64,
    pub len: u64,
}

/// Folders files may come from, as configured (resolved when read).
pub fn roots(cfg: &AgentConfig) -> Vec<PathBuf> {
    let mut roots = repo_roots(cfg);
    roots.push(std::env::temp_dir());
    roots.push(PathBuf::from("/tmp"));
    roots
}

/// The hidden folders in home `share_hidden` lists (`~` expanded; checked with
/// [`shareable_hidden`] where they are used).
pub fn share_hidden(cfg: &AgentConfig) -> Vec<PathBuf> {
    cfg.share_hidden
        .iter()
        .map(|p| expand_home(&p.to_string_lossy()))
        .collect()
}

/// Hidden folders in home that are never shared, whatever `share_hidden` lists (case ignored),
/// besides every `.claude*` profile: credentials, settings, pooltime's and Codex's own state.
const NEVER_SHARED: [&str; 10] = [
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".config",
    ".local",
    ".pooltime",
    ".codex",
];

pub(crate) fn never_shared(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with(".claude") || NEVER_SHARED.contains(&n.as_str())
}

/// `dir` (`~/…` meaning `home`) as a hidden folder `share_hidden` may list, resolved: once links
/// are resolved it must be a folder directly in `home` whose name starts with `.`, and neither
/// that name nor the one given may be in [`NEVER_SHARED`] or start `.claude` (nor be
/// [`sensitive`]). Home itself and anything above or outside it never is.
pub fn shareable_hidden(dir: &Path, home: &Path) -> Result<PathBuf, String> {
    let shown = dir.display();
    let never = || format!("{shown} holds credentials or settings and is never shared");
    let given = expand_tilde(&dir.to_string_lossy(), Some(home));
    if given
        .file_name()
        .is_some_and(|n| never_shared(&n.to_string_lossy()))
    {
        return Err(never());
    }
    let home = home
        .canonicalize()
        .map_err(|_| "the home folder is not there".to_owned())?;
    let real = given
        .canonicalize()
        .map_err(|_| format!("no folder at {shown}"))?;
    if home.parent().is_none() || real.parent() != Some(home.as_path()) || !real.is_dir() {
        return Err(format!(
            "{shown} is not a folder directly in the home folder; only those can be shared"
        ));
    }
    let name = real
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !name.starts_with('.') {
        return Err(format!(
            "{shown} is not a hidden folder; only hidden folders in home are shared this way"
        ));
    }
    if never_shared(&name) || sensitive(&real) {
        return Err(never());
    }
    Ok(real)
}

/// The entries of `shared` that [`shareable_hidden`] accepts, resolved.
fn shareable(shared: &[PathBuf], home: &Path) -> Vec<PathBuf> {
    shared
        .iter()
        .filter_map(|s| shareable_hidden(s, home).ok())
        .collect()
}

/// The configured repos and repo roots (as configured, resolved when read).
pub fn repo_roots(cfg: &AgentConfig) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = cfg.all_repos().values().map(|p| expand_home(p)).collect();
    roots.extend(cfg.repo_roots.iter().map(|r| expand_home(r)));
    roots
}

/// The job folders (`<config dir>/jobs/<id>/`, resolved) of `job_ids` in `config_dir`, where
/// Claude Code background sessions keep their scratch files (`$CLAUDE_JOB_DIR`). Only a real
/// folder directly in that `jobs/` counts: an invalid id, a missing folder, or one that is a
/// symlink elsewhere (or would contain the config dir itself) is left out. Nothing else in the
/// config dir is ever a root.
pub fn job_roots<'a>(
    config_dir: &Path,
    job_ids: impl IntoIterator<Item = &'a str>,
) -> Vec<PathBuf> {
    let (Ok(config), Ok(jobs)) = (
        config_dir.canonicalize(),
        config_dir.join("jobs").canonicalize(),
    ) else {
        return Vec::new();
    };
    job_ids
        .into_iter()
        .filter_map(|id| {
            let real = job_path(config_dir, id)?.canonicalize().ok()?;
            let direct = real.parent() == Some(jobs.as_path())
                && real.file_name() == Some(std::ffi::OsStr::new(id));
            (direct && real.is_dir() && !config.starts_with(&real)).then_some(real)
        })
        .collect()
}

/// The git work trees (resolved) holding the working folders of the sessions running on this
/// machine now (`cwd`, and the folder each was started in), where a session writes its mocks and
/// designs. The root is the work tree's top level (per `toplevel`, normally [`git_toplevel`]),
/// not the folder itself, and it counts only when it is:
/// - strictly inside `home`, under a first folder that is neither hidden (`.ssh`, `.config`,
///   `.claude*`, …) nor `Library`, or is one of `shared` ([`shareable_hidden`]), or inside one of
///   `repos` (the configured repos and roots);
/// - not `home`, `/` or a folder above home, and not inside or holding one of `protected`, nor
///   `~/.pooltime`, `~/.codex` or any `~/.claude*` profile;
/// - not under `/dev`, `/proc` or `/sys`.
///
/// A folder outside a git work tree is never a root, nor is anything when `home` is unknown.
/// Symlinks are resolved before those checks, on the folder and on the top level.
pub fn session_roots<'a>(
    folders: impl IntoIterator<Item = &'a str>,
    home: Option<&Path>,
    repos: &[PathBuf],
    shared: &[PathBuf],
    protected: &[PathBuf],
    toplevel: impl Fn(&Path) -> Option<PathBuf>,
) -> Vec<PathBuf> {
    let Some(home) = home.and_then(|h| h.canonicalize().ok()) else {
        return Vec::new();
    };
    if home.parent().is_none() {
        return Vec::new();
    }
    let shared = shareable(shared, &home);
    let resolve = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let repos: Vec<PathBuf> = repos.iter().filter_map(|r| r.canonicalize().ok()).collect();
    // A protected entry that is home or above it would hold every folder; files directly in
    // home are never under a root anyway (each root is strictly inside a folder in home).
    let protected: Vec<PathBuf> = protected
        .iter()
        .map(|p| resolve(p))
        .chain([home.join(".pooltime"), home.join(".codex")].map(|p| resolve(&p)))
        .filter(|p| p.is_absolute() && !home.starts_with(p))
        .collect();
    let allowed = |top: &Path| {
        // Under home, the first folder decides (whatever the configured roots say); elsewhere
        // only a configured repo or root does.
        let placed = match top.strip_prefix(&home) {
            Ok(rest) => match rest.components().next() {
                Some(Component::Normal(first)) => {
                    let name = first.to_string_lossy();
                    if name.starts_with('.') {
                        shared.contains(&home.join(first))
                    } else {
                        !name.eq_ignore_ascii_case("Library")
                    }
                }
                _ => false,
            },
            Err(_) => repos.iter().any(|r| top.starts_with(r)),
        };
        placed
            && top.parent().is_some()
            && !home.starts_with(top)
            && !special(top)
            && !protected
                .iter()
                .any(|p| top.starts_with(p) || p.starts_with(top))
    };
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut out: Vec<PathBuf> = Vec::new();
    for folder in folders {
        if folder.is_empty() || !Path::new(folder).is_absolute() {
            continue;
        }
        let Ok(real) = Path::new(folder).canonicalize() else {
            continue;
        };
        if seen.contains(&real) || !real.is_dir() || !allowed(&real) {
            continue;
        }
        seen.push(real.clone());
        let Some(top) = toplevel(&real).and_then(|t| t.canonicalize().ok()) else {
            continue;
        };
        if real.starts_with(&top) && top.is_dir() && allowed(&top) && !out.contains(&top) {
            out.push(top);
        }
    }
    out
}

/// The top level of the git work tree `dir` is in (`git rev-parse --show-toplevel`, local only),
/// or `None` outside one.
pub fn git_toplevel(dir: &Path) -> Option<PathBuf> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let top = String::from_utf8(out.stdout).ok()?;
    let top = top.trim_end_matches(['\n', '\r']);
    (!top.is_empty()).then(|| PathBuf::from(top))
}

/// Kernel and device trees, never read from whatever the roots say.
fn special(p: &Path) -> bool {
    ["/dev", "/proc", "/sys"].iter().any(|s| p.starts_with(s))
}

/// Folders whose content is never sent, wherever they are.
const SENSITIVE_DIRS: [&str; 7] = [
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    "keychains",
];
/// File names never sent (unless they end `.example`, `.sample` or `.template`): credentials,
/// environment files and browsers' saved logins and cookies.
const SENSITIVE_NAMES: [&str; 14] = [
    ".netrc",
    ".credentials.json",
    ".git-credentials",
    ".npmrc",
    ".pypirc",
    ".env",
    ".envrc",
    ".dev.vars",
    ".pgpass",
    "logins.json",
    "key4.db",
    "login data",
    "cookies",
    "cookies.sqlite",
];
/// Extensions of keys, certificates, password vaults and VPN profiles, never sent.
const SENSITIVE_EXT: [&str; 11] = [
    ".pem", ".key", ".p12", ".pfx", ".p8", ".kdbx", ".1pux", ".ovpn", ".ppk", ".asc", ".gpg",
];
/// Password-manager bundles (folders), never sent from.
const SENSITIVE_BUNDLES: [&str; 2] = [".agilekeychain", ".opvault"];

/// Whether the (lowercase) file name `name` looks like a password manager's export:
/// `*bitwarden*export*`, `*passwords*.csv`, `*lastpass*.csv`, `*1password*.csv`, `*keepass*.csv`
/// or `*keepass*.xml`.
fn password_export(name: &str) -> bool {
    let csv = name.ends_with(".csv");
    (name.contains("bitwarden") && name.contains("export"))
        || (csv
            && (name.contains("passwords")
                || name.contains("lastpass")
                || name.contains("1password")))
        || (name.contains("keepass") && (csv || name.ends_with(".xml")))
}

/// Whether `p` names (or lies in) a credentials file or folder: a component in
/// [`SENSITIVE_DIRS`] or ending in one of [`SENSITIVE_BUNDLES`], a file name in
/// [`SENSITIVE_NAMES`] or `.env.*`, a key, certificate or vault ([`SENSITIVE_EXT`], `id_rsa*`,
/// `id_ed25519*`, `id_ecdsa*`, `*.keychain*`), an environment or Terraform state file (`*.env`,
/// `*.tfstate*`, `*.tfvars`), a cloud credentials file (`credentials*.json`,
/// `*service-account*.json`, `*firebase-adminsdk*.json`), a shell history (`*_history`), a
/// password manager's export ([`password_export`]), or a git repo's `config`. Case is ignored, as on macOS's file system.
pub fn sensitive(p: &Path) -> bool {
    let names: Vec<String> = p
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    if names.iter().any(|n| {
        SENSITIVE_DIRS.contains(&n.as_str()) || SENSITIVE_BUNDLES.iter().any(|b| n.ends_with(b))
    }) {
        return true;
    }
    let Some(name) = names.last() else {
        return false;
    };
    let in_git = names[..names.len() - 1].iter().any(|n| n == ".git");
    let example = [".example", ".sample", ".template"]
        .iter()
        .any(|e| name.ends_with(e));
    let secret_name =
        (SENSITIVE_NAMES.contains(&name.as_str()) || name.starts_with(".env.")) && !example;
    let json = name.ends_with(".json");
    let key = SENSITIVE_EXT.iter().any(|e| name.ends_with(e))
        || ["id_rsa", "id_ed25519", "id_ecdsa"]
            .iter()
            .any(|k| name.starts_with(k))
        || name.contains(".keychain")
        || name.ends_with(".env")
        || name.contains(".tfstate")
        || name.ends_with(".tfvars")
        || name.ends_with("_history")
        || (json
            && (name.starts_with("credentials")
                || name.contains("service-account")
                || name.contains("firebase-adminsdk")))
        || password_export(name);
    secret_name || key || (in_git && name == "config")
}

/// `Err` for a path that must not be sent whatever the roots: a sensitive file, or one under
/// `/dev`, `/proc` or `/sys`.
fn guard(p: &Path, shown: &str) -> Result<(), String> {
    if sensitive(p) {
        return Err(format!("refused: sensitive file {shown}"));
    }
    if special(p) {
        return Err(format!("refused: {shown} is a device or kernel file"));
    }
    Ok(())
}

/// `roots`, resolved (missing ones left out).
pub(crate) fn resolved(roots: &[PathBuf]) -> Vec<PathBuf> {
    roots.iter().filter_map(|r| r.canonicalize().ok()).collect()
}

/// The folder directly in `home` that holds `p` when it is hidden (`.claude`, `.pooltime`,
/// `.ssh`, …) or `Library`: config and credentials live there.
pub(crate) fn private_top(p: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let home = home?;
    let home = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
    let first = p.strip_prefix(&home).ok()?.components().next()?;
    let name = first.as_os_str().to_string_lossy();
    (name.starts_with('.') || name.eq_ignore_ascii_case("Library")).then(|| home.join(first))
}

/// Whether `p` lies under one of `roots` (resolved). Inside a hidden folder of home (or
/// `~/Library`) only a root inside that folder counts (a session's job folder), never a broad one
/// such as a repo root configured as `~`, which would otherwise expose Claude's credentials or
/// pooltime's agent config.
pub(crate) fn covered(roots: &[PathBuf], p: &Path, home: Option<&Path>) -> bool {
    let top = private_top(p, home);
    roots
        .iter()
        .any(|r| p.starts_with(r) && top.as_ref().is_none_or(|t| r.starts_with(t)))
}

/// `path` with a leading `~` (alone or as `~/…`) replaced by `home`: transcripts show paths that
/// way, and a view can't know this machine's home.
pub(crate) fn expand_tilde(path: &str, home: Option<&Path>) -> PathBuf {
    match (path, home) {
        ("~", Some(home)) => home.to_path_buf(),
        (p, Some(home)) if p.starts_with("~/") => home.join(&p[2..]),
        (p, _) => PathBuf::from(p),
    }
}

/// The home folder's folders macOS guards (Files and Folders privacy): the first time a program
/// opens a file in one, macOS asks the user on that Mac, and the open waits for the answer, with
/// no time limit.
const PRIVACY_FOLDERS: [&str; 3] = ["Desktop", "Documents", "Downloads"];

/// The place macOS asks about before `path` (absolute) can be opened, as its privacy settings
/// name it: one of the home folder's [`PRIVACY_FOLDERS`], or the volumes under `/Volumes`.
/// However it is spelled: the disk ignores case, and has everything under `/System/Volumes/Data` too.
pub fn privacy_folder(path: &Path, home: Option<&Path>) -> Option<&'static str> {
    const DATA: [&str; 3] = ["system", "volumes", "data"];
    let names = |p: &Path| -> Vec<String> {
        let all = p.components().filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_string_lossy().to_lowercase()),
            _ => None,
        });
        let all: Vec<String> = all.collect();
        match all.strip_prefix(&DATA.map(str::to_owned)) {
            Some(rest) => rest.to_vec(),
            None => all,
        }
    };
    let at = names(path);
    if at.first().is_some_and(|f| f == "volumes") {
        return Some("network or removable volumes");
    }
    let first = at.strip_prefix(names(home?).as_slice())?.first()?;
    (PRIVACY_FOLDERS.into_iter()).find(|f| f.eq_ignore_ascii_case(first))
}

/// Why a read of `path` on `machine` did not finish within `waited`: in a folder macOS guards
/// (`folder`, see [`privacy_folder`]) that is almost surely its privacy prompt, waiting on that
/// Mac for an answer.
pub fn slow_read_error(
    path: &str,
    machine: &str,
    folder: Option<&str>,
    waited: std::time::Duration,
) -> String {
    match folder {
        Some(f) => {
            let place = if f.contains("volumes") {
                f.to_owned()
            } else {
                format!("the {f} folder")
            };
            format!(
                "{path} is in {place}, and macOS on {machine} is asking whether pooltime may \
                 open files there: answer that prompt on {machine} (or allow pooltime in System \
                 Settings › Privacy & Security › Files and Folders), then try again"
            )
        }
        None => format!(
            "{machine} did not finish reading {path} in {} s: try again in a moment (a long \
             session's first look takes a while), or its disk or folder may not be answering",
            waited.as_secs()
        ),
    }
}

/// What one session's transcript names (see `claude::refs`).
pub trait Referenced {
    /// Whether it names the file at `p` (absolute, `.` and `..` folded, symlinks as written).
    fn names(&self, p: &Path) -> bool;
    /// The HTML pages it names directly in the folder `dir` (absolute, folded).
    fn pages_in(&self, dir: &Path) -> Vec<PathBuf>;
    /// At most `max` of the HTML pages it names in the folder `dir` or one at most `depth` below
    /// it (absolute, folded), nearest first.
    fn pages_under(&self, dir: &Path, depth: usize, max: usize) -> Vec<PathBuf>;
}

/// The files one session opens besides the roots: those its transcript names, and the assets of
/// the HTML pages it names, when they are in the home folder, outside its hidden folders (but
/// those of `shared`) and `~/Library`, and in none of `protected` (the Claude config dir,
/// pooltime's state dir, …).
pub struct SessionFiles<'a> {
    pub refs: &'a dyn Referenced,
    pub protected: &'a [PathBuf],
    /// The hidden folders in home shared as if they weren't hidden (`share_hidden`, expanded).
    pub shared: &'a [PathBuf],
    /// This machine's name, for the hint on how to share a hidden folder.
    pub machine: &'a str,
}

/// How far below an HTML page's folder its assets may be.
const MAX_ASSET_DEPTH: usize = 6;
/// How far below the top of the git work tree a page is in its assets may be, when they are
/// elsewhere in that work tree than below the page (`../assets/logo.svg`).
const MAX_REPO_ASSET_DEPTH: usize = 12;
/// What a page loads by a relative path (stylesheets, scripts, images, fonts, media, subtitles)
/// and the pages it links to: the only files an HTML page opens for itself.
const ASSET_EXT: &[&str] = &[
    "css", "js", "mjs", "png", "jpg", "jpeg", "gif", "webp", "avif", "bmp", "svg", "ico", "heic",
    "heif", "tif", "tiff", "jxl", "woff", "woff2", "ttf", "otf", "eot", "mp4", "m4v", "mov",
    "webm", "ogv", "mp3", "wav", "ogg", "oga", "opus", "m4a", "aac", "flac", "aif", "aiff", "weba",
    "vtt", "html", "htm", "xhtml",
];
/// The largest page (and stylesheet) read for the assets it refers to.
const MAX_PAGE: u64 = 2 << 20;
/// Most references taken from one page or stylesheet.
const MAX_PAGE_REFS: usize = 2_000;
/// The longest URL taken from a page or stylesheet (a longer one is skipped, and no search for
/// where a value ends goes further).
const MAX_URL: usize = 2 << 10;
/// Most named pages looked at for one request (nearest first; each is parsed once per version,
/// [`parsed_urls`]): enough for a work tree whose other pages (a coverage report) come first.
const MAX_PAGES: usize = 128;
/// Most stylesheets and scripts looked into for one request.
const MAX_STYLESHEETS: usize = 64;
/// Pages and stylesheets whose parsed references are kept, and the path bytes they may hold in
/// all (the least recently used go first).
const PARSED_FILES: usize = 256;
const PARSED_BYTES: usize = 64 << 20;

/// The content of the regular file at `path` (`~/…` meaning this machine's home) when it lies
/// under one of `roots` (symlinks resolved on both sides), is not [`sensitive`], and is at most
/// [`MAX_FILE`]. The file is opened once, without following a final symlink or blocking on a
/// pipe, and the checks are made again on where the open file really is.
pub fn read(roots: &[PathBuf], path: &str) -> Result<Vec<u8>, String> {
    read_in(roots, path, crate::config::home_dir().as_deref())
}

/// [`read`], and for a view reading `session` also what that session names ([`SessionFiles`]).
pub fn read_for(
    roots: &[PathBuf],
    path: &str,
    session: Option<&SessionFiles>,
) -> Result<Vec<u8>, String> {
    read_with(roots, path, crate::config::home_dir().as_deref(), session)
}

fn read_in(roots: &[PathBuf], path: &str, home: Option<&Path>) -> Result<Vec<u8>, String> {
    read_with(roots, path, home, None)
}

/// Where else a session's view may mean by a path in the session's folder that isn't there (see
/// [`read_located`]).
pub struct Lookup<'a> {
    /// The session's folders (`~/…` meaning home; relative ones are left out), its working folder
    /// first.
    pub folders: &'a [String],
    /// Its transcript, when found.
    pub transcript: Option<&'a Path>,
    /// Nobody asked for the file: one in a folder macOS guards is not opened ([`GUARDED`]).
    pub quiet: bool,
}

/// Why such a file was not opened.
pub const GUARDED: &str = "in a folder macOS guards";

/// What [`read_located`] read: the content, and the file really read when it is not the one
/// asked for (absolute); for a [`Span`], the part asked for and the whole file's size.
#[derive(Debug)]
pub struct Located {
    pub bytes: Vec<u8>,
    pub at: Option<PathBuf>,
    pub size: Option<u64>,
}

/// Most tracked files of a repo looked at for a file by name.
const MAX_TRACKED: usize = 200_000;

/// [`read_for`], and when a session's view asks for a path in the session's folder (relative,
/// or absolute under one of [`Lookup::folders`]) that isn't there, where the session must have
/// meant: a link in a message (`profile-compare.html` in a code span) is joined to the session's
/// folder, while the file may be wherever a tool wrote it.
/// 1. The newest absolute or `~/…` path the end of the transcript names
///    ([`crate::fleet::claude::refs::mentions_ending`]) that ends with the relative path and is a
///    file, opened under the same rules as any read (roots, session grants, `share_hidden`,
///    sensitive files). When one such file exists but is refused, that refusal is the answer.
/// 2. Otherwise the one file git tracks in the folder's repo whose path ends with it.
/// 3. With none, or two or more, the newest such path anywhere in the transcript
///    ([`crate::fleet::claude::refs::mentions_ending_anywhere`]), as in 1: a long session names a
///    file in full once and by its name hours later. Still none: two or more tracked files are
///    ambiguous and open none (whatever an old mention was refused for).
///
/// [`Located::at`] says which file was read then (and for a relative path, where it is).
///
/// With a `span`, only that part of the file is read (the file may then be up to
/// [`MAX_SPANNED_FILE`]), and [`Located::size`] says how big it is.
pub fn read_located(
    roots: &[PathBuf],
    path: &str,
    session: Option<&SessionFiles>,
    lookup: Option<&Lookup>,
    span: Option<Span>,
) -> Result<Located, String> {
    read_located_span_in(
        roots,
        path,
        crate::config::home_dir().as_deref(),
        session,
        lookup,
        span,
    )
}

#[cfg(test)]
fn read_located_in(
    roots: &[PathBuf],
    path: &str,
    home: Option<&Path>,
    session: Option<&SessionFiles>,
    lookup: Option<&Lookup>,
) -> Result<Located, String> {
    read_located_span_in(roots, path, home, session, lookup, None)
}

fn read_located_span_in(
    roots: &[PathBuf],
    path: &str,
    home: Option<&Path>,
    session: Option<&SessionFiles>,
    lookup: Option<&Lookup>,
    span: Option<Span>,
) -> Result<Located, String> {
    let read = |p: &str| read_span_with(roots, p, home, session, span);
    let located = |(bytes, size): (Vec<u8>, u64), at: Option<PathBuf>| Located {
        bytes,
        at,
        size: span.map(|_| size),
    };
    let as_is = || read(path).map(|r| located(r, None));
    let (Some(lookup), Some(_)) = (lookup, session) else {
        return as_is();
    };
    let folders: Vec<PathBuf> = lookup
        .folders
        .iter()
        .map(|f| expand_tilde(f, home))
        .filter(|f| f.is_absolute() && f.parent().is_some())
        .map(|f| crate::fleet::claude::refs::fold(&f))
        .collect();
    let Some((asked, rel, folder)) = in_folder(&expand_tilde(path, home), &folders) else {
        return as_is();
    };
    let relative = !Path::new(path).is_absolute() && !path.starts_with('~');
    if asked.symlink_metadata().is_ok() {
        if !relative {
            return as_is();
        }
        let r = read(&asked.to_string_lossy())?;
        return Ok(located(r, Some(asked)));
    }
    let rel_s = rel.to_string_lossy().into_owned();
    let open = |p: &Path| read(&p.to_string_lossy()).map(|r| located(r, Some(p.to_path_buf())));
    // The first of these paths that is a file and may be read; the first refusal when there are
    // such files but none may.
    let first_of = |cands: Vec<PathBuf>| -> Result<Option<Located>, String> {
        let mut refused = None;
        for cand in &cands {
            if lookup.quiet && crate::fleet::claude::shown::guarded(cand, home) {
                return Err(GUARDED.into());
            }
            if !cand.is_file() {
                continue;
            }
            match open(cand) {
                Ok(found) => return Ok(Some(found)),
                Err(e) => {
                    refused.get_or_insert(e);
                }
            }
        }
        refused.map_or(Ok(None), Err)
    };
    // 1. Where the end of the session's transcript says such a file is, newest first.
    if let Some(t) = lookup.transcript {
        let cands = crate::fleet::claude::refs::mentions_ending(t, &rel_s, home);
        if let Some(found) = first_of(cands)? {
            return Ok(found);
        }
    }
    let missing = format!(
        "no file named {rel_s} in {} or mentioned in this session",
        folder.display()
    );
    // 2. The one file of that name git tracks in the folder's repo.
    let top = git_toplevel(&folder);
    let mut hits: Vec<PathBuf> = top
        .iter()
        .flat_map(|top| {
            git_tracked(top)
                .unwrap_or_default()
                .into_iter()
                .filter(|f| Path::new(f).ends_with(&rel))
                .map(|f| top.join(f))
        })
        .filter(|p| p.is_file())
        .collect();
    hits.dedup();
    if let [one] = hits.as_slice() {
        return open(one);
    }
    // 3. Where the session said it is any time before.
    if let Some(t) = lookup.transcript {
        let cands = crate::fleet::claude::refs::mentions_ending_anywhere(t, &rel_s, home);
        match first_of(cands) {
            Ok(Some(found)) => return Ok(found),
            // Which tracked files it could be says more than why an old mention won't open.
            Err(e) if hits.is_empty() => return Err(e),
            _ => {}
        }
    }
    match hits.as_slice() {
        [] => Err(missing),
        many => {
            let shown: Vec<String> = many
                .iter()
                .take(3)
                .map(|p| {
                    top.as_ref()
                        .and_then(|top| p.strip_prefix(top).ok())
                        .unwrap_or(p)
                        .to_string_lossy()
                        .into_owned()
                })
                .collect();
            Err(format!(
                "{missing}; {} files in its repo end with {rel_s}, which is ambiguous ({}{})",
                many.len(),
                shown.join(", "),
                if many.len() > shown.len() {
                    ", …"
                } else {
                    ""
                }
            ))
        }
    }
}

/// `given` as (the path asked for, that path relative to the folder, the folder) when it is a
/// relative path (in the first of `folders` that has it, else the first) or an absolute one in
/// one of `folders`; the relative part must be plain names (no `..`).
fn in_folder(given: &Path, folders: &[PathBuf]) -> Option<(PathBuf, PathBuf, PathBuf)> {
    let names = |r: &Path| {
        r.components().next().is_some() && r.components().all(|c| matches!(c, Component::Normal(_)))
    };
    if given.is_relative() {
        let rel: PathBuf = given
            .components()
            .filter(|c| *c != Component::CurDir)
            .collect();
        if !names(&rel) {
            return None;
        }
        let folder = folders
            .iter()
            .find(|f| f.join(&rel).symlink_metadata().is_ok())
            .or_else(|| folders.first())?;
        return Some((folder.join(&rel), rel, folder.clone()));
    }
    if given.components().any(|c| c == Component::ParentDir) {
        return None;
    }
    let folded = crate::fleet::claude::refs::fold(given);
    folders.iter().find_map(|f| {
        let rel = folded.strip_prefix(f).ok()?;
        names(rel).then(|| (folded.clone(), rel.to_path_buf(), f.clone()))
    })
}

/// The files git tracks in the work tree `top` (relative to it), at most [`MAX_TRACKED`].
fn git_tracked(top: &Path) -> Option<Vec<String>> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(top)
        .args(["ls-files", "-z"])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status.success().then(|| {
        out.stdout
            .split(|&b| b == 0)
            .filter(|f| !f.is_empty())
            .take(MAX_TRACKED)
            .map(|f| String::from_utf8_lossy(f).into_owned())
            .collect()
    })
}

/// Where a session's reference may open a file: strictly inside `home`, through no hidden folder
/// (nor a hidden file) at any depth, under a first folder that is not `Library`, and in none of
/// `protected`, nor `/dev`, `/proc` or `/sys`. A first folder in `shared` (resolved, directly in
/// home) counts as not hidden; below it the rule holds as anywhere. `p` is resolved.
fn session_place(p: &Path, home: &Path, protected: &[PathBuf], shared: &[PathBuf]) -> bool {
    let Ok(rest) = p.strip_prefix(home) else {
        return false;
    };
    let mut parts = rest.components();
    let first_ok = match parts.next() {
        Some(Component::Normal(first)) => {
            let name = first.to_string_lossy();
            if name.starts_with('.') {
                shared.contains(&home.join(first))
            } else {
                !name.eq_ignore_ascii_case("Library")
            }
        }
        _ => false,
    };
    first_ok && plain(parts.as_path()) && !special(p) && !protected.iter().any(|d| p.starts_with(d))
}

/// Whether every component of the relative path `p` is a plain name that is not hidden.
fn plain(p: &Path) -> bool {
    p.components()
        .all(|c| matches!(c, Component::Normal(n) if !n.to_string_lossy().starts_with('.')))
}

/// Why a session reference does or doesn't open the resolved file `real` (asked for as `lex`,
/// folded, and found open at `at`).
enum Grant {
    Yes,
    NotNamed,
    Elsewhere,
}

fn session_grant(
    s: &SessionFiles,
    lex: &Path,
    real: &Path,
    at: &Path,
    home: Option<&Path>,
) -> Grant {
    let Some(home) = home.and_then(|h| h.canonicalize().ok()) else {
        return Grant::Elsewhere;
    };
    // A home of `/` would hold every file.
    if home.parent().is_none() {
        return Grant::Elsewhere;
    }
    let protected: Vec<PathBuf> = s
        .protected
        .iter()
        .map(|p| p.canonicalize().unwrap_or_else(|_| p.clone()))
        .filter(|p| p.is_absolute() && !home.starts_with(p))
        .collect();
    let shared = shareable(s.shared, &home);
    let place = |p: &Path| session_place(p, &home, &protected, &shared);
    // The file itself is named (as asked for, or where it really is); a file found open
    // somewhere else than it resolved to counts only when that is named too.
    let named = (s.refs.names(lex) || s.refs.names(real)) && (at == real || s.refs.names(at));
    if named {
        return if place(real) && place(at) {
            Grant::Yes
        } else {
            Grant::Elsewhere
        };
    }
    if at == real && asset_of_named_page(s, lex, real, &place) {
        return Grant::Yes;
    }
    Grant::NotNamed
}

/// The lowercase extension of `p`'s name.
fn ext_of(p: &Path) -> String {
    p.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Whether `real` (asked for as `lex`) is an asset a page the session names refers to: a file of
/// a type a page loads ([`ASSET_EXT`], by its name as asked for and where it really is), that the
/// page's own markup or inline styles name by a relative (or absolute) URL, or that a stylesheet
/// the page names refers to by `url(…)` (one level, no further), really inside the page's scope
/// ([`asset_scope`]: its folder, at most [`MAX_ASSET_DEPTH`] folders below it, or the git work
/// tree it is in) and through no hidden folder. The page must be one that may be sent itself, and
/// not directly in home.
fn asset_of_named_page(
    s: &SessionFiles,
    lex: &Path,
    real: &Path,
    place: &dyn Fn(&Path) -> bool,
) -> bool {
    let (want, have) = (ext_of(lex), ext_of(real));
    if !ASSET_EXT.contains(&want.as_str()) || !ASSET_EXT.contains(&have.as_str()) {
        return false;
    }
    if !place(real) {
        return false;
    }
    // A reference matches as written, or (only when it has the same name) where it leads.
    let names = [lex.file_name(), real.file_name()];
    let matches = |cand: &Path| {
        cand == real
            || cand == lex
            || (names.contains(&cand.file_name()) && cand.canonicalize().is_ok_and(|c| c == real))
    };
    // Pages named in the folders above the file as asked for and above where it really is,
    // nearest first, then those named anywhere in the git work tree it is in (a sibling folder's
    // page), nearest to that work tree's top first. One look through the named pages per work
    // tree, however many there are.
    let mut found: Vec<PathBuf> = Vec::new();
    for (a, b) in lex
        .ancestors()
        .skip(1)
        .zip(real.ancestors().skip(1))
        .take(MAX_ASSET_DEPTH)
    {
        found.extend(s.refs.pages_in(a));
        found.extend(s.refs.pages_in(b));
    }
    for dir in [lex.parent(), real.parent()].into_iter().flatten() {
        if let Some(top) = work_tree(dir, place) {
            found.extend(s.refs.pages_under(&top, MAX_REPO_ASSET_DEPTH, MAX_PAGES));
        }
    }
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let (mut looked, mut sheets) = (0usize, 0usize);
    'pages: for page in found {
        if !seen.insert(page.clone()) {
            continue;
        }
        looked += 1;
        if looked > MAX_PAGES {
            break 'pages;
        }
        let Some((rp, folder)) = sendable_page(&page, place) else {
            continue;
        };
        let scope = asset_scope(&folder, place);
        let within = |p: &Path| asset_within(p, &folder, &scope);
        if !within(real) {
            continue;
        }
        let Some(refs) = parsed_urls(&rp, &Kind::Page) else {
            continue;
        };
        if refs.iter().any(|r| matches(r)) {
            return true;
        }
        // A stylesheet the page names brings what it refers to (relative to itself), and a
        // script the paths it holds (relative to the page, as the browser takes them).
        for sub in refs.iter() {
            let kind = match ext_of(sub).as_str() {
                "css" => Kind::Css,
                "js" | "mjs" => Kind::Script(folder.clone()),
                _ => continue,
            };
            if sheets >= MAX_STYLESHEETS {
                break 'pages;
            }
            sheets += 1;
            let Ok(sub_real) = sub.canonicalize() else {
                continue;
            };
            if !within(&sub_real) || !place(&sub_real) || guard(&sub_real, "").is_err() {
                continue;
            }
            if parsed_urls(&sub_real, &kind).is_some_and(|u| u.iter().any(|r| matches(r))) {
                return true;
            }
        }
    }
    false
}

/// Where the assets of a page in `folder` (resolved) may be: the top of the git work tree it is
/// in (the nearest folder above it holding `.git`), when that is a place a session's references
/// open ([`session_place`]: strictly inside home, through no hidden folder, …), so a mock in
/// `design/` shows `../assets/logo.svg`; else the page's folder alone.
fn asset_scope(folder: &Path, place: &dyn Fn(&Path) -> bool) -> PathBuf {
    work_tree(folder, place).unwrap_or_else(|| folder.to_path_buf())
}

/// The top of the git work tree `dir` is in (the nearest folder above it, itself included, that
/// holds `.git`, at most [`MAX_REPO_ASSET_DEPTH`] up), as `dir` is written (named pages are kept
/// as the transcript wrote them), when it and `dir`, resolved, are places a session's references
/// open (so no folder between them is hidden).
fn work_tree(dir: &Path, place: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    let top = dir
        .ancestors()
        .take(MAX_REPO_ASSET_DEPTH)
        .find(|d| d.join(".git").symlink_metadata().is_ok())?;
    let (rd, rt) = (dir.canonicalize().ok()?, top.canonicalize().ok()?);
    (rd.starts_with(&rt) && place(&rd) && place(&rt)).then(|| top.to_path_buf())
}

/// Whether `p` (resolved) is where a page in `folder` may load from (`scope`, [`asset_scope`]):
/// below the page's folder at most [`MAX_ASSET_DEPTH`] folders down, or elsewhere in its work
/// tree at most [`MAX_REPO_ASSET_DEPTH`] down, through no hidden folder either way.
fn asset_within(p: &Path, folder: &Path, scope: &Path) -> bool {
    let (base, depth) = match p.strip_prefix(folder) {
        Ok(_) => (folder, MAX_ASSET_DEPTH),
        Err(_) => (scope, MAX_REPO_ASSET_DEPTH),
    };
    p.strip_prefix(base)
        .is_ok_and(|b| plain(b) && b.components().count() <= depth)
}

/// Which version of a file parsed references belong to: (dev, inode, mtime s, mtime ns, ctime s,
/// ctime ns, length). The change time is set by the kernel, so a rewrite of the same size whose
/// modification time was set back (`touch -r`) is still a new version.
pub(crate) type Version = (u64, u64, i64, i64, i64, i64, u64);

pub(crate) fn version(meta: &std::fs::Metadata) -> Version {
    use std::os::unix::fs::MetadataExt;
    (
        meta.dev(),
        meta.ino(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
        meta.len(),
    )
}

/// One file's parsed references: its version, the references, when last used, and their path
/// bytes.
struct ParsedFile {
    version: Version,
    urls: std::sync::Arc<Vec<PathBuf>>,
    used: u64,
    bytes: usize,
}

/// How a file's references are read ([`parsed_urls`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Kind {
    /// An HTML page: the URLs of its markup ([`urls_in`]) and the quoted paths of files a page
    /// loads in its inline scripts ([`quoted_paths_into`]), relative to its folder.
    Page,
    /// A stylesheet: its `url(…)`s, relative to itself.
    Css,
    /// A script a page runs: the quoted paths of files a page loads in it, relative to the folder
    /// of that page (where the browser resolves them).
    Script(PathBuf),
}

/// Parsed references by resolved path and how it was read.
type Parsed = HashMap<(PathBuf, Kind), ParsedFile>;
static PARSED: std::sync::LazyLock<std::sync::Mutex<(Parsed, u64)>> =
    std::sync::LazyLock::new(Default::default);

/// Drop the least recently used entries of `parsed` (never `keep`) until it holds at most
/// `max_files` entries and `max_bytes` path bytes.
fn evict_parsed(parsed: &mut Parsed, keep: &(PathBuf, Kind), max_files: usize, max_bytes: usize) {
    let mut total: usize = parsed.values().map(|e| e.bytes).sum();
    while parsed.len() > max_files || total > max_bytes {
        let Some(oldest) = parsed
            .iter()
            .filter(|(k, _)| *k != keep)
            .min_by_key(|(_, e)| e.used)
            .map(|(k, _)| k.clone())
        else {
            return;
        };
        if let Some(e) = parsed.remove(&oldest) {
            total -= e.bytes;
        }
    }
}

/// The local files the page, stylesheet or script at `real` (resolved) refers to ([`Kind`]),
/// parsed once per version of the file.
fn parsed_urls(real: &Path, kind: &Kind) -> Option<std::sync::Arc<Vec<PathBuf>>> {
    let key = (real.to_path_buf(), kind.clone());
    let now = version(&std::fs::metadata(real).ok()?);
    {
        let mut g = PARSED.lock().unwrap_or_else(|p| p.into_inner());
        g.1 += 1;
        let tick = g.1;
        if let Some(e) = g.0.get_mut(&key) {
            if e.version == now {
                e.used = tick;
                return Some(e.urls.clone());
            }
        }
    }
    let (text, meta) = read_small(real)?;
    let urls = std::sync::Arc::new(match kind {
        Kind::Page => {
            let base = real.parent()?;
            let mut out = Urls::of(urls_in(&text, base));
            quoted_paths_into(&mut out, &text, base);
            out.list
        }
        Kind::Css => css_urls(&text, real.parent()?),
        Kind::Script(base) => {
            let mut out = Urls::default();
            quoted_paths_into(&mut out, &text, base);
            out.list
        }
    });
    let bytes = urls.iter().map(|u| u.as_os_str().len()).sum();
    let mut g = PARSED.lock().unwrap_or_else(|p| p.into_inner());
    g.1 += 1;
    let used = g.1;
    let entry = ParsedFile {
        version: version(&meta),
        urls: urls.clone(),
        used,
        bytes,
    };
    g.0.insert(key.clone(), entry);
    evict_parsed(&mut g.0, &key, PARSED_FILES, PARSED_BYTES);
    Some(urls)
}

/// The named page `page`, resolved, with its folder, when it may be sent itself: not sensitive,
/// a regular HTML file, in a place a session grant opens, and not directly in home.
fn sendable_page(page: &Path, place: &dyn Fn(&Path) -> bool) -> Option<(PathBuf, PathBuf)> {
    guard(page, "").ok()?;
    let rp = page.canonicalize().ok()?;
    let folder = rp.parent()?.to_path_buf();
    let html = ["html", "htm", "xhtml"].contains(&ext_of(&rp).as_str());
    (html && rp.is_file() && guard(&rp, "").is_ok() && place(&rp) && place(&folder))
        .then_some((rp, folder))
}

/// The text of the regular file at `real` (resolved) when it is at most [`MAX_PAGE`], opened as
/// [`read`] opens files: no final symlink followed, no pipe waited on, and only when the open
/// file really is `real`.
fn read_small(real: &Path) -> Option<(String, std::fs::Metadata)> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(real)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_PAGE || fd_path(&file)? != real {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_PAGE).read_to_end(&mut bytes).ok()?;
    Some((String::from_utf8_lossy(&bytes).into_owned(), meta))
}

/// The local files a page's markup refers to (`src`, `href`, `poster`, `srcset` and CSS `url(…)`
/// in inline styles), as paths: relative ones joined to `base` (the page's folder), absolute and
/// `file://` ones as they are, `.` and `..` folded. Web links, `data:`, anchors and the like are
/// left out, as are values longer than [`MAX_URL`]; at most [`MAX_PAGE_REFS`] are kept. Linear in
/// the page's length: no search for where a value ends goes past [`MAX_URL`] or the start of the
/// next attribute.
fn urls_in(html: &str, base: &Path) -> Vec<PathBuf> {
    let lower = html.to_ascii_lowercase();
    let mut out = Urls::default();
    for attr in ["src", "href", "poster", "srcset"] {
        let mut from = 0;
        while let Some(i) = lower[from..].find(attr).map(|i| i + from) {
            from = i + attr.len();
            let before = lower[..i].bytes().next_back();
            if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_') {
                continue;
            }
            let mut at = skip_space(html, from);
            if html.as_bytes().get(at) != Some(&b'=') {
                continue;
            }
            at = skip_space(html, at + 1);
            let v = match html.as_bytes().get(at) {
                Some(&q @ (b'"' | b'\'')) => {
                    // Up to the closing quote, or another tag (a missing quote).
                    match ends_within(html, at + 1, |c| c == q || c == b'<' || c == b'>') {
                        Some(end) if html.as_bytes()[end] == q => &html[at + 1..end],
                        _ => continue,
                    }
                }
                Some(_) => {
                    // Unquoted: up to a space, the tag's end, or anything that starts another
                    // attribute or value.
                    let end = ends_within(html, at, |c| {
                        c.is_ascii_whitespace()
                            || matches!(c, b'>' | b'<' | b'=' | b'"' | b'\'' | b'`')
                    })
                    .unwrap_or(html.len());
                    if end - at > MAX_URL {
                        continue;
                    }
                    &html[at..end]
                }
                None => break,
            };
            if attr == "srcset" {
                for part in v.split(',') {
                    if let Some(u) = part.split_whitespace().next() {
                        out.push(u, base);
                    }
                }
            } else {
                out.push(v, base);
            }
            if out.full() {
                return out.list;
            }
        }
    }
    css_urls_into(&mut out, html, &lower, base);
    out.list
}

/// The local files CSS `url(…)`s in `css` refer to, relative to `base` ([`urls_in`]'s limits).
fn css_urls(css: &str, base: &Path) -> Vec<PathBuf> {
    let mut out = Urls::default();
    css_urls_into(&mut out, css, &css.to_ascii_lowercase(), base);
    out.list
}

fn css_urls_into(out: &mut Urls, css: &str, lower: &str, base: &Path) {
    let mut from = 0;
    while !out.full() {
        let Some(i) = lower[from..].find("url(").map(|i| i + from) else {
            break;
        };
        from = i + 4;
        // Up to the closing parenthesis, not past the next `url(` or the rule's end.
        let Some(end) = ends_within(css, from, |c| {
            matches!(c, b')' | b'(' | b'\n' | b';' | b'{' | b'}')
        }) else {
            continue;
        };
        if css.as_bytes()[end] != b')' {
            continue;
        }
        let v = css[from..end]
            .trim()
            .trim_matches(|c| c == '"' || c == '\'');
        out.push(v, base);
    }
}

/// Quoted paths in `text` (`'shots/a.png'`, `"../assets/b.svg"`, `` `v.mp4` ``) to a file of a
/// type a page loads ([`ASSET_EXT`]), as a script names the images it puts in the page; relative
/// ones joined to `base`. A quoted value with white space, a template's `${`, or longer than
/// [`MAX_URL`] is skipped, and nothing past a line's end, `<` or `>` is taken for a value. Linear
/// in the length of `text`: from a quote, no search goes past [`MAX_URL`] or the next quote of its
/// kind.
fn quoted_paths_into(out: &mut Urls, text: &str, base: &Path) {
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() && !out.full() {
        let q = b[i];
        if !matches!(q, b'"' | b'\'' | b'`') {
            i += 1;
            continue;
        }
        match ends_within(text, i + 1, |c| matches!(c, b'\n' | b'<' | b'>') || c == q) {
            Some(end) if b[end] == q => {
                let v = &text[i + 1..end];
                let path = v.split(['#', '?']).next().unwrap_or("");
                let typed = path
                    .rsplit_once('.')
                    .is_some_and(|(_, e)| ASSET_EXT.contains(&e.to_ascii_lowercase().as_str()));
                if typed && !v.contains("${") && !v.bytes().any(|c| c.is_ascii_whitespace()) {
                    out.push(v, base);
                }
                i = end + 1;
            }
            _ => i += 1,
        }
    }
}

/// The index of the first byte from `from` on for which `stop` holds, looking at most
/// [`MAX_URL`] bytes ahead. `stop` only ever holds for ASCII bytes, so the index is a character
/// boundary.
fn ends_within(s: &str, from: usize, stop: impl Fn(u8) -> bool) -> Option<usize> {
    let bytes = s.as_bytes();
    let to = bytes.len().min(from.saturating_add(MAX_URL + 1));
    bytes
        .get(from..to)?
        .iter()
        .position(|&c| stop(c))
        .map(|i| from + i)
}

/// `from` past any ASCII white space (at most [`MAX_URL`] bytes of it).
fn skip_space(s: &str, from: usize) -> usize {
    ends_within(s, from, |c| !c.is_ascii_whitespace()).unwrap_or(s.len())
}

/// `s` with its `%XX` escapes decoded; `None` when one is broken or the result isn't UTF-8.
fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The local references found so far, each once.
#[derive(Default)]
struct Urls {
    list: Vec<PathBuf>,
    seen: HashSet<PathBuf>,
}

impl Urls {
    /// Those found in `list` already.
    fn of(list: Vec<PathBuf>) -> Urls {
        let seen = list.iter().cloned().collect();
        Urls { list, seen }
    }

    fn full(&self) -> bool {
        self.list.len() >= MAX_PAGE_REFS
    }

    /// Keep the local reference `url` (relative to `base`) as a path.
    fn push(&mut self, url: &str, base: &Path) {
        let u = url.trim();
        if u.is_empty() || u.len() > MAX_URL || self.full() {
            return;
        }
        let lower = u.to_ascii_lowercase();
        if u.starts_with('#')
            || u.starts_with("//")
            || lower.starts_with("data:")
            || lower.starts_with("blob:")
        {
            return;
        }
        let (u, absolute) = match u.strip_prefix("file://") {
            Some(rest) => (rest, true),
            None => {
                let scheme = u.split_once(':').map(|(s, _)| s);
                if scheme.is_some_and(|s| {
                    !s.is_empty()
                        && !s.contains('/')
                        && s.chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
                }) {
                    return;
                }
                (u, u.starts_with('/'))
            }
        };
        // As the browser asks for it: percent-decoded (`a%20b.png`, `caf%C3%A9.png`).
        let Some(u) = percent_decode(u.split(['#', '?']).next().unwrap_or("")) else {
            return;
        };
        if u.is_empty() {
            return;
        }
        let p = if absolute {
            PathBuf::from(&u)
        } else {
            base.join(&u)
        };
        let p = crate::fleet::claude::refs::fold(&p);
        if self.seen.insert(p.clone()) {
            self.list.push(p);
        }
    }
}

fn read_with(
    roots: &[PathBuf],
    path: &str,
    home: Option<&Path>,
    session: Option<&SessionFiles>,
) -> Result<Vec<u8>, String> {
    read_span_with(roots, path, home, session, None).map(|(bytes, _)| bytes)
}

/// [`read_with`], of the whole file (at most [`MAX_FILE`]) or of a `span` of it (a file of at
/// most [`MAX_SPANNED_FILE`], by its type); also the file's size.
fn read_span_with(
    roots: &[PathBuf],
    path: &str,
    home: Option<&Path>,
    session: Option<&SessionFiles>,
    span: Option<Span>,
) -> Result<(Vec<u8>, u64), String> {
    use std::io::{Read, Seek};
    use std::os::unix::fs::OpenOptionsExt;

    const ROOTS: &str = "this machine's repos, temp folders or session job folders";
    let given = expand_tilde(path, home);
    let limit_of = |p: &Path| match ext_of(p).as_str() {
        _ if span.is_none() => MAX_FILE,
        "apk" => MAX_APK,
        ext if SPAN_EXT.contains(&ext) => MAX_SPANNED_FILE,
        _ => MAX_FILE,
    };
    let too_big = |len: u64, limit: u64| {
        format!(
            "{path} is {} MiB; the limit is {} MiB",
            len >> 20,
            limit >> 20
        )
    };
    guard(&given, path)?;
    let real = given
        .canonicalize()
        .map_err(|_| format!("no file at {path}"))?;
    // `..` is folded without following links, so a folded path that climbs out of a link names
    // another file than the one it opens: then only where it really is counts.
    let lex = {
        let folded = crate::fleet::claude::refs::fold(&given);
        let climbs = given.components().any(|c| c == Component::ParentDir);
        if !climbs || folded.canonicalize().is_ok_and(|f| f == real) {
            folded
        } else {
            real.clone()
        }
    };
    let refuse = |grant: Option<Grant>| match grant {
        None => format!("{path} is not under {ROOTS}"),
        Some(Grant::NotNamed | Grant::Yes) => {
            format!("{path} is not referenced by this session and not under {ROOTS}")
        }
        Some(Grant::Elsewhere) => format!(
            "{path} is referenced by this session but not under {ROOTS}, and a session's \
             references only open files in the home folder outside its hidden folders, \
             ~/Library and the Claude and pooltime folders{}",
            session
                .and_then(|s| share_hint(&real, home, s))
                .unwrap_or_default()
        ),
    };
    let roots = resolved(roots);
    let check = |p: &Path| {
        guard(p, path)?;
        if covered(&roots, p, home) {
            return Ok(());
        }
        match session.map(|s| session_grant(s, &lex, &real, p, home)) {
            Some(Grant::Yes) => Ok(()),
            grant => Err(refuse(grant)),
        }
    };
    check(&real)?;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&real)
        .map_err(|_| format!("no file at {path}"))?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(format!("{path} is not a file"));
    }
    // What the file really is decides too (a `clip.mp4` that links to a large `dump.sql`).
    let limit = limit_of(&given).min(limit_of(&real));
    if meta.len() > limit {
        return Err(too_big(meta.len(), limit));
    }
    let opened = fd_path(&file).ok_or_else(|| format!("can't tell where {path} is"))?;
    check(&opened)?;
    let (from, want) = match span {
        Some(Span { offset, len }) => (offset.min(meta.len()), len.min(MAX_SPAN)),
        None => (0, limit + 1),
    };
    if from > 0 {
        file.seek(std::io::SeekFrom::Start(from))
            .map_err(|e| e.to_string())?;
    }
    let mut bytes =
        Vec::with_capacity(usize::try_from(meta.len().saturating_sub(from).min(want)).unwrap_or(0));
    file.take(want)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if span.is_none() && bytes.len() as u64 > MAX_FILE {
        return Err(too_big(bytes.len() as u64, MAX_FILE));
    }
    Ok((bytes, meta.len()))
}

/// How to open the resolved file `real`, refused for a session, when it is in a hidden folder
/// directly in `home` that isn't shared but could be ([`shareable_hidden`]).
fn share_hint(real: &Path, home: Option<&Path>, s: &SessionFiles) -> Option<String> {
    let home = home?;
    let top = private_top(real, Some(home))?;
    let name = top.file_name()?.to_string_lossy().into_owned();
    if !name.starts_with('.') {
        return None;
    }
    let top = shareable_hidden(&top, home).ok()?;
    if shareable(s.shared, home).contains(&top) {
        return None;
    }
    let dir = format!("~/{name}");
    Some(format!(
        "; to open files in {dir}, run `pooltime agent set --share-hidden {dir}` on {}",
        s.machine
    ))
}

/// Where the open `file` really is, per the kernel.
#[cfg(target_os = "macos")]
fn fd_path(file: &std::fs::File) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::AsRawFd;
    let mut buf = vec![0u8; libc::MAXPATHLEN as usize];
    // SAFETY: F_GETPATH writes at most MAXPATHLEN bytes, NUL-terminated, into `buf`.
    let rc = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) };
    if rc == -1 {
        return None;
    }
    let len = buf.iter().position(|&b| b == 0)?;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..len])))
}

/// Where the open `file` really is, per the kernel.
#[cfg(target_os = "linux")]
fn fd_path(file: &std::fs::File) -> Option<PathBuf> {
    use std::os::unix::io::AsRawFd;
    std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()
}

/// Elsewhere the open file's path can't be checked, so nothing is sent.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn fd_path(_file: &std::fs::File) -> Option<PathBuf> {
    None
}

/// Most paths [`list`] returns.
pub const MAX_LISTED: usize = 200;
/// Most paths looked at in one listing.
const MAX_SCANNED: usize = 50_000;
/// How deep a listing outside a git repo goes.
const MAX_DEPTH: usize = 12;
/// Folders a listing outside a git repo doesn't go into (besides hidden ones): build output,
/// dependencies and macOS's `Library`.
const SKIPPED_DIRS: [&str; 6] = [
    "node_modules",
    "target",
    "__pycache__",
    "Pods",
    "DerivedData",
    "Library",
];

/// Paths (relative to `dir`, which must lie under one of `roots`; `~/…` meaning this machine's
/// home) whose path contains `query` (case-insensitive), shortest first: git's tracked and
/// untracked-but-not-ignored files, or a capped walk outside a repo. [`sensitive`] paths are
/// left out, and a sensitive `dir` is refused.
pub fn list(roots: &[PathBuf], dir: &str, query: &str) -> Result<Vec<String>, String> {
    list_in(roots, dir, query, crate::config::home_dir().as_deref())
}

fn list_in(
    roots: &[PathBuf],
    dir: &str,
    query: &str,
    home: Option<&Path>,
) -> Result<Vec<String>, String> {
    let given = expand_tilde(dir, home);
    guard(&given, dir)?;
    let real = given
        .canonicalize()
        .map_err(|_| format!("no folder at {dir}"))?;
    guard(&real, dir)?;
    let allowed = covered(&resolved(roots), &real, home);
    if !allowed || !real.is_dir() {
        return Err(format!("{dir} is not under this machine's repos"));
    }
    let all = git_files(&real).unwrap_or_else(|| walk(&real, MAX_SCANNED));
    let q = query.to_lowercase();
    let mut hits: Vec<String> = all
        .into_iter()
        .filter(|p| p.to_lowercase().contains(&q) && !sensitive(Path::new(p)))
        .collect();
    hits.sort_by(|a, b| (a.len(), a).cmp(&(b.len(), b)));
    hits.truncate(MAX_LISTED);
    Ok(hits)
}

fn git_files(dir: &Path) -> Option<Vec<String>> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .split('\0')
            .filter(|f| !f.is_empty())
            .take(MAX_SCANNED)
            .map(str::to_owned)
            .collect()
    })
}

/// The files under `dir`, looking at no more than `max_scanned` entries (folders included) and
/// [`MAX_DEPTH`] folders deep, skipping hidden, [`SKIPPED_DIRS`] and sensitive folders and not
/// following symlinks.
fn walk(dir: &Path, max_scanned: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut scanned = 0usize;
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((d, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            scanned += 1;
            if scanned > max_scanned {
                return out;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || SKIPPED_DIRS.contains(&name.as_str()) {
                continue;
            }
            let p = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => {
                    if depth + 1 < MAX_DEPTH && !sensitive(Path::new(&name)) {
                        stack.push((p, depth + 1));
                    }
                }
                Ok(t) if t.is_file() => {
                    if let Ok(rel) = p.strip_prefix(dir) {
                        out.push(rel.to_string_lossy().into_owned());
                    }
                }
                _ => {}
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privacy_folders_are_the_ones_macos_asks_about() {
        let home = Path::new("/Users/me");
        let at = |p: &str| privacy_folder(Path::new(p), Some(home));
        assert_eq!(at("/Users/me/Documents/mockups/a.png"), Some("Documents"));
        assert_eq!(at("/Users/me/Desktop/shot.png"), Some("Desktop"));
        assert_eq!(at("/Users/me/Downloads/x.zip"), Some("Downloads"));
        assert_eq!(
            at("/Volumes/nas/share/a.txt"),
            Some("network or removable volumes")
        );
        for other in [
            "/Users/me/downloads/x.zip",
            "/users/ME/DOWNLOADS/x.zip",
            "/System/Volumes/Data/Users/me/Downloads/x.zip",
            "/system/volumes/data/users/me/downloads/x.zip",
        ] {
            assert_eq!(at(other), Some("Downloads"), "{other}");
        }
        assert!(at("/System/Volumes/Data/Volumes/nas/a.txt").is_some());
        assert_eq!(at("/System/Volumes/Data/Users/me/git/a.rs"), None);
        assert_eq!(at("/Users/me/git/repo/a.rs"), None);
        assert_eq!(at("/Users/me/DocumentsOld/a.txt"), None, "a prefix only");
        assert_eq!(at("/Users/other/Documents/a.txt"), None, "another user's");
        assert_eq!(
            privacy_folder(Path::new("/Users/me/Documents/a"), None),
            None
        );
    }

    #[test]
    fn a_read_that_hangs_says_why_and_what_to_do() {
        let wait = std::time::Duration::from_secs(20);
        let e = slow_read_error("~/Documents/a.png", "laptop", Some("Documents"), wait);
        assert!(e.contains("Documents folder"), "{e}");
        assert!(e.contains("laptop"), "{e}");
        assert!(e.contains("Privacy & Security"), "{e}");
        let e = slow_read_error("/srv/a.txt", "mini", None, wait);
        assert!(e.contains("20 s"), "{e}");
        assert!(e.contains("mini"), "{e}");
    }

    #[test]
    fn lists_matching_files_under_a_root_only() {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repo");
        std::fs::create_dir_all(repo.join("src/auth")).unwrap();
        std::fs::create_dir_all(repo.join("node_modules/x")).unwrap();
        std::fs::write(repo.join("src/auth/redirect.rs"), b"").unwrap();
        std::fs::write(repo.join("src/main.rs"), b"").unwrap();
        std::fs::write(repo.join("node_modules/x/redirect.js"), b"").unwrap();
        let roots = vec![repo.clone()];
        let got = list(&roots, repo.to_str().unwrap(), "REDIR").unwrap();
        assert_eq!(got, ["src/auth/redirect.rs"]);
        assert_eq!(list(&roots, repo.to_str().unwrap(), "").unwrap().len(), 2);
        assert!(list(&roots, d.path().to_str().unwrap(), "").is_err());
    }

    /// Also names that git quotes unless it is told not to.
    #[test]
    fn files_in_a_git_project_are_listed_by_their_real_names() {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let mut git = std::process::Command::new("git");
        let made = git.arg("-C").arg(&repo).args(["init", "-q"]).status();
        assert!(made.unwrap().success());
        for name in ["café.md", "say \"hi\".md", "clé.pem"] {
            std::fs::write(repo.join(name), b"").unwrap();
        }
        let roots = vec![repo.clone()];
        let find = |q: &str| list(&roots, repo.to_str().unwrap(), q).unwrap();
        assert_eq!(find("café"), ["café.md"]);
        assert_eq!(find(".md").len(), 2);
        assert_eq!(find("hi"), ["say \"hi\".md"]);
        assert!(find("pem").is_empty());
    }

    #[test]
    fn only_files_under_a_root_are_read() {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repo");
        std::fs::create_dir_all(repo.join("build")).unwrap();
        std::fs::write(repo.join("build/shot.png"), b"png").unwrap();
        let secret = d.path().join("secret.txt");
        std::fs::write(&secret, b"no").unwrap();
        let roots = vec![repo.clone()];
        let p = |p: &Path| p.to_string_lossy().into_owned();
        assert_eq!(
            read(&roots, &p(&repo.join("build/shot.png"))).unwrap(),
            b"png"
        );
        assert!(read(&roots, &p(&secret)).is_err());
        assert!(read(&roots, &p(&repo.join("build/../../secret.txt"))).is_err());
        assert!(read(&roots, &p(&repo.join("build"))).is_err());
        std::os::unix::fs::symlink(&secret, repo.join("link")).unwrap();
        assert!(read(&roots, &p(&repo.join("link"))).is_err());
    }

    /// A config dir with a current job `cur` (holding `tmp/shot.png`), a stale job `old`, and
    /// credentials and settings at its top.
    fn config_dir() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join("claude");
        for id in ["cur", "old"] {
            std::fs::create_dir_all(cfg.join("jobs").join(id).join("tmp")).unwrap();
            std::fs::write(cfg.join("jobs").join(id).join("tmp/shot.png"), b"png").unwrap();
        }
        std::fs::write(cfg.join(".credentials.json"), b"secret").unwrap();
        std::fs::write(cfg.join("settings.json"), b"{}").unwrap();
        (d, cfg)
    }

    fn s(p: &Path) -> String {
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn a_current_sessions_job_folder_is_read() {
        let (_d, cfg) = config_dir();
        let roots = job_roots(&cfg, ["cur"]);
        let shot = cfg.join("jobs/cur/tmp/shot.png");
        assert_eq!(read(&roots, &s(&shot)).unwrap(), b"png");
    }

    #[test]
    fn a_stale_or_unknown_job_is_refused() {
        let (_d, cfg) = config_dir();
        let roots = job_roots(&cfg, ["cur", "gone", "../jobs/old", ""]);
        assert_eq!(roots.len(), 1);
        let err = read(&roots, &s(&cfg.join("jobs/old/tmp/shot.png"))).unwrap_err();
        assert!(
            err.ends_with("is not under this machine's repos, temp folders or session job folders")
        );
        // `jobs/` itself is never a root.
        assert!(read(&roots, &s(&cfg.join("jobs"))).is_err());
    }

    #[test]
    fn nothing_else_in_the_config_dir_is_read() {
        let (_d, cfg) = config_dir();
        let roots = job_roots(&cfg, ["cur"]);
        assert!(read(&roots, &s(&cfg.join(".credentials.json"))).is_err());
        assert!(read(&roots, &s(&cfg.join("settings.json"))).is_err());
        let escape = cfg.join("jobs/cur/../../.credentials.json");
        assert!(read(&roots, &s(&escape)).is_err());
        let escape = cfg.join("jobs/cur/tmp/../../old/tmp/shot.png");
        assert!(read(&roots, &s(&escape)).is_err());
    }

    #[test]
    fn a_symlink_out_of_a_job_folder_is_refused() {
        let (_d, cfg) = config_dir();
        let job = cfg.join("jobs/cur");
        std::os::unix::fs::symlink(cfg.join(".credentials.json"), job.join("tmp/creds")).unwrap();
        std::os::unix::fs::symlink(&cfg, job.join("tmp/up")).unwrap();
        let roots = job_roots(&cfg, ["cur"]);
        assert!(read(&roots, &s(&job.join("tmp/creds"))).is_err());
        assert!(read(&roots, &s(&job.join("tmp/up/settings.json"))).is_err());
    }

    #[test]
    fn a_job_folder_that_links_elsewhere_is_not_a_root() {
        let (_d, cfg) = config_dir();
        std::os::unix::fs::symlink(&cfg, cfg.join("jobs/home")).unwrap();
        std::os::unix::fs::symlink(cfg.join("jobs/cur"), cfg.join("jobs/alias")).unwrap();
        assert!(job_roots(&cfg, ["home", "alias"]).is_empty());
        let roots = job_roots(&cfg, ["home"]);
        assert!(read(&roots, &s(&cfg.join("jobs/home/.credentials.json"))).is_err());
    }

    #[test]
    fn a_tilde_path_means_this_machines_home() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        let repo = home.join("src/app");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("mock.html"), b"<p>").unwrap();
        std::fs::write(home.join("notes.txt"), b"no").unwrap();
        let roots = vec![repo.clone()];
        let h = Some(home.as_path());
        assert_eq!(read_in(&roots, "~/src/app/mock.html", h).unwrap(), b"<p>");
        // The same root checks apply afterwards.
        let err = read_in(&roots, "~/notes.txt", h).unwrap_err();
        assert!(err.starts_with("~/notes.txt is not under"));
        assert!(read_in(&roots, "~/src/app/../../notes.txt", h).is_err());
        assert!(read_in(&roots, "~", h).is_err());
        // Only a leading `~/` or a bare `~` is expanded.
        assert!(read_in(&roots, "~src/app/mock.html", h).is_err());
        assert!(read_in(&roots, "~/src/app/mock.html", None).is_err());
        assert_eq!(
            list_in(&roots, "~/src/app", "mock", h).unwrap(),
            ["mock.html"]
        );
        assert_eq!(expand_tilde("~", h), home);
        assert_eq!(expand_tilde("/x/~/y", h), PathBuf::from("/x/~/y"));
    }

    /// A home holding a project folder, a plain folder, a Claude config dir, pooltime's own
    /// folder and the folders no session root may be: credentials, settings, another Claude
    /// profile, Codex.
    fn home_dir() -> (tempfile::TempDir, PathBuf, Vec<PathBuf>) {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        for sub in [
            "src/app/design",
            "git/notes",
            ".claude/projects",
            ".claude-x/projects",
            ".pooltime/fleet",
            ".codex",
            ".ssh",
            ".aws",
            ".config/gh",
            "Library/Keychains",
        ] {
            std::fs::create_dir_all(home.join(sub)).unwrap();
        }
        let protected = vec![home.join(".claude"), home.join(".pooltime")];
        (d, home, protected)
    }

    /// `src/app` is a git work tree; nothing else is.
    fn app_tree(home: &Path) -> impl Fn(&Path) -> Option<PathBuf> {
        let app = home.join("src/app").canonicalize().unwrap();
        move |p: &Path| p.starts_with(&app).then(|| app.clone())
    }

    /// Every folder is a work tree of its own, so only where it is decides.
    fn every_tree(p: &Path) -> Option<PathBuf> {
        Some(p.to_path_buf())
    }

    #[test]
    fn a_sessions_work_tree_is_a_root() {
        let (_d, home, protected) = home_dir();
        let app = home.join("src/app");
        std::fs::write(app.join("design/mock.html"), b"<p>").unwrap();
        let (cwd, project) = (s(&app.join("design")), s(&app));
        let roots = session_roots(
            [cwd.as_str(), project.as_str()],
            Some(&home),
            &[],
            &[],
            &protected,
            app_tree(&home),
        );
        // Both folders are in one work tree: its top level is the one root.
        assert_eq!(roots, [app.canonicalize().unwrap()]);
        let mock = app.join("design/mock.html");
        assert_eq!(read_in(&roots, &s(&mock), None).unwrap(), b"<p>");
    }

    #[test]
    fn folders_outside_home_or_in_hidden_folders_are_never_session_roots() {
        let (d, home, protected) = home_dir();
        for sub in ["etc", "Library"] {
            std::fs::create_dir_all(d.path().join(sub)).unwrap();
        }
        let refused = [
            "/etc".to_owned(),
            "/Library".to_owned(),
            "/dev".to_owned(),
            "/".to_owned(),
            s(&d.path().join("etc")),
            s(&d.path().join("Library")),
            s(d.path()),
            s(&home),
            s(&home.join("src/..")),
            s(&home.join(".ssh")),
            s(&home.join(".aws")),
            s(&home.join(".config")),
            s(&home.join(".config/gh")),
            s(&home.join("Library")),
            s(&home.join("Library/Keychains")),
            s(&home.join(".claude")),
            s(&home.join(".claude/projects")),
            s(&home.join(".claude-x")),
            s(&home.join(".claude-x/projects")),
            s(&home.join(".pooltime/fleet")),
            s(&home.join(".codex")),
            String::new(),
            "relative/dir".to_owned(),
            s(&home.join("missing")),
        ];
        for f in &refused {
            let got = session_roots([f.as_str()], Some(&home), &[], &[], &protected, every_tree);
            assert!(got.is_empty(), "{f} was accepted as {got:?}");
        }
        // Without a known home nothing is accepted.
        let app = s(&home.join("src/app"));
        assert!(session_roots([app.as_str()], None, &[], &[], &protected, every_tree).is_empty());
    }

    #[test]
    fn a_folder_outside_a_work_tree_or_in_one_at_home_is_not_a_session_root() {
        let (_d, home, protected) = home_dir();
        let notes = s(&home.join("git/notes"));
        let git = s(&home.join("git"));
        // `~/git` and `~/git/notes` are in no work tree.
        let none = |_: &Path| None;
        assert!(session_roots(
            [git.as_str(), notes.as_str()],
            Some(&home),
            &[],
            &[],
            &protected,
            none
        )
        .is_empty());
        // A home that is itself a work tree doesn't make its folders roots.
        let h = home.canonicalize().unwrap();
        let at_home = move |_: &Path| Some(h.clone());
        assert!(
            session_roots([notes.as_str()], Some(&home), &[], &[], &protected, at_home).is_empty()
        );
        // Nor does a top level in a hidden folder, or one that doesn't hold the folder.
        for top in [home.join(".ssh"), home.join("src/app")] {
            let t = top.clone();
            let got = session_roots(
                [notes.as_str()],
                Some(&home),
                &[],
                &[],
                &protected,
                move |_: &Path| Some(t.clone()),
            );
            assert!(got.is_empty(), "{top:?} was accepted");
        }
    }

    #[test]
    fn protected_folders_hold_back_session_roots_but_home_as_one_does_not() {
        let (d, home, _) = home_dir();
        let app = s(&home.join("src/app"));
        // A folder holding the config dir (here one outside home, in a configured root) is
        // refused.
        let outside = d.path().join("cfgparent");
        std::fs::create_dir_all(outside.join("claude")).unwrap();
        let repos = vec![d.path().to_path_buf()];
        let prot = vec![outside.join("claude")];
        assert!(session_roots(
            [s(&outside).as_str()],
            Some(&home),
            &repos,
            &[],
            &prot,
            every_tree
        )
        .is_empty());
        // A folder outside home in a configured root is a root.
        let roots = session_roots(
            [s(&outside.join("claude")).as_str()],
            Some(&home),
            &repos,
            &[],
            &[],
            every_tree,
        );
        assert_eq!(roots.len(), 1);
        // A configured root of home itself doesn't open its hidden folders.
        let repos = vec![home.clone()];
        for f in [".ssh", ".pooltime/fleet", ".codex", ".claude-x"] {
            let f = s(&home.join(f));
            assert!(
                session_roots([f.as_str()], Some(&home), &repos, &[], &[], every_tree).is_empty()
            );
        }
        // A state dir (or `POOLTIME_HOME`) that is home itself, or above it, protects nothing
        // more, rather than everything.
        let prot = vec![home.clone(), PathBuf::from("/"), d.path().join("elsewhere")];
        let roots = session_roots(
            [app.as_str()],
            Some(&home),
            &[],
            &[],
            &prot,
            app_tree(&home),
        );
        assert_eq!(roots.len(), 1);
    }

    #[test]
    fn a_symlink_to_home_or_a_hidden_folder_is_not_a_session_root() {
        let (_d, home, protected) = home_dir();
        let app = home.join("src/app");
        std::os::unix::fs::symlink(&home, app.join("up")).unwrap();
        std::os::unix::fs::symlink(home.join(".claude"), app.join("cfg")).unwrap();
        std::os::unix::fs::symlink(home.join(".ssh"), app.join("keys")).unwrap();
        std::os::unix::fs::symlink("/etc", app.join("etc")).unwrap();
        std::os::unix::fs::symlink(&app, home.join("app-link")).unwrap();
        for f in ["up", "cfg", "keys", "etc", "design/../up"] {
            let f = s(&app.join(f));
            let got = session_roots([f.as_str()], Some(&home), &[], &[], &protected, every_tree);
            assert!(got.is_empty(), "{f} was accepted");
        }
        // A top level that is a link to a hidden folder is resolved, then refused.
        let link = app.join("keys");
        let got = session_roots(
            [s(&app).as_str()],
            Some(&home),
            &[],
            &[],
            &protected,
            move |_: &Path| Some(link.clone()),
        );
        assert!(got.is_empty());
        // A link to a normal folder counts as the work tree it is in.
        let roots = session_roots(
            [s(&home.join("app-link")).as_str()],
            Some(&home),
            &[],
            &[],
            &protected,
            app_tree(&home),
        );
        assert_eq!(roots, [app.canonicalize().unwrap()]);
        // So does everything through a home that is a link.
        let home_link = home.parent().unwrap().join("home-link");
        std::os::unix::fs::symlink(&home, &home_link).unwrap();
        let roots = session_roots(
            [s(&home_link.join("src/app/design")).as_str()],
            Some(&home_link),
            &[],
            &[],
            &protected,
            app_tree(&home),
        );
        assert_eq!(roots, [app.canonicalize().unwrap()]);
    }

    fn git(dir: &Path, args: &[&str]) -> bool {
        std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    #[test]
    fn a_real_git_work_tree_is_found_and_one_at_home_is_refused() {
        let (_d, home, protected) = home_dir();
        let app = home.join("src/app");
        if !git(&app, &["init", "-q"]) {
            eprintln!("git is not available; skipped");
            return;
        }
        let design = s(&app.join("design"));
        let roots = session_roots(
            [design.as_str()],
            Some(&home),
            &[],
            &[],
            &protected,
            git_toplevel,
        );
        assert_eq!(roots, [app.canonicalize().unwrap()]);
        // Outside any work tree there is no top level.
        let notes = s(&home.join("git/notes"));
        assert!(session_roots(
            [notes.as_str()],
            Some(&home),
            &[],
            &[],
            &protected,
            git_toplevel
        )
        .is_empty());
        // A home that is a work tree is never the root of a plain folder in it.
        assert!(git(&home, &["init", "-q"]));
        assert_eq!(
            git_toplevel(&home.join("git/notes")).map(|t| t.canonicalize().unwrap()),
            Some(home.canonicalize().unwrap())
        );
        assert!(session_roots(
            [notes.as_str()],
            Some(&home),
            &[],
            &[],
            &protected,
            git_toplevel
        )
        .is_empty());
        // The nested work tree still is one.
        let roots = session_roots(
            [design.as_str()],
            Some(&home),
            &[],
            &[],
            &protected,
            git_toplevel,
        );
        assert_eq!(roots, [app.canonicalize().unwrap()]);
    }

    /// A repo root and its files.
    fn repo_with(files: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repo");
        for f in files {
            let p = repo.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"x").unwrap();
        }
        (d, repo)
    }

    const SENSITIVE: [&str; 29] = [
        ".ssh/id_x",
        ".SSH/notes.txt",
        ".gnupg/pubring.kbx",
        ".aws/credentials",
        ".azure/config.json",
        ".kube/config",
        ".docker/config.json",
        "Keychains/login.db",
        ".netrc",
        ".git-credentials",
        ".npmrc",
        ".pypirc",
        ".env",
        ".ENV",
        ".env.local",
        ".env.production",
        "certs/server.pem",
        "tls.key",
        "cert.p12",
        "cert.pfx",
        "id_rsa",
        "id_rsa.pub",
        "id_ed25519",
        "id_ecdsa_sk",
        "login.keychain-db",
        ".git/config",
        ".git/modules/sub/config",
        ".credentials.json",
        "app/.CREDENTIALS.json",
    ];

    #[test]
    fn a_root_of_home_never_opens_its_hidden_folders() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().canonicalize().unwrap();
        for f in [
            ".claude/.credentials.json",
            ".claude/jobs/j1/mock.html",
            ".pooltime/fleet/agent.toml",
            "Library/Preferences/x.plist",
            "src/app/page.html",
        ] {
            let p = home.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "x").unwrap();
        }
        // A repo root configured as `~`, plus one session's job folder.
        let roots = vec![home.clone(), home.join(".claude/jobs/j1")];
        let h = Some(home.as_path());
        for f in [
            "~/.claude/.credentials.json",
            "~/.pooltime/fleet/agent.toml",
            "~/Library/Preferences/x.plist",
        ] {
            assert!(read_in(&roots, f, h).is_err(), "{f}");
        }
        assert!(list_in(&roots, "~/.claude", "", h).is_err());
        assert_eq!(read_in(&roots, "~/src/app/page.html", h).unwrap(), b"x");
        assert_eq!(
            read_in(&roots, "~/.claude/jobs/j1/mock.html", h).unwrap(),
            b"x"
        );
    }

    /// The credentials, vaults, histories and browser-profile files added for session grants.
    const MORE_SENSITIVE: [&str; 40] = [
        "bitwarden_export_20261213.json",
        "Bitwarden-Export.csv",
        "my_passwords.csv",
        "lastpass_vault.csv",
        "1Password-export.csv",
        "keepass-db.csv",
        "KeePass-export.xml",
        "prod.env",
        "Staging.ENV",
        ".envrc",
        ".dev.vars",
        "infra/terraform.tfstate",
        "infra/terraform.tfstate.backup",
        "infra/prod.tfvars",
        "credentials.json",
        "Credentials-prod.json",
        "keys/my-service-account-123.json",
        "app-firebase-adminsdk-abc12.json",
        ".pgpass",
        ".bash_history",
        "zsh_history",
        ".python_history",
        "vault.kdbx",
        "export.1pux",
        "old.agilekeychain/data/default/contents.js",
        "x.opvault/default/profile.js",
        "office.ovpn",
        "putty.ppk",
        "public.asc",
        "secret.gpg",
        "AuthKey_ABC.p8",
        "profile/logins.json",
        "profile/key4.db",
        "Chrome/Default/Login Data",
        "Chrome/Default/Cookies",
        "firefox/cookies.sqlite",
        "LOGINS.JSON",
        "ok/../.envrc",
        "a/.Dev.Vars",
        "x.KDBX",
    ];

    #[test]
    fn more_credentials_vaults_and_browser_files_are_sensitive() {
        for f in MORE_SENSITIVE {
            assert!(sensitive(Path::new(f)), "{f}");
        }
        let (_d, repo) = repo_with(&MORE_SENSITIVE);
        let roots = vec![repo.clone()];
        for f in MORE_SENSITIVE {
            let err = read_in(&roots, &s(&repo.join(f)), None).unwrap_err();
            assert!(err.starts_with("refused: sensitive file"), "{f}: {err}");
        }
        for f in [
            "env.md",
            "src/environment.ts",
            "credentials.md",
            "docs/service-account.md",
            "history.txt",
            "cookies.md",
            "logins.ts",
            "tfvars.md",
            "app.js",
            "bitwarden.md",
            "docs/export.csv",
            "passwords.md",
            "lastpass.txt",
            "1password.md",
            "keepass.md",
            "sitemap.xml",
        ] {
            assert!(!sensitive(Path::new(f)), "{f}");
        }
    }

    #[test]
    fn sensitive_files_are_refused_under_any_root() {
        let (_d, repo) = repo_with(&SENSITIVE);
        let roots = vec![repo.clone()];
        for f in SENSITIVE {
            let err = read_in(&roots, &s(&repo.join(f)), None).unwrap_err();
            assert!(err.starts_with("refused: sensitive file"), "{f}: {err}");
        }
        // Before looking whether it is there.
        let err = read_in(&roots, "~/.ssh/id_ed25519", Some(&repo)).unwrap_err();
        assert!(err.starts_with("refused: sensitive file"), "{err}");
        let err = read_in(&roots, &s(&repo.join(".aws/missing")), None).unwrap_err();
        assert!(err.starts_with("refused: sensitive file"), "{err}");
        // Through a link too.
        std::os::unix::fs::symlink(repo.join(".ssh/id_x"), repo.join("shot.png")).unwrap();
        let err = read_in(&roots, &s(&repo.join("shot.png")), None).unwrap_err();
        assert!(err.starts_with("refused: sensitive file"), "{err}");
    }

    #[test]
    fn look_alikes_and_examples_are_read() {
        let ok = [
            ".env.example",
            ".env.sample",
            ".env.template",
            ".environment",
            "config",
            "src/config",
            "keys.md",
            "docs/ssh.md",
            ".gitignore",
        ];
        let (_d, repo) = repo_with(&ok);
        let roots = vec![repo.clone()];
        for f in ok {
            assert_eq!(
                read_in(&roots, &s(&repo.join(f)), None).unwrap(),
                b"x",
                "{f}"
            );
        }
    }

    #[test]
    fn device_kernel_and_special_files_are_refused() {
        let (_d, repo) = repo_with(&["a.txt"]);
        let all = vec![PathBuf::from("/"), repo.clone()];
        for f in [
            "/dev/null",
            "/dev/zero",
            "/dev/fd/0",
            "/proc/self/environ",
            "/sys/x",
        ] {
            assert!(read_in(&all, f, None).is_err(), "{f}");
        }
        assert!(read_in(&all, "/dev/zero", None)
            .unwrap_err()
            .starts_with("refused:"));
        std::os::unix::fs::symlink("/dev/zero", repo.join("zero.png")).unwrap();
        let err = read_in(&all, &s(&repo.join("zero.png")), None).unwrap_err();
        assert!(err.starts_with("refused:"), "{err}");
        // A named pipe is neither waited on nor read.
        let fifo = repo.join("pipe.png");
        let c = std::ffi::CString::new(s(&fifo)).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let err = read_in(std::slice::from_ref(&repo), &s(&fifo), None).unwrap_err();
        assert!(err.ends_with("is not a file"), "{err}");
    }

    #[test]
    fn a_file_over_the_limit_is_refused() {
        let (_d, repo) = repo_with(&["big.bin"]);
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(repo.join("big.bin"))
            .unwrap();
        f.set_len(MAX_FILE + 1).unwrap();
        let err =
            read_in(std::slice::from_ref(&repo), &s(&repo.join("big.bin")), None).unwrap_err();
        assert!(err.contains("the limit is 25 MiB"), "{err}");
        f.set_len(MAX_FILE).unwrap();
        let got = read_in(std::slice::from_ref(&repo), &s(&repo.join("big.bin")), None).unwrap();
        assert_eq!(got.len() as u64, MAX_FILE);
    }

    #[test]
    fn an_open_files_path_is_where_it_really_is() {
        let (_d, repo) = repo_with(&["a.txt"]);
        let real = repo.join("a.txt").canonicalize().unwrap();
        let f = std::fs::File::open(&real).unwrap();
        assert_eq!(fd_path(&f).unwrap(), real);
    }

    #[test]
    fn listings_leave_out_sensitive_files_and_refuse_sensitive_folders() {
        let (_d, repo) = repo_with(&[
            "src/main.rs",
            "server.pem",
            "secrets/id_rsa",
            "Keychains/login.db",
            ".ssh/id_x",
        ]);
        let roots = vec![repo.clone()];
        let got = list_in(&roots, &s(&repo), "", None).unwrap();
        assert_eq!(got, ["src/main.rs"]);
        for dir in [".ssh", "Keychains"] {
            let err = list_in(&roots, &s(&repo.join(dir)), "", None).unwrap_err();
            assert!(err.starts_with("refused: sensitive file"), "{dir}: {err}");
        }
    }

    /// A home whose session wrote mocks outside any root: `mocks/proj-1/spec.md`, an HTML page
    /// `mocks/proj-1/x/x.html` with its assets, and files it never named; plus credentials it
    /// named. The transcript is in `.claude/projects/p/s.jsonl`.
    struct Session {
        _d: tempfile::TempDir,
        home: PathBuf,
        transcript: PathBuf,
    }

    impl Session {
        fn new(named: &[&str], texts: &[&str]) -> Session {
            let d = tempfile::tempdir().unwrap();
            let home = d.path().join("home");
            for f in [
                "mocks/proj-1/spec.md",
                "mocks/proj-1/unnamed.md",
                "mocks/proj-1/other.css",
                "mocks/proj-1/x/x.html",
                "mocks/proj-1/x/css/site.css",
                "mocks/proj-1/x/img/logo.png",
                "mocks/proj-1/x/notes.txt",
                "mocks/proj-1/x/.hidden/a.css",
                "mocks/proj-1/.env",
                "proj/out/report.md",
                ".ssh/id_x",
                ".config/gh/hosts.yml",
                "cfg/claude/settings.json",
            ] {
                let p = home.join(f);
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(&p, b"x").unwrap();
            }
            let transcript = home.join(".claude/projects/p/s.jsonl");
            std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
            let mut body = String::new();
            for n in named {
                let path = s(&home.join(n));
                body += &format!(
                    "{}\n",
                    serde_json::json!({
                        "type": "assistant", "cwd": s(&home.join("proj")),
                        "message": {"content": [{"type": "tool_use", "name": "Write",
                            "input": {"file_path": path, "content": "x"}}]}
                    })
                );
            }
            for t in texts {
                body += &format!(
                    "{}\n",
                    serde_json::json!({
                        "type": "assistant", "cwd": s(&home.join("proj")),
                        "message": {"content": [{"type": "text", "text": t}]}
                    })
                );
            }
            std::fs::write(&transcript, body).unwrap();
            Session {
                _d: d,
                home,
                transcript,
            }
        }

        /// Read `rel` (in home) as a view of this session would, with no roots.
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
            self.read_as(rel, &[])
        }

        fn read_as(&self, rel: &str, folders: &[String]) -> Result<Vec<u8>, String> {
            self.read_sharing(rel, folders, &[])
        }

        /// [`Self::read_as`] on an agent sharing the hidden folders `shared` (`~/…` allowed).
        fn read_sharing(
            &self,
            rel: &str,
            folders: &[String],
            shared: &[&str],
        ) -> Result<Vec<u8>, String> {
            let refs = crate::fleet::claude::refs::SessionRefs::of(
                &self.transcript,
                folders,
                Some(&self.home),
            );
            let protected = [self.home.join("cfg/claude")];
            let shared: Vec<PathBuf> = shared
                .iter()
                .map(|d| expand_tilde(d, Some(&self.home)))
                .collect();
            let session = SessionFiles {
                refs: &refs,
                protected: &protected,
                shared: &shared,
                machine: "mach-a",
            };
            read_with(
                &[],
                &s(&self.home.join(rel)),
                Some(&self.home),
                Some(&session),
            )
        }
    }

    #[test]
    fn a_file_the_session_named_is_read_outside_the_roots() {
        let t = Session::new(&["mocks/proj-1/spec.md"], &[]);
        assert_eq!(t.read("mocks/proj-1/spec.md").unwrap(), b"x");
        // Named as `~/…` too.
        let t = Session::new(&[], &["see ~/mocks/proj-1/spec.md"]);
        assert_eq!(t.read("mocks/proj-1/spec.md").unwrap(), b"x");
    }

    #[test]
    fn a_file_the_session_never_named_is_refused_and_says_why() {
        let t = Session::new(&["mocks/proj-1/spec.md"], &[]);
        let err = t.read("mocks/proj-1/unnamed.md").unwrap_err();
        assert!(
            err.ends_with(
                "is not referenced by this session and not under this machine's repos, \
                 temp folders or session job folders"
            ),
            "{err}"
        );
        // A folded escape is the file it lands on.
        assert!(t.read("mocks/proj-1/x/../unnamed.md").is_err());
    }

    #[test]
    fn what_a_board_names_opens_as_what_the_transcript_names() {
        let t = Session::new(&[], &["nothing"]);
        let put = |rel: &str, text: &str| {
            let p = t.home.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
            p
        };
        put("shop/page/index.html", r#"<img src="in-page.png">"#);
        for f in ["1.png", "unnamed.png", "page/in-page.png", "page/other.png"] {
            put(&format!("shop/{f}"), "x");
        }
        let hidden = "git/shop/.claude/worktrees/w/.scratch/show/1.png";
        for f in [hidden, "shop/.env", ".config/app/1.png", "cfg/claude/1.png"] {
            put(f, "x");
        }
        std::os::unix::fs::symlink(t.home.join(".config/app/1.png"), t.home.join("shop/l.png"))
            .unwrap();
        let board = [
            "~/shop/1.png",
            "~/shop/page/index.html",
            "~/shop/.env",
            "~/shop/l.png",
            "~/.config/app/1.png",
            "~/cfg/claude/1.png",
            &format!("~/{hidden}"),
        ]
        .map(str::to_owned);
        let read = |rel: &str, roots: &[PathBuf], board: &[String]| {
            let home = Some(t.home.as_path());
            let refs = crate::fleet::claude::refs::SessionRefs::of(&t.transcript, &[], home)
                .naming(board, home);
            let session = SessionFiles {
                refs: &refs,
                protected: &[t.home.join("cfg/claude")],
                shared: &[],
                machine: "mach-a",
            };
            read_with(roots, &s(&t.home.join(rel)), home, Some(&session))
        };
        for f in [
            "shop/1.png",
            "shop/page/index.html",
            "shop/page/in-page.png",
        ] {
            assert!(read(f, &[], &board).is_ok(), "{f}");
            assert!(read(f, &[], &[]).is_err(), "{f} without the board");
        }
        for (f, why) in [
            ("shop/unnamed.png", "is not referenced by this session"),
            ("shop/page/other.png", "is not referenced by this session"),
            ("shop/.env", "refused: sensitive file"),
            ("shop/l.png", "is referenced by this session but"),
            (".config/app/1.png", "is referenced by this session but"),
            ("cfg/claude/1.png", "is referenced by this session but"),
            // A name alone opens no hidden folder; the work tree of a running session does.
            (hidden, "is referenced by this session but"),
        ] {
            let err = read(f, &[], &board).unwrap_err();
            assert!(err.contains(why), "{f}: {err}");
        }
        let tree = t.home.join("git/shop/.claude/worktrees/w");
        let folder = s(&tree);
        let roots = session_roots([folder.as_str()], Some(&t.home), &[], &[], &[], |_| {
            Some(tree.clone())
        });
        assert_eq!(read(hidden, &roots, &board).unwrap(), b"x");
    }

    #[test]
    fn a_named_credentials_file_or_private_folder_is_refused() {
        let t = Session::new(
            &[
                "mocks/proj-1/.env",
                ".ssh/id_x",
                ".config/gh/hosts.yml",
                ".claude/projects/p/s.jsonl",
                "cfg/claude/settings.json",
            ],
            &[],
        );
        for f in ["mocks/proj-1/.env", ".ssh/id_x"] {
            let err = t.read(f).unwrap_err();
            assert!(err.starts_with("refused: sensitive file"), "{f}: {err}");
        }
        for f in [
            ".config/gh/hosts.yml",
            ".claude/projects/p/s.jsonl",
            "cfg/claude/settings.json",
        ] {
            let err = t.read(f).unwrap_err();
            assert!(
                err.contains("is referenced by this session but"),
                "{f}: {err}"
            );
        }
    }

    #[test]
    fn a_named_link_into_a_private_place_is_refused() {
        let t = Session::new(
            &[
                "mocks/proj-1/link.yml",
                "mocks/proj-1/key.png",
                "mocks/proj-1/up/spec.md",
            ],
            &[],
        );
        let m = t.home.join("mocks/proj-1");
        std::os::unix::fs::symlink(t.home.join(".config/gh/hosts.yml"), m.join("link.yml"))
            .unwrap();
        std::os::unix::fs::symlink(t.home.join(".ssh/id_x"), m.join("key.png")).unwrap();
        std::os::unix::fs::symlink(t.home.join(".config"), m.join("up")).unwrap();
        assert!(t.read("mocks/proj-1/link.yml").is_err());
        let err = t.read("mocks/proj-1/key.png").unwrap_err();
        assert!(err.starts_with("refused: sensitive file"), "{err}");
        assert!(t.read("mocks/proj-1/up/gh/hosts.yml").is_err());
    }

    #[test]
    fn a_relative_reference_resolves_against_the_sessions_folder() {
        // Against the folder the row was written in.
        let t = Session::new(&[], &["I wrote out/report.md"]);
        assert_eq!(t.read("proj/out/report.md").unwrap(), b"x");
        // And against the session's folder, as the app resolves it.
        let t = Session::new(&[], &["see x/x.html"]);
        assert!(t.read("mocks/proj-1/x/x.html").is_err());
        let folder = [s(&t.home.join("mocks/proj-1"))];
        assert_eq!(t.read_as("mocks/proj-1/x/x.html", &folder).unwrap(), b"x");
        assert!(t.read_as("mocks/proj-1/spec.md", &folder).is_err());
    }

    /// The page `mocks/proj-1/x/x.html` refers to a stylesheet, an image, a `srcset` picture, an
    /// inline style's background and (out of its folder) `../other.css`; the stylesheet to a font.
    fn with_page(t: &Session) -> PathBuf {
        let x = t.home.join("mocks/proj-1/x");
        let page = r#"<html><head><link rel="stylesheet" href="css/site.css?v=2">
            <style>body { background: url('img/bg.png') }</style></head>
            <body><img src="img/logo.png#a"><img srcset="img/a.png 1x, img/b.png 2x">
            <a href="../other.css">up</a><img src="https://example.com/r.png">
            <img data-src="img/lazy.png"><img src=".hidden/a.css"></body></html>"#;
        std::fs::write(x.join("x.html"), page).unwrap();
        std::fs::write(
            x.join("css/site.css"),
            "@font-face{src:url(\"../fonts/f.woff2\")}",
        )
        .unwrap();
        for f in [
            "img/bg.png",
            "img/a.png",
            "img/b.png",
            "img/lazy.png",
            "img/unused.png",
            "fonts/f.woff2",
            "fonts/g.woff2",
            "css/other.css",
        ] {
            std::fs::create_dir_all(x.join(f).parent().unwrap()).unwrap();
            std::fs::write(x.join(f), b"x").unwrap();
        }
        x
    }

    #[test]
    fn a_named_pages_referenced_assets_are_read() {
        let t = Session::new(&["mocks/proj-1/x/x.html"], &[]);
        with_page(&t);
        assert!(t.read("mocks/proj-1/x/x.html").is_ok());
        for f in [
            "mocks/proj-1/x/css/site.css",
            "mocks/proj-1/x/img/logo.png",
            "mocks/proj-1/x/img/bg.png",
            "mocks/proj-1/x/img/a.png",
            "mocks/proj-1/x/img/b.png",
            "mocks/proj-1/x/img/lazy.png",
            // From the stylesheet, relative to it.
            "mocks/proj-1/x/fonts/f.woff2",
        ] {
            assert!(t.read(f).is_ok(), "{f}");
        }
    }

    #[test]
    fn what_a_named_page_doesnt_refer_to_or_lies_outside_its_folder_is_refused() {
        let t = Session::new(&["mocks/proj-1/x/x.html"], &[]);
        let x = with_page(&t);
        for f in [
            // Siblings the page never names.
            "mocks/proj-1/x/img/unused.png",
            "mocks/proj-1/x/css/other.css",
            "mocks/proj-1/x/fonts/g.woff2",
            // Not a type a page loads, in a hidden folder, beside or above the page's folder.
            "mocks/proj-1/x/notes.txt",
            "mocks/proj-1/x/.hidden/a.css",
            "mocks/proj-1/other.css",
            "mocks/proj-1/x/../other.css",
            "mocks/proj-1/x/css/../../other.css",
        ] {
            assert!(t.read(f).is_err(), "{f}");
        }
        // A referenced asset that links out of the page's folder.
        std::fs::remove_file(x.join("img/logo.png")).unwrap();
        std::os::unix::fs::symlink(
            t.home.join("mocks/proj-1/other.css"),
            x.join("img/logo.png"),
        )
        .unwrap();
        assert!(t.read("mocks/proj-1/x/img/logo.png").is_err());
        // A page that is gone opens nothing.
        std::fs::remove_file(x.join("x.html")).unwrap();
        assert!(t.read("mocks/proj-1/x/css/site.css").is_err());
    }

    /// A mock in a git work tree loads what it names elsewhere in that work tree (a sibling
    /// folder's images, a shared stylesheet, an absolute path, a percent-encoded name, a video
    /// and its subtitles), but nothing it doesn't name, nothing hidden, and nothing outside the
    /// work tree.
    #[test]
    fn a_named_page_in_a_work_tree_loads_what_it_names_elsewhere_in_it() {
        // Many other named pages nearer the work tree's top (a coverage report) don't use up
        // the pages looked into.
        let mut named: Vec<String> = (0..40)
            .map(|i| format!("mocks/proj-1/coverage/p{i}.html"))
            .collect();
        named.push("mocks/proj-1/design/v2/mock.html".into());
        let refs: Vec<&str> = named.iter().map(String::as_str).collect();
        let t = Session::new(&refs, &[]);
        let top = t.home.join("mocks/proj-1");
        std::fs::create_dir_all(top.join(".git")).unwrap();
        std::fs::create_dir_all(top.join("coverage")).unwrap();
        for i in 0..40 {
            std::fs::write(top.join(format!("coverage/p{i}.html")), "<p>x</p>").unwrap();
        }
        let page = format!(
            r#"<link rel=stylesheet href="../../other.css">
            <img src="../../assets/logo.svg"><img src="{}/assets/abs.png">
            <img srcset="../../assets/caf%C3%A9.webp 1x, ../../assets/a%20b.avif 2x">
            <video src="../../media/demo.mov" poster="../../media/poster.jpg">
            <track src="../../media/demo.vtt"></video><audio src="../../media/clip.m4a"></audio>
            <img src="../../.cache/x.png"><img src="../../../outside.png">
            <img src="../../assets/../.env">"#,
            s(&top)
        );
        for (f, body) in [
            ("design/v2/mock.html", page.as_str()),
            ("other.css", "body{background:url(assets/bg.png)}"),
            ("assets/logo.svg", "<svg/>"),
            ("assets/abs.png", "x"),
            ("assets/café.webp", "x"),
            ("assets/a b.avif", "x"),
            ("assets/bg.png", "x"),
            ("assets/unnamed.png", "x"),
            ("media/demo.mov", "x"),
            ("media/demo.vtt", "x"),
            ("media/poster.jpg", "x"),
            ("media/clip.m4a", "x"),
            (".cache/x.png", "x"),
        ] {
            let p = top.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, body).unwrap();
        }
        std::fs::write(t.home.join("mocks/outside.png"), "x").unwrap();
        for f in [
            "other.css",
            "assets/logo.svg",
            "assets/abs.png",
            "assets/café.webp",
            "assets/a b.avif",
            "media/demo.mov",
            "media/demo.vtt",
            "media/poster.jpg",
            "media/clip.m4a",
            // From the stylesheet the page names, relative to the stylesheet.
            "assets/bg.png",
        ] {
            assert!(t.read(&format!("mocks/proj-1/{f}")).is_ok(), "{f}");
        }
        for f in [
            "mocks/proj-1/assets/unnamed.png",
            "mocks/proj-1/.cache/x.png",
            "mocks/proj-1/.env",
            "mocks/outside.png",
        ] {
            assert!(t.read(f).is_err(), "{f}");
        }
        // Without the work tree, the page's folder alone.
        std::fs::remove_dir(top.join(".git")).unwrap();
        assert!(t.read("mocks/proj-1/assets/logo.svg").is_err());
    }

    /// A page's scripts put images in it by name: the quoted paths in its inline scripts and in
    /// the scripts it loads (relative to the page) open; other quoted text, a template, and
    /// another type don't.
    #[test]
    fn the_images_a_named_pages_scripts_name_are_read() {
        let t = Session::new(&["mocks/proj-1/x/x.html"], &[]);
        let x = t.home.join("mocks/proj-1/x");
        std::fs::write(
            x.join("x.html"),
            r#"<script src="js/app.js"></script><script>
            const shots = ["shots/a.png", 'shots/b.webp', `shots/c.mp4`];
            const say = "don't show shots/d.png";
            const t = `shots/${n}.png`; const n = 'notes.txt';
            </script>"#,
        )
        .unwrap();
        std::fs::create_dir_all(x.join("js")).unwrap();
        std::fs::write(x.join("js/app.js"), "img.src = 'shots/e.svg';").unwrap();
        for f in ["a.png", "b.webp", "c.mp4", "d.png", "e.svg", "1.png"] {
            std::fs::create_dir_all(x.join("shots")).unwrap();
            std::fs::write(x.join("shots").join(f), "x").unwrap();
        }
        for f in ["a.png", "b.webp", "c.mp4", "e.svg"] {
            assert!(t.read(&format!("mocks/proj-1/x/shots/{f}")).is_ok(), "{f}");
        }
        assert!(t.read("mocks/proj-1/x/js/app.js").is_ok());
        for f in ["shots/d.png", "shots/1.png", "notes.txt", "js/shots/e.svg"] {
            assert!(t.read(&format!("mocks/proj-1/x/{f}")).is_err(), "{f}");
        }
    }

    /// A part of a file comes with the whole file's size, from a file too big to send whole.
    #[test]
    fn a_part_of_a_file_is_read_with_its_size() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let small = root.join("clip.mp3");
        std::fs::write(&small, b"0123456789").unwrap();
        let roots = [root.clone()];
        let part = |path: &Path, offset, len| {
            read_span_with(&roots, &s(path), None, None, Some(Span { offset, len }))
        };
        assert_eq!(part(&small, 2, 3).unwrap(), (b"234".to_vec(), 10));
        assert_eq!(part(&small, 8, 100).unwrap(), (b"89".to_vec(), 10));
        assert_eq!(part(&small, 10, 4).unwrap(), (Vec::new(), 10), "at the end");
        assert_eq!(part(&small, 99, 4).unwrap(), (Vec::new(), 10), "past it");
        assert_eq!(
            part(&small, 0, 0).unwrap(),
            (Vec::new(), 10),
            "only the size"
        );
        // A part is at most MAX_SPAN.
        let big = root.join("demo.mp4");
        let f = std::fs::File::create(&big).unwrap();
        f.set_len(MAX_FILE + 1).unwrap();
        let (bytes, size) = part(&big, 0, u64::MAX).unwrap();
        assert_eq!((bytes.len() as u64, size), (MAX_SPAN, MAX_FILE + 1));
        // Too big to send whole, and parts of it still go through every check.
        let err = read(&roots, &s(&big)).unwrap_err();
        assert!(err.contains("the limit is 25 MiB"), "{err}");
        // Only audio, video and pictures may be bigger in parts.
        let dump = root.join("dump.sql");
        std::fs::File::create(&dump)
            .unwrap()
            .set_len(MAX_FILE + 1)
            .unwrap();
        let err = part(&dump, 0, 4).unwrap_err();
        assert!(err.contains("the limit is 25 MiB"), "{err}");
        std::os::unix::fs::symlink(&dump, root.join("dump.mp4")).unwrap();
        let err = part(&root.join("dump.mp4"), 0, 4).unwrap_err();
        assert!(
            err.contains("the limit is 25 MiB"),
            "a link named as a video: {err}"
        );
        assert_eq!(
            part(&small, 0, 2).unwrap().1,
            10,
            "a small file of any type in parts"
        );
        // An Android app has a limit of its own, in parts only.
        let app = root.join("app.APK");
        let f = std::fs::File::create(&app).unwrap();
        f.set_len(MAX_APK).unwrap();
        assert_eq!(part(&app, MAX_APK - 3, 9).unwrap(), (vec![0; 3], MAX_APK));
        assert!(read(&roots, &s(&app)).is_err());
        std::os::unix::fs::symlink(&app, root.join("app.mp4")).unwrap();
        f.set_len(MAX_APK + 1).unwrap();
        for name in ["app.APK", "app.mp4"] {
            let err = part(&root.join(name), 0, 0).unwrap_err();
            assert!(err.contains("the limit is 200 MiB"), "{name}: {err}");
        }
        std::fs::write(root.join(".env"), b"SECRET=1").unwrap();
        assert!(part(&root.join(".env"), 0, 4).is_err());
        assert!(part(&d.path().join("elsewhere.mp3"), 0, 4).is_err());
    }

    /// A page of `MAX_PAGE` bytes made of `unit` repeated (`tail` at the end).
    fn hostile(unit: &str, tail: &str) -> String {
        hostile_sized(unit, tail, MAX_PAGE as usize)
    }

    fn hostile_sized(unit: &str, tail: &str, bytes: usize) -> String {
        let n = (bytes - tail.len()) / unit.len();
        let mut page = unit.repeat(n);
        page.push_str(tail);
        page
    }

    fn thread_cpu_time() -> std::time::Duration {
        let mut t = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `t` is a valid place for the time.
        let r = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
        assert_eq!(r, 0);
        std::time::Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
    }

    #[test]
    fn hostile_pages_are_parsed_in_linear_time() {
        let base = Path::new("/w/site");
        for (unit, tail) in [
            ("src=/", ""),
            ("src=/a", ""),
            ("src='/a", ""),
            ("src=\"/a src='/b ", ""),
            ("src   ", ""),
            ("url(/a", ")"),
            ("url('/a", ")"),
            ("'a.png", ""),
            ("'a.png' ", ""),
            ("\"'`a", ""),
            ("`", ""),
        ] {
            // Linear, not quadratic: 8x the page may take about 8x as long (64x would be
            // quadratic). Compared against an eighth-size page so a slow CI runner or debug
            // build does not matter; the slack absorbs timer noise on tiny inputs. In processor
            // time of this thread: other tests take the processor away, not this.
            let time = |page: &str| {
                let started = thread_cpu_time();
                let mut quoted = Urls::default();
                quoted_paths_into(&mut quoted, page, base);
                let mut css = css_urls(page, base);
                css.extend(quoted.list);
                let found = (urls_in(page, base), css);
                (thread_cpu_time() - started, found)
            };
            let eighth = hostile_sized(unit, tail, MAX_PAGE as usize / 8);
            let page = hostile(unit, tail);
            // A processor shared or slowed for a moment only ever adds time, so one of a few
            // measurements within bounds shows it is linear.
            let mut tries = Vec::new();
            let (took, (urls, css)) = loop {
                let (small, _) = time(&eighth);
                let (took, found) = time(&page);
                tries.push((small, took));
                if took < small * 20 + std::time::Duration::from_millis(250) {
                    break (took, found);
                }
                assert!(
                    tries.len() < 3,
                    "{unit:?}: an eighth vs the full page: {tries:?}"
                );
            };
            assert!(
                took < std::time::Duration::from_secs(60),
                "{unit:?}: {took:?}"
            );
            assert!(urls.len() <= MAX_PAGE_REFS && css.len() <= 2 * MAX_PAGE_REFS);
            assert!(
                urls.iter()
                    .chain(&css)
                    .all(|u| u.as_os_str().len() <= MAX_URL + 16),
                "{unit:?}"
            );
        }
        // Many distinct values stop at the cap.
        let many: String = (0..50_000).map(|i| format!("<img src=a{i}.png>")).collect();
        assert_eq!(urls_in(&many, base).len(), MAX_PAGE_REFS);
        // A value longer than the limit is skipped, quoted or not.
        let long = "a".repeat(MAX_URL + 1);
        let page = format!("<img src={long}.png><img src=\"{long}.png\"><style>x{{background:url({long}.png)}}</style>");
        assert!(urls_in(&page, base).is_empty());
    }

    #[test]
    fn a_hostile_named_page_answers_asset_requests_quickly() {
        let t = Session::new(&["mocks/proj-1/x/x.html"], &[]);
        let x = with_page(&t);
        std::fs::write(x.join("x.html"), hostile("src=/a", "")).unwrap();
        let started = std::time::Instant::now();
        for _ in 0..3 {
            assert!(t.read("mocks/proj-1/x/img/logo.png").is_err());
        }
        let took = started.elapsed();
        // Minutes before the fix; generous for slow CI runners and debug builds.
        assert!(took < std::time::Duration::from_secs(30), "{took:?}");
    }

    #[test]
    fn many_named_pages_cost_a_bounded_amount_per_request() {
        let mut named: Vec<String> = vec!["mocks/proj-1/x/x.html".into()];
        named.extend((0..300).map(|i| format!("mocks/proj-1/x/p{i}.html")));
        let refs: Vec<&str> = named.iter().map(String::as_str).collect();
        let t = Session::new(&refs, &[]);
        let x = with_page(&t);
        let filler: String = (0..400)
            .map(|i| format!("<img src=img/f{i}.png>"))
            .collect();
        for i in 0..300 {
            std::fs::write(x.join(format!("p{i}.html")), &filler).unwrap();
        }
        let started = std::time::Instant::now();
        assert!(t.read("mocks/proj-1/x/img/logo.png").is_ok());
        assert!(t.read("mocks/proj-1/x/img/unused.png").is_err());
        assert!(t.read("mocks/proj-1/x/img/unused.png").is_err());
        let took = started.elapsed();
        // Minutes before the fix; generous for slow CI runners and debug builds.
        assert!(took < std::time::Duration::from_secs(30), "{took:?}");
    }

    #[test]
    fn the_parsed_cache_drops_the_oldest_past_its_byte_cap() {
        let entry = |used: u64, bytes: usize| ParsedFile {
            version: (0, 0, 0, 0, 0, 0, 0),
            urls: std::sync::Arc::new(Vec::new()),
            used,
            bytes,
        };
        let key = |n: &str| (PathBuf::from(n), Kind::Page);
        let mut parsed: Parsed = HashMap::new();
        parsed.insert(key("/a"), entry(1, 40));
        parsed.insert(key("/b"), entry(2, 40));
        parsed.insert(key("/c"), entry(3, 40));
        // 120 bytes over a cap of 100: the oldest goes.
        evict_parsed(&mut parsed, &key("/c"), 10, 100);
        assert!(!parsed.contains_key(&key("/a")));
        assert!(parsed.contains_key(&key("/b")) && parsed.contains_key(&key("/c")));
        // The entry just added is kept even when it alone is over the cap.
        parsed.insert(key("/d"), entry(4, 500));
        evict_parsed(&mut parsed, &key("/d"), 10, 100);
        assert_eq!(parsed.len(), 1);
        assert!(parsed.contains_key(&key("/d")));
        // And past the file cap, the oldest goes too.
        for (i, n) in ["/e", "/f", "/g"].iter().enumerate() {
            parsed.insert(key(n), entry(5 + i as u64, 1));
        }
        evict_parsed(&mut parsed, &key("/g"), 2, usize::MAX);
        assert_eq!(parsed.len(), 2);
        assert!(parsed.contains_key(&key("/f")) && parsed.contains_key(&key("/g")));
    }

    #[test]
    fn a_same_size_rewrite_with_its_old_mtime_is_parsed_again() {
        let t = Session::new(&["mocks/proj-1/x/x.html"], &[]);
        let x = t.home.join("mocks/proj-1/x");
        let page = x.join("x.html");
        std::fs::write(&page, "<img src=\"img/logo.png\">").unwrap();
        std::fs::create_dir_all(x.join("img")).unwrap();
        for f in ["img/logo.png", "img/xxxx.png"] {
            std::fs::write(x.join(f), b"x").unwrap();
        }
        assert!(t.read("mocks/proj-1/x/img/logo.png").is_ok());
        assert!(t.read("mocks/proj-1/x/img/xxxx.png").is_err());
        let before = std::fs::metadata(&page).unwrap();
        let mtime = filetime::FileTime::from_last_modification_time(&before);
        std::thread::sleep(std::time::Duration::from_millis(20));
        // Same length, other reference, modification time set back.
        std::fs::write(&page, "<img src=\"img/xxxx.png\">").unwrap();
        filetime::set_file_mtime(&page, mtime).unwrap();
        let after = std::fs::metadata(&page).unwrap();
        assert_eq!(after.len(), before.len());
        assert_eq!(
            filetime::FileTime::from_last_modification_time(&after),
            mtime
        );
        assert!(t.read("mocks/proj-1/x/img/xxxx.png").is_ok());
        assert!(t.read("mocks/proj-1/x/img/logo.png").is_err());
    }

    #[test]
    fn an_edited_page_is_parsed_again() {
        let t = Session::new(&["mocks/proj-1/x/x.html"], &[]);
        let x = with_page(&t);
        assert!(t.read("mocks/proj-1/x/img/unused.png").is_err());
        let page = std::fs::read_to_string(x.join("x.html")).unwrap();
        std::fs::write(x.join("x.html"), page + "<img src=\"img/unused.png\">").unwrap();
        assert!(t.read("mocks/proj-1/x/img/unused.png").is_ok());
    }

    #[test]
    fn a_referenced_asset_that_is_really_another_type_is_refused() {
        let t = Session::new(&["mocks/proj-1/x/x.html"], &[]);
        let x = with_page(&t);
        std::fs::create_dir_all(x.join("notes")).unwrap();
        std::fs::write(x.join("notes/diary.txt"), b"dear diary").unwrap();
        std::fs::remove_file(x.join("img/a.png")).unwrap();
        std::os::unix::fs::symlink(x.join("notes/diary.txt"), x.join("img/a.png")).unwrap();
        assert!(t.read("mocks/proj-1/x/img/a.png").is_err());
    }

    #[test]
    fn a_folded_climb_out_of_a_link_is_not_the_named_file() {
        let t = Session::new(&["mocks/proj-1/spec.md"], &[]);
        let private = t.home.join("docs/private");
        std::fs::create_dir_all(private.join("sub")).unwrap();
        std::fs::write(private.join("spec.md"), b"secret").unwrap();
        std::os::unix::fs::symlink(private.join("sub"), t.home.join("mocks/proj-1/lnk")).unwrap();
        // Folded, `lnk/../spec.md` is the named file; opened, it is `docs/private/spec.md`.
        let err = t.read("mocks/proj-1/lnk/../spec.md").unwrap_err();
        assert!(err.contains("not referenced by this session"), "{err}");
        // A climb that lands where it says still counts.
        assert_eq!(t.read("mocks/proj-1/x/../spec.md").unwrap(), b"x");
    }

    #[test]
    fn a_home_of_root_opens_nothing_through_a_session() {
        let t = Session::new(&["mocks/proj-1/spec.md"], &[]);
        let refs = crate::fleet::claude::refs::SessionRefs::of(&t.transcript, &[], Some(&t.home));
        let session = SessionFiles {
            refs: &refs,
            protected: &[],
            shared: &[],
            machine: "mach-a",
        };
        let spec = s(&t.home.join("mocks/proj-1/spec.md"));
        let err = read_with(&[], &spec, Some(Path::new("/")), Some(&session)).unwrap_err();
        assert!(err.contains("is referenced by this session but"), "{err}");
    }

    #[test]
    fn a_named_file_in_a_hidden_folder_at_any_depth_is_refused() {
        let t = Session::new(
            &[
                "mocks/.private/a.md",
                "mocks/proj-1/.cache/b.md",
                "mocks/proj-1/.notes.md",
            ],
            &[],
        );
        for f in [
            "mocks/.private/a.md",
            "mocks/proj-1/.cache/b.md",
            "mocks/proj-1/.notes.md",
        ] {
            let p = t.home.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"x").unwrap();
            let err = t.read(f).unwrap_err();
            assert!(
                err.contains("is referenced by this session but"),
                "{f}: {err}"
            );
        }
    }

    #[test]
    fn a_page_in_a_private_folder_opens_no_assets() {
        let t = Session::new(&[".config/site/index.html"], &[]);
        let site = t.home.join(".config/site");
        std::fs::create_dir_all(&site).unwrap();
        std::fs::write(site.join("index.html"), b"<p>").unwrap();
        std::fs::write(site.join("a.css"), b"x").unwrap();
        assert!(t.read(".config/site/a.css").is_err());
    }

    #[test]
    fn a_request_without_a_session_reads_only_the_roots_as_before() {
        let t = Session::new(&["mocks/proj-1/spec.md"], &[]);
        let spec = s(&t.home.join("mocks/proj-1/spec.md"));
        let err = read_in(&[], &spec, Some(&t.home)).unwrap_err();
        assert_eq!(
            err,
            format!(
                "{spec} is not under this machine's repos, temp folders or session job folders"
            )
        );
        let roots = vec![t.home.join("mocks")];
        assert_eq!(read_in(&roots, &spec, Some(&t.home)).unwrap(), b"x");
        // A session whose transcript is unknown names nothing.
        let none = crate::fleet::claude::refs::SessionRefs::none();
        let session = SessionFiles {
            refs: &none,
            protected: &[],
            shared: &[],
            machine: "mach-a",
        };
        let err = read_with(&[], &spec, Some(&t.home), Some(&session)).unwrap_err();
        assert!(err.contains("not referenced by this session"), "{err}");
        assert_eq!(
            read_with(&roots, &spec, Some(&t.home), Some(&session)).unwrap(),
            b"x"
        );
    }

    #[test]
    fn a_reference_added_later_is_found() {
        let t = Session::new(&["mocks/proj-1/spec.md"], &[]);
        assert!(t.read("mocks/proj-1/unnamed.md").is_err());
        let line = serde_json::json!({
            "type": "user", "cwd": s(&t.home.join("proj")),
            "message": {"content": format!("and {}", s(&t.home.join("mocks/proj-1/unnamed.md")))}
        });
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&t.transcript)
            .unwrap();
        writeln!(f, "{line}").unwrap();
        assert_eq!(t.read("mocks/proj-1/unnamed.md").unwrap(), b"x");
        assert_eq!(t.read("mocks/proj-1/spec.md").unwrap(), b"x");
    }

    #[test]
    fn a_walk_is_capped_in_depth_entries_and_heavy_folders() {
        let deep: String = (0..MAX_DEPTH + 2).map(|i| format!("d{i}/")).collect();
        let (_d, repo) = repo_with(&[
            "top.txt",
            "d0/d1/near.txt",
            &format!("{deep}far.txt"),
            "Library/Caches/x.txt",
            "Pods/p.txt",
            "__pycache__/c.pyc",
        ]);
        let got = walk(&repo, MAX_SCANNED);
        assert!(got.contains(&"top.txt".to_owned()));
        assert!(got.contains(&"d0/d1/near.txt".to_owned()));
        assert!(!got.iter().any(|p| p.ends_with("far.txt")), "{got:?}");
        for skipped in ["Library/", "Pods/", "__pycache__/"] {
            assert!(!got.iter().any(|p| p.starts_with(skipped)), "{got:?}");
        }
        // Folders count toward the entries looked at.
        let wide = tempfile::tempdir().unwrap();
        for i in 0..20 {
            std::fs::create_dir_all(wide.path().join(format!("e{i}"))).unwrap();
            std::fs::write(wide.path().join(format!("e{i}/f")), b"").unwrap();
        }
        assert_eq!(walk(wide.path(), MAX_SCANNED).len(), 20);
        assert!(walk(wide.path(), 20).is_empty());
        assert!(walk(wide.path(), 25).len() < 20);
    }

    /// A session naming files in `~/.mytool` (a tool's hidden work folder) and around it.
    fn tool_session() -> Session {
        let files = [
            ".mytool/stacks/t-1/compare/page.html",
            ".mytool/stacks/t-1/compare/a.css",
            ".mytool/stacks/t-1/.env",
            ".mytool/stacks/t-1/id_rsa",
            ".mytool/.cache/a.html",
            ".mytool/.git/config",
            ".other/notes.md",
        ];
        let t = Session::new(&files, &[]);
        for f in files {
            let p = t.home.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"x").unwrap();
        }
        std::fs::write(
            t.home.join(".mytool/stacks/t-1/compare/page.html"),
            b"<link href=\"a.css\">",
        )
        .unwrap();
        t
    }

    #[test]
    fn a_named_file_in_a_shared_hidden_folder_opens() {
        let t = tool_session();
        let page = ".mytool/stacks/t-1/compare/page.html";
        assert!(t.read_sharing(page, &[], &["~/.mytool"]).is_ok());
        // As an absolute path too, and the page's assets with it.
        let abs = s(&t.home.join(".mytool"));
        assert!(t.read_sharing(page, &[], &[abs.as_str()]).is_ok());
        let css = ".mytool/stacks/t-1/compare/a.css";
        assert_eq!(t.read_sharing(css, &[], &["~/.mytool"]).unwrap(), b"x");
        // Sharing one hidden folder opens no other.
        let err = t
            .read_sharing(".other/notes.md", &[], &["~/.mytool"])
            .unwrap_err();
        assert!(err.contains("is referenced by this session but"), "{err}");
    }

    #[test]
    fn a_named_file_in_an_unshared_hidden_folder_is_refused_with_a_hint() {
        let t = tool_session();
        let page = ".mytool/stacks/t-1/compare/page.html";
        let err = t.read(page).unwrap_err();
        assert!(err.contains("is referenced by this session but"), "{err}");
        assert!(
            err.ends_with(
                "; to open files in ~/.mytool, run \
                 `pooltime agent set --share-hidden ~/.mytool` on mach-a"
            ),
            "{err}"
        );
        // No hint for a folder that is never shared, nor inside one already shared.
        let t2 = Session::new(&[".config/gh/hosts.yml"], &[]);
        let err = t2.read(".config/gh/hosts.yml").unwrap_err();
        assert!(!err.contains("share-hidden"), "{err}");
        let err = t
            .read_sharing(".mytool/.cache/a.html", &[], &["~/.mytool"])
            .unwrap_err();
        assert!(!err.contains("share-hidden"), "{err}");
    }

    #[test]
    fn credentials_and_nested_hidden_folders_in_a_shared_folder_stay_refused() {
        let t = tool_session();
        let shared = ["~/.mytool"];
        for f in [".mytool/stacks/t-1/.env", ".mytool/stacks/t-1/id_rsa"] {
            let err = t.read_sharing(f, &[], &shared).unwrap_err();
            assert!(err.starts_with("refused: sensitive file"), "{f}: {err}");
        }
        for f in [".mytool/.cache/a.html", ".mytool/.git/config"] {
            assert!(t.read_sharing(f, &[], &shared).is_err(), "{f}");
        }
    }

    #[test]
    fn folders_that_are_never_shared_are_ignored_when_listed() {
        let t = Session::new(&[".config/gh/hosts.yml", ".claude-x/notes.md"], &[]);
        let notes = t.home.join(".claude-x/notes.md");
        std::fs::create_dir_all(notes.parent().unwrap()).unwrap();
        std::fs::write(&notes, b"x").unwrap();
        let home = s(&t.home);
        let all = [
            "~/.config",
            "~/.claude-x",
            "~/.ssh",
            "~",
            home.as_str(),
            "/tmp",
        ];
        for f in [".config/gh/hosts.yml", ".claude-x/notes.md"] {
            assert!(t.read_sharing(f, &[], &all).is_err(), "{f}");
        }
        for d in all {
            assert!(shareable_hidden(Path::new(d), &t.home).is_err(), "{d}");
        }
        assert!(shareable_hidden(Path::new("~/.CONFIG"), &t.home).is_err());
    }

    #[test]
    fn a_shared_link_to_a_credentials_folder_is_refused() {
        let t = Session::new(&[".tool-link/known_hosts", ".tool-link2/notes.md"], &[]);
        std::os::unix::fs::symlink(t.home.join(".ssh"), t.home.join(".tool-link")).unwrap();
        std::fs::write(t.home.join(".ssh/known_hosts"), b"x").unwrap();
        let err = shareable_hidden(Path::new("~/.tool-link"), &t.home).unwrap_err();
        assert!(err.contains("never shared"), "{err}");
        assert!(t
            .read_sharing(".tool-link/known_hosts", &[], &["~/.tool-link"])
            .is_err());
        // Nor a link out of home, even to a hidden folder.
        let out = t.home.parent().unwrap().join(".elsewhere");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("notes.md"), b"x").unwrap();
        std::os::unix::fs::symlink(&out, t.home.join(".tool-link2")).unwrap();
        assert!(shareable_hidden(Path::new("~/.tool-link2"), &t.home).is_err());
        assert!(t
            .read_sharing(".tool-link2/notes.md", &[], &["~/.tool-link2"])
            .is_err());
    }

    #[test]
    fn a_work_tree_in_a_shared_hidden_folder_is_a_session_root() {
        let (_d, home, protected) = home_dir();
        let tree = home.join(".mytool/stacks/t-1");
        std::fs::create_dir_all(tree.join("compare")).unwrap();
        let folder = s(&tree.join("compare"));
        let top = tree.clone();
        let at = move |_: &Path| Some(top.clone());
        let shared = [home.join(".mytool")];
        assert!(
            session_roots([folder.as_str()], Some(&home), &[], &[], &protected, &at).is_empty()
        );
        let roots = session_roots(
            [folder.as_str()],
            Some(&home),
            &[],
            &shared,
            &protected,
            &at,
        );
        assert_eq!(roots, [tree.canonicalize().unwrap()]);
        // A listed folder that is never shared still makes no root.
        let ssh = home.join(".ssh");
        let s2 = s(&ssh);
        let got = session_roots(
            [s2.as_str()],
            Some(&home),
            &[],
            std::slice::from_ref(&ssh),
            &protected,
            every_tree,
        );
        assert!(got.is_empty());
    }

    /// A session working in the git work tree `~/git/wt` (tracked: `docs/only.md`,
    /// `docs/x/notes.md`, `docs/y/notes.md`) whose transcript's `texts` say where it wrote files.
    struct Elsewhere {
        _d: tempfile::TempDir,
        home: PathBuf,
        wt: PathBuf,
        transcript: PathBuf,
    }

    impl Elsewhere {
        fn new(texts: &[&str]) -> Elsewhere {
            let d = tempfile::tempdir().unwrap();
            let home = d.path().join("home");
            let wt = home.join("git/wt");
            for f in ["docs/only.md", "docs/x/notes.md", "docs/y/notes.md"] {
                let p = wt.join(f);
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(&p, f).unwrap();
            }
            assert!(git(&wt, &["init", "-q"]));
            assert!(git(&wt, &["add", "."]));
            let transcript = home.join(".claude/projects/p/s.jsonl");
            std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
            let body: String = texts
                .iter()
                .map(|t| {
                    let t = t
                        .replace("<home>", &s(&home))
                        .replace("<tmp>", &s(d.path()));
                    format!(
                        "{}\n",
                        serde_json::json!({
                            "type": "user", "cwd": s(&wt),
                            "message": {"content": [{"type": "tool_result",
                                "content": t}]}
                        })
                    )
                })
                .collect();
            std::fs::write(&transcript, body).unwrap();
            Elsewhere {
                _d: d,
                home,
                wt,
                transcript,
            }
        }

        /// Put `content` at `rel` (`<home>/…` or `<tmp>/…`).
        fn put(&self, rel: &str, content: &str) -> PathBuf {
            let p = PathBuf::from(
                rel.replace("<home>", &s(&self.home))
                    .replace("<tmp>", &s(self._d.path())),
            );
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, content).unwrap();
            p
        }

        /// Read `path` as a view of this session would, the work tree a root, sharing `shared`.
        fn read(&self, path: &str, shared: &[&str]) -> Result<Located, String> {
            let folders = [s(&self.wt)];
            let refs = crate::fleet::claude::refs::SessionRefs::of(
                &self.transcript,
                &folders,
                Some(&self.home),
            );
            let protected = [self.home.join(".claude")];
            let shared: Vec<PathBuf> = shared
                .iter()
                .map(|d| expand_tilde(d, Some(&self.home)))
                .collect();
            let session = SessionFiles {
                refs: &refs,
                protected: &protected,
                shared: &shared,
                machine: "mach-a",
            };
            let lookup = Lookup {
                folders: &folders,
                transcript: Some(&self.transcript),
                quiet: false,
            };
            read_located_in(
                std::slice::from_ref(&self.wt),
                path,
                Some(&self.home),
                Some(&session),
                Some(&lookup),
            )
        }
    }

    const PAGE: &str = "<home>/.mytool/stacks/st-1/tickets/tk-1/compare/profile-compare.html";

    #[test]
    fn a_missing_name_in_the_folder_opens_where_the_transcript_says_it_is() {
        let t = Elsewhere::new(&[&format!("Wrote {PAGE}"), "done"]);
        let page = t.put(PAGE, "the page");
        let asked = s(&t.wt.join("profile-compare.html"));
        let got = t.read(&asked, &["~/.mytool"]).unwrap();
        assert_eq!(got.bytes, b"the page");
        assert_eq!(got.at.as_deref(), Some(page.as_path()));
        // Asked for by its relative path too, and named as `~/…`.
        let t = Elsewhere::new(&[
            "open ~/.mytool/stacks/st-1/tickets/tk-1/compare/profile-compare.html",
        ]);
        let page = t.put(PAGE, "the page");
        let got = t
            .read("compare/profile-compare.html", &["~/.mytool"])
            .unwrap();
        assert_eq!(got.at.as_deref(), Some(page.as_path()));
        // The hidden folder not shared: refused, saying how to share it.
        let err = t.read("profile-compare.html", &[]).unwrap_err();
        assert!(err.contains("--share-hidden ~/.mytool"), "{err}");
    }

    #[test]
    fn the_newest_mention_wins() {
        let t = Elsewhere::new(&[
            "first <home>/out/a/report.html",
            "then <home>/out/b/report.html",
            "and a different <home>/out/c/report.md",
        ]);
        t.put("<home>/out/a/report.html", "old");
        let b = t.put("<home>/out/b/report.html", "new");
        let got = t.read(&s(&t.wt.join("report.html")), &[]).unwrap();
        assert_eq!((got.bytes.as_slice(), got.at), (&b"new"[..], Some(b)));
    }

    #[test]
    fn a_mention_long_ago_still_finds_the_file() {
        // More than the transcript's searched end since the session named the files in full.
        let filler = "x ".repeat(crate::fleet::claude::refs::MENTION_TAIL as usize / 2 + 1);
        let t = Elsewhere::new(&[
            "sed -n 1,70p ~/git/infra/playbooks/deploy.yml",
            "old <home>/out/notes.md",
            "new <home>/out/z/notes.md, and <home>/out/only.md",
            &filler,
            "run the playbook (deploy.yml)",
        ]);
        let play = t.put("<home>/git/infra/playbooks/deploy.yml", "the play");
        let got = t.read(&s(&t.wt.join("deploy.yml")), &[]).unwrap();
        assert_eq!(got.bytes, b"the play");
        assert_eq!(got.at, Some(play));
        // Two tracked files of that name: the one the session named last, not neither.
        t.put("<home>/out/notes.md", "old");
        let named = t.put("<home>/out/z/notes.md", "new");
        let got = t.read(&s(&t.wt.join("notes.md")), &[]).unwrap();
        assert_eq!(got.at, Some(named));
        // An old mention that may not be read: refused, but not in place of the tracked ones.
        let t = Elsewhere::new(&["<tmp>/x/notes.md and <tmp>/x/far.md", &filler]);
        t.put("<tmp>/x/notes.md", "x");
        t.put("<tmp>/x/far.md", "x");
        let err = t.read(&s(&t.wt.join("notes.md")), &[]).unwrap_err();
        assert!(err.contains("which is ambiguous"), "{err}");
        let err = t.read(&s(&t.wt.join("far.md")), &[]).unwrap_err();
        assert!(
            err.contains("is referenced by this session but not under"),
            "{err}"
        );
        // The one tracked file goes before an old mention.
        let t = Elsewhere::new(&["<home>/out/only.md", &filler]);
        t.put("<home>/out/only.md", "elsewhere");
        let got = t.read(&s(&t.wt.join("only.md")), &[]).unwrap();
        assert_eq!(got.bytes, b"docs/only.md");
    }

    #[test]
    fn a_mention_outside_what_may_be_read_is_refused() {
        // Outside home, and a credentials file in a shared folder.
        let t = Elsewhere::new(&["<tmp>/outside/report.html", "<home>/.mytool/.env"]);
        t.put("<tmp>/outside/report.html", "x");
        t.put("<home>/.mytool/.env", "SECRET=1");
        let err = t.read(&s(&t.wt.join("report.html")), &[]).unwrap_err();
        assert!(
            err.contains("is referenced by this session but not under"),
            "{err}"
        );
        let err = t.read(&s(&t.wt.join(".env")), &["~/.mytool"]).unwrap_err();
        assert!(err.starts_with("refused: sensitive file"), "{err}");
    }

    #[test]
    fn a_file_in_the_folder_wins_over_mentions() {
        let t = Elsewhere::new(&[&format!("Wrote {PAGE}")]);
        t.put(PAGE, "elsewhere");
        let here = t.put(&s(&t.wt.join("profile-compare.html")), "here");
        let got = t.read(&s(&here), &["~/.mytool"]).unwrap();
        assert_eq!((got.bytes.as_slice(), got.at), (&b"here"[..], None));
        // A relative path says where it is.
        let got = t.read("profile-compare.html", &["~/.mytool"]).unwrap();
        assert_eq!(got.at, Some(here));
    }

    #[test]
    fn a_unique_tracked_file_opens_and_two_are_ambiguous() {
        let t = Elsewhere::new(&[]);
        let got = t.read(&s(&t.wt.join("only.md")), &[]).unwrap();
        assert_eq!(got.bytes, b"docs/only.md");
        let real = t.wt.canonicalize().unwrap().join("docs/only.md");
        assert_eq!(got.at, Some(real));
        let err = t.read(&s(&t.wt.join("notes.md")), &[]).unwrap_err();
        assert!(
            err.contains("2 files in its repo end with notes.md, which is ambiguous"),
            "{err}"
        );
        assert!(err.contains("docs/x/notes.md, docs/y/notes.md"), "{err}");
    }

    #[test]
    fn nothing_anywhere_says_so() {
        let t = Elsewhere::new(&["<home>/out/a/other.html"]);
        let err = t.read(&s(&t.wt.join("nope.html")), &[]).unwrap_err();
        assert_eq!(
            err,
            format!(
                "no file named nope.html in {} or mentioned in this session",
                t.wt.display()
            )
        );
        // Without a session, or for a path outside its folder, the error is as before.
        let err = read_located_in(&[], &s(&t.wt.join("nope.html")), Some(&t.home), None, None)
            .unwrap_err();
        assert!(err.starts_with("no file at"), "{err}");
        let err = t.read(&s(&t.home.join("out/nope.html")), &[]).unwrap_err();
        assert!(err.starts_with("no file at"), "{err}");
    }
}
