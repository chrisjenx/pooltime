//! What a moved session depends on outside its checkout, found from its transcript at the move
//! (see `docs/superpowers/specs/2026-12-20-move-dependencies.md`):
//!
//! - **home folders** it used (the paths of its Read/Write/Edit/Glob/Grep calls and the path
//!   words of its Bash commands, `cd` and `source` followed), rolled up to their folder directly
//!   in the home folder (`~/.foo/…` → `~/.foo/`; `~/.config/<app>/`, `~/.local/share/<app>/`
//!   one deeper). Only hidden folders are carried; other repos, Claude Code's and pooltime's
//!   folders, caches, package managers and toolchains, shells, editors and browsers, and anything
//!   [`sensitive`] are never; folders over the caps are left out, the biggest first, and said;
//! - **secrets**: the [`sensitive`] files in those folders, and the private ones named like key
//!   material ([`key_like`]) (never packed: the target restores them from Bitwarden's Deploy
//!   collection), and the env files it sourced or read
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

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::fleet::agent::files::sensitive;
use crate::fleet::proto::Skipped;
use crate::secrets::envfile;

/// The most a move carries from home folders, in all (before compression); the biggest folders
/// are left out until the rest fits.
pub const HOME_MAX: u64 = 1 << 30;
/// The most a move carries of project memory and rules, each.
const PROFILE_MAX: u64 = 20 << 20;

/// How much of the session's home folders, project memory and rules a move carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    /// Home folders, in all.
    pub home: u64,
    /// Project memory, and rules, each.
    pub profile: u64,
}

impl Caps {
    /// In a pack through the server ([`HOME_MAX`]; the pack's own limit applies besides).
    pub const PACK: Caps = Caps {
        home: HOME_MAX,
        profile: PROFILE_MAX,
    };
    /// With rsync over fleet SSH: only the move's overall limit.
    pub const RSYNC: Caps = Caps {
        home: super::ship::RSYNC_MAX,
        profile: super::ship::RSYNC_MAX,
    };
}
/// Files read for the names of env keys: each at most this big…
const SCAN_FILE_MAX: u64 = 256 << 10;
/// …and this much in all.
const SCAN_TOTAL_MAX: u64 = 32 << 20;
/// Folders directly in the home folder never carried (lowercase; `.claude*` too): Claude Code's,
/// pooltime's, credentials, caches, the trash, package managers, toolchains and their data,
/// virtual machines, editors, shells and browsers.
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
    ".zsh",
    ".mozilla",
    ".conda",
    ".miniconda3",
    ".anaconda3",
    ".miniforge3",
    ".mambaforge",
    ".minikube",
    ".vagrant.d",
    ".lmstudio",
    ".ghcup",
    ".cabal",
    ".stack",
    ".platformio",
    ".arduino15",
    ".julia",
    ".wine",
    ".var",
    ".sops",
    ".age",
    ".railway",
    ".wrangler",
    ".fly",
    ".netlify",
    ".heroku",
    ".stripe",
    ".kaggle",
    ".turbo",
    ".git",
    ".github",
];

/// Folders whose own folders are the units carried (`~/.config/<app>/`), by depth.
const CONTAINERS: &[&[&str]] = &[&[".config"], &[".local", "share"], &[".local", "state"]];

/// Apps of those never carried (lowercase): logins, pooltime's own, shells, editors, what starts
/// at login, the trash, browsers, and toolchains' data.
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
    "fish",
    "zsh",
    "nvim",
    "tmux",
    "code",
    "autostart",
    "systemd",
    "trash",
    "google-chrome",
    "chromium",
    "bravesoftware",
    "mozilla",
    "firefox",
    "uv",
    "pnpm",
    "mise",
    "sops",
    "age",
    "glab-cli",
    "doctl",
    "railway",
    "wrangler",
    ".wrangler",
    "fly",
    "netlify",
    "heroku",
    "stripe",
    "kaggle",
    "turborepo",
];

/// Folders in a carried folder that are never carried: dependencies and other checkouts.
pub(super) const SKIP_IN_FOLDERS: &[&str] =
    &["node_modules", ".venv", "venv", "__pycache__", ".git"];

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
    /// Folders left out of the pack (over a cap) whose secrets and env files are still restored.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_folders: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_files: Vec<EnvNeed>,
    /// Project memory files (under `memory/`), `<n>/<file>`: the `n`th different copy of the
    /// file (relative to the memory folder) the session's memory folders have.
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
    /// Env keys it uses whose value in Deploy differs from the source's (names only: the source
    /// compared them in memory).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deploy_differs: Vec<String>,
    /// The source could not compare them in time.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deploy_not_compared: bool,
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

/// The home folders (home-relative, as [`folder_of`] rolls them up) the transcript at
/// `transcript` shows a session used, read as [`detect`] reads them: whether they exist, are
/// carried or sensitive is not asked. `cwd`: the session's folder, for rows without one.
pub(super) fn folders_used(transcript: &Path, home: &Path, cwd: &Path) -> BTreeSet<PathBuf> {
    let homes = with_canon(home);
    let uses = uses_in(transcript, home, cwd);
    uses.paths
        .iter()
        .chain(&uses.sourced)
        .chain(&uses.executed)
        .filter_map(|p| inside_any(p, &homes))
        .filter(|r| super::clean_rel(r))
        .filter_map(|r| folder_of(&r).ok())
        .collect()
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
    /// Every Claude Code profile folder here (never carried, whatever its name).
    pub profiles: &'a [PathBuf],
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

/// Whether a file's name looks like key material, by whole word parts (split at anything but
/// letters and digits) or extension: `*.key`, `*_key`, `*-key`, `api_key`, `apikey`, `*.pem` and
/// other key stores, `id_*`, or a part `token`, `secret`, `credential`, `creds`, `password`,
/// `passwd`, `pass`, `pwd`, `signing`, `auth`, `oauth`, `session`, `cookie` or `jwt` (plurals
/// too). `hotkeys.json`, `keyboard.json`, `monkey.png` and `author.txt` are not.
pub(super) fn key_like(rel: &Path) -> bool {
    let n = rel
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    const EXT: &[&str] = &[
        ".key",
        ".pem",
        ".p12",
        ".pfx",
        ".seal",
        ".jks",
        ".keystore",
        ".gpg",
        ".asc",
        ".age",
        ".kdbx",
    ];
    const PARTS: &[&str] = &[
        "key",
        "apikey",
        "token",
        "tokens",
        "secret",
        "secrets",
        "credential",
        "credentials",
        "creds",
        "password",
        "passwords",
        "passwd",
        "pass",
        "pwd",
        "signing",
        "auth",
        "oauth",
        "session",
        "cookie",
        "cookies",
        "jwt",
    ];
    EXT.iter().any(|e| n.ends_with(e))
        || n.starts_with("id_")
        || n.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|p| PARTS.contains(&p))
}

/// Text that marks key material, looked for in every file's first bytes.
const KEY_MATERIAL: &[&str] = &[
    "-----BEGIN ",
    "AGE-SECRET-KEY-",
    "PuTTY-User-Key-File",
    "\"private_key\"",
    "\"refresh_token\"",
    "\"access_token\"",
];

/// Text that marks a credential inside a file in a carried folder, looked for in all of it
/// ([`has_credential`]).
const CREDENTIALS: &[&[u8]] = &[
    b"-----BEGIN",
    b"PRIVATE KEY",
    b"AGE-SECRET-KEY-",
    b"Bearer ",
    b"ghp_",
    b"github_pat_",
    b"glpat-",
    b"xoxb-",
    b"xoxp-",
    b"xoxa-",
    b"xoxe-",
    b"xapp-",
    b"sk_live_",
    b"AKIA",
    // A JWT's usual headers (`{"alg"`, `{"typ"`).
    b"eyJhbGci",
    b"eyJ0eXAi",
    b"\"access_token\"",
    b"\"refresh_token\"",
    b"\"client_secret\"",
    b"\"id_token\"",
    b"\"password\"",
    b"\"api_key\"",
    b"\"apiKey\"",
    b"\"accessToken\"",
    b"\"refreshToken\"",
    b"\"clientSecret\"",
    b"\"idToken\"",
];

/// Prefixes that mark a token only at the start of a word and followed by at least this many
/// token characters (`disk-usage`, `task-list` or `shelf_` are not tokens).
const TOKENS: &[(&[u8], usize)] = &[
    (b"sk-", 20),
    (b"gho_", 20),
    (b"ghu_", 20),
    (b"ghs_", 20),
    (b"ghr_", 20),
    (b"ya29.", 20),
    (b"AIza", 30),
    (b"npm_", 30),
    (b"hf_", 30),
];

/// Whether `b` holds one of [`CREDENTIALS`], a token ([`TOKENS`]), an AWS key id (`ASIA` and 16
/// capitals or digits) or a JWT (`eyJ…` then base64url, a dot, base64url, a dot).
fn has_credential(b: &[u8]) -> bool {
    let key_char = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'-';
    let run = |from: usize| {
        b.get(from..)
            .map_or(0, |r| r.iter().take_while(|c| key_char(**c)).count())
    };
    let word_start = |i: usize| i == 0 || !key_char(b[i - 1]);
    let jwt = |i: usize| {
        // Its header and payload: base64url, each ended by a dot.
        let first = run(i);
        let dot1 = i + first;
        if first < 10 || b.get(dot1) != Some(&b'.') {
            return false;
        }
        let second = run(dot1 + 1);
        second >= 10 && b.get(dot1 + 1 + second) == Some(&b'.')
    };
    let aws = |i: usize| {
        b[i + 4..]
            .iter()
            .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            .count()
            >= 16
    };
    // The bytes a marker can start with: every other position is passed over at once.
    const FIRST: [bool; 256] = {
        let mut t = [false; 256];
        let mut k = 0;
        while k < CREDENTIALS.len() {
            t[CREDENTIALS[k][0] as usize] = true;
            k += 1;
        }
        let mut k = 0;
        while k < TOKENS.len() {
            t[TOKENS[k].0[0] as usize] = true;
            k += 1;
        }
        t[b'A' as usize] = true;
        t[b'e' as usize] = true;
        t
    };
    (0..b.len()).any(|i| {
        if !FIRST[b[i] as usize] {
            return false;
        }
        let at = &b[i..];
        CREDENTIALS.iter().any(|c| at.starts_with(c))
            || (word_start(i)
                && (TOKENS
                    .iter()
                    .any(|(p, min)| at.starts_with(p) && run(i + p.len()) >= *min)
                    || (at.starts_with(b"ASIA") && aws(i))
                    || (at.starts_with(b"eyJ") && jwt(i))))
    })
}

/// How many of a file's first bytes are looked at.
const HEAD: usize = 4096;
/// A raw key is at most this big ([`raw_key`]).
const DATA_SIZE: u64 = 64 << 10;

/// What a file in a carried folder is.
#[derive(Debug, PartialEq, Eq)]
enum Kind {
    /// Packed and carried, its mode kept.
    Data,
    /// Restored from Deploy, never packed: the move needs it.
    Secret,
    /// Maybe a secret: left on the source (never packed, never required), and said.
    Private,
}

/// The first [`HEAD`] bytes of `p`.
fn head(p: &Path) -> Vec<u8> {
    let mut b = vec![0u8; HEAD];
    let n = std::fs::File::open(p)
        .and_then(|mut f| f.read(&mut b))
        .unwrap_or(0);
    b.truncate(n);
    b
}

/// Whether `p` holds a credential anywhere ([`has_credential`], read in pieces that overlap).
/// A file that can't be opened or read all through counts as holding one: it is never carried
/// unchecked. Not found: text in UTF-16, inside a compressed store (gzip, LevelDB, an archive)
/// or split across an SQLite database's overflow pages.
fn holds_credentials(p: &Path) -> bool {
    let Ok(mut f) = std::fs::File::open(p) else {
        return true;
    };
    let keep = 512;
    let mut buf = vec![0u8; 1 << 20];
    let mut tail: Vec<u8> = Vec::new();
    loop {
        let n = match f.read(&mut buf) {
            Ok(0) => return false,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return true,
            Ok(n) => n,
        };
        tail.extend_from_slice(&buf[..n]);
        if has_credential(&tail) {
            return true;
        }
        let cut = tail.len().saturating_sub(keep);
        tail.drain(..cut);
    }
}

/// Whether a file's first bytes `h` (of a file `len` long) look like a raw key: up to 64 KiB of
/// bytes that are not text, or one word of 16 to 1024 key characters (hex, base64).
fn raw_key(h: &[u8], len: u64) -> bool {
    if len == 0 || len > DATA_SIZE || known_format(h) {
        return false;
    }
    let Ok(text) = std::str::from_utf8(h) else {
        return true;
    };
    if text.chars().any(|c| c.is_control() && !c.is_whitespace()) {
        return true;
    }
    let t = text.trim();
    (16..=1024).contains(&t.len())
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || "+/=_-".contains(c))
}

/// Whether `h` starts like a file format that is not a key: an SQLite database, an image, a PDF
/// or a compressed file.
fn known_format(h: &[u8]) -> bool {
    const MAGIC: &[&[u8]] = &[
        b"SQLite format 3\0",
        // An SQLite write-ahead log, and a rollback journal.
        b"\x37\x7f\x06\x82",
        b"\x37\x7f\x06\x83",
        b"\xd9\xd5\x05\xf9\x20\xa1\x63\xd7",
        b"\x89PNG\r\n\x1a\n",
        b"\xff\xd8\xff",
        b"GIF87a",
        b"GIF89a",
        b"%PDF-",
        b"\x1f\x8b",
        b"PK\x03\x04",
        b"\x28\xb5\x2f\xfd",
    ];
    MAGIC.iter().any(|m| h.starts_with(m))
}

/// What the file `abs` (home-relative `rel`) is:
/// - a **secret** when [`sensitive`] matches it, or it is private (no group or other access)
///   and holds key material ([`KEY_MATERIAL`]), or is named like it ([`key_like`]) and looks
///   like a key ([`raw_key`]);
/// - **left** when it is named like a key or holds key material but is not one of those
///   (readable by others, or not key-shaped), when it is private and looks like a raw key
///   whatever its name, or when it holds a credential anywhere, whatever its mode
///   ([`has_credential`]);
/// - else **data**, whatever its mode: a private ledger, cached page or script goes with the
///   session (its mode kept).
///
/// `scan`: whether to read the whole file for credentials ([`holds_credentials`]). The folder
/// walk asks without it first and reads through only what it would carry ([`detect_with`]).
fn kind(abs: &Path, rel: &Path, meta: &std::fs::Metadata, scan: bool) -> Kind {
    if sensitive(rel) {
        return Kind::Secret;
    }
    let private = meta.permissions().mode() & 0o077 == 0;
    let h = head(abs);
    let material = KEY_MATERIAL
        .iter()
        .any(|k| String::from_utf8_lossy(&h).contains(k));
    let named = key_like(rel);
    let raw = raw_key(&h, meta.len());
    if private && (material || (named && raw)) {
        return Kind::Secret;
    }
    // Named like a key, or holding key material, but not a key file anyone keeps private: never
    // required, never packed. Nor a private file shaped like a raw key, whatever its name, or any
    // file holding a credential: no list of markers knows every format.
    if named || material || (private && raw) || (scan && holds_credentials(abs)) {
        Kind::Private
    } else {
        Kind::Data
    }
}

/// What a file of a moved session's checkout that git does not track is, for the whole-tree
/// gather ([`super::tree`]): [`kind`] in full (the name alone, key material, a raw key, and a
/// credential anywhere in it), and besides, in a config-shaped file ([`config_shaped`]), a line
/// that sets a password, secret, token or key (`storePassword=…`). `Some(true)`: a secret,
/// `Some(false)`: maybe one; neither is ever copied. `None`: a plain file.
///
/// One exception, for a file git sees (untracked, not `ignored`): source code named like a key
/// (`auth.ts`, `token_count.rs`) is code a session writes; it goes (in the WIP commit) unless it
/// holds key material or a credential. A git-ignored one (`src/secrets.ts`) gets [`kind`] in
/// full.
pub(super) fn checkout_secret(
    abs: &Path,
    rel: &Path,
    meta: &std::fs::Metadata,
    ignored: bool,
) -> Option<bool> {
    match kind(abs, rel, meta, true) {
        Kind::Secret => Some(true),
        Kind::Private if !ignored && source_code(rel) && !holds_key(abs, meta) => None,
        Kind::Private => Some(false),
        Kind::Data if config_shaped(rel) && sets_credential(abs) => Some(false),
        Kind::Data => None,
    }
}

/// Whether `rel` is a source file by its extension.
fn source_code(rel: &Path) -> bool {
    const EXT: &[&str] = &[
        "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go", "kt", "kts", "java", "swift",
        "m", "mm", "c", "cc", "cpp", "h", "hpp", "cs", "rb", "php", "ex", "exs", "erl", "dart",
        "scala", "clj", "hs", "zig", "lua", "vue", "svelte",
    ];
    rel.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXT.contains(&e))
}

/// Whether the file `abs` holds key material in its first bytes, looks like a raw key while
/// private, or holds a credential anywhere: what makes a file a secret besides its name.
fn holds_key(abs: &Path, meta: &std::fs::Metadata) -> bool {
    let h = head(abs);
    let material = KEY_MATERIAL
        .iter()
        .any(|k| String::from_utf8_lossy(&h).contains(k));
    let private = meta.permissions().mode() & 0o077 == 0;
    material || (private && raw_key(&h, meta.len())) || holds_credentials(abs)
}

/// Whether `rel` is named like a config or script file whose `NAME=value` lines may set a
/// credential: `*.properties`, `*.ini`, `*.cfg`, `*.conf`, `*.toml`, `*.yml`, `*.yaml`, a shell
/// script, or a file without an extension (`.secrets`).
fn config_shaped(rel: &Path) -> bool {
    let n = rel
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let ext = n.trim_start_matches('.').rsplit_once('.').map(|(_, e)| e);
    match ext {
        None => true,
        Some(e) => matches!(
            e,
            "properties"
                | "ini"
                | "cfg"
                | "conf"
                | "toml"
                | "yml"
                | "yaml"
                | "sh"
                | "bash"
                | "zsh"
                | "env"
                | "local"
        ),
    }
}

/// The most of a config file [`sets_credential`] reads.
const CONFIG_READ: u64 = 1 << 20;

/// The parts of a key name, lowercase: split at `_`, `-`, `.` and where a lowercase letter or
/// digit meets a capital (`storePassword` is `store`, `password`).
fn name_parts(name: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in name.chars() {
        if matches!(c, '_' | '-' | '.') {
            if !cur.is_empty() {
                parts.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
            parts.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        cur.push(c.to_ascii_lowercase());
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

/// What a key name says its value is ([`credential_name`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CredentialName {
    /// A password or secret: any real value counts, however short.
    Password,
    /// A token or key: one that looks like one (long enough).
    Token,
}

/// Whether a key name names a credential, and which kind: a part `password`, `passwd`, `pwd`,
/// `pass`, `secret` or `pin` (`storePassword`, `client_secret`) is a password; a part `token`,
/// `apikey`, `credential(s)`, or the parts `api key`, `private key` or `access key` together, a
/// token. `max_tokens` and `keyboard_layout` are neither.
fn credential_name(name: &str) -> Option<CredentialName> {
    const PASSWORD: &[&str] = &["password", "passwd", "pwd", "pass", "secret", "pin"];
    const TOKEN: &[&str] = &["token", "apikey", "credential", "credentials"];
    const TWO: &[[&str; 2]] = &[["api", "key"], ["private", "key"], ["access", "key"]];
    let p = name_parts(name);
    if p.iter().any(|x| PASSWORD.contains(&x.as_str())) {
        return Some(CredentialName::Password);
    }
    let token = p.iter().any(|x| TOKEN.contains(&x.as_str()))
        || p.windows(2)
            .any(|w| TWO.iter().any(|t| w[0] == t[0] && w[1] == t[1]));
    token.then_some(CredentialName::Token)
}

/// Whether `v` is a template reference standing for the whole value: `$NAME`, `${NAME}`,
/// `${NAME:-}`, `${NAME:?message}`, `%(name)s`, `{{ name }}` or `<…>`; `${NAME:-hunter2}` is
/// not (its default is a value). `$uper$ecret1` or a `$2b$12$…` hash is
/// not.
fn template_value(v: &str) -> bool {
    fn ident(s: &str) -> bool {
        let mut c = s.chars();
        c.next()
            .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
            && c.all(|c| c.is_ascii_alphanumeric() || c == '_')
    }
    if let Some(inner) = v.strip_prefix("${").and_then(|r| r.strip_suffix('}')) {
        let end = inner
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(inner.len());
        let (name, rest) = inner.split_at(end);
        // `${NAME:-word}` and the like: a placeholder only with no word, or when the word is an
        // error message (`:?`, `?`); any other default is a value, so it counts as real.
        let default_ok = rest.is_empty()
            || [":-", "-", ":=", "=", ":?", "?", ":+", "+"]
                .iter()
                .find(|op| rest.starts_with(**op))
                .is_some_and(|op| {
                    let word = &rest[op.len()..];
                    !word.contains(['{', '}', '$']) && (word.is_empty() || op.ends_with('?'))
                });
        return ident(name) && default_ok;
    }
    if let Some(name) = v.strip_prefix('$') {
        return ident(name);
    }
    if let Some(name) = v.strip_prefix("%(").and_then(|r| r.strip_suffix(")s")) {
        return ident(name);
    }
    if let Some(inner) = v.strip_prefix("{{").and_then(|r| r.strip_suffix("}}")) {
        return !inner.trim().is_empty() && !inner.contains("{{") && !inner.contains("}}");
    }
    if let Some(inner) = v.strip_prefix('<').and_then(|r| r.strip_suffix('>')) {
        return !inner.is_empty() && !inner.contains(['<', '>']);
    }
    false
}

/// Whether a value set in a config file under a credential name of kind `kind` looks like a
/// real one. Not one: an empty value, a boolean, a whole template reference
/// ([`template_value`]), only `x`s or only `*`s, or exactly (any case) one of the stand-in
/// words (`changeme`, `example`, `your_password`, `redacted`, …); any extra character makes
/// it real. A password (any length) counts when it is a number too; a token needs 12
/// characters and not to be a number.
fn credential_value(v: &str, kind: CredentialName) -> bool {
    const STAND_INS: &[&str] = &[
        "changeme",
        "change_me",
        "example",
        "password",
        "secret",
        "your_password",
        "your-password",
        "<redacted>",
        "redacted",
        "todo",
        "none",
        "null",
        "placeholder",
    ];
    let v = v
        .trim()
        .trim_end_matches(',')
        .trim_matches(|c| c == '"' || c == '\'');
    let low = v.to_ascii_lowercase();
    let placeholder = template_value(v)
        || (v.len() >= 3 && low.chars().all(|c| c == 'x'))
        || v.chars().all(|c| c == '*')
        || STAND_INS.contains(&low.as_str());
    let boolean = matches!(
        low.as_str(),
        "true" | "false" | "yes" | "no" | "on" | "off" | "~"
    );
    let shaped = match kind {
        CredentialName::Password => true,
        CredentialName::Token => v.chars().count() >= 12 && v.parse::<f64>().is_err(),
    };
    !v.is_empty() && !boolean && !placeholder && shaped
}

/// Whether the file `abs` has a line `NAME=value` or `NAME: value` (after an optional `export`)
/// whose name names a credential ([`credential_name`]) and whose value looks like one
/// ([`credential_value`]). A file too big or not text counts as not.
fn sets_credential(abs: &Path) -> bool {
    let Ok(f) = std::fs::File::open(abs) else {
        return false;
    };
    let mut text = String::new();
    if f.take(CONFIG_READ).read_to_string(&mut text).is_err() {
        return false;
    }
    text.lines().any(|line| {
        let l = line.trim();
        let l = l.strip_prefix("export ").unwrap_or(l).trim_start();
        let Some(at) = l.find(['=', ':']) else {
            return false;
        };
        let (name, value) = (l[..at].trim(), l[at + 1..].trim());
        let ident = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c));
        ident && credential_name(name).is_some_and(|k| credential_value(value, k))
    })
}

/// The files of a store that only works whole, in a carried folder `fabs` (home-relative
/// `folder`) whose files are `items` (relative to it, with what [`kind`] made of each): an SQLite
/// database and its `-wal`, `-shm` and `-journal` files, or a LevelDB folder (`CURRENT` and a
/// `MANIFEST-*`). Its files other than the database go by what they hold ([`member_kind`]: a
/// credential, or a sensitive name), not their shape; then the store goes whole, or is left
/// whole (its secrets still secrets) when any of it is not data. Never half of it.
fn stores_together(fabs: &Path, folder: &Path, items: &mut [(PathBuf, std::fs::Metadata, Kind)]) {
    const SIBLINGS: &[&str] = &["-wal", "-shm", "-journal"];
    let index: BTreeMap<PathBuf, usize> = items
        .iter()
        .enumerate()
        .map(|(i, (rel, _, _))| (rel.clone(), i))
        .collect();
    // Each store's files, and whether its first is a database (kept as [`kind`] made it).
    let mut groups: Vec<(Vec<usize>, bool)> = Vec::new();
    let mut in_group = BTreeSet::new();
    // LevelDB folders.
    let stores: BTreeSet<PathBuf> = items
        .iter()
        .filter_map(|(rel, _, _)| {
            let dir = rel.parent()?;
            let manifest = rel.file_name()?.to_str()?.starts_with("MANIFEST-");
            (manifest && index.contains_key(&dir.join("CURRENT"))).then(|| dir.to_path_buf())
        })
        .collect();
    for dir in &stores {
        let g: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(i, (rel, _, _))| rel.starts_with(dir) && !in_group.contains(i))
            .map(|(i, _)| i)
            .collect();
        in_group.extend(g.iter().copied());
        groups.push((g, false));
    }
    // Databases and their siblings (the database first).
    for (i, (rel, _, _)) in items.iter().enumerate() {
        if in_group.contains(&i) {
            continue;
        }
        let Some(name) = rel.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if SIBLINGS.iter().any(|x| name.ends_with(x)) {
            continue;
        }
        let sibs: Vec<usize> = SIBLINGS
            .iter()
            .filter_map(|x| {
                index
                    .get(&rel.with_file_name(format!("{name}{x}")))
                    .copied()
            })
            .filter(|j| !in_group.contains(j))
            .collect();
        if !sibs.is_empty() {
            let mut g = vec![i];
            g.extend(sibs);
            groups.push((g, true));
        }
    }
    for (g, db) in groups {
        for (n, &i) in g.iter().enumerate() {
            if !(db && n == 0) {
                let rel = items[i].0.clone();
                items[i].2 = member_kind(&fabs.join(&rel), &folder.join(&rel));
            }
        }
        if g.iter().any(|&i| items[i].2 != Kind::Data) {
            for &i in &g {
                if items[i].2 == Kind::Data {
                    items[i].2 = Kind::Private;
                }
            }
        }
    }
}

/// What a file of a store ([`stores_together`]) is by what it holds: a secret when its name is
/// sensitive, left when it holds a credential, else data.
fn member_kind(abs: &Path, rel: &Path) -> Kind {
    if sensitive(rel) {
        Kind::Secret
    } else if holds_credentials(abs) {
        Kind::Private
    } else {
        Kind::Data
    }
}

/// Why a private file is left on the source (the note lists these on their own).
pub const PRIVATE_LEFT: &str = "a private file, left there";

/// Whether the folder `a` is, holds or is in one of `profiles`.
fn overlaps(a: &Path, profiles: &[PathBuf]) -> bool {
    let a = with_canon(a);
    profiles
        .iter()
        .flat_map(|p| with_canon(p))
        .any(|p| a.iter().any(|a| a.starts_with(&p) || p.starts_with(a)))
}

/// The plain files under `dir` (relative to it), skipping [`SKIP_IN_FOLDERS`] and other
/// checkouts (and pooltime's [`super::stale::MARKER`]s); the links seen are counted.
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
            } else if m.is_file()
                && e.file_name() != ".DS_Store"
                && e.file_name() != super::stale::MARKER
            {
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
/// its checkout's and folder's): every different copy of each, named `<n>/<file>` (the `n`th
/// different copy of the file). [`sensitive`] ones are left out, and said in `not_carried`.
fn memory_files(p: &Places<'_>, not_carried: &mut Vec<Skipped>) -> Vec<(PathBuf, PathBuf)> {
    use sha2::{Digest, Sha256};
    let mut out = Vec::new();
    let mut copies: BTreeMap<PathBuf, Vec<Vec<u8>>> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for project in [main_root(p.top), p.top.to_path_buf(), p.cwd.to_path_buf()] {
        for project in with_canon(&project) {
            let dir = crate::fleet::agent::sync::memory_dir(p.cfg, &project);
            if !seen.insert(dir.clone()) {
                continue;
            }
            for (rel, m) in walk(&dir).0 {
                if sensitive(&rel) {
                    let path = format!("project memory's {}", rel.display());
                    if !not_carried.iter().any(|s| s.path == path) {
                        not_carried.push(Skipped {
                            path,
                            bytes: m.len(),
                            why: "a sensitive file, never carried".into(),
                        });
                    }
                    continue;
                }
                let abs = dir.join(&rel);
                let Ok(body) = std::fs::read(&abs) else {
                    continue;
                };
                let digest = Sha256::digest(&body).to_vec();
                let have = copies.entry(rel.clone()).or_default();
                if have.contains(&digest) {
                    continue;
                }
                let n = have.len();
                have.push(digest);
                out.push((abs, PathBuf::from(n.to_string()).join(&rel)));
            }
        }
    }
    out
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
/// checkout. Home folders over [`HOME_MAX`] in all are left out, the biggest first, and said in
/// `not_carried` (as is everything else not carried).
pub fn detect(transcript: &Path, p: &Places<'_>) -> Result<Found> {
    detect_with(transcript, p, Caps::PACK)
}

/// [`detect`] within `caps`.
pub fn detect_with(transcript: &Path, p: &Places<'_>, caps: Caps) -> Result<Found> {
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
        if in_checkout || sensitive(&folder) || overlaps(&fabs, p.profiles) {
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
        // The cheap checks first (name, first 4 KiB). When what they would carry is over the cap
        // on its own, the folder is left out below whatever it holds (those bytes are its
        // `bytes`, which the cap compares), so its files aren't read through; its secrets are
        // still found. Otherwise what they would carry is read through for credentials.
        let mut items = Vec::new();
        for (rel, m) in files {
            let hrel = folder.join(&rel);
            if env_files.contains_key(&hrel) {
                continue;
            }
            let k = kind(&fabs.join(&rel), &hrel, &m, false);
            items.push((rel, m, k));
        }
        let data: u64 = items
            .iter()
            .filter(|(_, _, k)| *k == Kind::Data)
            .map(|(_, m, _)| m.len())
            .sum();
        let scan = data <= caps.home;
        if scan {
            for (rel, _, k) in items.iter_mut() {
                if *k == Kind::Data && holds_credentials(&fabs.join(&*rel)) {
                    *k = Kind::Private;
                }
            }
        }
        if scan {
            stores_together(&fabs, folder, &mut items);
        }
        for (rel, m, k) in items {
            let hrel = folder.join(&rel);
            // A script it sources (not only `NAME=` lines): the keys it names count.
            let sourced = homes.iter().any(|h| uses.sourced.contains(&h.join(&hrel)));
            if sourced {
                scanned.push(fabs.join(&rel));
            }
            if k == Kind::Private {
                note(shown(&hrel), PRIVATE_LEFT, m.len());
                continue;
            }
            if k == Kind::Secret {
                if m.len() > crate::secrets::FILE_ITEM_MAX {
                    note(
                        shown(&hrel),
                        &format!(
                            "too big for a secret: over the {} KiB a Bitwarden item holds",
                            crate::secrets::FILE_ITEM_MAX >> 10
                        ),
                        m.len(),
                    );
                } else {
                    deps.secret_files.push(hrel);
                }
                continue;
            }
            f.files += 1;
            f.bytes += m.len();
            if !sourced {
                scanned.push(fabs.join(&rel));
            }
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
    let mem = memory_files(p, &mut not_carried);
    let mem = capped(mem, caps.profile, "project memory", &mut not_carried);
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
    for (abs, rel) in capped(rules, caps.profile, "rules", &mut not_carried) {
        entries.push((abs, Path::new("rules").join(&rel)));
        deps.rules.push(rel);
    }

    deps.not_carried = not_carried;
    let mut found = Found { deps, entries };
    // The biggest folders go first until the rest is within the cap.
    while total > caps.home {
        let Some(big) = found.biggest_folder(|f| f.bytes) else {
            break;
        };
        let why = format!("over the {} a move carries of home folders", mib(caps.home));
        total -= found.drop_folder(&big, &why);
    }
    Ok(found)
}

/// Counts what is written to it.
#[derive(Default)]
struct Counter(u64);

impl std::io::Write for Counter {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0 += b.len() as u64;
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// About how big the files `files` are once compressed as a pack compresses them.
pub fn compressed_size<'a>(files: impl IntoIterator<Item = &'a Path>) -> u64 {
    let Ok(mut enc) = zstd::Encoder::new(Counter::default(), super::pack::ZSTD_LEVEL) else {
        return u64::MAX;
    };
    for f in files {
        if let Ok(mut file) = std::fs::File::open(f) {
            let _ = std::io::copy(&mut file, &mut enc);
        }
        // A tar header and padding.
        let _ = std::io::Write::write_all(&mut enc, &[0u8; 512]);
    }
    enc.finish().map_or(u64::MAX, |c| c.0)
}

impl Found {
    /// The carried folder that is biggest by `size`.
    fn biggest_folder(&self, size: impl Fn(&Folder) -> u64) -> Option<PathBuf> {
        self.deps
            .folders
            .iter()
            .max_by_key(|f| size(f))
            .map(|f| f.path.clone())
    }

    /// The files of the carried folder `folder` in the pack (where they are).
    fn folder_files(&self, folder: &Path) -> Vec<&Path> {
        let name = Path::new("home").join(folder);
        self.entries
            .iter()
            .filter(|(_, n)| n.starts_with(&name))
            .map(|(a, _)| a.as_path())
            .collect()
    }

    /// Leave the carried folder `folder`'s files out (its secrets and env files are still
    /// restored, [`Deps::secret_folders`]), saying `why` in `not_carried`; its size before
    /// compression.
    pub fn drop_folder(&mut self, folder: &Path, why: &str) -> u64 {
        let d = &mut self.deps;
        let Some(i) = d.folders.iter().position(|f| f.path == folder) else {
            return 0;
        };
        let f = d.folders.remove(i);
        let name = Path::new("home").join(folder);
        self.entries.retain(|(_, n)| !n.starts_with(&name));
        d.home_files.retain(|h| !h.starts_with(folder));
        // Its secrets and env files still come from Deploy: they cost the pack nothing.
        let restored = d.secret_files.iter().any(|h| h.starts_with(folder))
            || d.env_files.iter().any(|e| e.path.starts_with(folder));
        if restored && !d.secret_folders.iter().any(|f| f == folder) {
            d.secret_folders.push(folder.to_path_buf());
        }
        d.not_carried.push(Skipped {
            path: format!("{}/", shown(folder)),
            bytes: f.bytes,
            why: why.to_owned(),
        });
        f.bytes
    }

    /// Leave out the biggest carried folders (by their compressed size) until they come to at
    /// most `budget` bytes compressed: a pack over the server's limit fails the move. The ones
    /// left out are said in `not_carried`.
    pub fn fit(&mut self, budget: u64) {
        let mut sizes: BTreeMap<PathBuf, u64> = self
            .deps
            .folders
            .iter()
            .map(|f| (f.path.clone(), compressed_size(self.folder_files(&f.path))))
            .collect();
        while sizes.values().sum::<u64>() > budget {
            let Some(big) = self.biggest_folder(|f| sizes.get(&f.path).copied().unwrap_or(0))
            else {
                break;
            };
            let why = format!(
                "it would make the move's pack over its {} limit",
                mib(super::pack::PACK_MAX)
            );
            self.drop_folder(&big, &why);
            sizes.remove(&big);
        }
    }

    /// Leave out the carried folder biggest before compression (the pack came out over its
    /// limit); `false` when none is left.
    pub fn drop_biggest(&mut self) -> bool {
        let why = format!(
            "it would make the move's pack over its {} limit",
            mib(super::pack::PACK_MAX)
        );
        self.drop_biggest_for(&why)
    }

    /// Leave out the carried folder biggest before compression, saying `why`; `false` when
    /// none is left.
    pub fn drop_biggest_for(&mut self, why: &str) -> bool {
        let Some(big) = self.biggest_folder(|f| f.bytes) else {
            return false;
        };
        self.drop_folder(&big, why);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_line_counts_only_with_a_credential_name_and_value() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("app.yml");
        for (body, want) in [
            ("max_tokens: 1024\n", false),
            ("tokenizer: cl100k_base_tokenizer\n", false),
            ("api_token: ghx_placeholder_fake_value\n", true),
            ("api_token: placeholder\n", false),
            ("api_token: ghx0FAKE0VALUE0abcdef\n", true),
            ("storePassword=VALUE-S-FAKE-123456\n", true),
            ("storePassword=${STORE_PASSWORD}\n", false),
            ("db_password: \"\"\n", false),
            ("secret_enabled: true\n", false),
            ("aws_access_key_id = VALUE0FAKE0123456\n", true),
            ("keyboard_layout = us-international-x\n", false),
            ("password: short\n", true),
            ("password: s3cret99\n", true),
            ("storePassword=android1\n", true),
            ("password: ${DB_PASSWORD}\n", false),
            ("password: %(db_password)s\n", false),
            ("password: your_password\n", false),
            ("password: xxxxxx\n", false),
            ("password: 123456\n", true),
            ("pin: 1234\n", true),
            ("api_key: short-key\n", false),
            ("password: $uper$ecret1\n", true),
            (
                "password: $2b$12$abcdefghijklmnopqrstuv0123456789ABCDEFGHIJKLMNOPQRSTU\n",
                true,
            ),
            ("password: example123\n", true),
            ("password: Example#2024\n", true),
            ("password: $DB_PASSWORD\n", false),
            ("password: ${DB_PASSWORD:-dev}\n", true),
            ("password: ${DB_PASSWORD:-hunter2}\n", true),
            ("password: ${DB_PASSWORD:-}\n", false),
            ("password: ${DB_PASSWORD:?set it}\n", false),
            ("password: \"{{ db_password }}\"\n", false),
            ("password: <your password here>\n", false),
            ("password: changeme\n", false),
            ("password: CHANGEME\n", false),
            ("password: xxxx\n", false),
            ("password: ********\n", false),
            ("password: redacted\n", false),
            ("password: null\n", false),
            ("api_token: 123456789012345\n", false),
        ] {
            std::fs::write(&f, body).unwrap();
            assert_eq!(sets_credential(&f), want, "{body}");
        }
        assert_eq!(name_parts("storePassword"), ["store", "password"]);
        assert_eq!(name_parts("API_KEY"), ["api", "key"]);
    }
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
        // Private, but not key material: carried, its mode kept. A key too big for Bitwarden
        // is said, never carried. A private file holding a token is left.
        put(
            &st.join("big-private.db"),
            &[&b"SQLite format 3\0"[..], &[1u8; 4984]].concat(),
            0o600,
        );
        put(&st.join("big.key"), &vec![1u8; 5000], 0o600);
        put(&st.join("settings.yml"), b"plain", 0o600);
        put(
            &st.join("req-cache.json"),
            b"{\"auth\": \"Bearer ghp_x\"}",
            0o600,
        );
        // A script it sources, named like a secret but readable by others: left on the source,
        // and the keys it names still count.
        put(
            &st.join("api-token.sh"),
            b"login() { curl -H \"$D_KEY\" x; }\n",
            0o644,
        );
        put(&st.join("node_modules/x/i.js"), b"x", 0o644);
        put(&st.join("empty.lock"), b"", 0o600);
        // A shared env file with many keys, three of them used.
        put(
            &home.join(".infra.env"),
            b"export A_TOKEN=v1\nexport B_TOKEN=v2\nexport C_KEY=v3\nexport D_KEY=v5\nexport UNUSED=v4\nPATH=/x\n",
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
        put(&mem.join(".env"), b"A=1", 0o644);
        // The session's folder's memory: its different copy goes too, its same one doesn't.
        let sub = top.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let sub_mem = crate::fleet::agent::sync::memory_dir(&cfg, &sub.canonicalize().unwrap());
        put(&sub_mem.join("MEMORY.md"), b"- other note", 0o644);
        put(&sub_mem.join("same.md"), b"same", 0o644);
        put(&mem.join("same.md"), b"same", 0o644);
        // Another profile, not named `.claude*`, and an editor's config.
        let alt = home.join(".config/claude-alt");
        put(&alt.join("settings.json"), b"{}", 0o644);
        put(&home.join(".config/nvim/init.lua"), b"x", 0o644);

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
                json!({"command": "cd ~/.app-state && source api-token.sh && python3 tools/sync.py && echo $A_TOKEN"}),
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
            row(
                &top,
                "Bash",
                json!({"command": "cat ~/.config/claude-alt/settings.json ~/.config/nvim/init.lua"}),
            ),
        ];
        std::fs::write(&t, lines.join("\n")).unwrap();
        let found = detect(
            &t,
            &Places {
                home: &home,
                top: &top,
                cwd: &sub,
                cfg: &cfg,
                profiles: &[cfg.clone(), alt.clone()],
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
                PathBuf::from(".app-state/big-private.db"),
                PathBuf::from(".app-state/empty.lock"),
                PathBuf::from(".app-state/results/r1.json"),
                PathBuf::from(".app-state/settings.yml"),
                PathBuf::from(".app-state/tools/sync.py"),
            ]
        );
        assert_eq!(d.secret_files, [PathBuf::from(".app-state/signing")]);
        assert!(d
            .not_carried
            .iter()
            .any(|s| s.path == "~/.app-state/api-token.sh" && s.why == PRIVATE_LEFT));
        let big = d
            .not_carried
            .iter()
            .find(|s| s.path.contains("big.key"))
            .unwrap();
        assert_eq!(big.bytes, 5000);
        assert!(
            d.not_carried
                .iter()
                .any(|s| s.path == "~/.app-state/req-cache.json" && s.why == PRIVATE_LEFT),
            "{:?}",
            d.not_carried
        );
        assert!(big.why.starts_with("too big for a secret"), "{}", big.why);
        assert!(
            d.not_carried
                .iter()
                .any(|s| s.path == "project memory's .env"),
            "{:?}",
            d.not_carried
        );
        assert!(!d
            .not_carried
            .iter()
            .any(|s| s.path.contains("claude-alt") || s.path.contains("nvim")));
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
                keys: vec![
                    "A_TOKEN".into(),
                    "B_TOKEN".into(),
                    "C_KEY".into(),
                    "D_KEY".into()
                ],
            }]
        );
        assert_eq!(d.tools, [PathBuf::from("build/install/app/bin/app")]);
        assert_eq!(d.toolchains, ["JDK", "python3", "rsync"]);
        assert_eq!(
            d.memory,
            [
                PathBuf::from("0/MEMORY.md"),
                PathBuf::from("0/same.md"),
                PathBuf::from("1/MEMORY.md"),
            ]
        );
        assert_eq!(d.rules, [PathBuf::from("paths.md")]);
        // Nothing secret is packed.
        let names: Vec<String> = found
            .entries
            .iter()
            .map(|(_, n)| n.to_string_lossy().into_owned())
            .collect();
        assert!(names.contains(&"home/.app-state/tools/sync.py".to_owned()));
        assert!(names.contains(&"memory/1/MEMORY.md".to_owned()));
        assert!(names.contains(&"rules/paths.md".to_owned()));
        assert!(!names.iter().any(|n| n.contains("signing")
            || n.contains("infra")
            || n.contains("big.key")
            || n.contains("req-cache")
            || n.contains(".env")
            || n.contains("claude-alt")
            || n.contains("nvim")
            || n.contains("node_modules")));
        assert!(d.needs_secrets());
        assert_eq!(
            d.summary().unwrap(),
            "carrying ~/.app-state/ (0.0 MiB), project memory, rules, 5 secrets from Deploy"
        );
    }

    #[test]
    fn what_a_file_in_a_carried_folder_is() {
        let tmp = tempfile::tempdir().unwrap();
        let k = |rel: &str, body: &[u8], mode: u32| {
            let abs = tmp.path().join(rel);
            put(&abs, body, mode);
            let m = std::fs::metadata(&abs).unwrap();
            kind(&abs, Path::new(rel), &m, true)
        };
        const OPENSSH: &[u8] = b"-----BEGIN OPENSSH PRIVATE KEY-----\nb3Blbn\n";
        // Private and holding key material, or named like a key and looking like one: secrets.
        for body in [
            OPENSSH,
            b"# created\nAGE-SECRET-KEY-1QQQ\n",
            b"PuTTY-User-Key-File-3: ssh-ed25519\n",
            b"{\"private_key\": \"x\"}",
            b"{\"refresh_token\": \"x\"}",
            b"{\"access_token\": \"x\"}",
        ] {
            assert_eq!(k("a/config.yml", body, 0o600), Kind::Secret);
        }
        let token = b"FAKEKEYFAKEKEYFAKEKEYFAKEKEY0000";
        for name in [
            "a/x.key",
            "a/deploy_key",
            "a/deploy-key",
            "a/api_key",
            "a/apikey",
            "a/x.pem",
            "a/id_deploy",
            "a/api-token",
            "a/client_secret.txt",
            "a/credentials",
            "a/password.txt",
            "a/signing",
        ] {
            assert_eq!(k(name, token, 0o600), Kind::Secret, "{name}");
        }
        assert_eq!(k("a/signing", &[7u8; 64], 0o600), Kind::Secret, "raw bytes");
        // Named like a key without looking like one: left, never required.
        assert_eq!(
            k("a/token-notes.md", b"how the token is made", 0o600),
            Kind::Private
        );
        assert_eq!(
            k("a/api-token.txt", b"token: see the wiki page", 0o600),
            Kind::Private
        );
        // Not key names: `hotkeys.json` and the like are data when shared, but a private one
        // that is one bare token (or a few bytes that are not text) is left whatever its name.
        for name in [
            "a/hotkeys.json",
            "a/keyboard.json",
            "a/monkey.png",
            "a/author.txt",
        ] {
            assert_eq!(k(name, token, 0o644), Kind::Data, "{name}");
            assert_eq!(k(name, token, 0o600), Kind::Private, "{name}");
            assert_eq!(k(name, b"{\"a\": 1}", 0o600), Kind::Data, "{name}");
        }
        assert_eq!(k("a/blob", &[7u8; 64], 0o600), Kind::Private, "raw bytes");
        // A private image, database or database log is not a raw key.
        assert_eq!(
            k("a/x.db-wal", b"\x37\x7f\x06\x82\0\0\x01", 0o600),
            Kind::Data
        );
        assert_eq!(
            k("a/p.png", b"\x89PNG\r\n\x1a\n\0\0\x01", 0o600),
            Kind::Data
        );
        // New key-like words: kept back whatever they hold.
        for name in [
            "a/auth.json",
            "a/creds.json",
            "a/oauth-state.json",
            "a/session.json",
            "a/cookies.txt",
            "a/jwt",
            "a/pass.txt",
            "a/pwd",
        ] {
            assert_eq!(
                k(name, b"{\"user\": \"me\", \"pass\": \"hunter2\"}", 0o600),
                Kind::Private,
                "{name}"
            );
        }
        // Readable by others and named like a key or holding one: left, never packed, never
        // required.
        assert_eq!(k("a/deploy_key", OPENSSH, 0o644), Kind::Private);
        assert_eq!(k("a/notes.txt", OPENSSH, 0o640), Kind::Private);
        assert_eq!(k("a/api-token", token, 0o644), Kind::Private);
        assert_eq!(k("a/readme.md", b"hello", 0o644), Kind::Data);
        // Private data: carried, still private, unless it holds a credential.
        assert_eq!(
            k("a/state.bin", b"SQLite format 3\0rest", 0o600),
            Kind::Data
        );
        for name in [
            "a/cache.db",
            "a/x.sqlite",
            "a/run.log",
            "a/r.jsonl",
            "a/r.ndjson",
            "a/t.csv",
            "a/t.parquet",
        ] {
            assert_eq!(k(name, b"x", 0o600), Kind::Data, "{name}");
        }
        let mut big = vec![b'x'; 2 << 20];
        assert_eq!(k("a/big.yml", &big, 0o600), Kind::Data);
        // A credential deep in a big log (past the first read) is found.
        let at = (1 << 20) - 3;
        big[at..at + 12].copy_from_slice(b"Bearer ghp_x");
        assert_eq!(k("a/big.log", &big, 0o600), Kind::Private);
        assert_eq!(
            k("a/run.log", b"GET / Authorization: Bearer ghp_abc\n", 0o600),
            Kind::Private
        );
        assert_eq!(k("a/empty.lock", b"", 0o600), Kind::Data);
        // Any other private file goes: a mode says nothing of what a file holds.
        for name in ["a/config.yml", "a/config.json", "a/default.toml"] {
            assert_eq!(k(name, b"plain", 0o600), Kind::Data, "{name}");
        }
        // An app's state: a ledger, a cached page, a script that reads a password from the
        // environment. All private, all carried.
        assert_eq!(
            k(
                "a/ledger/2026-11.json",
                b"{\"entries\": [{\"id\": 1, \"amount\": 12.5}]}",
                0o600
            ),
            Kind::Data
        );
        assert_eq!(
            k(
                "a/cache/pages/abc123.json",
                b"{\"url\": \"https://example.com/\", \"html\": \"<html><body>hi</body></html>\"}",
                0o600
            ),
            Kind::Data
        );
        assert_eq!(
            k(
                "a/bin/sync.sh",
                b"#!/bin/sh\nset -eu\ncurl -u \"user:$APP_PASSWORD\" https://example.com/sync\n",
                0o600
            ),
            Kind::Data
        );
        // A private key in a private file is still a secret; a token in a private one is left.
        assert_eq!(k("a/ledger/x.json", OPENSSH, 0o600), Kind::Secret);
        assert_eq!(
            k("a/cache/req.json", b"{\"h\": \"Bearer ghp_abc\"}", 0o600),
            Kind::Private
        );
        let fake = "FAKEFAKEFAKEFAKEFAKEFAKE";
        for body in [
            format!("x = \"xoxb-{fake}\""),
            format!("x = \"xoxp-{fake}\""),
            format!("x = \"xoxa-{fake}\""),
            format!("x = \"xapp-{fake}\""),
            format!("x = \"sk-{fake}\""),
            format!("x = \"sk_live_{fake}\""),
            format!("x = \"github_pat_{fake}\""),
            format!("x = \"glpat-{fake}\""),
            // Any PEM block, past the first 4 KiB looked at for key material.
            format!("{}\n-----BEGIN CERTIFICATE-----\nMIIB\n", "x".repeat(5000)),
            format!("x = eyJ{fake}.{fake}.{fake}"),
            format!("x = gho_{fake}"),
            format!("x = ghu_{fake}"),
            format!("x = ghs_{fake}"),
            format!("x = ghr_{fake}"),
            format!("x = ya29.{fake}"),
            format!("x = AIza{fake}{fake}"),
            format!("x = npm_{fake}{fake}"),
            format!("x = hf_{fake}{fake}"),
            "x = ASIAFAKEFAKEFAKEFAKE".to_owned(),
            format!("x = \"xoxe-{fake}\""),
            // A JWT's usual header, cut short.
            "x = eyJhbGci".to_owned(),
            "x = eyJ0eXAi".to_owned(),
        ] {
            assert_eq!(
                k("a/state.json", body.as_bytes(), 0o600),
                Kind::Private,
                "{body}"
            );
            // Readable by others too.
            assert_eq!(
                k("a/shared.json", body.as_bytes(), 0o644),
                Kind::Private,
                "{body}"
            );
        }
        // JSON keys that name a credential, past the first 4 KiB.
        for key in [
            "access_token",
            "refresh_token",
            "client_secret",
            "id_token",
            "password",
            "api_key",
            "apiKey",
            "accessToken",
            "refreshToken",
            "clientSecret",
            "idToken",
        ] {
            let body = format!("{{\"pad\": \"{}\", \"{key}\": \"x\"}}", "x".repeat(5000));
            assert_eq!(
                k("a/state.json", body.as_bytes(), 0o600),
                Kind::Private,
                "{key}"
            );
            assert_eq!(
                k("a/state.json", body.as_bytes(), 0o644),
                Kind::Private,
                "{key}"
            );
        }
        // Words that only look like a marker's start are data.
        assert_eq!(
            k(
                "a/state.json",
                b"{\"disk-usage\": 3, \"task-list-for-the-week-ahead\": [], \"eyJ\": 1, \
                  \"shelf_of_books_on_the_wall_by_the_door\": 2, \"region\": \"EURASIA\"}",
                0o600
            ),
            Kind::Data
        );
        // A file that can't be read all through is never carried unchecked.
        let unreadable = tmp.path().join("a/locked.json");
        put(&unreadable, b"{}", 0o000);
        if std::fs::File::open(&unreadable).is_err() {
            let m = std::fs::metadata(&unreadable).unwrap();
            assert_eq!(
                kind(&unreadable, Path::new("a/locked.json"), &m, true),
                Kind::Private
            );
        }
        // Sensitive: a secret whatever its mode.
        assert_eq!(k("a/.env", b"A=1", 0o644), Kind::Secret);
        assert_eq!(k("a/id_rsa", b"x", 0o644), Kind::Secret);
    }

    #[test]
    fn a_store_goes_whole_or_stays_whole() {
        let tmp = tempfile::tempdir().unwrap();
        let fabs = tmp.path().join(".app");
        let files: &[(&str, &[u8])] = &[
            // A database with its write-ahead log and shared memory: data, all three.
            ("data.db", b"SQLite format 3\0rows"),
            ("data.db-wal", b"\x37\x7f\x06\x82\0\0\x01\x02"),
            ("data.db-shm", &[3u8; 64]),
            // A database named like a key: left, and its journal with it.
            ("tokens.db", b"SQLite format 3\0rows"),
            ("tokens.db-journal", &[9u8; 64]),
            // A database carried alone, but its log holds a token: both left.
            ("cache.db", b"SQLite format 3\0rows"),
            ("cache.db-wal", b"\x37\x7f\x06\x83 Bearer ghp_x"),
            // A LevelDB folder: data, all of it.
            ("ldb/CURRENT", b"MANIFEST-000001\n"),
            ("ldb/MANIFEST-000001", &[5u8; 64]),
            ("ldb/000003.log", &[6u8; 64]),
            ("ldb/LOCK", b""),
            // One holding a token somewhere: left, all of it.
            ("ldb2/CURRENT", b"MANIFEST-000002\n"),
            ("ldb2/MANIFEST-000002", &[5u8; 64]),
            ("ldb2/000005.ldb", b"\x01\x02 \"refreshToken\" \x03"),
            ("ldb2/LOCK", b""),
            // Bytes in no store: left, as before.
            ("blob", &[7u8; 64]),
        ];
        let mut items = Vec::new();
        for (rel, body) in files {
            let abs = fabs.join(rel);
            put(&abs, body, 0o600);
            let m = std::fs::metadata(&abs).unwrap();
            let hrel = Path::new(".app").join(rel);
            let k = kind(&abs, &hrel, &m, true);
            items.push((PathBuf::from(rel), m, k));
        }
        stores_together(&fabs, Path::new(".app"), &mut items);
        let got: BTreeMap<String, Kind> = items
            .into_iter()
            .map(|(rel, _, k)| (rel.display().to_string(), k))
            .collect();
        for (rel, want) in [
            ("data.db", Kind::Data),
            ("data.db-wal", Kind::Data),
            ("data.db-shm", Kind::Data),
            ("tokens.db", Kind::Private),
            ("tokens.db-journal", Kind::Private),
            ("cache.db", Kind::Private),
            ("cache.db-wal", Kind::Private),
            ("ldb/CURRENT", Kind::Data),
            ("ldb/MANIFEST-000001", Kind::Data),
            ("ldb/000003.log", Kind::Data),
            ("ldb/LOCK", Kind::Data),
            ("ldb2/CURRENT", Kind::Private),
            ("ldb2/MANIFEST-000002", Kind::Private),
            ("ldb2/000005.ldb", Kind::Private),
            ("ldb2/LOCK", Kind::Private),
            ("blob", Kind::Private),
        ] {
            assert_eq!(got[rel], want, "{rel}");
        }
    }

    #[test]
    fn credential_tools_folders_are_never_carried() {
        for never in [
            ".config/sops/age/keys.txt",
            ".config/age/keys.txt",
            ".sops/x",
            ".config/glab-cli/config.yml",
            ".config/doctl/config.yaml",
            ".railway/config.json",
            ".config/railway/config.json",
            ".wrangler/config/default.toml",
            ".config/.wrangler/config/default.toml",
            ".fly/config.yml",
            ".netlify/config.json",
            ".config/netlify/config.json",
            ".config/heroku/config.json",
            ".heroku/x",
            ".config/stripe/config.toml",
            ".kaggle/kaggle.json",
            ".config/kaggle/kaggle.json",
            ".config/turborepo/config.json",
        ] {
            assert_eq!(folder_of(Path::new(never)), Err(None), "{never}");
        }
    }

    #[test]
    fn a_folder_over_the_cap_only_by_what_stays_behind_is_still_scanned() {
        // Over the cap counting a big key file that stays behind, but what would be carried fits:
        // the folder is carried, so its files are read through and a credential stays behind.
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let top = home.join("app");
        std::fs::create_dir_all(&top).unwrap();
        put(&home.join(".big/dump.key"), &[1u8; 6 << 10], 0o600);
        put(&home.join(".big/filler"), &[b'a'; 5 << 10], 0o644);
        let mut settings = vec![b' '; 5000];
        settings.extend_from_slice(b"{\"note\":\"eyJhbGciOiJIUzI1NiJ9.e30.x\"}");
        put(&home.join(".big/settings.json"), &settings, 0o600);
        let t = tmp.path().join("t.jsonl");
        std::fs::write(
            &t,
            row(&top, "Bash", json!({"command": "cat ~/.big/filler"})),
        )
        .unwrap();
        let found = detect_with(
            &t,
            &Places {
                home: &home,
                top: &top,
                cwd: &top,
                cfg: &home.join(".claude"),
                profiles: &[],
            },
            Caps {
                home: 12 << 10,
                profile: PROFILE_MAX,
            },
        )
        .unwrap();
        assert!(found
            .deps
            .folders
            .iter()
            .any(|f| f.path == Path::new(".big")));
        assert!(found
            .deps
            .home_files
            .iter()
            .any(|h| h == Path::new(".big/filler")));
        assert!(!found
            .deps
            .home_files
            .iter()
            .any(|h| h == Path::new(".big/settings.json")));
        assert!(!found
            .entries
            .iter()
            .any(|(_, n)| n.ends_with("settings.json")));
    }

    #[test]
    fn folders_over_the_caps_are_left_out_and_said() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let top = home.join("app");
        std::fs::create_dir_all(&top).unwrap();
        std::fs::create_dir_all(home.join(".big")).unwrap();
        let f = std::fs::File::create(home.join(".big/blob")).unwrap();
        f.set_len(HOME_MAX + 1).unwrap();
        // A key in the folder over the cap: still found (it comes from Deploy), though the
        // folder's files aren't read through.
        put(
            &home.join(".big/id_ed25519"),
            b"-----BEGIN OPENSSH PRIVATE KEY-----\nFAKE\n-----END OPENSSH PRIVATE KEY-----\n",
            0o600,
        );
        // Bytes that don't compress, and a small folder.
        let mut x: u32 = 1;
        let noise: Vec<u8> = (0..256 << 10)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 24) as u8
            })
            .collect();
        put(&home.join(".noisy/data.bin"), &noise, 0o644);
        put(
            &home.join(".noisy/api.key"),
            b"FAKEKEYFAKEKEYFAKEKEYFAKEKEY0000",
            0o600,
        );
        put(&home.join(".small/a.txt"), b"small", 0o644);
        let t = tmp.path().join("t.jsonl");
        std::fs::write(
            &t,
            row(
                &top,
                "Bash",
                json!({"command": "cat ~/.big/blob ~/.noisy/data.bin ~/.small/a.txt"}),
            ),
        )
        .unwrap();
        let mut found = detect(
            &t,
            &Places {
                home: &home,
                top: &top,
                cwd: &top,
                cfg: &home.join(".claude"),
                profiles: &[],
            },
        )
        .unwrap();
        let folders =
            |f: &Found| -> Vec<PathBuf> { f.deps.folders.iter().map(|f| f.path.clone()).collect() };
        assert_eq!(
            folders(&found),
            [PathBuf::from(".noisy"), PathBuf::from(".small")]
        );
        let big = found
            .deps
            .not_carried
            .iter()
            .find(|s| s.path == "~/.big/")
            .unwrap();
        assert!(big.why.contains("over the 1024.0 MiB"), "{}", big.why);
        assert!(found
            .deps
            .secret_files
            .iter()
            .any(|h| h == Path::new(".big/id_ed25519")));
        assert!(!found
            .entries
            .iter()
            .any(|(_, n)| n.starts_with("home/.big")));
        // Compressed, the noisy folder is over what is left of the pack: it goes, the small
        // one stays.
        found.fit(64 << 10);
        assert_eq!(folders(&found), [PathBuf::from(".small")]);
        assert!(found
            .deps
            .not_carried
            .iter()
            .any(|s| s.path == "~/.noisy/" && s.why.contains("pack over its")));
        assert!(!found
            .entries
            .iter()
            .any(|(_, n)| n.starts_with("home/.noisy")));
        assert!(found.drop_biggest());
        assert!(!found.drop_biggest());
    }
}
