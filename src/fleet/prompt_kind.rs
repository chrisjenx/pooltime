//! Which kind of call a permission prompt asks about, to be counted (issue 575, step 1). Nothing is
//! offered or answered by it.
//!
//! What is counted outlives the prompt, so it holds no value and nothing free: the tool, the bare words
//! and the names of the options, with [`VALUE`] for everything else. What can't be told from a value
//! counts as one. Of a call that is no kind ([`Kind::why`]) only words that stand in this file are kept,
//! so a command that is read wrong still can't leak.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::prompt;
use super::proto::{PermissionPrompt, PromptGap};

/// Stands for all that isn't kept.
pub const VALUE: &str = "[value]";
/// Stands for a program that isn't kept.
pub const PROGRAM: &str = "[program]";
/// Stands for a tool with an odd name.
const TOOL: &str = "[tool]";
/// The most words kept of a call.
const MAX_WORDS: usize = 12;
/// The most bytes of one of them, and of a tool's name.
const MAX_WORD: usize = 48;
const MAX_TOOL: usize = 128;
/// The most bare words after a program that starts tasks by name ([`RUNNERS`]). Of any other the second
/// is as likely a value.
const MAX_BARE: usize = 4;
/// The most lines of a command that can be a kind.
const MAX_LINES: usize = 20;

/// Why a call is no kind, whatever the owner answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    // Not one plain command.
    SeveralCommands,
    Pipe,
    Redirect,
    Heredoc,
    ShellExpansion,
    Assignment,
    ManyLines,
    /// A quote that doesn't end, or no command at all.
    Unreadable,
    // Not whole, or easily misread.
    NotWhole,
    EasilyOverlooked,
    NotAscii,
    /// An option's value or an argument that isn't one plain word.
    ValueNotPlain,
    // What it does.
    Deletes,
    Sends,
    Secrets,
    OutsideWorktree,
    NoSandbox,
    Settings,
    Privileged,
    Installs,
    Cloud,
    /// It has one of [`NEVER`].
    NeverWord,
    RunsWhatItIsHanded,
    LoadsCodeOrSettings,
    // Which tool.
    McpTool,
    WebTool,
    OtherTool,
    /// One that a newer pooltime knows.
    #[serde(other)]
    Unknown,
}

impl Why {
    /// In the owner's words.
    pub fn says(self) -> &'static str {
        match self {
            Why::SeveralCommands => "more than one command",
            Why::Pipe => "a pipe",
            Why::Redirect => "reads or writes a file with < or >",
            Why::Heredoc => "a heredoc",
            Why::ShellExpansion => "the shell fills something in ($ or `)",
            Why::Assignment => "sets a variable in front",
            Why::ManyLines => "over 20 lines",
            Why::Unreadable => "can't be read as a command",
            Why::NotWhole => "not all of it can be shown",
            Why::EasilyOverlooked => "something in it is easily overlooked",
            Why::NotAscii => "a character outside ASCII",
            Why::ValueNotPlain => "a value that isn't one plain word",
            Why::Deletes => "it deletes",
            Why::Sends => "it sends or fetches",
            Why::Secrets => "secrets",
            Why::OutsideWorktree => "outside the worktree",
            Why::NoSandbox => "asks to run without the sandbox",
            Why::Settings => "settings, .git or CI files",
            Why::Privileged => "sudo or permissions",
            Why::Installs => "it installs",
            Why::Cloud => "a cloud tool",
            Why::NeverWord => "a word that is never allowed (deploy, release, clean, …)",
            Why::RunsWhatItIsHanded => "runs what it is handed",
            Why::LoadsCodeOrSettings => "an option that loads code or settings",
            Why::McpTool => "an MCP tool",
            Why::WebTool => "a web tool",
            Why::OtherTool => "a tool that is no command and no file tool",
            Why::Unknown => "a reason this pooltime doesn't know",
        }
    }
}

/// What is counted of a call.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Kind {
    pub tool: String,
    /// Of one shell command its program, bare words and option names, in order. Of several
    /// ([`Kind::several`]) the known programs they start, each once. Of any other tool nothing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<String>,
    /// Why it is no kind; empty when it could be one.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub why: BTreeSet<Why>,
}

impl Kind {
    /// Whether [`Kind::words`] are those of several commands.
    pub fn several(&self) -> bool {
        self.why.contains(&Why::SeveralCommands) || self.why.contains(&Why::Pipe)
    }

    /// Whether it has the form that [`of`] gives it: what comes from elsewhere is not kept unless.
    pub fn well_formed(&self) -> bool {
        let word = |w: &String| {
            let name = w.strip_suffix(VALUE).unwrap_or(w);
            let char = |c: char| c.is_ascii_alphabetic() || " _-.:/=[".contains(c);
            let char = |c: char| char(c) && !w.starts_with('/');
            w == PROGRAM
                || known_program(w)
                || (w.len() <= MAX_WORD + VALUE.len() + 1 && name.chars().all(char))
        };
        (self.tool == TOOL || tool_name(&self.tool))
            && self.words.len() <= MAX_WORDS
            && self.words.iter().all(word)
    }
}

/// Their arguments are never bare words.
const NO_WORDS: &[&str] = &[
    "[",
    "ack",
    "ag",
    "awk",
    "cat",
    "cd",
    "cp",
    "cut",
    "date",
    "defaults",
    "diff",
    "du",
    "echo",
    "egrep",
    "eslint",
    "export",
    "fd",
    "fgrep",
    "file",
    "find",
    "grep",
    "head",
    "jest",
    "jq",
    "kill",
    "killall",
    "launchctl",
    "less",
    "ln",
    "ls",
    "lsof",
    "man",
    "mkdir",
    "more",
    "mv",
    "mysql",
    "open",
    "openssl",
    "pkill",
    "printf",
    "ps",
    "psql",
    "pwd",
    "pytest",
    "redis-cli",
    "rg",
    "say",
    "sed",
    "set",
    "sleep",
    "sort",
    "sqlite3",
    "stat",
    "tail",
    "tee",
    "test",
    "touch",
    "tr",
    "tree",
    "true",
    "uniq",
    "vitest",
    "wc",
    "which",
    "zgrep",
];
/// They start tasks by name, which may have a `:` in it.
const RUNNERS: &[&str] = &[
    "bun",
    "gradle",
    "./gradlew",
    "just",
    "make",
    "npm",
    "pnpm",
    "task",
    "yarn",
];
/// Others that are named in what is kept of several commands.
const TOOLS: &[&str] = &[
    "adb",
    "cargo",
    "claude",
    "git",
    "go",
    "mvn",
    "pooltime",
    "rustc",
    "rustfmt",
    "swift",
    "tsc",
    "xcodebuild",
    "xcrun",
    "case",
    "for",
    "if",
    "until",
    "while",
];
const DELETES: &[&str] = &["dd", "rm", "rmdir", "shred", "truncate", "unlink"];
const SENDS: &[&str] = &[
    "curl", "ftp", "gh", "glab", "mail", "nc", "rsync", "scp", "sendmail", "sftp", "ssh", "telnet",
    "wget",
];
const SECRETS: &[&str] = &[
    "bw",
    "gpg",
    "op",
    "pass",
    "printenv",
    "security",
    "ssh-add",
    "ssh-keygen",
];
const PRIVILEGED: &[&str] = &["chgrp", "chmod", "chown", "doas", "su", "sudo"];
const INSTALLERS: &[&str] = &[
    "apk", "apt", "apt-get", "brew", "dnf", "gem", "pacman", "pip", "pip3", "pipx", "yum",
];
/// They install with one of [`INSTALLS`].
const PACKAGES: &[&str] = &[
    "bun", "bundle", "cargo", "composer", "go", "npm", "pnpm", "poetry", "uv", "yarn",
];
const INSTALLS: &[&str] = &[
    "add", "ci", "get", "i", "install", "sync", "update", "upgrade",
];
const CLOUD: &[&str] = &[
    "aws",
    "az",
    "doctl",
    "firebase",
    "fly",
    "flyctl",
    "gcloud",
    "helm",
    "heroku",
    "kubectl",
    "netlify",
    "pulumi",
    "supabase",
    "terraform",
    "tofu",
    "vercel",
    "wrangler",
];
const HANDED: &[&str] = &[
    ".",
    "bash",
    "bunx",
    "command",
    "dash",
    "deno",
    "docker",
    "env",
    "eval",
    "exec",
    "fish",
    "ksh",
    "kubectl",
    "nice",
    "node",
    "nohup",
    "npx",
    "osascript",
    "parallel",
    "perl",
    "php",
    "podman",
    "python",
    "python3",
    "ruby",
    "sh",
    "source",
    "time",
    "timeout",
    "uvx",
    "watch",
    "xargs",
    "zsh",
];
/// Commands of a program that make it one of [`HANDED`].
const HANDS: &[(&str, &str)] = &[
    ("go", "run"),
    ("npm", "exec"),
    ("pnpm", "dlx"),
    ("pnpm", "exec"),
    ("uv", "run"),
    ("yarn", "dlx"),
    ("yarn", "exec"),
];
const LOADS: &[&str] = &[
    "--command",
    "--config",
    "--eval",
    "--exec",
    "--init-script",
    "--plugin",
    "--require",
];
/// No kind has one of these, wherever it stands.
pub const NEVER: &[&str] = &[
    "clean", "deploy", "force", "login", "prod", "prune", "publish", "push", "release", "reset",
    "upload",
];
const GIT: &[&str] = &[
    "add",
    "blame",
    "branch",
    "checkout",
    "cherry-pick",
    "commit",
    "config",
    "diff",
    "fetch",
    "grep",
    "log",
    "ls-files",
    "merge",
    "merge-base",
    "pull",
    "push",
    "rebase",
    "remote",
    "reset",
    "restore",
    "rev-parse",
    "revert",
    "rm",
    "show",
    "stash",
    "status",
    "switch",
    "tag",
    "worktree",
];
/// Commands of other programs that say what a call which is no kind was for.
const COMMANDS: &[&str] = &[
    "api", "build", "check", "clippy", "comment", "create", "edit", "exec", "fmt", "issue", "list",
    "pr", "run", "start", "test", "view", "workflow",
];
const SECRET_FILES: &[&str] = &[
    ".aws",
    ".gnupg",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".ssh",
    "credentials",
    "id_ed25519",
    "id_rsa",
    "secrets",
];
const SETTINGS_FILES: &[&str] = &[
    ".circleci",
    ".claude",
    ".claude.json",
    ".git",
    ".gitattributes",
    ".github",
    ".gitlab-ci.yml",
    ".gitmodules",
    ".mcp.json",
    "agents.md",
    "claude.md",
    "jenkinsfile",
];

/// What is counted of the call that a hook's input `hook` asks about, which a view is shown as
/// `shown`. `root`: the top of the worktree it is made in.
pub fn of(hook: &Value, shown: &PermissionPrompt, root: &Path) -> Option<Kind> {
    let (tool, input) = prompt::call(hook)?;
    let text = |k: &str| input.get(k).and_then(Value::as_str);
    let cwd = hook.get("cwd").and_then(Value::as_str);
    let at = &At {
        root,
        cwd: Path::new(cwd.unwrap_or_default()),
    };
    let mut kind = Kind {
        tool: if tool_name(tool) { tool } else { TOOL }.to_owned(),
        ..Kind::default()
    };
    match shown.gap {
        None => {}
        Some(PromptGap::Hidden) => add(&mut kind, Why::Secrets),
        Some(_) => add(&mut kind, Why::NotWhole),
    }
    if !shown.hints.is_empty() {
        add(&mut kind, Why::EasilyOverlooked);
    }
    match tool {
        "Bash" => {
            let off = input.get("dangerouslyDisableSandbox");
            if off.is_some_and(|v| v != &Value::Bool(false) && !v.is_null()) {
                add(&mut kind, Why::NoSandbox);
            }
            command(&mut kind, text("command").unwrap_or_default(), at);
        }
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "Read" | "Grep" | "Glob" => {
            let path = ["file_path", "notebook_path", "path"]
                .iter()
                .find_map(|k| text(k));
            match path {
                Some(p) => {
                    if !p.is_ascii() {
                        add(&mut kind, Why::NotAscii);
                    }
                    kind.why.extend(place(p, at));
                }
                // These look in the folder they are in.
                None if ["Grep", "Glob"].contains(&tool) => {}
                None => add(&mut kind, Why::Unreadable),
            }
        }
        "WebFetch" | "WebSearch" => add(&mut kind, Why::WebTool),
        t if t.starts_with("mcp__") => add(&mut kind, Why::McpTool),
        _ => add(&mut kind, Why::OtherTool),
    }
    Some(kind)
}

fn add(kind: &mut Kind, why: Why) {
    kind.why.insert(why);
}

fn tool_name(t: &str) -> bool {
    let char = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    !t.is_empty() && t.len() <= MAX_TOOL && t.chars().all(char)
}

/// A shell's word, as the program gets it.
#[derive(Debug, Default)]
struct Word {
    text: String,
    /// Some of it was quoted or escaped: it isn't bare.
    quoted: bool,
}

/// What `command` starts, each with its words, and what makes it more than one plain command.
fn parts(command: &str) -> (Vec<Vec<Word>>, BTreeSet<Why>) {
    let mut why = BTreeSet::new();
    let mut all: Vec<Vec<Word>> = vec![Vec::new()];
    let mut word: Option<Word> = None;
    let mut chars = command.trim().chars().peekable();
    // What ends the quote we are in.
    let mut quote: Option<char> = None;
    fn end(all: &mut [Vec<Word>], word: &mut Option<Word>) {
        if let (Some(w), Some(last)) = (word.take(), all.last_mut()) {
            last.push(w);
        }
    }
    while let Some(c) = chars.next() {
        if quote != Some('\'') && (c == '`' || c == '$') {
            why.insert(Why::ShellExpansion);
        }
        if let Some(q) = quote {
            let w = word.get_or_insert_with(Word::default);
            match c {
                c if c == q => quote = None,
                '\\' if q == '"' => w.text.extend(chars.next()),
                c => w.text.push(c),
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                word.get_or_insert_with(Word::default).quoted = true;
            }
            '\\' => match chars.next() {
                Some('\n') => {}
                next => {
                    let w = word.get_or_insert_with(Word::default);
                    w.quoted = true;
                    w.text.extend(next);
                }
            },
            '#' if word.is_none() => {
                while chars.peek().is_some_and(|c| *c != '\n') {
                    chars.next();
                }
            }
            '<' | '>' => {
                // The number of what goes there is no word.
                word = word.filter(|w| !w.text.chars().all(|c| c.is_ascii_digit()));
                end(&mut all, &mut word);
                if c == '<' && chars.peek() == Some(&'<') {
                    // What follows may be no command.
                    why.insert(Why::Heredoc);
                    break;
                }
                why.insert(Why::Redirect);
                while chars.next_if(|c| "<>&|".contains(*c)).is_some() {}
            }
            ';' | '\n' | '&' | '|' | '(' | ')' => {
                end(&mut all, &mut word);
                let pipe = c == '|' && chars.peek() != Some(&'|');
                if pipe {
                    why.insert(Why::Pipe);
                } else if c != '\n' {
                    why.insert(Why::SeveralCommands);
                }
                chars
                    .next_if(|n| (c == '|' && (*n == '|' || *n == '&')) || (c == '&' && *n == '&'));
                all.push(Vec::new());
            }
            c if c.is_whitespace() => end(&mut all, &mut word),
            c => word.get_or_insert_with(Word::default).text.push(c),
        }
    }
    if quote.is_some() {
        why.insert(Why::Unreadable);
    }
    end(&mut all, &mut word);
    all.retain(|p| !p.is_empty());
    match all.len() {
        0 => drop(why.insert(Why::Unreadable)),
        1 => {}
        _ if why.contains(&Why::Pipe) => {}
        _ => drop(why.insert(Why::SeveralCommands)),
    }
    (all, why)
}

fn command(kind: &mut Kind, command: &str, at: &At) {
    if !command.is_ascii() {
        add(kind, Why::NotAscii);
    }
    if command.trim().lines().count() > MAX_LINES {
        add(kind, Why::ManyLines);
    }
    if !prompt::deletes(command).is_empty() {
        add(kind, Why::Deletes);
    }
    let (all, why) = parts(command);
    kind.why.extend(why);
    let mut calls = Vec::new();
    for part in &all {
        let mut words = part.as_slice();
        while let [first, rest @ ..] = words {
            let sets = assigns(&first.text);
            let inner = ["do", "then", "else", "elif", "!", "{"].contains(&first.text.as_str());
            if sets {
                kind.why.insert(Why::Assignment);
            } else if !inner {
                break;
            }
            words = rest;
        }
        if words
            .first()
            .is_some_and(|w| !["done", "fi", "esac", "}"].contains(&w.text.as_str()))
        {
            judge(kind, words, at);
            calls.push(words);
        }
    }
    kind.words = match calls.as_slice() {
        [one] if !kind.several() => said(one, kind.why.is_empty(), at),
        many => {
            let mut heads: Vec<String> = Vec::new();
            for head in many.iter().map(|words| known_head(words)) {
                if !heads.contains(&head) && heads.len() < MAX_WORDS {
                    heads.push(head);
                }
            }
            heads
        }
    };
}

fn assigns(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let name = name.trim_end_matches('+');
    let char = |c: char| c.is_ascii_alphanumeric() || c == '_';
    !name.is_empty() && name.chars().all(char) && !name.starts_with(|c: char| c.is_ascii_digit())
}

/// The name a program goes by, without the folder it is in.
fn base(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

/// Why the command `words` is no kind.
fn judge(kind: &mut Kind, words: &[Word], at: &At) {
    let [program, rest @ ..] = words else { return };
    let name = base(&program.text).to_ascii_lowercase();
    let is = |list: &[&str]| list.contains(&name.as_str());
    let git = name == "git";
    let own = rest.len() - after_own_options(rest).len();
    // Which command of it this is. Where an option comes first, that may be its value: any word may be
    // the command then.
    let args = after_own_options(rest).iter().map(|w| w.text.as_str());
    let args = args.filter(|w| !w.starts_with('-'));
    let first: Vec<&str> = match git || own == 0 {
        true => args.take(1).collect(),
        false => args.collect(),
    };
    let does = |c: &str| first.contains(&c);
    let has = |o: &str| {
        rest.iter()
            .any(|w| w.text == o || w.text.starts_with(&format!("{o}=")))
    };
    let versioned = ["python", "ruby", "perl", "node"].iter().any(|p| {
        let v = name.strip_prefix(p);
        v.is_some_and(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.'))
    });
    let runs = |o: &&str| ["-exec", "-execdir", "-ok", "-okdir"].contains(o);
    for (yes, why) in [
        (is(SENDS) || (git && does("push")), Why::Sends),
        (
            is(SECRETS) || (name == "pooltime" && does("secrets")),
            Why::Secrets,
        ),
        (is(PRIVILEGED), Why::Privileged),
        (
            is(INSTALLERS) || (is(PACKAGES) && INSTALLS.iter().any(|c| does(c))),
            Why::Installs,
        ),
        // It installs by itself.
        (name == "yarn" && first.is_empty(), Why::Installs),
        (is(CLOUD), Why::Cloud),
        (git && does("config"), Why::Settings),
        (
            is(HANDED)
                || versioned
                || HANDS.iter().any(|(p, c)| *p == name && does(c))
                || (name == "find" && rest.iter().any(|w| runs(&w.text.as_str()))),
            Why::RunsWhatItIsHanded,
        ),
        (
            LOADS.iter().any(|o| has(o))
                || (git && rest[..own].iter().any(|w| w.text.starts_with("-c"))),
            Why::LoadsCodeOrSettings,
        ),
    ] {
        if yes {
            add(kind, why);
        }
    }
    kind.why.extend(place(&program.text, at));
    if never(&program.text) {
        add(kind, Why::NeverWord);
    }
    for w in rest {
        // An option's own name is no word: `cargo build --release` only builds.
        let value = match w.text.starts_with('-') {
            true => w.text.split_once('=').map(|(_, v)| v),
            false => Some(w.text.as_str()),
        };
        let Some(value) = value else {
            if w.text == "--force" {
                add(kind, Why::NeverWord);
            }
            // `-C../x`: its value may be attached.
            if let Some(v) = w
                .text
                .get(2..)
                .filter(|v| *v != "/" && !w.text.starts_with("--"))
            {
                kind.why.extend(place(v, at));
            }
            continue;
        };
        kind.why.extend(place(value, at));
        if never(value) {
            add(kind, Why::NeverWord);
        }
        let plain = |c: char| c.is_ascii_alphanumeric() || "_-.:/*,@".contains(c);
        if !value.chars().all(plain) {
            add(kind, Why::ValueNotPlain);
        }
    }
}

/// The words of git, or the like, from its command on: its own options come before that, and some take
/// a word more.
fn after_own_options(mut words: &[Word]) -> &[Word] {
    while let [first, rest @ ..] = words {
        if !first.text.starts_with('-') {
            break;
        }
        let takes = ["-C", "-c", "--git-dir", "--work-tree"].contains(&first.text.as_str());
        words = rest.get(usize::from(takes)..).unwrap_or_default();
    }
    words
}

/// Whether one of [`NEVER`] is in `text`, also as a part of a name: `web:deploy`, `publishDebug`.
fn never(text: &str) -> bool {
    let mut word = String::new();
    let mut before = ' ';
    for c in text.chars().chain([' ']) {
        let begins = c.is_ascii_uppercase() && before.is_ascii_lowercase();
        if begins || !c.is_ascii_alphabetic() {
            if NEVER.contains(&word.as_str()) {
                return true;
            }
            word.clear();
        }
        if c.is_ascii_alphabetic() {
            word.push(c.to_ascii_lowercase());
        }
        before = c;
    }
    false
}

/// Where a call is made.
struct At<'a> {
    /// The top of its worktree.
    root: &'a Path,
    cwd: &'a Path,
}

/// `path` with its `..` taken away, by the text alone.
fn plain_path(path: &Path) -> PathBuf {
    let mut all = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => drop(all.pop()),
            Component::CurDir => {}
            c => all.push(c),
        }
    }
    all
}

/// What is to be said of `path`, or of a word that may be one. It goes by the text alone: a link that
/// leads elsewhere isn't seen.
fn place(path: &str, at: &At) -> BTreeSet<Why> {
    let mut why = BTreeSet::new();
    if path.contains("://") {
        why.insert(Why::Sends);
        return why;
    }
    // An absolute one takes the place of the folder.
    let whole = plain_path(&at.cwd.join(path));
    let within = whole.strip_prefix(at.root).ok();
    if (within.is_none() || path.starts_with('~')) && path != "/dev/null" {
        why.insert(Why::OutsideWorktree);
    }
    // Of one in the worktree the part below it: that may be in a `.claude` itself.
    let within = within.filter(|_| Path::new(path).is_absolute());
    let its = within
        .unwrap_or(Path::new(path))
        .to_string_lossy()
        .to_ascii_lowercase();
    for p in its.split('/') {
        let key = [".pem", ".key", ".p12", ".jks", ".keystore"]
            .iter()
            .any(|e| p.ends_with(e));
        if key || p == ".env" || p.starts_with(".env.") || SECRET_FILES.contains(&p) {
            why.insert(Why::Secrets);
        }
        if SETTINGS_FILES.contains(&p) {
            why.insert(Why::Settings);
        }
    }
    why
}

/// Whether `word` stands in this file as the name of a program.
fn known_program(word: &str) -> bool {
    [
        NO_WORDS, RUNNERS, TOOLS, DELETES, SENDS, SECRETS, PRIVILEGED, INSTALLERS, PACKAGES, CLOUD,
        HANDED,
    ]
    .iter()
    .any(|l| l.contains(&word))
}

/// The program of `words` when it is a known one, and which command of git it is.
fn known_head(words: &[Word]) -> String {
    let Some((program, rest)) = words.split_first() else {
        return PROGRAM.to_owned();
    };
    let name = match known_program(&program.text) {
        true => program.text.as_str(),
        false => base(&program.text),
    };
    match rest.first() {
        _ if !known_program(name) => PROGRAM.to_owned(),
        Some(w) if name == "git" && GIT.contains(&w.text.as_str()) => format!("git {}", w.text),
        _ => name.to_owned(),
    }
}

/// What is kept of one command. `kind`: it could be one, so names of its own are kept, too.
fn said(words: &[Word], kind: bool, at: &At) -> Vec<String> {
    let Some((program, rest)) = words.split_first() else {
        return Vec::new();
    };
    // The same command in every checkout, with no folder of its user in it.
    let whole = plain_path(&at.cwd.join(&program.text));
    let below = whole.strip_prefix(at.root).ok();
    let below = below.map_or_else(|| PROGRAM.to_owned(), |p| format!("./{}", p.display()));
    let name = match program.text.contains('/') {
        true => below.as_str(),
        false => program.text.as_str(),
    };
    // As with [`bare`]: one with a digit that isn't known here may be anything.
    let char = |c: char| c.is_ascii_alphabetic() || "_-./".contains(c);
    let own = kind && !program.quoted && name.len() <= MAX_WORD && name.chars().all(char);
    let mut all = vec![match own {
        true => name.to_owned(),
        false => known_head(&words[..1]),
    }];
    let mut left = match name {
        n if NO_WORDS.contains(&n) => 0,
        // `npm run build`: what follows goes to the script.
        "bun" | "npm" | "pnpm" | "yarn" => match rest.first() {
            Some(w) if w.text == "run" => 2,
            _ => 1,
        },
        n if RUNNERS.contains(&n) => MAX_BARE,
        _ => 1,
    };
    // Whether what starts with a dash is an option.
    let mut options = !["echo", "printf"].contains(&name);
    let known = |w: &str| {
        [NEVER, INSTALLS, GIT, COMMANDS]
            .iter()
            .any(|l| l.contains(&w))
    };
    // Where the word after `-e` or `-m` is most often its value, whatever it looks like.
    let texts = name == "git" || NO_WORDS.contains(&name);
    let mut before = "";
    for w in rest {
        let handed = texts && before.len() == 2 && before.starts_with('-') && before != "--";
        before = &w.text;
        let its = option(&w.text).filter(|_| options && !w.quoted);
        options &= w.text != "--";
        let keep = match its {
            // It may be the option's value from here on.
            Some(o) => {
                left = 0;
                let ours = !o.starts_with("--")
                    || LOADS.contains(&o.split('=').next().unwrap_or(&o))
                    || o == "--";
                match (kind && !handed) || ours {
                    true => o,
                    false => format!("--{VALUE}"),
                }
            }
            None if left > 0 && !w.quoted && bare(&w.text, name) && (kind || known(&w.text)) => {
                left -= 1;
                w.text.clone()
            }
            None => {
                left = 0;
                VALUE.to_owned()
            }
        };
        if keep == VALUE && all.last().is_some_and(|l| l == VALUE) {
            continue;
        }
        if all.len() + 1 == MAX_WORDS {
            all.push(VALUE.to_owned());
            break;
        }
        all.push(keep);
    }
    all
}

/// The name of the option `word`, without a value that is attached to it. `None` when it is none.
fn option(word: &str) -> Option<String> {
    let rest = word.strip_prefix('-')?;
    let Some(long) = rest.strip_prefix('-') else {
        // `-la` may be two options, and `-psecret` one with its value.
        let mut chars = rest.chars();
        return Some(match (chars.next(), chars.next()) {
            (None, _) => VALUE.to_owned(),
            (Some(c), None) if c.is_ascii_alphabetic() => format!("-{c}"),
            (Some(c), Some(_)) if c.is_ascii_alphabetic() => format!("-{c}{VALUE}"),
            _ => format!("-{VALUE}"),
        });
    };
    let (name, value) = match long.split_once('=') {
        Some((n, _)) => (n, true),
        None => (long, false),
    };
    let plain =
        name.chars().all(|c| c.is_ascii_lowercase() || c == '-') && name.len() < MAX_WORD - 2;
    Some(match (plain, value) {
        (true, false) => format!("--{name}"),
        (true, true) => format!("--{name}={VALUE}"),
        (false, _) => format!("--{VALUE}"),
    })
}

/// Whether `word`, after `program`, reads as the name of a command or task. One with a digit, a dot
/// or a `/` is as likely a path, a host or a password.
fn bare(word: &str, program: &str) -> bool {
    let colon = RUNNERS.contains(&program) && program != "make";
    let char = |c: char| c.is_ascii_alphabetic() || c == '-' || c == '_' || (colon && c == ':');
    word.len() <= MAX_WORD && !word.is_empty() && word.chars().all(char)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ROOT: &str = "/w/shop";

    fn call(tool: &str, input: Value) -> Kind {
        let hook = json!({"session_id": "s", "cwd": ROOT, "permission_mode": "default",
            "hook_event_name": "PermissionRequest", "tool_name": tool, "tool_input": input});
        let shown = prompt::shown(&hook, "p1", 0).unwrap();
        let kind = of(&hook, &shown, Path::new(ROOT)).unwrap();
        assert!(kind.well_formed(), "{kind:?}");
        kind
    }

    fn bash(command: &str) -> Kind {
        call(
            "Bash",
            json!({"command": command, "description": "words9 of Claude"}),
        )
    }

    #[test]
    fn a_plain_command_keeps_its_words_and_option_names() {
        for (command, kept) in [
            ("cargo test", "cargo test"),
            ("cargo test cards::pay", "cargo test [value]"),
            ("cargo fmt --check", "cargo fmt --check"),
            ("cargo build --release", "cargo build --release"),
            (
                "./gradlew :app:testDebugUnitTest --tests '*CardTest*'",
                "./gradlew :app:testDebugUnitTest --tests [value]",
            ),
            (
                "npm run test:unit -- --shard=2",
                "npm run test:unit -- [value]",
            ),
            ("./scripts/check.sh fast", "./scripts/check.sh fast"),
            ("make check lint", "make check lint"),
            ("mytool check lint", "mytool check [value]"),
            ("make a:b", "make [value]"),
            ("/w/shop/gradlew test", "./gradlew test"),
            ("./src/../gradlew test", "./gradlew test"),
            ("cut -d/ x", "cut -d[value] [value]"),
            ("git switch -c alice", "git switch -c [value]"),
            ("cat src/../x", "cat [value]"),
            ("git diff main -- src/pay.rs", "git diff [value] -- [value]"),
            ("git log -20 --oneline", "git log -[value] --oneline"),
            ("ls -la src test", "ls -l[value] [value]"),
            ("grep -rn alice src", "grep -r[value] [value]"),
            ("go test ./pay", "go test [value]"),
            ("pytest -k alice", "pytest -k [value]"),
            ("ls /w/shop/src # alice", "ls [value]"),
        ] {
            let k = bash(command);
            assert_eq!(k.words.join(" "), kept, "{command}");
            assert_eq!(
                (k.tool.as_str(), k.why),
                ("Bash", BTreeSet::new()),
                "{command}"
            );
        }
    }

    #[test]
    fn it_is_said_why_a_prompt_is_no_kind() {
        use Why::*;
        for (command, kept, why) in [
            // The one real prompt that was looked at, but for its names.
            (
                "cd /w/shop; git status; for f in a b; do git log $f; done",
                "cd|git status|for|git log",
                vec![SeveralCommands, ShellExpansion, ValueNotPlain],
            ),
            (
                "git status && cargo test",
                "git status|cargo",
                vec![SeveralCommands],
            ),
            ("ls\npwd", "ls|pwd", vec![SeveralCommands]),
            ("cargo test | tail -5", "cargo|tail", vec![Pipe]),
            (
                "./alice.sh & sleep 5",
                "[program]|sleep",
                vec![SeveralCommands],
            ),
            ("cargo test 2>&1", "cargo|test|[value]", vec![Redirect]),
            ("cat <<EOF\nrm x\nEOF", "cat", vec![Deletes, Heredoc]),
            (
                "echo $(date)",
                "echo|date",
                vec![ShellExpansion, SeveralCommands, ValueNotPlain],
            ),
            ("FOO=bar make check", "make|check", vec![Assignment]),
            ("echo 'open", "echo|[value]", vec![Unreadable]),
            ("", "", vec![Unreadable]),
            (
                "git commit -m 'Fix it'",
                "git|commit|-m|[value]",
                vec![ValueNotPlain],
            ),
            (
                "make caf\u{e9}",
                "make|[value]",
                vec![NotAscii, EasilyOverlooked, ValueNotPlain],
            ),
            ("rm -rf build", "rm|-r[value]|[value]", vec![Deletes]),
            (
                "git push origin main",
                "git|push|[value]",
                vec![Sends, NeverWord],
            ),
            ("gh pr view 5", "gh|pr|[value]", vec![Sends]),
            ("curl https://alice.example/x", "curl|[value]", vec![Sends]),
            ("cat .env.local", "cat|[value]", vec![Secrets]),
            ("cat ../alice/x", "cat|[value]", vec![OutsideWorktree]),
            (
                "cat ~/x",
                "cat|[value]",
                vec![OutsideWorktree, ValueNotPlain],
            ),
            ("/opt/alice/run", "[program]", vec![OutsideWorktree]),
            ("cat .github/x.yml", "cat|[value]", vec![Settings]),
            (
                "git switch -c ../x",
                "git|switch|-c|[value]",
                vec![OutsideWorktree],
            ),
            ("git -C app push", "git|-C|[value]", vec![Sends, NeverWord]),
            ("git -C app config a b", "git|-C|[value]", vec![Settings]),
            (
                "npm --prefix app install x",
                "npm|--[value]|[value]",
                vec![Installs],
            ),
            (
                "npm --prefix app exec x",
                "npm|--[value]|[value]",
                vec![RunsWhatItIsHanded],
            ),
            ("make -C../x", "make|-C[value]", vec![OutsideWorktree]),
            ("grep x -f.env", "grep|[value]|-f[value]", vec![Secrets]),
            ("sudo ls", "sudo|[value]", vec![Privileged]),
            ("npm install alice", "npm|install|[value]", vec![Installs]),
            ("aws s3 ls", "aws|[value]", vec![Cloud]),
            (
                "kubectl get pods",
                "kubectl|get|[value]",
                vec![Cloud, RunsWhatItIsHanded],
            ),
            ("npm run web:deploy", "npm|run|[value]", vec![NeverWord]),
            (
                "./gradlew publishDebug",
                "./gradlew|[value]",
                vec![NeverWord],
            ),
            (
                "python3.12 x.py",
                "[program]|[value]",
                vec![RunsWhatItIsHanded],
            ),
            (
                "find . -exec cat x",
                "find|[value]|-e[value]|[value]",
                vec![RunsWhatItIsHanded],
            ),
            (
                "./gradlew test --init-script alice",
                "./gradlew|test|--init-script|[value]",
                vec![LoadsCodeOrSettings],
            ),
            (
                "git -c a=b status",
                "git|-c|[value]",
                vec![LoadsCodeOrSettings, ValueNotPlain],
            ),
        ] {
            let k = bash(command);
            assert_eq!(k.words.join("|"), kept, "{command}");
            assert_eq!(k.why, why.into_iter().collect(), "{command}");
        }
        assert_eq!(bash(&"make x \\\n".repeat(21)).why, [ManyLines].into());
        let free = call(
            "Bash",
            json!({"command": "ls", "dangerouslyDisableSandbox": true}),
        );
        assert_eq!(free.why, [NoSandbox].into());
    }

    #[test]
    fn of_another_tool_only_its_name_is_kept() {
        use Why::*;
        for (tool, input, why) in [
            (
                "Edit",
                json!({"file_path": "/w/shop/src/alice.rs", "new_string": "alice"}),
                vec![],
            ),
            (
                "Write",
                json!({"file_path": "/w/alice/x", "content": ""}),
                vec![OutsideWorktree],
            ),
            (
                "Edit",
                json!({"file_path": "/w/shop/.claude/x"}),
                vec![Settings],
            ),
            ("Read", json!({"file_path": "/w/shop/.env"}), vec![Secrets]),
            ("Edit", json!({"new_string": "alice"}), vec![Unreadable]),
            ("Grep", json!({"pattern": "alice"}), vec![]),
            (
                "WebFetch",
                json!({"url": "https://alice.example"}),
                vec![WebTool],
            ),
            (
                "mcp__linear__CreateIssue",
                json!({"title": "alice"}),
                vec![McpTool],
            ),
            ("Skill", json!({"skill": "alice"}), vec![OtherTool]),
        ] {
            let kind = Kind {
                tool: tool.into(),
                words: vec![],
                why: why.into_iter().collect(),
            };
            assert_eq!(call(tool, input), kind);
        }
        assert_eq!(call("Ali ce", json!({})).tool, TOOL);
    }

    /// `..` goes from the folder that the call is made in.
    #[test]
    fn a_path_counts_from_the_folder_of_the_call() {
        let why = |path: &str| {
            let (root, cwd) = (Path::new(ROOT), Path::new("/w/shop/app"));
            place(path, &At { root, cwd })
        };
        assert_eq!(why("../README"), [].into());
        assert_eq!(why("../../x"), [Why::OutsideWorktree].into());
        assert_eq!(why("/w/shop/../x"), [Why::OutsideWorktree].into());
        assert_eq!(why("../.git/x"), [Why::Settings].into());
    }

    /// A value of letters alone reads like a name: where it can be told from one, it isn't kept either.
    #[test]
    fn a_value_that_reads_like_a_name_is_not_kept() {
        for command in [
            "grep '--alice-smith' src",
            "grep -- --alice-smith src",
            "grep -e --alice-smith src",
            "git commit -m --alice",
            "npm config set token alice",
            "npm test alice",
            "../../w/alice/x",
            "../alice/x",
            "echo --alice-smith",
            "echo alice",
            "printf --alice",
            "git commit -m '--alice'",
            "git commit -m alice",
            "git commit -malice",
            "make '--alice'",
            "make 'alice'",
            "make a\\lice alice",
            "make --only alice alice",
            "make --only=alice",
            "git checkout alice",
            "cargo test alice",
            "cargo test -- --alice",
            "egrep alice src",
            "jest alice",
            "redis-cli auth alice",
            "openssl passwd alice",
            "launchctl setenv TOKEN alice",
            "make user:alice",
            "sudo x --config-alice",
            "curl --require-alice x",
            "/srv/alice/x",
            "mytool login alice",
        ] {
            let kept = serde_json::to_string(&bash(command)).unwrap();
            assert!(!kept.contains("alice"), "{command:?}: {kept}");
        }
        // Not the name of the user in whose home the checkout is.
        let root = Path::new("/home/user/shop");
        for (cwd, program) in [
            ("", "/home/user/shop/gradlew"),
            ("", "../../user/shop/gradlew"),
            ("", "/tmp/../home/user/shop/gradlew"),
            ("app", "../gradlew"),
        ] {
            let hook = json!({"session_id": "s", "cwd": root.join(cwd), "permission_mode": "default",
                "hook_event_name": "PermissionRequest", "tool_name": "Bash",
                "tool_input": {"command": format!("{program} test")}});
            let shown = prompt::shown(&hook, "p1", 0).unwrap();
            let kind = of(&hook, &shown, root).unwrap();
            let got = (kind.words.join(" "), kind.why);
            assert_eq!(got, ("./gradlew test".into(), [].into()), "{program}");
        }
    }

    /// Wherever a value stands in a call, and however the call is written, it is not in what is kept.
    #[test]
    fn no_value_is_ever_kept() {
        let values = [
            "hunter2",
            "alice@example.com",
            "s3cr3t/x",
            "a1.example",
            "4111-1111",
            "Tr0ub4dor",
        ];
        let forms = [
            "V",
            "'V'",
            "\"V\"",
            "./V",
            "make V",
            "make 'V'",
            "make -p V",
            "make -pV",
            "make --p=V",
            "make --V",
            "make --p V V",
            "make -- V",
            "make a b c d V",
            "mysql -u root -pV",
            "V=x make",
            "x=V make",
            "x='V' make a",
            "export X=V",
            "echo V",
            "echo V | cat",
            "cat <V",
            "cat <<V\nV\nV",
            "cat <<'E'\nV; V\nE",
            "ls; V",
            "ls && V x",
            "$V",
            "echo \"$V V\"",
            "$(V)",
            "`V`",
            "echo 'a",
            "V 'a",
            "make \\V",
            "make \\\nV",
            "# V",
            "ls # V",
            "(V)",
            "{ V; }",
            "for V in V; do V; done",
            "if V; then V; fi",
            "git V",
            "git commit -m V",
            "git -c V status",
            "curl -H V https://V",
            "ssh V",
            "npm run V",
            "npm run a:V",
            "sh -c 'V'",
            "sh -c \"V; V\"",
            "/V",
            "~/V",
            "../V",
            "a/V b",
            "make V>V",
            "make 2>V",
            "case V in V) V;; esac",
            "f() { V; }",
            "rm V",
            "sudo V",
            "docker login -p V",
        ];
        for form in forms {
            for v in values {
                let command = form.replace('V', v);
                let kept = serde_json::to_string(&bash(&command)).unwrap();
                // The parts of it, too.
                for part in v
                    .split(['/', '@', '.', '-'])
                    .filter(|p| p.len() > 3 && *p != "example")
                {
                    assert!(!kept.contains(part), "{command:?}: {kept}");
                }
            }
        }
    }

    /// Of a call that is no kind, not even a word that reads like a name is kept.
    #[test]
    fn of_no_kind_only_words_from_here_are_kept() {
        for command in [
            "alice; alice bob",
            "alice | bob",
            "alice bob > bob",
            "ssh alice",
            "curl -u alice bob",
            "docker login alice",
            "gh alice --bob bob",
            "npm install alice --bob",
            "bob=alice make alice",
            "cd alice && ./bob alice",
            "sudo alice",
            "alice --config bob",
            "git push alice bob",
            "make alice --exec bob",
            "alice \"$bob\"",
            "alice 'bob",
            "alice --bob='a b'",
            "alice/bob $x",
        ] {
            let k = bash(command);
            assert!(!k.why.is_empty(), "{command}");
            let kept = serde_json::to_string(&k).unwrap();
            assert!(
                !kept.contains("alice") && !kept.contains("bob"),
                "{command:?}: {kept}"
            );
        }
    }

    #[test]
    fn a_long_call_is_cut() {
        let long = format!("make {}", "--a-b x ".repeat(400));
        assert_eq!(bash(&long).words.len(), MAX_WORDS);
        assert_eq!(
            bash(&format!("make {}", "a".repeat(400))).words,
            ["make", VALUE]
        );
        assert_eq!(bash(&"a".repeat(400)).words, [PROGRAM]);
    }

    #[test]
    fn what_has_another_form_is_not_taken() {
        let kind = |tool: &str, words: &[&str]| Kind {
            tool: tool.into(),
            words: words.iter().map(|w| (*w).to_owned()).collect(),
            why: BTreeSet::new(),
        };
        assert!(kind(
            "Bash",
            &["python3", "git status", "--a=[value]", PROGRAM, "["]
        )
        .well_formed());
        for k in [
            kind("", &[]),
            kind("Ba sh", &[]),
            kind("Bash", &["a\nb"]),
            kind("Bash", &["user@example.com"]),
            kind("Bash", &["hunter2"]),
            kind("Bash", &["/w/shop/x"]),
            kind("Bash", &[&"a".repeat(100)]),
            kind("Bash", &["a"; MAX_WORDS + 1]),
        ] {
            assert!(!k.well_formed(), "{k:?}");
        }
        // A reason from a newer pooltime.
        let k: Kind = serde_json::from_value(json!({"tool": "Bash", "why": ["news"]})).unwrap();
        assert_eq!(k.why, [Why::Unknown].into());
    }
}
