//! The files a session's transcript refers to, so a view may open what the session itself wrote,
//! read or named even outside the machine's repos (see `agent::files`):
//! - `file_path`, `notebook_path` and `path` in a tool call's input (Write, Edit, MultiEdit, Read,
//!   NotebookEdit, …) and `filePath`/`file_path` in what a tool answered (`toolUseResult`);
//! - paths in the text of user and assistant messages and of tool results: absolute, `~/…`,
//!   `file://…`, and relative ones (resolved against the folder the row was written in, and kept
//!   as written to resolve against the session's folder when asked, as the phone app does).
//!
//! [`Refs`] is built once per file and then extended with the lines appended since, like
//! [`super::chain::Index`], so a big transcript is read in full once per agent process. This only
//! says what a transcript names; whether such a file may be sent is `agent::files`'s call.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use serde_json::Value;

/// Transcript files whose references are kept in memory (a session and its subagents count one
/// each); the least recently used goes first.
const CACHE_FILES: usize = 128;
/// References taken from free text (not tool inputs) per file: a session that printed a huge
/// listing stops adding them there.
const MAX_TEXT_REFS: usize = 100_000;
/// Longer whitespace-separated tokens are not looked at (base64, minified code).
const MAX_TOKEN: usize = 512;
/// The longest quoted path (it may hold spaces).
const MAX_QUOTED: usize = 1024;
/// The longest path kept.
const MAX_PATH: usize = 4096;
/// Most subagent transcripts of one session looked at.
const MAX_SUBAGENTS: usize = 200;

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
    text_refs: usize,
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

    fn add_line(&mut self, line: &[u8], home: Option<&Path>) {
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
                    self.add(s, &at, false);
                }
            }
            if let Some(file) = result.get("file").and_then(Value::as_object) {
                if let Some(s) = file.get("filePath").and_then(Value::as_str) {
                    self.add(s, &at, false);
                }
            }
        }
        let Some(content) = row.get("message").and_then(|m| m.get("content")) else {
            return;
        };
        match content {
            Value::String(text) => self.add_text(text, &at),
            Value::Array(blocks) => {
                for b in blocks {
                    self.add_block(b, &at);
                }
            }
            _ => {}
        }
    }

    fn add_block(&mut self, b: &Value, at: &Base) {
        match b.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(t) = b.get("text").and_then(Value::as_str) {
                    self.add_text(t, at);
                }
            }
            Some("tool_use") => {
                let Some(input) = b.get("input").and_then(Value::as_object) else {
                    return;
                };
                for key in ["file_path", "notebook_path", "path"] {
                    if let Some(s) = input.get(key).and_then(Value::as_str) {
                        self.add(s, at, false);
                    }
                }
            }
            Some("tool_result") => match b.get("content") {
                Some(Value::String(t)) => self.add_text(t, at),
                Some(Value::Array(parts)) => {
                    for p in parts {
                        if p.get("type").and_then(Value::as_str) == Some("text") {
                            if let Some(t) = p.get("text").and_then(Value::as_str) {
                                self.add_text(t, at);
                            }
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn add_text(&mut self, text: &str, at: &Base) {
        if !text.contains('/') && !text.contains('.') {
            return;
        }
        for p in paths_in_text(text) {
            if self.text_refs >= MAX_TEXT_REFS {
                return;
            }
            self.add(&p, at, true);
        }
    }

    /// Keep the reference `raw` (as written), resolved per `at`.
    fn add(&mut self, raw: &str, at: &Base, from_text: bool) {
        let r = clean(raw.trim());
        if r.is_empty() || r.len() > MAX_PATH || r.contains('\0') {
            return;
        }
        let before = self.files.len() + self.relative.len();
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
                        pages.push(rel.clone());
                    }
                }
                self.relative.insert(rel);
            }
            at.cwd.map(|c| fold(&c.join(&r)))
        };
        if let Some(abs) = abs.filter(|a| a.parent().is_some()) {
            if is_page(&abs.to_string_lossy()) {
                if let Some(dir) = abs.parent() {
                    let pages = self.pages.entry(dir.to_path_buf()).or_default();
                    if !pages.contains(&abs) {
                        pages.push(abs.clone());
                    }
                }
            }
            self.files.insert(abs);
        }
        if from_text {
            self.text_refs += self.files.len() + self.relative.len() - before;
        }
    }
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
    files: HashMap<PathBuf, (Arc<Mutex<Refs>>, u64)>,
    tick: u64,
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);

fn cached(path: &Path) -> Arc<Mutex<Refs>> {
    let mut c = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    c.tick += 1;
    let tick = c.tick;
    if let Some((r, used)) = c.files.get_mut(path) {
        *used = tick;
        return r.clone();
    }
    if c.files.len() >= CACHE_FILES {
        if let Some(oldest) = c
            .files
            .iter()
            .min_by_key(|(_, (_, used))| *used)
            .map(|(p, _)| p.clone())
        {
            c.files.remove(&oldest);
        }
    }
    let r = Arc::new(Mutex::new(Refs::default()));
    c.files.insert(path.to_path_buf(), (r.clone(), tick));
    r
}

/// `path`'s references, brought up to date with what was appended.
pub fn open(path: &Path, home: Option<&Path>) -> std::io::Result<Arc<Mutex<Refs>>> {
    let r = cached(path);
    r.lock()
        .unwrap_or_else(|p| p.into_inner())
        .update(path, home)?;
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
            let mut subs: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| super::transcript::subagent_id(p).is_some())
                .collect();
            subs.sort();
            subs.truncate(MAX_SUBAGENTS);
            paths.extend(subs);
        }
        let files = paths.iter().filter_map(|p| open(p, home).ok()).collect();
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
        let mut out: Vec<PathBuf> = Vec::new();
        for r in &self.files {
            for p in r
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pages_in(dir, &self.cwds)
            {
                if !out.contains(&p) {
                    out.push(p);
                }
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
