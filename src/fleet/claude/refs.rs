//! The files a session's transcript refers to, so a view may open what the session itself wrote,
//! read or named even outside the machine's repos (see `agent::files`):
//! - `file_path`, `notebook_path` and `path` in a tool call's input (Write, Edit, MultiEdit, Read,
//!   NotebookEdit, …) and `filePath`/`file_path` in what a tool answered (`toolUseResult`);
//! - paths in the strings of the tool inputs the phone app shows as linked text (a question and
//!   its options, a plan, a subagent's prompt, a command, an MCP call's arguments: every tool but
//!   those shown as a file, a diff, a to-do list or a web address), as free text;
//! - paths in the text of user and assistant messages and of tool results: absolute, `~/…`,
//!   `file://…`, and relative ones (resolved against the folder the row was written in, and kept
//!   as written to resolve against the session's folder when asked, as the phone app does).
//!
//! [`Refs`] is built once per file and then extended with the lines appended since, like
//! [`super::chain::Index`], so a big transcript is read in full once per agent process. This only
//! says what a transcript names; whether such a file may be sent is `agent::files`'s call.
//!
//! Claude Code only appends to a transcript (a rewind or compaction adds rows and leaves the old
//! ones in the file), so a reference once read stays: a file a dead branch named still opens,
//! which is what the session did name. A file that shrinks or is replaced (another inode) is read
//! again from the start; one rewritten in place at the same or a larger size is not noticed, and
//! its old references stay until the agent restarts.
//!
//! Memory is bounded: each file keeps at most [`MAX_REF_BYTES`] of paths (free text stops adding
//! at [`MAX_TEXT_BYTES`]), and the cache drops the least recently used files past
//! [`CACHE_FILES`] files or [`MAX_CACHE_BYTES`] bytes, never those of the session being read.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use serde_json::Value;

/// Transcript files whose references are kept in memory (a session and its subagents count one
/// each); the least recently used goes first. Well above one session's files
/// (1 + [`MAX_SUBAGENTS`]), so reading a session never drops its own.
const CACHE_FILES: usize = 4 * (MAX_SUBAGENTS + 1);
/// Path bytes kept per file, from anywhere.
const MAX_REF_BYTES: usize = 4 << 20;
/// Path bytes taken from free text (not tool inputs) per file: a session that printed a huge
/// listing stops adding them there, while its tool calls still count.
const MAX_TEXT_BYTES: usize = 2 << 20;
/// Path bytes kept by the whole cache (at least one whole session's worth).
const MAX_CACHE_BYTES: usize = 192 << 20;
/// Longer whitespace-separated tokens are not looked at (base64, minified code).
const MAX_TOKEN: usize = 512;
/// The longest quoted path (it may hold spaces).
const MAX_QUOTED: usize = 1024;
/// The longest path kept.
const MAX_PATH: usize = 4096;
/// Most subagent transcripts of one session looked at (the newest).
const MAX_SUBAGENTS: usize = 32;

/// What one transcript file refers to.
#[derive(Default)]
pub struct Refs {
    ident: Option<(u64, u64)>,
    indexed_to: u64,
    /// Absolute, `.` and `..` folded.
    files: HashSet<PathBuf>,
    /// Relative references as written (folded, never climbing out), for the session's folder.
    relative: HashSet<String>,
    /// The HTML pages in `files`, by folder.
    pages: HashMap<PathBuf, Vec<PathBuf>>,
    /// The HTML pages in `relative`, by relative folder (`""` for the folder itself).
    relative_pages: HashMap<String, Vec<String>>,
    /// Path bytes kept, in all and from free text.
    bytes: usize,
    text_bytes: usize,
}

impl Refs {
    /// Read what was appended to `path` since the last call (everything, when the file shrank or
    /// was replaced). Only complete lines are taken. `home` expands `~/…`.
    pub fn update(&mut self, path: &Path, home: Option<&Path>) -> std::io::Result<()> {
        let f = std::fs::File::open(path)?;
        let meta = f.metadata()?;
        let id = ident(&meta);
        if self.ident != Some(id) || meta.len() < self.indexed_to {
            *self = Refs {
                ident: Some(id),
                ..Refs::default()
            };
        }
        if meta.len() == self.indexed_to {
            return Ok(());
        }
        let mut reader = BufReader::with_capacity(1 << 20, f);
        reader.seek(SeekFrom::Start(self.indexed_to))?;
        let mut pos = self.indexed_to;
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = reader.read_until(b'\n', &mut line)?;
            if n == 0 || line.last() != Some(&b'\n') {
                break;
            }
            self.add_line(&line, home);
            pos += n as u64;
        }
        self.indexed_to = pos;
        Ok(())
    }

    /// Bytes read so far.
    pub fn indexed_to(&self) -> u64 {
        self.indexed_to
    }

    /// Path bytes kept.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Whether this transcript names the file at `p` (absolute, folded), directly or relative to
    /// one of `cwds`.
    pub fn names(&self, p: &Path, cwds: &[PathBuf]) -> bool {
        self.files.contains(p)
            || cwds.iter().any(|c| {
                p.strip_prefix(c)
                    .ok()
                    .and_then(|r| r.to_str())
                    .is_some_and(|r| self.relative.contains(r))
            })
    }

    /// The HTML pages this transcript names directly in `dir` (absolute, folded), directly or
    /// relative to one of `cwds`.
    pub fn pages_in(&self, dir: &Path, cwds: &[PathBuf]) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self.pages.get(dir).cloned().unwrap_or_default();
        for c in cwds {
            let Some(rel) = dir.strip_prefix(c).ok().and_then(|r| r.to_str()) else {
                continue;
            };
            if let Some(pages) = self.relative_pages.get(rel) {
                out.extend(pages.iter().map(|p| c.join(p)));
            }
        }
        out
    }

    /// The HTML pages this transcript names in `dir` or a folder at most `depth` below it
    /// (absolute, folded), directly or relative to one of `cwds`, with how far below `dir` each
    /// one's folder is.
    pub fn pages_under(&self, dir: &Path, depth: usize, cwds: &[PathBuf]) -> Vec<(usize, PathBuf)> {
        let below = |d: &Path| {
            d.strip_prefix(dir)
                .ok()
                .map(|r| r.components().count())
                .filter(|n| *n <= depth)
        };
        let mut out: Vec<(usize, PathBuf)> = Vec::new();
        for (d, pages) in &self.pages {
            if let Some(n) = below(d) {
                out.extend(pages.iter().map(|p| (n, p.clone())));
            }
        }
        for c in cwds {
            for (rel, pages) in &self.relative_pages {
                if let Some(n) = below(&c.join(rel)) {
                    out.extend(pages.iter().map(|p| (n, c.join(p))));
                }
            }
        }
        out
    }

    fn add_line(&mut self, line: &[u8], home: Option<&Path>) {
        each_ref(line, home, &mut |raw, at, from_text| {
            self.add(raw, at, from_text)
        });
    }

    /// Keep the reference `raw` (as written), resolved per `at`.
    fn add(&mut self, raw: &str, at: &Base, from_text: bool) {
        if from_text && self.text_bytes >= MAX_TEXT_BYTES {
            return;
        }
        let r = clean(raw.trim());
        if r.is_empty() || r.len() > MAX_PATH || r.contains('\0') || self.bytes >= MAX_REF_BYTES {
            return;
        }
        let before = self.bytes;
        let abs = if r.starts_with('/') {
            Some(fold(Path::new(&r)))
        } else if r == "~" || r.starts_with("~/") {
            at.home
                .map(|h| fold(&h.join(r.trim_start_matches('~').trim_start_matches('/'))))
        } else {
            if let Some(rel) = fold_relative(&r) {
                if is_page(&rel) {
                    let (dir, _) = rel.rsplit_once('/').unwrap_or(("", &rel));
                    let pages = self.relative_pages.entry(dir.to_owned()).or_default();
                    if !pages.contains(&rel) {
                        self.bytes += rel.len();
                        pages.push(rel.clone());
                    }
                }
                let len = rel.len();
                if self.relative.insert(rel) {
                    self.bytes += len;
                }
            }
            at.cwd.map(|c| fold(&c.join(&r)))
        };
        if let Some(abs) = abs.filter(|a| a.parent().is_some()) {
            if is_page(&abs.to_string_lossy()) {
                if let Some(dir) = abs.parent() {
                    let pages = self.pages.entry(dir.to_path_buf()).or_default();
                    if !pages.contains(&abs) {
                        self.bytes += abs.as_os_str().len();
                        pages.push(abs.clone());
                    }
                }
            }
            let len = abs.as_os_str().len();
            if self.files.insert(abs) {
                self.bytes += len;
            }
        }
        if from_text {
            self.text_bytes += self.bytes - before;
        }
    }
}

/// Each reference one transcript row makes, in the order it makes them: `f(raw, base,
/// from_text)` with the reference as written, what it is resolved against, and whether it came
/// from free text (not a tool's input or answer). Rows other than user and assistant ones name
/// nothing.
fn each_ref(line: &[u8], home: Option<&Path>, f: &mut dyn FnMut(&str, &Base, bool)) {
    // Only conversation rows; snapshots, summaries and the like name nothing for a view.
    if !(contains(line, b"\"user\"") || contains(line, b"\"assistant\"")) {
        return;
    }
    let Ok(row) = serde_json::from_slice::<Value>(line) else {
        return;
    };
    if !matches!(
        row.get("type").and_then(Value::as_str),
        Some("user" | "assistant")
    ) {
        return;
    }
    let cwd = row
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .filter(|c| c.is_absolute());
    let at = Base {
        cwd: cwd.as_deref(),
        home,
    };
    if let Some(result) = row.get("toolUseResult").and_then(Value::as_object) {
        for key in ["filePath", "file_path", "notebook_path"] {
            if let Some(s) = result.get(key).and_then(Value::as_str) {
                f(s, &at, false);
            }
        }
        if let Some(file) = result.get("file").and_then(Value::as_object) {
            if let Some(s) = file.get("filePath").and_then(Value::as_str) {
                f(s, &at, false);
            }
        }
    }
    let Some(content) = row.get("message").and_then(|m| m.get("content")) else {
        return;
    };
    match content {
        Value::String(text) => each_text_ref(text, &at, f),
        Value::Array(blocks) => {
            for b in blocks {
                each_block_ref(b, &at, f);
            }
        }
        _ => {}
    }
}

fn each_block_ref(b: &Value, at: &Base, f: &mut dyn FnMut(&str, &Base, bool)) {
    match b.get("type").and_then(Value::as_str) {
        Some("text") => {
            if let Some(t) = b.get("text").and_then(Value::as_str) {
                each_text_ref(t, at, f);
            }
        }
        Some("tool_use") => {
            let Some(input) = b.get("input").and_then(Value::as_object) else {
                return;
            };
            for key in ["file_path", "notebook_path", "path"] {
                if let Some(s) = input.get(key).and_then(Value::as_str) {
                    f(s, at, false);
                }
            }
            // What the phone app shows of the input with tappable paths is free text here too:
            // a question and its options, a plan, a subagent's prompt, a command, an MCP call's
            // arguments.
            if shown_as_text(b.get("name").and_then(Value::as_str).unwrap_or("")) {
                let mut budget = MAX_INPUT_STRINGS;
                each_string(input.values(), &mut budget, &mut |t| {
                    each_text_ref(t, at, f)
                });
            }
        }
        Some("tool_result") => match b.get("content") {
            Some(Value::String(t)) => each_text_ref(t, at, f),
            Some(Value::Array(parts)) => {
                for p in parts {
                    if p.get("type").and_then(Value::as_str) == Some("text") {
                        if let Some(t) = p.get("text").and_then(Value::as_str) {
                            each_text_ref(t, at, f);
                        }
                    }
                }
            }
            _ => {}
        },
        _ => {}
    }
}

/// Whether the phone app shows the input of a call to tool `name` as text whose paths it links
/// (all but those it shows as a file, a diff, a to-do list or a web address; their path keys
/// still count).
fn shown_as_text(name: &str) -> bool {
    !matches!(
        name,
        "Write"
            | "Edit"
            | "MultiEdit"
            | "NotebookEdit"
            | "Read"
            | "TodoWrite"
            | "WebFetch"
            | "WebSearch"
    )
}

/// Most strings taken from one tool input.
const MAX_INPUT_STRINGS: usize = 256;
/// How deep a tool input is looked into.
const MAX_INPUT_DEPTH: usize = 6;

/// Each string in `values` and in the arrays and objects they hold (at most [`MAX_INPUT_DEPTH`]
/// deep), while `budget` lasts.
fn each_string<'v>(
    values: impl Iterator<Item = &'v Value>,
    budget: &mut usize,
    f: &mut dyn FnMut(&str),
) {
    fn walk(v: &Value, depth: usize, budget: &mut usize, f: &mut dyn FnMut(&str)) {
        if *budget == 0 {
            return;
        }
        match v {
            Value::String(t) => {
                *budget -= 1;
                f(t);
            }
            Value::Array(items) if depth < MAX_INPUT_DEPTH => {
                for i in items {
                    walk(i, depth + 1, budget, f);
                }
            }
            Value::Object(map) if depth < MAX_INPUT_DEPTH => {
                for i in map.values() {
                    walk(i, depth + 1, budget, f);
                }
            }
            _ => {}
        }
    }
    for v in values {
        walk(v, 1, budget, f);
    }
}

fn each_text_ref(text: &str, at: &Base, f: &mut dyn FnMut(&str, &Base, bool)) {
    if !text.contains('/') && !text.contains('.') {
        return;
    }
    for p in paths_in_text(text) {
        f(&p, at, true);
    }
}

/// How much of a transcript's end [`mentions_ending`] reads.
pub const MENTION_TAIL: u64 = 4 << 20;
/// Most paths [`mentions_ending`] returns.
const MAX_MENTIONS: usize = 16;

/// The absolute (or `~/…`, expanded with `home`) paths the transcript at `path` names in its last
/// [`MENTION_TAIL`] bytes that end with the relative path `rel` (whole components, so
/// `b/c.md` matches `/a/b/c.md` but not `/a/xb/c.md`): newest first (the last row first, and in
/// a row the last mention first), folded, each once, at most [`MAX_MENTIONS`]. Relative mentions
/// are not taken: they are what is being looked for. Whether such a file exists or may be sent is
/// the caller's call.
pub fn mentions_ending(path: &Path, rel: &str, home: Option<&Path>) -> Vec<PathBuf> {
    mentions_ending_in(path, rel, home, MENTION_TAIL)
}

fn mentions_ending_in(path: &Path, rel: &str, home: Option<&Path>, tail: u64) -> Vec<PathBuf> {
    use std::io::Read;
    let rel = Path::new(rel);
    if rel.is_absolute() || rel.file_name().is_none() {
        return Vec::new();
    }
    let Ok(mut f) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    // From the byte before the tail, to tell whether its first row starts there.
    let from = len.saturating_sub(tail).saturating_sub(1);
    let mut buf = Vec::new();
    if f.seek(SeekFrom::Start(from)).is_err() || f.take(tail + 1).read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    // A row cut by the start of the tail is not read; nor is an unfinished last one.
    let mut lines: Vec<&[u8]> = buf.split(|&b| b == b'\n').collect();
    lines.pop();
    if from > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    let mut out: Vec<PathBuf> = Vec::new();
    for line in lines.into_iter().rev() {
        for abs in row_mentions(line, rel, home).into_iter().rev() {
            if !out.contains(&abs) {
                out.push(abs);
                if out.len() >= MAX_MENTIONS {
                    return out;
                }
            }
        }
    }
    out
}

/// [`mentions_ending`] over the whole transcript, however long: a session of many hours names a
/// file in full once and only by its name later. The file is read a row at a time, and only rows
/// that hold the file's name are parsed.
pub fn mentions_ending_anywhere(path: &Path, rel: &str, home: Option<&Path>) -> Vec<PathBuf> {
    let rel = Path::new(rel);
    let Some(name) = rel.file_name().filter(|_| !rel.is_absolute()) else {
        return Vec::new();
    };
    // The longest part of the name written the same however the row writes it (JSON escapes, a
    // space as `%20` or `\ `).
    let name = name.to_string_lossy();
    let part = name
        .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
        .max_by_key(|p| p.len())
        .unwrap_or("");
    if part.is_empty() {
        return Vec::new();
    }
    let finder = memchr::memmem::Finder::new(part);
    let Ok(f) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut reader = BufReader::with_capacity(1 << 20, f);
    // Oldest first, each where it was named last.
    let mut out: Vec<PathBuf> = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(n) if n > 0 && line.last() == Some(&b'\n') => {}
            _ => break,
        }
        if finder.find(&line).is_none() {
            continue;
        }
        for abs in row_mentions(&line, rel, home) {
            out.retain(|p| *p != abs);
            out.push(abs);
            if out.len() > MAX_MENTIONS {
                out.remove(0);
            }
        }
    }
    out.reverse();
    out
}

/// The absolute (or `~/…`, expanded) paths one transcript row names that end with `rel`, folded,
/// in the order it names them.
fn row_mentions(line: &[u8], rel: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let mut row: Vec<PathBuf> = Vec::new();
    each_ref(line, home, &mut |raw, at, _| {
        let r = clean(raw.trim());
        if r.is_empty() || r.len() > MAX_PATH || r.contains('\0') {
            return;
        }
        let abs = if r.starts_with('/') {
            fold(Path::new(&r))
        } else if let (Some(rest), Some(h)) = (r.strip_prefix("~/"), at.home) {
            fold(&h.join(rest))
        } else {
            return;
        };
        if abs.ends_with(rel) && abs != rel {
            row.push(abs);
        }
    });
    row
}

/// What a row's relative and `~/` references are resolved against.
struct Base<'a> {
    cwd: Option<&'a Path>,
    home: Option<&'a Path>,
}

/// An HTML page, by extension.
fn is_page(p: &str) -> bool {
    let name = p.rsplit('/').next().unwrap_or(p).to_ascii_lowercase();
    [".html", ".htm", ".xhtml"]
        .iter()
        .any(|e| name.ends_with(e))
}

/// `p` without `file://`, and with `%20` and a shell-escaped space (`\ `) as spaces.
fn clean(p: &str) -> String {
    p.strip_prefix("file://")
        .unwrap_or(p)
        .replace("%20", " ")
        .replace("\\ ", " ")
}

/// `p` with `.` and `..` folded away, as written (no symlinks resolved).
pub fn fold(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// A relative reference folded (`./a/../b.md` → `b.md`), or `None` when it climbs out of its
/// folder or names nothing.
fn fold_relative(r: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for seg in r.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Characters a path written in text is made of (besides a shell-escaped space).
fn path_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '.' | '@' | '+' | '-' | '/' | '~' | '%' | '#')
}

/// Path-like references in `text`: quoted ones (which may hold spaces) starting `/`, `~/`, `./`,
/// `../` or `file://`, and runs of path characters in each whitespace-separated token that hold a
/// `/` or a file extension. Generous on purpose: a reference only ever matches a file the view
/// asks for by its exact path. URLs (`https://host/a.png`) are not taken.
pub fn paths_in_text(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    // Quoted paths.
    for q in ['"', '\'', '`'] {
        let mut rest = text;
        while let Some(start) = rest.find(q) {
            let after = &rest[start + 1..];
            let Some(end) = after.find(q) else {
                break;
            };
            let inner = &after[..end];
            if inner.len() <= MAX_QUOTED
                && !inner.contains('\n')
                && ["/", "~/", "./", "../", "file://"]
                    .iter()
                    .any(|p| inner.starts_with(p))
            {
                out.push(inner.to_owned());
                rest = &after[end + 1..];
            } else {
                rest = after;
            }
        }
    }
    // Tokens.
    for tok in tokens(text) {
        if tok.len() > MAX_TOKEN {
            continue;
        }
        let tok = tok.replace("file://", " ");
        let chars: Vec<char> = tok.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if !(path_char(chars[i]) || escaped_space(&chars, i)) {
                i += 1;
                continue;
            }
            let start = i;
            while i < chars.len() && (path_char(chars[i]) || escaped_space(&chars, i)) {
                i += if escaped_space(&chars, i) { 2 } else { 1 };
            }
            let run: String = chars[start..i.min(chars.len())].iter().collect();
            // Just after a scheme (`https:`) it is a URL's rest.
            let url = start > 0 && chars[start - 1] == ':' && run.starts_with("//");
            if let Some(p) = trim_run(&run).filter(|_| !url) {
                out.push(p);
            }
        }
    }
    out
}

fn escaped_space(chars: &[char], i: usize) -> bool {
    chars[i] == '\\' && chars.get(i + 1) == Some(&' ')
}

/// A run of path characters as a reference: trailing punctuation and `#anchor` dropped; `None`
/// unless it holds a `/` or a file extension and a letter or digit.
fn trim_run(run: &str) -> Option<String> {
    let run = run.split('#').next().unwrap_or(run);
    let run = run.trim_end_matches(['.', '-']);
    if run.starts_with("//") || !run.chars().any(char::is_alphanumeric) {
        return None;
    }
    let name = run.rsplit('/').next().unwrap_or(run);
    let ext = name
        .rsplit_once('.')
        .is_some_and(|(stem, e)| !stem.is_empty() && !e.is_empty());
    (run.contains('/') || ext).then(|| run.to_owned())
}

/// Whitespace-separated tokens (a shell-escaped space does not separate).
fn tokens(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut prev = '\0';
    for (i, c) in text.char_indices() {
        let sep = c.is_whitespace() && !(c == ' ' && prev == '\\');
        if sep {
            if let Some(s) = start.take() {
                out.push(&text[s..i]);
            }
        } else if start.is_none() {
            start = Some(i);
        }
        prev = c;
    }
    if let Some(s) = start {
        out.push(&text[s..]);
    }
    out
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

#[cfg(unix)]
fn ident(meta: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

#[cfg(not(unix))]
fn ident(_: &std::fs::Metadata) -> (u64, u64) {
    (0, 0)
}

#[derive(Default)]
struct Cache {
    /// Each file's references, when last used, and their path bytes then.
    files: HashMap<PathBuf, (Arc<Mutex<Refs>>, u64, usize)>,
    tick: u64,
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);

fn cache() -> std::sync::MutexGuard<'static, Cache> {
    CACHE.lock().unwrap_or_else(|p| p.into_inner())
}

fn cached(path: &Path) -> Arc<Mutex<Refs>> {
    let mut c = cache();
    c.tick += 1;
    let tick = c.tick;
    if let Some((r, used, _)) = c.files.get_mut(path) {
        *used = tick;
        return r.clone();
    }
    let r = Arc::new(Mutex::new(Refs::default()));
    c.files.insert(path.to_path_buf(), (r.clone(), tick, 0));
    r
}

/// Note `path`'s size, then drop the least recently used files past [`CACHE_FILES`] or
/// [`MAX_CACHE_BYTES`], except those in `keep`.
fn settle(path: &Path, bytes: usize, keep: &[PathBuf]) {
    let mut c = cache();
    if let Some(e) = c.files.get_mut(path) {
        e.2 = bytes;
    }
    loop {
        let total: usize = c.files.values().map(|e| e.2).sum();
        if c.files.len() <= CACHE_FILES && total <= MAX_CACHE_BYTES {
            return;
        }
        let Some(oldest) = c
            .files
            .iter()
            .filter(|(p, _)| p.as_path() != path && !keep.contains(p))
            .min_by_key(|(_, e)| e.1)
            .map(|(p, _)| p.clone())
        else {
            return;
        };
        c.files.remove(&oldest);
    }
}

/// `path`'s references, brought up to date with what was appended.
pub fn open(path: &Path, home: Option<&Path>) -> std::io::Result<Arc<Mutex<Refs>>> {
    open_keeping(path, home, &[])
}

fn open_keeping(
    path: &Path,
    home: Option<&Path>,
    keep: &[PathBuf],
) -> std::io::Result<Arc<Mutex<Refs>>> {
    let r = cached(path);
    let bytes = {
        let mut g = r.lock().unwrap_or_else(|p| p.into_inner());
        g.update(path, home)?;
        g.bytes()
    };
    settle(path, bytes, keep);
    Ok(r)
}

/// What one session refers to: its transcript and its subagents' (whichever can be read), with
/// the session's folders for relative references.
pub struct SessionRefs {
    files: Vec<Arc<Mutex<Refs>>>,
    cwds: Vec<PathBuf>,
}

impl SessionRefs {
    /// A session whose transcript can't be found: it names nothing.
    pub fn none() -> SessionRefs {
        SessionRefs {
            files: Vec::new(),
            cwds: Vec::new(),
        }
    }

    /// The references of the session whose transcript is `main` (and of the subagent files next
    /// to it), each brought up to date; `cwds` are the session's folders (absolute ones kept).
    pub fn of(main: &Path, cwds: &[String], home: Option<&Path>) -> SessionRefs {
        let mut paths = vec![main.to_path_buf()];
        if let Ok(rd) = std::fs::read_dir(super::transcript::subagent_dir(main)) {
            let mut subs: Vec<(std::time::SystemTime, PathBuf)> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| super::transcript::subagent_id(p).is_some())
                .map(|p| {
                    let modified = p.metadata().and_then(|m| m.modified());
                    (modified.unwrap_or(std::time::UNIX_EPOCH), p)
                })
                .collect();
            // The newest first.
            subs.sort_by(|a, b| b.cmp(a));
            paths.extend(subs.into_iter().take(MAX_SUBAGENTS).map(|(_, p)| p));
        }
        let files = paths
            .iter()
            .filter_map(|p| open_keeping(p, home, &paths).ok())
            .collect();
        let cwds = cwds
            .iter()
            .filter(|c| !c.is_empty())
            .map(|c| match (c.as_str(), home) {
                ("~", Some(h)) => h.to_path_buf(),
                (c, Some(h)) if c.starts_with("~/") => h.join(&c[2..]),
                (c, _) => PathBuf::from(c),
            })
            .filter(|c| c.is_absolute())
            .map(|c| fold(&c))
            .collect();
        SessionRefs { files, cwds }
    }

    /// With the files `paths` (as written, `~/…` allowed) named too, as a tool call names one:
    /// what the session's board shows ([`super::board::named`]).
    pub fn naming(mut self, paths: &[String], home: Option<&Path>) -> SessionRefs {
        let mut refs = Refs::default();
        for p in paths {
            refs.add(p, &Base { cwd: None, home }, false);
        }
        self.files.push(Arc::new(Mutex::new(refs)));
        self
    }
}

impl crate::fleet::agent::files::Referenced for SessionRefs {
    fn names(&self, p: &Path) -> bool {
        self.files.iter().any(|r| {
            r.lock()
                .unwrap_or_else(|e| e.into_inner())
                .names(p, &self.cwds)
        })
    }

    fn pages_in(&self, dir: &Path) -> Vec<PathBuf> {
        let mut seen: HashSet<PathBuf> = HashSet::new();
        let mut out: Vec<PathBuf> = Vec::new();
        for r in &self.files {
            for p in r
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pages_in(dir, &self.cwds)
            {
                if seen.insert(p.clone()) {
                    out.push(p);
                }
            }
        }
        out
    }

    fn pages_under(&self, dir: &Path, depth: usize, max: usize) -> Vec<PathBuf> {
        let mut all: Vec<(usize, PathBuf)> = Vec::new();
        for r in &self.files {
            all.extend(
                r.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pages_under(dir, depth, &self.cwds),
            );
        }
        // Nearest first, then by folder, each folder's pages in the order they were named, so the
        // same pages are looked into each time.
        all.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.parent().cmp(&b.1.parent())));
        let mut seen: HashSet<PathBuf> = HashSet::new();
        let mut out: Vec<PathBuf> = Vec::new();
        for (_, p) in all {
            if out.len() >= max {
                break;
            }
            if seen.insert(p.clone()) {
                out.push(p);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::agent::files::Referenced;
    use std::io::Write;

    fn row(v: Value) -> String {
        format!("{v}\n")
    }

    fn write_tool(cwd: &str, path: &str) -> String {
        row(serde_json::json!({
            "type": "assistant", "uuid": "a1", "cwd": cwd,
            "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "t1", "name": "Write",
                 "input": {"file_path": path, "content": "x"}}
            ]}
        }))
    }

    fn text_row(kind: &str, cwd: &str, text: &str) -> String {
        row(serde_json::json!({
            "type": kind, "uuid": "u1", "cwd": cwd,
            "message": {"role": kind, "content": [{"type": "text", "text": text}]}
        }))
    }

    #[test]
    fn tool_inputs_results_and_text_are_found() {
        let d = tempfile::tempdir().unwrap();
        let t = d.path().join("s.jsonl");
        let mut body = write_tool("/Users/me/proj", "/Users/me/mocks/proj-1/spec.md");
        body += &row(serde_json::json!({
            "type": "user", "cwd": "/Users/me/proj",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t1",
                 "content": "Wrote /Users/me/mocks/proj-1/x/x.html and see docs/plan.md."}
            ]},
            "toolUseResult": {"type": "create", "filePath": "/Users/me/mocks/proj-1/out.json"}
        }));
        body += &text_row(
            "assistant",
            "/Users/me/proj",
            "Open `~/designs/My Board.pen` or file:///tmp/a%20b.png, not https://example.com/c.png",
        );
        body += &row(serde_json::json!({
            "type": "user", "cwd": "/Users/me/proj",
            "message": {"role": "user", "content": "look at /Users/me/notes/todo.txt please"}
        }));
        std::fs::write(&t, body).unwrap();
        let r = open(&t, Some(Path::new("/Users/me"))).unwrap();
        let r = r.lock().unwrap();
        let names = |p: &str| r.names(Path::new(p), &[]);
        for p in [
            "/Users/me/mocks/proj-1/spec.md",
            "/Users/me/mocks/proj-1/x/x.html",
            "/Users/me/mocks/proj-1/out.json",
            "/Users/me/proj/docs/plan.md",
            "/Users/me/designs/My Board.pen",
            "/tmp/a b.png",
            "/Users/me/notes/todo.txt",
        ] {
            assert!(names(p), "{p}");
        }
        for p in [
            "/Users/me/mocks/proj-1/other.md",
            "/example.com/c.png",
            "/Users/me/proj/example.com/c.png",
        ] {
            assert!(!names(p), "{p}");
        }
        assert_eq!(
            r.pages_in(Path::new("/Users/me/mocks/proj-1/x"), &[]),
            [PathBuf::from("/Users/me/mocks/proj-1/x/x.html")]
        );
    }

    fn tool_row(name: &str, input: Value) -> String {
        row(serde_json::json!({
            "type": "assistant", "uuid": "a1", "cwd": "/Users/me/proj",
            "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "t1", "name": name, "input": input}
            ]}
        }))
    }

    #[test]
    fn paths_in_questions_plans_and_other_shown_inputs_are_named() {
        let d = tempfile::tempdir().unwrap();
        let t = d.path().join("s.jsonl");
        let mut body = tool_row(
            "AskUserQuestion",
            serde_json::json!({"questions": [{
                "question": "Which look?", "header": "Look", "multiSelect": false,
                "options": [
                    {"label": "A", "description": "See /Users/me/some-mocks/x-compare/stills.html"},
                    {"label": "B", "description": "Plain", "preview": "~/some-mocks/b.png"}
                ]
            }]}),
        );
        body += &tool_row(
            "ExitPlanMode",
            serde_json::json!({"plan": "1. Edit `/Users/me/proj/src/main.rs`\n2. Done"}),
        );
        body += &tool_row(
            "Task",
            serde_json::json!({"description": "d", "prompt": "Read /Users/me/specs/brief.md"}),
        );
        body += &tool_row(
            "Bash",
            serde_json::json!({"command": "open /Users/me/out/report.pdf"}),
        );
        body += &tool_row(
            "mcp__tool__render",
            serde_json::json!({"args": {"target": "/Users/me/out/chart.svg"}}),
        );
        // A file's content and a to-do list are not shown with links.
        body += &tool_row(
            "Write",
            serde_json::json!({"file_path": "/Users/me/proj/a.md",
                "content": "links to /Users/me/hidden/in-content.md"}),
        );
        body += &tool_row(
            "TodoWrite",
            serde_json::json!({"todos": [{"content": "fix /Users/me/todo/item.md"}]}),
        );
        std::fs::write(&t, body).unwrap();
        let r = open(&t, Some(Path::new("/Users/me"))).unwrap();
        let r = r.lock().unwrap();
        for p in [
            "/Users/me/some-mocks/x-compare/stills.html",
            "/Users/me/some-mocks/b.png",
            "/Users/me/proj/src/main.rs",
            "/Users/me/specs/brief.md",
            "/Users/me/out/report.pdf",
            "/Users/me/out/chart.svg",
            "/Users/me/proj/a.md",
        ] {
            assert!(r.names(Path::new(p), &[]), "{p}");
        }
        for p in ["/Users/me/hidden/in-content.md", "/Users/me/todo/item.md"] {
            assert!(!r.names(Path::new(p), &[]), "{p}");
        }
    }

    #[test]
    fn a_big_written_file_does_not_eat_the_text_budget() {
        let d = tempfile::tempdir().unwrap();
        let t = d.path().join("s.jsonl");
        // More paths in a Write's content than the whole free-text budget holds.
        let content: String = (0..(MAX_TEXT_BYTES / 20 + 10))
            .map(|i| format!("/Users/me/gen/f{i:07}.md\n"))
            .collect();
        let mut body = tool_row(
            "Write",
            serde_json::json!({"file_path": "/Users/me/gen/index.md", "content": content}),
        );
        body += &tool_row(
            "AskUserQuestion",
            serde_json::json!({"questions": [{"question": "Ok?", "options": [
                {"label": "Yes", "description": "see /Users/me/later/after.html"}]}]}),
        );
        std::fs::write(&t, body).unwrap();
        let r = open(&t, Some(Path::new("/Users/me"))).unwrap();
        let r = r.lock().unwrap();
        assert!(r.names(Path::new("/Users/me/later/after.html"), &[]));
        assert!(!r.names(Path::new("/Users/me/gen/f0000001.md"), &[]));
        assert!(r.bytes() < 1024, "{}", r.bytes());
    }

    #[test]
    fn mentions_ending_a_name_come_newest_first_from_the_tail() {
        let d = tempfile::tempdir().unwrap();
        let t = d.path().join("s.jsonl");
        let mut body = text_row("assistant", "/Users/me/proj", "old /Users/me/a/out/p.html");
        body += &text_row(
            "user",
            "/Users/me/proj",
            "both /Users/me/b/out/p.html then ~/c/out/p.html, not /Users/me/d/xout/p.html or out/p.html",
        );
        std::fs::write(&t, &body).unwrap();
        let home = Some(Path::new("/Users/me"));
        let got = mentions_ending(&t, "out/p.html", home);
        let want: Vec<PathBuf> = [
            "/Users/me/c/out/p.html",
            "/Users/me/b/out/p.html",
            "/Users/me/a/out/p.html",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(got, want);
        assert_eq!(mentions_ending_anywhere(&t, "out/p.html", home), want);
        // Only the tail is read; a row cut by its start is not.
        let tail = (body.len() - body.find('\n').unwrap() - 1) as u64;
        assert_eq!(mentions_ending_in(&t, "out/p.html", home, tail), want[..2]);
        assert_eq!(
            mentions_ending_in(&t, "out/p.html", home, tail - 1),
            Vec::<PathBuf>::new()
        );
    }

    #[test]
    fn mentions_anywhere_take_escaped_names_and_the_newest_ones() {
        let d = tempfile::tempdir().unwrap();
        let t = d.path().join("s.jsonl");
        let mut body = text_row("user", "/w", "open /Users/me/a/my%20shot.png");
        body += &text_row("user", "/w", "and '/Users/me/b/my shot.png'");
        for n in 0..MAX_MENTIONS + 4 {
            body += &text_row("user", "/w", &format!("/Users/me/{n}/p.html"));
        }
        body += &text_row("user", "/w", "again /Users/me/9/p.html");
        std::fs::write(&t, &body).unwrap();
        assert_eq!(
            mentions_ending_anywhere(&t, "my shot.png", None),
            [
                PathBuf::from("/Users/me/b/my shot.png"),
                PathBuf::from("/Users/me/a/my shot.png")
            ]
        );
        let got = mentions_ending_anywhere(&t, "p.html", None);
        assert_eq!(got.len(), MAX_MENTIONS);
        assert_eq!(got[0], Path::new("/Users/me/9/p.html"));
        assert_eq!(
            got[1],
            PathBuf::from(format!("/Users/me/{}/p.html", MAX_MENTIONS + 3))
        );
    }

    #[test]
    fn relative_references_resolve_against_the_rows_and_the_sessions_folder() {
        let d = tempfile::tempdir().unwrap();
        let t = d.path().join("s.jsonl");
        let mut body = text_row(
            "assistant",
            "/w/a",
            "I wrote ./out/report.html and src/../x.md",
        );
        // A row without a folder still keeps the reference as written.
        body += &row(serde_json::json!({
            "type": "assistant",
            "message": {"content": [{"type": "text", "text": "see notes/b.md and ../up.md"}]}
        }));
        std::fs::write(&t, body).unwrap();
        let r = open(&t, None).unwrap();
        let r = r.lock().unwrap();
        assert!(r.names(Path::new("/w/a/out/report.html"), &[]));
        assert!(r.names(Path::new("/w/a/x.md"), &[]));
        assert!(!r.names(Path::new("/w/b/notes/b.md"), &[]));
        let cwd = [PathBuf::from("/w/b")];
        assert!(r.names(Path::new("/w/b/notes/b.md"), &cwd));
        assert!(r.names(Path::new("/w/b/out/report.html"), &cwd));
        // `../up.md` climbs out: never matched relative to a folder.
        assert!(!r.names(Path::new("/w/up.md"), &cwd));
        assert_eq!(
            r.pages_in(Path::new("/w/b/out"), &cwd),
            [PathBuf::from("/w/b/out/report.html")]
        );
    }

    #[test]
    fn the_index_grows_with_the_file_and_restarts_when_it_is_replaced() {
        let d = tempfile::tempdir().unwrap();
        let t = d.path().join("s.jsonl");
        std::fs::write(&t, write_tool("/w", "/w/one.md")).unwrap();
        let home = None;
        let r = open(&t, home).unwrap();
        let first = r.lock().unwrap().indexed_to();
        assert!(r.lock().unwrap().names(Path::new("/w/one.md"), &[]));
        assert!(!r.lock().unwrap().names(Path::new("/w/two.md"), &[]));
        // A line being written is not taken until it is complete.
        let line = write_tool("/w", "/w/two.md");
        let (head, tail) = line.split_at(line.len() / 2);
        let mut f = std::fs::OpenOptions::new().append(true).open(&t).unwrap();
        f.write_all(head.as_bytes()).unwrap();
        let r = open(&t, home).unwrap();
        assert_eq!(r.lock().unwrap().indexed_to(), first);
        assert!(!r.lock().unwrap().names(Path::new("/w/two.md"), &[]));
        f.write_all(tail.as_bytes()).unwrap();
        let r = open(&t, home).unwrap();
        assert!(r.lock().unwrap().indexed_to() > first);
        assert!(r.lock().unwrap().names(Path::new("/w/two.md"), &[]));
        assert!(r.lock().unwrap().names(Path::new("/w/one.md"), &[]));
        // A replaced file (another inode) is read again from the start.
        let new = d.path().join("new.jsonl");
        std::fs::write(&new, write_tool("/w", "/w/three.md")).unwrap();
        std::fs::rename(&new, &t).unwrap();
        let r = open(&t, home).unwrap();
        assert!(r.lock().unwrap().names(Path::new("/w/three.md"), &[]));
        assert!(!r.lock().unwrap().names(Path::new("/w/one.md"), &[]));
    }

    #[test]
    fn subagent_transcripts_count_for_their_session() {
        let d = tempfile::tempdir().unwrap();
        let main = d.path().join("s.jsonl");
        std::fs::write(&main, write_tool("/w", "/w/main.md")).unwrap();
        let subs = super::super::transcript::subagent_dir(&main);
        std::fs::create_dir_all(&subs).unwrap();
        std::fs::write(subs.join("agent-a1.jsonl"), write_tool("/w", "/w/sub.md")).unwrap();
        std::fs::write(subs.join("other.jsonl"), write_tool("/w", "/w/no.md")).unwrap();
        let s = SessionRefs::of(&main, &["/w".to_owned()], None);
        assert!(s.names(Path::new("/w/main.md")));
        assert!(s.names(Path::new("/w/sub.md")));
        assert!(!s.names(Path::new("/w/no.md")));
    }

    #[test]
    fn a_session_with_many_subagents_keeps_its_own_index() {
        let d = tempfile::tempdir().unwrap();
        let main = d.path().join("s.jsonl");
        std::fs::write(&main, write_tool("/w", "/w/main.md")).unwrap();
        let subs = super::super::transcript::subagent_dir(&main);
        std::fs::create_dir_all(&subs).unwrap();
        for i in 0..MAX_SUBAGENTS + 8 {
            let f = subs.join(format!("agent-a{i}.jsonl"));
            std::fs::write(f, write_tool("/w", &format!("/w/sub{i}.md"))).unwrap();
        }
        let first = SessionRefs::of(&main, &[], None);
        assert_eq!(first.files.len(), MAX_SUBAGENTS + 1);
        assert!(first.names(Path::new("/w/main.md")));
        let again = SessionRefs::of(&main, &[], None);
        // The same index, not one built again.
        assert!(Arc::ptr_eq(&first.files[0], &again.files[0]));
        assert!(cache().files.contains_key(&main));
    }

    #[test]
    fn a_files_references_are_capped_in_bytes() {
        let d = tempfile::tempdir().unwrap();
        let t = d.path().join("s.jsonl");
        let mut f = std::fs::File::create(&t).unwrap();
        // About 3 MiB of paths in text: more than free text may add.
        let line: String = (0..2_000)
            .map(|i| format!("/w/some/long/folder/name/file-{i:05}.md "))
            .collect();
        for i in 0..80 {
            let text = line.replace("/w/", &format!("/w{i}/"));
            f.write_all(text_row("assistant", "/w", &text).as_bytes())
                .unwrap();
        }
        // A tool call after that still counts.
        f.write_all(write_tool("/w", "/w/late.md").as_bytes())
            .unwrap();
        drop(f);
        let r = open(&t, None).unwrap();
        let r = r.lock().unwrap();
        assert!(
            r.bytes() <= MAX_TEXT_BYTES + 2 * MAX_PATH + 64,
            "{}",
            r.bytes()
        );
        assert!(r.bytes() >= MAX_TEXT_BYTES);
        assert!(r.names(Path::new("/w/late.md"), &[]));
        assert!(r.names(Path::new("/w0/some/long/folder/name/file-00000.md"), &[]));
        assert!(!r.names(Path::new("/w79/some/long/folder/name/file-01999.md"), &[]));
    }

    #[test]
    fn text_paths_are_taken_generously_but_not_urls() {
        let got = paths_in_text(
            "see (/tmp/out.html), src/a.rs. [x](docs/b.md) https://h.example/c.png \
             'Design work/hero.psd' \"~/My Designs/a.pen\" /Users/me/My\\ Designs/b.pen 1/2 word",
        );
        for want in [
            "/tmp/out.html",
            "src/a.rs",
            "docs/b.md",
            "~/My Designs/a.pen",
            "/Users/me/My\\ Designs/b.pen",
        ] {
            assert!(got.iter().any(|g| g == want), "{want} in {got:?}");
        }
        assert!(!got.iter().any(|g| g.contains("h.example")), "{got:?}");
        assert!(!got.iter().any(|g| g == "word"), "{got:?}");
    }
}
