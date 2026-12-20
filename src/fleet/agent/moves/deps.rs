//! What a moved session depends on outside its checkout, found from its transcript at the move
//! (see `docs/superpowers/specs/2026-12-20-move-dependencies.md`):
//!
//! - **home folders** it used (the paths of its Read/Write/Edit/Glob/Grep calls and the path
//!   words of its Bash commands, `cd` and `source` followed), rolled up to their folder directly
//!   in the home folder (`~/.foo/…` → `~/.foo/`; `~/.config/<app>/`, `~/.local/share/<app>/`
//!   one deeper). Only hidden folders are carried; other repos, Claude Code's and pooltime's
//!   folders, caches, package managers and toolchains, and anything [`sensitive`] are never;
//! - **secrets**: the private or [`sensitive`] files in those folders (never packed: the target
//!   restores them from Bitwarden's Deploy collection), and the env files it sourced or read
//!   (`~/.infra.env`) with the keys of theirs it uses (named in its commands, its repo's files or
//!   the carried folders' scripts); only names are read here, never values;
//! - its **project memory** (`projects/<slug>/memory/`) and the profile's **`rules/`**, merged on
//!   the target (config sync carries them only when it is on, and memory only for repos it
//!   knows);
//! - the **build output** it ran from its checkout (`build/install/x/bin/x`) and the
//!   **toolchains** its commands need (JDK, python3, rsync, node): reported, never carried.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::fleet::agent::files::sensitive;
use crate::fleet::proto::Skipped;
use crate::secrets::envfile;

/// The most a move carries from home folders, in all (before compression).
pub const HOME_MAX: u64 = 1 << 30;
/// The most a move carries of project memory and rules, each.
const PROFILE_MAX: u64 = 20 << 20;
/// Files read for the names of env keys: each at most this big…
const SCAN_FILE_MAX: u64 = 256 << 10;
/// …and this much in all.
const SCAN_TOTAL_MAX: u64 = 32 << 20;
/// The most paths listed as not carried.
const NOT_CARRIED_MAX: usize = 20;

/// Folders directly in the home folder never carried (lowercase; `.claude*` too): Claude Code's,
/// pooltime's, credentials, caches, package managers, toolchains, editors and shells.
const NEVER: &[&str] = &[
    ".pooltime",
    ".codex",
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".password-store",
    ".cache",
    ".trash",
    ".npm",
    ".npm-global",
    ".nvm",
    ".node-gyp",
    ".pnpm-store",
    ".yarn",
    ".bun",
    ".deno",
    ".volta",
    ".cargo",
    ".rustup",
    ".gradle",
    ".m2",
    ".ivy2",
    ".sbt",
    ".konan",
    ".kotlin",
    ".android",
    ".java",
    ".jdks",
    ".sdkman",
    ".jenv",
    ".pyenv",
    ".rbenv",
    ".gem",
    ".bundle",
    ".cocoapods",
    ".swiftpm",
    ".dotnet",
    ".nuget",
    ".asdf",
    ".mise",
    ".pub-cache",
    ".terraform.d",
    ".vscode",
    ".vscode-server",
    ".cursor",
    ".idea",
    ".colima",
    ".orbstack",
    ".lima",
    ".ollama",
    ".oh-my-zsh",
    ".zsh_sessions",
    ".vim",
    ".emacs.d",
    ".tmux",
    ".git",
    ".github",
];

/// Folders whose own folders are the units carried (`~/.config/<app>/`), by depth.
const CONTAINERS: &[&[&str]] = &[&[".config"], &[".local", "share"], &[".local", "state"]];

/// Apps of those never carried (lowercase): logins and pooltime's own.
const NEVER_IN_CONTAINERS: &[&str] = &[
    "gh",
    "hub",
    "gcloud",
    "op",
    "1password",
    "bitwarden cli",
    "pooltime",
    "configstore",
    "rclone",
    "git",
    "github-copilot",
    "keyrings",
    "containers",
];

/// Folders in a carried folder that are never carried: dependencies and other checkouts.
const SKIP_IN_FOLDERS: &[&str] = &["node_modules", ".venv", "venv", "__pycache__", ".git"];

/// Env key names never taken from an env file (the machine's own).
const MACHINE_VARS: &[&str] = &[
    "PATH", "HOME", "USER", "SHELL", "LANG", "TERM", "PWD", "TMPDIR", "EDITOR", "LOGNAME",
];

/// A home folder carried.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    /// Relative to the home folder.
    pub path: PathBuf,
    pub files: usize,
    pub bytes: u64,
}

/// An env file the session uses, and the keys of it it needs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvNeed {
    /// Relative to the home folder.
    pub path: PathBuf,
    #[serde(default)]
    pub keys: Vec<String>,
}

/// What the session depends on, as the pack's manifest says (names and paths only).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deps {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<Folder>,
    /// The files of [`Deps::folders`] carried (in the pack under `home/`), home-relative.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub home_files: Vec<PathBuf>,
    /// Files in them restored from Deploy instead, home-relative.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_files: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_files: Vec<EnvNeed>,
    /// Project memory files (under `memory/`), relative to the memory folder.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub memory: Vec<PathBuf>,
    /// The profile's rules (under `rules/`), relative to `rules/`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<PathBuf>,
    /// Build output in the checkout it ran, relative to the checkout's top.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<PathBuf>,
    /// Toolchains its commands need ([`TOOLCHAINS`]' names).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub toolchains: Vec<String>,
    /// Paths it used that are not carried, and why (`~/…`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_carried: Vec<Skipped>,
}

impl Deps {
    /// Whether the target must read Deploy for it.
    pub fn needs_secrets(&self) -> bool {
        !self.secret_files.is_empty() || self.env_files.iter().any(|e| !e.keys.is_empty())
    }

    /// Whether there is anything to say about it.
    pub fn is_empty(&self) -> bool {
        *self == Deps::default()
    }

    /// One line for the owner: what goes with the session.
    pub fn summary(&self) -> Option<String> {
        let mut parts = Vec::new();
        for f in &self.folders {
            parts.push(format!("~/{}/ ({})", f.path.display(), mib(f.bytes)));
        }
        if !self.memory.is_empty() {
            parts.push("project memory".into());
        }
        if !self.rules.is_empty() {
            parts.push("rules".into());
        }
        let keys: usize = self.env_files.iter().map(|e| e.keys.len()).sum();
        let secrets = self.secret_files.len() + keys;
        if secrets > 0 {
            parts.push(format!(
                "{secrets} secret{} from Deploy",
                if secrets == 1 { "" } else { "s" }
            ));
        }
        (!parts.is_empty()).then(|| format!("carrying {}", parts.join(", ")))
    }
}

/// What the session's commands need from the machine: a name, the commands that need it, and
/// the programs that show it is installed.
pub const TOOLCHAINS: &[(&str, &[&str], &[&str])] = &[
    (
        "JDK",
        &[
            "java",
            "javac",
            "jar",
            "gradle",
            "gradlew",
            "mvn",
            "mvnw",
            "kotlin",
            "kotlinc",
            "sdkmanager",
        ],
        &["java"],
    ),
    (
        "python3",
        &["python3", "python", "pip", "pip3", "pytest"],
        &["python3"],
    ),
    ("rsync", &["rsync"], &["rsync"]),
    ("node", &["node", "npm", "npx", "pnpm", "yarn"], &["node"]),
];

fn toolchain_of(cmd: &str) -> Option<&'static str> {
    TOOLCHAINS
        .iter()
        .find(|(_, cmds, _)| cmds.contains(&cmd))
        .map(|(n, _, _)| *n)
}

pub(crate) fn mib(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / f64::from(1 << 20))
}

/// `p` with `.` and `..` folded away, `None` when `..` would leave its root.
fn normalize(p: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            c => out.push(c),
        }
    }
    Some(out)
}

/// What the transcript says the session used.
#[derive(Debug, Default)]
struct Uses {
    /// Paths named (absolute, folded).
    paths: BTreeSet<PathBuf>,
    /// Files it `source`d.
    sourced: BTreeSet<PathBuf>,
    /// Paths it ran as commands.
    executed: BTreeSet<PathBuf>,
    /// Command names it ran.
    commands: BTreeSet<String>,
    /// Every identifier in its commands (env key names are looked for among them).
    words: BTreeSet<String>,
}

/// A shell command line as segments of words (quotes and backslashes taken off; `;`, `&`, `|`,
/// parentheses, backticks and new lines split segments; redirections split words).
fn shell_segments(cmd: &str) -> Vec<Vec<String>> {
    let mut segs = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = cmd.chars().peekable();
    let end_word = |words: &mut Vec<String>, word: &mut String, in_word: &mut bool| {
        if *in_word {
            words.push(std::mem::take(word));
            *in_word = false;
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                for n in chars.by_ref() {
                    if n == '\'' {
                        break;
                    }
                    word.push(n);
                }
            }
            '"' => {
                in_word = true;
                while let Some(n) = chars.next() {
                    match n {
                        '"' => break,
                        '\\' => {
                            if let Some(e) = chars.next() {
                                word.push(e);
                            }
                        }
                        n => word.push(n),
                    }
                }
            }
            '\\' => {
                if let Some(n) = chars.next() {
                    if n != '\n' {
                        in_word = true;
                        word.push(n);
                    }
                }
            }
            ';' | '&' | '|' | '(' | ')' | '`' | '\n' => {
                end_word(&mut words, &mut word, &mut in_word);
                if !words.is_empty() {
                    segs.push(std::mem::take(&mut words));
                }
            }
            '<' | '>' => end_word(&mut words, &mut word, &mut in_word),
            c if c.is_whitespace() => end_word(&mut words, &mut word, &mut in_word),
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    end_word(&mut words, &mut word, &mut in_word);
    if !words.is_empty() {
        segs.push(words);
    }
    segs
}

/// The identifiers in `text`.
fn identifiers(text: &str, out: &mut BTreeSet<String>) {
    for w in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
        if w.len() >= 2 && w.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
            out.insert(w.to_owned());
        }
    }
}

/// The path a shell word names, read in `cwd`: `~/…`, `$HOME/…`, absolute, or relative with a
/// `/` (or `./`). A glob is cut at its folder; other variables and URLs are not paths.
fn word_path(w: &str, cwd: &Path, home: &Path) -> Option<PathBuf> {
    let w = match w.find(['*', '?', '[']) {
        Some(i) => &w[..w[..i].rfind('/')? + 1],
        None => w,
    };
    if w.contains("://") || w.is_empty() {
        return None;
    }
    let mut p = None;
    for pre in ["~/", "$HOME/", "${HOME}/"] {
        if let Some(rest) = w.strip_prefix(pre) {
            p = Some(home.join(rest));
        }
    }
    let p = match p {
        Some(p) => p,
        None if w.contains('$') || w.starts_with('~') => return None,
        None if w.starts_with('/') => PathBuf::from(w),
        None if w.contains('/') || w.starts_with('.') && w.len() > 1 => cwd.join(w),
        None => return None,
    };
    normalize(&p)
}

/// The wrappers a command may be run through (`sudo make`, `env A=1 x`).
const WRAPPERS: &[&str] = &["sudo", "env", "time", "nohup", "exec", "command", "nice"];

fn read_bash(cmd: &str, cwd: &Path, home: &Path, uses: &mut Uses) {
    identifiers(cmd, &mut uses.words);
    let mut cwd = cwd.to_path_buf();
    for seg in shell_segments(cmd) {
        let mut i = 0;
        // Leading assignments (`A=1 cmd`) and wrappers.
        while let Some(w) = seg.get(i) {
            let assign = w
                .split_once('=')
                .is_some_and(|(n, _)| crate::secrets::valid_name(n));
            if assign || WRAPPERS.contains(&w.as_str()) {
                i += 1;
            } else {
                break;
            }
        }
        for w in &seg {
            let part = w.split_once('=').map_or(w.as_str(), |(_, v)| v);
            for c in [w.as_str(), part] {
                if let Some(p) = word_path(c, &cwd, home) {
                    uses.paths.insert(p);
                }
            }
        }
        let Some(cmd) = seg.get(i) else { continue };
        let arg = seg.get(i + 1).and_then(|a| {
            word_path(a, &cwd, home).or_else(|| {
                // `source x.env`, `cd sub`: a bare name is in the folder.
                (!a.starts_with('-') && !a.contains('$')).then(|| cwd.join(a))
            })
        });
        match cmd.as_str() {
            "cd" | "pushd" => {
                if let Some(a) = arg {
                    cwd = a;
                }
            }
            "source" | "." => {
                if let Some(a) = arg {
                    uses.sourced.insert(a.clone());
                    uses.paths.insert(a);
                }
            }
            _ => {}
        }
        let name = Path::new(cmd)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        uses.commands.insert(name);
        if cmd.contains('/') {
            if let Some(p) = word_path(cmd, &cwd, home) {
                uses.executed.insert(p);
            }
        }
    }
}

fn str_of<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(|s| s.as_str()).filter(|s| !s.is_empty())
}

/// What the transcript's tool calls used.
fn uses_in(transcript: &Path, home: &Path, fallback_cwd: &Path) -> Uses {
    let mut uses = Uses::default();
    let Ok(f) = std::fs::File::open(transcript) else {
        return uses;
    };
    use std::io::BufRead;
    for line in std::io::BufReader::new(f)
        .split(b'\n')
        .map_while(|l| l.ok())
    {
        let Ok(row) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        let cwd = str_of(&row, "cwd").map_or_else(|| fallback_cwd.to_path_buf(), PathBuf::from);
        let blocks = row
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_array());
        for b in blocks.into_iter().flatten() {
            if b.get("type").and_then(|t| t.as_str()) != Some("tool_use") {
                continue;
            }
            let input = b.get("input").cloned().unwrap_or(Value::Null);
            match str_of(b, "name") {
                Some("Bash") => {
                    if let Some(c) = str_of(&input, "command") {
                        read_bash(c, &cwd, home, &mut uses);
                    }
                }
                Some(_) => {
                    for key in ["file_path", "notebook_path", "path"] {
                        if let Some(p) = str_of(&input, key) {
                            let p = Path::new(p);
                            let abs = if p.is_absolute() {
                                p.to_path_buf()
                            } else {
                                cwd.join(p)
                            };
                            uses.paths.extend(normalize(&abs));
                        }
                    }
                }
                None => {}
            }
        }
    }
    uses
}

/// Where a session's dependencies are looked for.
pub struct Places<'a> {
    pub home: &'a Path,
    /// The checkout's top.
    pub top: &'a Path,
    /// The session's folder.
    pub cwd: &'a Path,
    /// The profile's folder.
    pub cfg: &'a Path,
}

/// What [`detect`] found: the manifest's part, and the files to pack (where they are, their
/// name in the pack).
#[derive(Debug, Default)]
pub struct Found {
    pub deps: Deps,
    pub entries: Vec<(PathBuf, PathBuf)>,
}

/// `p` relative to one of `roots`, when inside.
fn inside_any(p: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    roots
        .iter()
        .find_map(|r| p.strip_prefix(r).ok().map(Path::to_path_buf))
}

fn with_canon(p: &Path) -> Vec<PathBuf> {
    let mut v = vec![p.to_path_buf()];
    if let Ok(c) = p.canonicalize() {
        if c != p {
            v.push(c);
        }
    }
    v
}

/// The home-relative folder a used path `rel` belongs to (`.foo`, `.config/app`), else why not
/// (`None`: never carried, nothing to say).
pub(super) fn folder_of(rel: &Path) -> Result<PathBuf, Option<&'static str>> {
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let Some(first) = parts.first() else {
        return Err(None);
    };
    let low = first.to_ascii_lowercase();
    if low.starts_with(".claude") || NEVER.contains(&low.as_str()) || low == "library" {
        return Err(None);
    }
    if !first.starts_with('.') {
        return Err(Some(
            "not a hidden folder in the home folder (only ~/.<name>/ folders are carried)",
        ));
    }
    let depth = CONTAINERS
        .iter()
        .find(|c| {
            c.len() < parts.len() && c.iter().zip(&parts).all(|(a, b)| a.eq_ignore_ascii_case(b))
        })
        .map_or(1, |c| c.len() + 1);
    if depth > 1 {
        if parts.len() < depth {
            return Err(None);
        }
        if NEVER_IN_CONTAINERS.contains(&parts[depth - 1].to_ascii_lowercase().as_str()) {
            return Err(None);
        }
    } else if CONTAINERS.iter().any(|c| c[0].eq_ignore_ascii_case(first)) {
        // `.config` or `.local` itself, or a file directly in it.
        return Err(None);
    }
    Ok(parts[..depth].iter().collect())
}

/// Whether a file in a carried folder is a secret (restored from Deploy, never packed): one
/// [`sensitive`] matches, or a private one (no group or other access). Empty files, locks and
/// pid files never are.
fn is_secret(rel: &Path, meta: &std::fs::Metadata) -> bool {
    if sensitive(rel) {
        return true;
    }
    let name = rel
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let private = meta.permissions().mode() & 0o077 == 0;
    private && meta.len() > 0 && !name.ends_with(".lock") && !name.ends_with(".pid")
}

/// The plain files under `dir` (relative to it), skipping [`SKIP_IN_FOLDERS`] and other
/// checkouts; the links seen are counted.
fn walk(dir: &Path) -> (Vec<(PathBuf, std::fs::Metadata)>, usize) {
    let mut out = Vec::new();
    let mut links = 0;
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(dir.join(&rel)) else {
            continue;
        };
        for e in rd.flatten() {
            let r = rel.join(e.file_name());
            let Ok(m) = std::fs::symlink_metadata(dir.join(&r)) else {
                continue;
            };
            if m.is_symlink() {
                links += 1;
            } else if m.is_dir() {
                let name = e.file_name();
                let skip = SKIP_IN_FOLDERS.iter().any(|s| name == *s)
                    || std::fs::symlink_metadata(dir.join(&r).join(".git")).is_ok();
                if !skip {
                    stack.push(r);
                }
            } else if m.is_file() && e.file_name() != ".DS_Store" {
                out.push((r, m));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    (out, links)
}

/// The repo's main checkout (the top of the checkout whose `.git` folder `top` shares).
pub fn main_root(top: &Path) -> PathBuf {
    super::git_out(
        top,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .ok()
    .map(PathBuf::from)
    .filter(|c| c.file_name().is_some_and(|n| n == ".git"))
    .and_then(|c| c.parent().map(Path::to_path_buf))
    .unwrap_or_else(|| top.to_path_buf())
}

/// The files of the session's project memory folders (the repo's main checkout's first, then
/// its checkout's and folder's), newest copy of each.
fn memory_files(p: &Places<'_>) -> Vec<(PathBuf, PathBuf)> {
    let mut by_rel: BTreeMap<PathBuf, (std::time::SystemTime, PathBuf)> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for project in [main_root(p.top), p.top.to_path_buf(), p.cwd.to_path_buf()] {
        for project in with_canon(&project) {
            let dir = crate::fleet::agent::sync::memory_dir(p.cfg, &project);
            if !seen.insert(dir.clone()) {
                continue;
            }
            for (rel, m) in walk(&dir).0 {
                let t = m.modified().unwrap_or(std::time::UNIX_EPOCH);
                if by_rel.get(&rel).is_none_or(|(bt, _)| t > *bt) {
                    by_rel.insert(rel.clone(), (t, dir.join(&rel)));
                }
            }
        }
    }
    by_rel
        .into_iter()
        .map(|(rel, (_, abs))| (abs, rel))
        .collect()
}

/// Up to `max` bytes of the files `list` (where, relative name), else they are left and said.
fn capped(
    list: Vec<(PathBuf, PathBuf)>,
    max: u64,
    what: &str,
    not_carried: &mut Vec<Skipped>,
) -> Vec<(PathBuf, PathBuf)> {
    let total: u64 = list
        .iter()
        .filter_map(|(a, _)| std::fs::metadata(a).ok())
        .map(|m| m.len())
        .sum();
    if total > max {
        not_carried.push(Skipped {
            path: what.to_owned(),
            bytes: total,
            why: format!("over the {} a move carries of it", mib(max)),
        });
        return Vec::new();
    }
    list
}

/// The env key names of `names` found in `top`'s tracked files (`git grep`).
fn names_in_repo(top: &Path, names: &BTreeSet<String>) -> BTreeSet<String> {
    if names.is_empty() {
        return BTreeSet::new();
    }
    let mut args = vec!["grep", "-I", "-o", "-h", "-w", "-F"];
    for n in names {
        args.push("-e");
        args.push(n);
    }
    crate::fleet::git::git_out(top, &args)
        .map(|o| o.lines().map(|l| l.trim().to_owned()).collect())
        .unwrap_or_default()
}

/// The identifiers in the carried files `files` (small text ones).
fn names_in_files(files: &[PathBuf]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut read = 0u64;
    for f in files {
        let Ok(m) = std::fs::metadata(f) else {
            continue;
        };
        if m.len() > SCAN_FILE_MAX || read + m.len() > SCAN_TOTAL_MAX {
            continue;
        }
        let Ok(b) = std::fs::read(f) else { continue };
        if b.contains(&0) {
            continue;
        }
        read += m.len();
        identifiers(&String::from_utf8_lossy(&b), &mut out);
    }
    out
}

/// The toolchain a file the session ran needs, from its first bytes: its `#!` interpreter, or
/// a JVM launcher (a Gradle start script).
fn toolchain_of_file(p: &Path) -> Option<&'static str> {
    let mut head = vec![0u8; 4096];
    let n = std::fs::File::open(p).ok()?.read(&mut head).ok()?;
    let head = String::from_utf8_lossy(&head[..n]);
    if let Some(line) = head.strip_prefix("#!").and_then(|h| h.lines().next()) {
        let mut words = line.split_whitespace();
        let first = words.next().unwrap_or("");
        let interp = if first.ends_with("/env") {
            words.find(|w| !w.starts_with('-')).unwrap_or("")
        } else {
            first.rsplit('/').next().unwrap_or("")
        };
        if let Some(t) = toolchain_of(interp) {
            return Some(t);
        }
    }
    head.contains("JAVA_HOME").then_some("JDK")
}

fn shown(rel: &Path) -> String {
    format!("~/{}", rel.display())
}

/// Find what the stopped session (its transcript at `transcript`) depends on outside its
/// checkout. Refused (with why) when its home folders are over [`HOME_MAX`].
pub fn detect(transcript: &Path, p: &Places<'_>) -> Result<Found> {
    let homes = with_canon(p.home);
    let tops = with_canon(p.top);
    let uses = uses_in(transcript, p.home, p.cwd);
    let mut deps = Deps::default();
    let mut entries = Vec::new();
    let mut not_carried: Vec<Skipped> = Vec::new();
    let mut note = |path: String, why: &str, bytes: u64| {
        if !not_carried.iter().any(|s| s.path == path) {
            not_carried.push(Skipped {
                path,
                bytes,
                why: why.to_owned(),
            });
        }
    };

    // Build output it ran from its checkout, and the toolchains it needs.
    let mut toolchains: BTreeSet<&str> = uses
        .commands
        .iter()
        .filter_map(|c| toolchain_of(c))
        .collect();
    for e in &uses.executed {
        if e.is_file() {
            toolchains.extend(toolchain_of_file(e));
        }
        if let Some(rel) = inside_any(e, &tops) {
            let r = rel.to_string_lossy().into_owned();
            let ignored =
                crate::fleet::git::git_out(p.top, &["check-ignore", "-q", "--", &r]).is_some();
            if ignored && e.is_file() && super::clean_rel(&rel) {
                deps.tools.push(rel);
            }
        }
    }
    deps.toolchains = toolchains.into_iter().map(str::to_owned).collect();

    // Home folders and env files.
    let mut folders: BTreeSet<PathBuf> = BTreeSet::new();
    let mut env_files: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
    for used in uses.paths.iter().chain(&uses.sourced).chain(&uses.executed) {
        if inside_any(used, &tops).is_some() {
            continue;
        }
        let Some(rel) = inside_any(used, &homes).filter(|r| super::clean_rel(r)) else {
            continue;
        };
        let abs = p.home.join(&rel);
        let meta = std::fs::symlink_metadata(&abs).ok();
        let name = rel
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if meta.as_ref().is_some_and(|m| m.is_file())
            && (envfile::env_name(&name) || uses.sourced.contains(used))
        {
            let text = std::fs::metadata(&abs)
                .ok()
                .filter(|m| m.len() <= SCAN_FILE_MAX)
                .and_then(|_| std::fs::read_to_string(&abs).ok());
            if let Some(t) = text.filter(|t| envfile::is_env_file(t)) {
                let single = rel.components().count() == 1;
                if (!single && folder_of(&rel).is_ok()) || (single && envfile::env_name(&name)) {
                    env_files.insert(rel.clone(), envfile::names(&t));
                }
                continue;
            }
        }
        let folder = match folder_of(&rel) {
            Ok(f) => f,
            Err(Some(why)) => {
                // Another repo (`~/git/other/…`) is not worth a word.
                let in_repo = used
                    .ancestors()
                    .take_while(|a| a.starts_with(p.home) && *a != p.home)
                    .any(|a| std::fs::symlink_metadata(a.join(".git")).is_ok());
                if meta.is_some() && !in_repo {
                    let top: PathBuf = rel.components().take(1).collect();
                    note(shown(&top), why, 0);
                }
                continue;
            }
            Err(None) => continue,
        };
        let fabs = p.home.join(&folder);
        let Ok(fm) = std::fs::symlink_metadata(&fabs) else {
            continue;
        };
        if fm.is_symlink() {
            note(shown(&folder), "a link, not carried", 0);
            continue;
        }
        if !fm.is_dir() {
            if fm.is_file() && !sensitive(&folder) {
                note(
                    shown(&folder),
                    "a single file, not carried (only folders are)",
                    fm.len(),
                );
            }
            continue;
        }
        // Another repo, or one inside the folder on the way to the path.
        let in_checkout = used
            .ancestors()
            .take_while(|a| a.starts_with(&fabs))
            .any(|a| std::fs::symlink_metadata(a.join(".git")).is_ok());
        if in_checkout || sensitive(&folder) {
            continue;
        }
        folders.insert(folder);
    }

    // The folders' files: secrets out, the rest carried.
    let mut total = 0u64;
    let mut scanned = Vec::new();
    for folder in &folders {
        let fabs = p.home.join(folder);
        let (files, links) = walk(&fabs);
        let mut f = Folder {
            path: folder.clone(),
            ..Folder::default()
        };
        for (rel, m) in files {
            let hrel = folder.join(&rel);
            if env_files.contains_key(&hrel) {
                continue;
            }
            if is_secret(&hrel, &m) {
                if m.len() > crate::secrets::FILE_ITEM_MAX {
                    note(
                        shown(&hrel),
                        "a private file too big to restore from Bitwarden (over 4 KiB)",
                        m.len(),
                    );
                } else {
                    deps.secret_files.push(hrel);
                }
                continue;
            }
            f.files += 1;
            f.bytes += m.len();
            scanned.push(fabs.join(&rel));
            entries.push((fabs.join(&rel), Path::new("home").join(&hrel)));
            deps.home_files.push(hrel);
        }
        if links > 0 {
            note(
                format!(
                    "{} ({links} link{})",
                    shown(folder),
                    if links == 1 { "" } else { "s" }
                ),
                "links in a carried folder are not carried",
                0,
            );
        }
        total += f.bytes;
        deps.folders.push(f);
    }
    if total > HOME_MAX {
        let mut big: Vec<&Folder> = deps.folders.iter().collect();
        big.sort_by_key(|f| std::cmp::Reverse(f.bytes));
        let list: Vec<String> = big
            .iter()
            .take(3)
            .map(|f| format!("{}/ {}", shown(&f.path), mib(f.bytes)))
            .collect();
        bail!(
            "the session uses {} of folders in the home folder, over the {} a move carries: {}",
            mib(total),
            mib(HOME_MAX),
            list.join(", ")
        );
    }

    // The keys of each env file it uses.
    let all_names: BTreeSet<String> = env_files
        .values()
        .flatten()
        .filter(|n| !MACHINE_VARS.contains(&n.as_str()))
        .cloned()
        .collect();
    let mut used_names = names_in_repo(p.top, &all_names);
    used_names.extend(
        names_in_files(&scanned)
            .into_iter()
            .filter(|n| all_names.contains(n)),
    );
    used_names.extend(
        uses.words
            .iter()
            .filter(|n| all_names.contains(*n))
            .cloned(),
    );
    for (path, names) in env_files {
        let keys: Vec<String> = names
            .into_iter()
            .filter(|n| used_names.contains(n) && !MACHINE_VARS.contains(&n.as_str()))
            .collect();
        deps.env_files.push(EnvNeed { path, keys });
    }

    // Project memory and rules.
    let mem = capped(
        memory_files(p),
        PROFILE_MAX,
        "project memory",
        &mut not_carried,
    );
    for (abs, rel) in mem {
        entries.push((abs, Path::new("memory").join(&rel)));
        deps.memory.push(rel);
    }
    let rules_dir = p.cfg.join("rules");
    let rules: Vec<(PathBuf, PathBuf)> = walk(&rules_dir)
        .0
        .into_iter()
        .filter(|(rel, _)| !sensitive(rel))
        .map(|(rel, _)| (rules_dir.join(&rel), rel))
        .collect();
    for (abs, rel) in capped(rules, PROFILE_MAX, "rules", &mut not_carried) {
        entries.push((abs, Path::new("rules").join(&rel)));
        deps.rules.push(rel);
    }

    not_carried.truncate(NOT_CARRIED_MAX);
    deps.not_carried = not_carried;
    Ok(Found { deps, entries })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn put(p: &Path, body: &[u8], mode: u32) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn row(cwd: &Path, tool: &str, input: Value) -> String {
        json!({"type": "assistant", "cwd": cwd, "message": {"content": [
            {"type": "tool_use", "name": tool, "input": input}
        ]}})
        .to_string()
    }

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn shell_words_and_paths() {
        let segs = shell_segments(
            r#"cd ~/.st && A=1 ./tool --out="$HOME/.st/x y" | grep 'a b'; echo `date`"#,
        );
        assert_eq!(
            segs,
            vec![
                vec!["cd", "~/.st"],
                vec!["A=1", "./tool", "--out=$HOME/.st/x y"],
                vec!["grep", "a b"],
                vec!["echo"],
                vec!["date"],
            ]
        );
        let home = Path::new("/home/user");
        let cwd = Path::new("/home/user/git/app");
        assert_eq!(word_path("~/.st/a", cwd, home), Some(home.join(".st/a")));
        assert_eq!(
            word_path("${HOME}/.st/*.log", cwd, home),
            Some(home.join(".st"))
        );
        assert_eq!(word_path("./x", cwd, home), Some(cwd.join("x")));
        assert_eq!(word_path("../up/f", cwd, home), Some(home.join("git/up/f")));
        assert_eq!(word_path("https://example.com/a", cwd, home), None);
        assert_eq!(word_path("$OTHER/x", cwd, home), None);
        assert_eq!(word_path("plain", cwd, home), None);
    }

    #[test]
    fn folders_from_paths_and_the_exclusions() {
        let ok = |s: &str| folder_of(Path::new(s));
        assert_eq!(ok(".st/results/a.json"), Ok(PathBuf::from(".st")));
        assert_eq!(ok(".st"), Ok(PathBuf::from(".st")));
        assert_eq!(ok(".config/tool/c.toml"), Ok(PathBuf::from(".config/tool")));
        assert_eq!(
            ok(".local/share/app/db"),
            Ok(PathBuf::from(".local/share/app"))
        );
        for never in [
            ".claude-personal/projects/x",
            ".claude.json",
            ".pooltime/secrets/creds",
            ".cargo/bin/x",
            ".gradle/caches/x",
            ".npm/x",
            ".cache/x",
            ".ssh/id_x",
            "Library/Caches/x",
            ".config/gh/hosts.yml",
            ".local/bin/tool",
        ] {
            assert_eq!(ok(never), Err(None), "{never}");
        }
        assert!(matches!(ok("Documents/notes.md"), Err(Some(_))));
    }

    #[test]
    fn detection_from_tool_inputs() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let top = home.join("git/app");
        std::fs::create_dir_all(&top).unwrap();
        git(&top, &["init", "-q"]);
        put(&top.join(".gitignore"), b"build/\n", 0o644);
        put(
            &top.join("src/deploy.sh"),
            b"curl -H \"$B_TOKEN\" x\n",
            0o644,
        );
        git(&top, &["add", "."]);
        put(
            &top.join("build/install/app/bin/app"),
            b"#!/bin/sh\nexec \"$JAVA_HOME/bin/java\"\n",
            0o755,
        );
        // The state folder: results, a tool, a key and a big private file.
        let st = home.join(".app-state");
        put(&st.join("results/r1.json"), b"{}", 0o644);
        put(
            &st.join("tools/sync.py"),
            b"#!/usr/bin/env python3\nimport os\nos.environ['C_KEY']\n",
            0o755,
        );
        put(&st.join("signing"), &[7u8; 64], 0o600);
        put(&st.join("big-private.db"), &vec![1u8; 5000], 0o600);
        put(&st.join("node_modules/x/i.js"), b"x", 0o644);
        put(&st.join("empty.lock"), b"", 0o600);
        // A shared env file with many keys, three of them used.
        put(
            &home.join(".infra.env"),
            b"export A_TOKEN=v1\nexport B_TOKEN=v2\nexport C_KEY=v3\nexport UNUSED=v4\nPATH=/x\n",
            0o600,
        );
        // Excluded: another repo, the profile, a toolchain, a plain folder.
        let other = home.join("git/other");
        std::fs::create_dir_all(&other).unwrap();
        git(&other, &["init", "-q"]);
        put(&home.join(".cargo/bin/cargo-x"), b"x", 0o755);
        put(&home.join("Documents/n.md"), b"x", 0o644);
        let cfg = home.join(".claude-test");
        put(&cfg.join("rules/paths.md"), b"rule", 0o644);
        let mem = crate::fleet::agent::sync::memory_dir(&cfg, &top.canonicalize().unwrap());
        put(&mem.join("MEMORY.md"), b"- note", 0o644);

        let t = tmp.path().join("t.jsonl");
        let lines = [
            row(
                &top,
                "Bash",
                json!({"command": "source ~/.infra.env && ./build/install/app/bin/app run"}),
            ),
            row(
                &top,
                "Bash",
                json!({"command": "cd ~/.app-state && python3 tools/sync.py && echo $A_TOKEN"}),
            ),
            row(
                &top,
                "Read",
                json!({"file_path": home.join(".app-state/results/r1.json")}),
            ),
            row(
                &top,
                "Bash",
                json!({"command": "ls ~/git/other/src ~/.cargo/bin ~/Documents/n.md ~/.claude-test/x && rsync -a a b"}),
            ),
            row(&top, "Grep", json!({"path": home.join(".ssh")})),
        ];
        std::fs::write(&t, lines.join("\n")).unwrap();
        let found = detect(
            &t,
            &Places {
                home: &home,
                top: &top,
                cwd: &top,
                cfg: &cfg,
            },
        )
        .unwrap();
        let d = &found.deps;
        assert_eq!(
            d.folders.iter().map(|f| f.path.clone()).collect::<Vec<_>>(),
            [PathBuf::from(".app-state")]
        );
        assert_eq!(
            d.home_files,
            [
                PathBuf::from(".app-state/empty.lock"),
                PathBuf::from(".app-state/results/r1.json"),
                PathBuf::from(".app-state/tools/sync.py"),
            ]
        );
        assert_eq!(d.secret_files, [PathBuf::from(".app-state/signing")]);
        assert_eq!(
            d.not_carried
                .iter()
                .find(|s| s.path.contains("big-private"))
                .map(|s| s.bytes),
            Some(5000)
        );
        assert!(
            d.not_carried.iter().any(|s| s.path == "~/Documents"),
            "{:?}",
            d.not_carried
        );
        assert!(!d
            .not_carried
            .iter()
            .any(|s| s.path.contains("git") || s.path.contains("cargo")));
        assert_eq!(
            d.env_files,
            [EnvNeed {
                path: ".infra.env".into(),
                keys: vec!["A_TOKEN".into(), "B_TOKEN".into(), "C_KEY".into()],
            }]
        );
        assert_eq!(d.tools, [PathBuf::from("build/install/app/bin/app")]);
        assert_eq!(d.toolchains, ["JDK", "python3", "rsync"]);
        assert_eq!(d.memory, [PathBuf::from("MEMORY.md")]);
        assert_eq!(d.rules, [PathBuf::from("paths.md")]);
        // Nothing secret is packed.
        let names: Vec<String> = found
            .entries
            .iter()
            .map(|(_, n)| n.to_string_lossy().into_owned())
            .collect();
        assert!(names.contains(&"home/.app-state/tools/sync.py".to_owned()));
        assert!(names.contains(&"memory/MEMORY.md".to_owned()));
        assert!(names.contains(&"rules/paths.md".to_owned()));
        assert!(!names.iter().any(|n| n.contains("signing")
            || n.contains("infra")
            || n.contains("big-private")
            || n.contains("node_modules")));
        assert!(d.needs_secrets());
        assert_eq!(
            d.summary().unwrap(),
            "carrying ~/.app-state/ (0.0 MiB), project memory, rules, 4 secrets from Deploy"
        );
    }

    #[test]
    fn home_folders_over_the_cap_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let top = home.join("app");
        std::fs::create_dir_all(&top).unwrap();
        let f = std::fs::File::create({
            std::fs::create_dir_all(home.join(".big")).unwrap();
            home.join(".big/blob")
        })
        .unwrap();
        f.set_len(HOME_MAX + 1).unwrap();
        let t = tmp.path().join("t.jsonl");
        std::fs::write(&t, row(&top, "Bash", json!({"command": "cat ~/.big/blob"}))).unwrap();
        let err = detect(
            &t,
            &Places {
                home: &home,
                top: &top,
                cwd: &top,
                cfg: &home.join(".claude"),
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("over the 1024.0 MiB a move carries"), "{err}");
        assert!(err.contains("~/.big/"), "{err}");
    }
}
