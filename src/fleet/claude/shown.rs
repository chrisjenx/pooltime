//! What a session showed lately: the links in its messages and dialogs, the files its messages
//! name by a path from its folder, and those its tools made or sent. Read from the end of its
//! transcript, across the owner's messages: a question often says "the drawings" of links several
//! messages earlier. Whether each opens is looked up on this machine ([`check`]).

use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Component, Path};

use pooltime_plugin::Shown;
use serde_json::Value;

use super::peek::{redact, written_at};
use super::refs::paths_in_text;
use super::transcript;
use crate::fleet::ask::is_pooltimes;
use crate::fleet::git::git_out;
use crate::fleet::looks::{self, is_file, Look};
use crate::fleet::transcript::{Block, TranscriptEntry};

/// The most kept of what messages and dialogs link to, and of what tools made.
const MAX_LINKED: usize = 48;
const MAX_MADE: usize = 24;
/// And of the issues and pull requests it worked with.
const MAX_USED: usize = 48;
/// And of the issues' addresses that the owner typed.
const MAX_TYPED: usize = 48;
/// The longest command looked into for files.
const MAX_COMMAND: usize = 20_000;
/// Stands for the files of a folder, until [`check`].
pub(super) const INSIDE: &str = "*.html";
/// The most shown of a folder, and the page that shows the rest, where there is one.
const MAX_INSIDE: usize = 12;
const FRONT: &[&str] = &["index.html", "screens.html", "show.html", "README.md"];
/// Tools that write the one file they name, and those that give the owner files.
const WRITERS: &[&str] = &["Write", "Edit", "MultiEdit", "NotebookEdit"];
const SENDERS: &[&str] = &["SendUserFile"];
/// How much older than its command a file may be that the command made: clocks are read apart.
const SKEW: u64 = 2_000;
/// The most kept of the line a link stood in.
const MAX_SAID: usize = 240;

/// How much of a transcript's end is read: more than a peek does, as a few pictures a tool gave
/// back can take all of that.
const TAIL_BYTES: u64 = 48 << 20;
/// A longer row is no message.
pub(super) const MAX_ROW: usize = 2 << 20;

/// What the session of the transcript at `path` showed, oldest first; `keep` as for
/// [`super::peek::parse_live`].
pub fn read(path: &Path, keep: impl FnMut(&str) -> bool) -> std::io::Result<Vec<Shown>> {
    let mut file = std::fs::File::open(path)?;
    let len = file.seek(SeekFrom::End(0))?;
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)))?;
    let lines = BufReader::with_capacity(1 << 16, file).split(b'\n');
    let lines = lines.map_while(Result::ok).filter(|l| l.len() <= MAX_ROW);
    let project = path.parent().and_then(Path::file_name);
    let project = project.map(|p| p.to_string_lossy().into_owned());
    Ok(shown(
        project.as_deref(),
        lines.map(|l| String::from_utf8_lossy(&l).into_owned()),
        keep,
    ))
}

/// Whether `cwd` is in the checkout, or a worktree of it, that Claude Code's `project` folder is
/// named after. By the checkout's name: a session that was moved has rows from another home.
fn at_home(project: &str, cwd: &str) -> bool {
    const TREES: &str = "/.claude/worktrees/";
    let plain = |t: &str| t.replace(|c: char| !c.is_ascii_alphanumeric(), "-");
    let top = |t: &str, trees: &str| t.split(trees).next().unwrap_or_default().to_owned();
    let root = top(cwd, TREES);
    let name = format!("-{}", plain(root.rsplit('/').next().unwrap_or_default()));
    name.len() > 1 && top(project, &plain(TREES)).ends_with(&name)
}

/// What the transcript lines `rows` show, of a session of `project` ([`at_home`]).
fn shown(
    project: Option<&str>,
    rows: impl Iterator<Item = String>,
    mut keep: impl FnMut(&str) -> bool,
) -> Vec<Shown> {
    let (mut linked, mut made) = (Vec::new(), Vec::new());
    let mut used: Vec<u64> = Vec::new();
    let mut typed = Vec::new();
    let mut cwd = String::new();
    for line in rows {
        // Most rows are what tools gave back.
        let asks = line.contains("https://") && !line.contains("\"tool_result\"");
        if !asks && !line.contains("\"assistant\"") {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if row.get("isSidechain").and_then(Value::as_bool) == Some(true)
            || (row.get("uuid").and_then(Value::as_str)).is_some_and(|u| !keep(u))
        {
            continue;
        }
        if row.get("type").and_then(Value::as_str) != Some("assistant") {
            if asks {
                add(&mut typed, issues_typed(&line), None, looks::TYPED);
            }
            continue;
        }
        if let Some(dir) = row.get("cwd").and_then(Value::as_str) {
            dir.clone_into(&mut cwd);
        }
        let at = written_at(&row);
        let content = row.pointer("/message/content").and_then(Value::as_array);
        for c in content.into_iter().flatten() {
            let of = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or_default();
            match of("type") {
                "text" => add(&mut linked, links(of("text"), &cwd), at, "message"),
                "tool_use" if of("name") == "AskUserQuestion" => {
                    let input = c.get("input").unwrap_or(&Value::Null);
                    // Each by itself: code that one leaves open hides nothing in the next.
                    let mut found: Vec<(Look, String)> = Vec::new();
                    strings(input, &mut |s| {
                        for (l, said) in links(s, &cwd) {
                            if !found.iter().any(|(o, _)| o.target == l.target) {
                                found.push((l, said));
                            }
                        }
                    });
                    add(&mut linked, found, at, "dialog");
                }
                "tool_use" => {
                    let input = c.get("input").unwrap_or(&Value::Null);
                    let (found, from) = match of("name") {
                        n if WRITERS.contains(&n) => (written(input, &cwd), "made"),
                        n if SENDERS.contains(&n) => (sent(input, &cwd), "sent"),
                        "Bash" => {
                            let command = input.get("command").and_then(Value::as_str);
                            let command = command.filter(|c| c.len() <= MAX_COMMAND);
                            let (files, numbers) = ran(command.unwrap_or_default(), &cwd);
                            // In another repository's folder they are that one's.
                            if project.is_some_and(|p| at_home(p, &cwd)) {
                                used.extend(numbers);
                            }
                            (files, "made")
                        }
                        _ => continue,
                    };
                    let found = found.into_iter().map(|l| (l, String::new())).collect();
                    add(&mut made, found, at, from);
                }
                _ => {}
            }
        }
    }
    newest(&mut linked, MAX_LINKED);
    newest(&mut made, MAX_MADE);
    linked.append(&mut made);
    linked.sort_by_key(|s| s.at);
    used.reverse();
    let mut seen = std::collections::HashSet::new();
    used.retain(|n| seen.insert(*n));
    linked.extend(used.into_iter().take(MAX_USED).map(|n| Shown {
        target: format!("#{n}"),
        from: "used".into(),
        ..Shown::default()
    }));
    newest(&mut typed, MAX_TYPED);
    linked.append(&mut typed);
    linked
}

/// The issues' pages that the owner typed the address of, where the transcript row `row` is theirs.
fn issues_typed(row: &str) -> Vec<(Look, String)> {
    let text = typed(row).unwrap_or_default();
    // Quoted: the session's words.
    let own = |l: &&str| !l.trim_start().starts_with('>') && !l.starts_with("You asked: \"");
    let all = text.lines().filter(own).flat_map(|l| links(l, ""));
    // Only the address: what they called it and the line are their own words.
    let all = all.map(|(l, _)| (Look::new(String::new(), l.target), String::new()));
    all.filter(|(l, _)| looks::is_issue(&l.target)).collect()
}

/// What the owner typed, where the transcript row `row` is that; not what pooltime wrote for them,
/// nor a suggested reply they accepted.
fn typed(row: &str) -> Option<String> {
    let e = owners(row).filter(|e| e.is_prompt() && !is_command(e))?;
    let mut lines = Vec::new();
    for b in &e.blocks {
        match b {
            // Not all of it is here.
            Block::Text {
                truncated: true, ..
            } => return None,
            Block::Text { text, .. } => lines.push(text.as_str()),
            _ => {}
        }
    }
    let text = lines.join("\n");
    (!is_pooltimes(&text)).then_some(text)
}

/// The message that the transcript row `row` is, where Claude Code marks it as typed by a person in
/// the session itself: also a slash command, as the row has it, and one of pictures alone.
pub(super) fn owners(row: &str) -> Option<TranscriptEntry> {
    let e = transcript::entry(row, 0, None)?;
    let source = matches!(e.prompt_source.as_deref(), Some("typed" | "queued"));
    let typed = e.queued || source || e.prompt_source.is_none() && is_command(&e);
    let human = e.role == "user" && e.origin.as_deref() == Some("human");
    (human && typed && !e.meta && !e.compact_summary).then_some(e)
}

/// Whether it is the row of a slash command, which has no source.
fn is_command(e: &TranscriptEntry) -> bool {
    let is = |t: &str| t.starts_with("<command-name>") || t.starts_with("<command-message>");
    matches!(e.blocks.first(), Some(Block::Text { text, .. }) if is(text.trim_start()))
}

/// The links of a message, and the files it names by a path from the session's folder, each with
/// the line it stands in.
pub(super) fn links(text: &str, cwd: &str) -> Vec<(Look, String)> {
    let text = redact(text);
    let mut out: Vec<(Look, String)> = Vec::new();
    let mut code = false;
    for line in text.lines() {
        let start = line.trim_start();
        if start.starts_with("```") || start.starts_with("~~~") {
            code = !code;
            continue;
        }
        let mut here = if code {
            Vec::new()
        } else {
            looks::looks(line, cwd)
        };
        for path in paths_in_text(line) {
            // A folder is what is in it ([`check`]).
            if path.ends_with('/') && path.len() > 2 && !line.contains(&format!("]({path}")) {
                named(&format!("{path}{INSIDE}"), cwd, &mut here);
            }
            let from_here = !path.starts_with(['/', '~']) && path.contains('/') && is_file(&path);
            // A name in a longer address is no file here.
            if from_here && !line.contains(&format!("/{path}")) {
                named(&path, cwd, &mut here);
            }
        }
        if here.is_empty() {
            continue;
        }
        let said = without_addresses(line);
        for l in here {
            if !out.iter().any(|(o, _)| o.target == l.target) {
                out.push((l, said.clone()));
            }
        }
    }
    out
}

/// `line` with each markdown link as its label, cut.
fn without_addresses(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(at) = rest.find("](") {
        out.push_str(&rest[..at]);
        out.push(' ');
        rest = &rest[at + 2..];
        rest = rest.find(')').map_or("", |end| &rest[end + 1..]);
    }
    out.push_str(rest);
    out.truncate(out.floor_char_boundary(MAX_SAID));
    out
}

/// `path` as a link would name it, unless `out` has it.
fn named(path: &str, cwd: &str, out: &mut Vec<Look>) {
    let label = path.rsplit('/').next().unwrap_or(path);
    let found = looks::looks(&format!("[{label}](<{path}>)"), cwd);
    out.extend(
        found
            .into_iter()
            .find(|l| !out.iter().any(|o| o.target == l.target)),
    );
}

/// The file to look at that an editing tool's `input` says it writes.
fn written(input: &Value, cwd: &str) -> Vec<Look> {
    let mut out = Vec::new();
    let path = ["file_path", "notebook_path"]
        .iter()
        .find_map(|k| input.get(k)?.as_str());
    if let Some(p) = path.filter(|p| is_file(p)) {
        named(&redact(p), cwd, &mut out);
    }
    out
}

/// The files a tool gives the owner.
fn sent(input: &Value, cwd: &str) -> Vec<Look> {
    let mut out = Vec::new();
    strings(input, &mut |s| {
        if is_file(s) && !s.contains('\n') {
            named(&redact(s), cwd, &mut out);
        }
    });
    out
}

/// The pictures that the tool call `c`, made in `cwd`, draws (`made`), gives the owner (`sent`) or looks at
/// (`seen`). One that it downloads is none of these.
pub(super) fn pictures(c: &Value, cwd: &str) -> Vec<(Look, &'static str)> {
    let input = c.get("input").unwrap_or(&Value::Null);
    let (mut found, from) = match c.get("name").and_then(Value::as_str).unwrap_or_default() {
        n if WRITERS.contains(&n) => (written(input, cwd), "made"),
        n if SENDERS.contains(&n) => (sent(input, cwd), "sent"),
        "Read" => (written(input, cwd), "seen"),
        "Bash" => {
            let command = input.get("command").and_then(Value::as_str);
            let command = command.filter(|c| c.len() <= MAX_COMMAND);
            let command = command.unwrap_or_default();
            let fetched = commands(command).into_iter();
            let fetched = fetched.filter(|w| matches!(w[0].as_str(), "curl" | "wget"));
            let fetched: Vec<String> = fetched.flatten().collect();
            let mut files = ran(command, cwd).0;
            files.retain(|l| !fetched.iter().any(|w| is_file(w) && l.target.ends_with(w)));
            (files, "made")
        }
        _ => return Vec::new(),
    };
    found.retain(|l| looks::is_picture(&l.target));
    found.into_iter().map(|l| (l, from)).collect()
}

/// The files to look at that the shell `command` writes, as far as it says so (`> a.png`,
/// `-o a.png`, `--screenshot=a.png`, the last name of a `cp` or `mv`), and the issues and pull
/// requests of the folder's own repository it names to `gh`.
fn ran(command: &str, cwd: &str) -> (Vec<Look>, Vec<u64>) {
    let (mut out, mut used) = (Vec::new(), Vec::new());
    let mut dir = Some(cwd.to_owned());
    for words in commands(command) {
        let mut put = |path: &str| {
            let whole = path.starts_with(['/', '~']);
            let fine = is_file(path) && !path.contains(['*', '$', '{', '?']);
            if let Some(d) = dir.as_deref().or(whole.then_some("")).filter(|_| fine) {
                named(&redact(path), d, &mut out);
            }
        };
        let word = |n: usize| words.get(n).map(String::as_str);
        for (n, w) in words.iter().enumerate() {
            let next = || word(n + 1).filter(|w| !w.starts_with('-'));
            let to = match w.as_str() {
                ">" | "-o" | "--output" | "--out" | "--outfile" | "--screenshot" => next(),
                w => [
                    "--output=",
                    "--out=",
                    "--outfile=",
                    "--screenshot=",
                    "--print-to-pdf=",
                ]
                .iter()
                .find_map(|o| w.strip_prefix(o)),
            };
            to.into_iter().for_each(&mut put);
        }
        let args: Vec<&str> = words[1..]
            .iter()
            .take_while(|w| *w != ">")
            .map(String::as_str)
            .filter(|w| !w.starts_with('-'))
            .collect();
        match (words[0].as_str(), args.as_slice()) {
            ("cp" | "mv", [from @ .., to]) if !from.is_empty() => {
                put(to);
                if to.ends_with('/') {
                    let name = |f: &&str| f.rsplit('/').next().map(|n| format!("{to}{n}"));
                    from.iter().filter_map(name).for_each(|p| put(&p));
                }
            }
            ("cd", [to]) => {
                dir = match (to, &dir) {
                    (to, _) if to.contains(['$', '`', '~']) && !to.starts_with("~/") => None,
                    (to, _) if to.starts_with(['/', '~']) => Some((*to).to_owned()),
                    (to, _) if to.contains("..") => None,
                    (to, Some(d)) => Some(format!("{d}/{to}")),
                    _ => None,
                }
            }
            // With no folder change the repository is the session's.
            ("gh", ["issue" | "pr", _, number, ..]) if dir.as_deref() == Some(cwd) => {
                let elsewhere = words
                    .iter()
                    .any(|w| w.starts_with("-R") || w.starts_with("--repo"));
                used.extend(
                    number
                        .trim_start_matches('#')
                        .parse::<u64>()
                        .ok()
                        .filter(|_| !elsewhere),
                );
            }
            _ => {}
        }
    }
    (out, used)
}

/// The words of each simple command in the shell text `script`, `>` a word of its own; what
/// stands in a here-document is no command.
fn commands(script: &str) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = vec![Vec::new()];
    let mut word: Option<String> = None;
    let mut quote: Option<char> = None;
    let mut until: Option<String> = None;
    for line in script.split_inclusive('\n') {
        if let Some(end) = &until {
            if line.trim() == end {
                until = None;
            }
            continue;
        }
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            if let Some(q) = quote {
                match c {
                    c if c == q => quote = None,
                    '\\' if q == '"' => word.get_or_insert_default().extend(chars.next()),
                    c => word.get_or_insert_default().push(c),
                }
                continue;
            }
            match c {
                '\'' | '"' => {
                    quote = Some(c);
                    word.get_or_insert_default();
                }
                '\\' if chars.peek() == Some(&'\n') => {
                    chars.next();
                }
                '\\' => word.get_or_insert_default().extend(chars.next()),
                '<' if chars.peek() == Some(&'<') && until.is_none() => {
                    let rest: String = chars.clone().skip(1).collect();
                    // `<<<` is a word, not a document.
                    if !rest.starts_with('<') {
                        let end = rest.trim_start_matches(['-', ' ']);
                        let end = end.split([' ', '\n', ';', '|', '&', ')', '>']).next();
                        until = end.map(|e| e.trim_matches(['\'', '"', '\\']).to_owned());
                        until = until.filter(|e| !e.is_empty());
                    }
                    chars.next();
                }
                '>' => {
                    // `2>` and `>&2` go to no file of the owner's.
                    let mark = word.take();
                    let errors = mark.as_deref() == Some("2");
                    if let Some(w) = mark.filter(|w| !matches!(w.as_str(), "1" | "2" | "&")) {
                        out.last_mut().expect("one").push(w);
                    }
                    if chars.peek() == Some(&'>') {
                        chars.next();
                    }
                    let mark = if errors { "2>" } else { ">" };
                    out.last_mut().expect("one").push(mark.into());
                }
                ' ' | '\t' | '\n' | ';' | '|' | '&' | '(' | ')' => {
                    out.last_mut().expect("one").extend(word.take());
                    if !matches!(c, ' ' | '\t') {
                        out.push(Vec::new());
                    }
                }
                '#' if word.is_none() => break,
                c => word.get_or_insert_default().push(c),
            }
        }
        // A comment took the line's end with it.
        if quote.is_none() && !line.ends_with("\\\n") {
            out.last_mut().expect("one").extend(word.take());
            out.push(Vec::new());
        }
    }
    out.last_mut().expect("one").extend(word);
    out.retain(|w| !w.is_empty());
    out
}

fn strings(v: &Value, f: &mut impl FnMut(&str)) {
    match v {
        Value::String(s) => f(s),
        Value::Array(a) => a.iter().for_each(|v| strings(v, f)),
        Value::Object(o) => o.values().for_each(|v| strings(v, f)),
        _ => {}
    }
}

fn add(to: &mut Vec<Shown>, found: Vec<(Look, String)>, at: Option<u64>, from: &str) {
    to.extend(found.into_iter().map(|(l, said)| Shown {
        label: l.label,
        target: l.target,
        at,
        from: from.to_owned(),
        said,
        ..Shown::default()
    }));
}

/// The last `most` of `list`, of what a tool made more than once the last time only.
fn newest(list: &mut Vec<Shown>, most: usize) {
    let mut kept: Vec<Shown> = Vec::new();
    while let Some(s) = list.pop() {
        if kept.len() == most {
            break;
        }
        let again = |k: &Shown| k.target == s.target && (k.at == s.at || s.from == "made");
        if !kept.iter().any(again) {
            kept.push(s);
        }
    }
    kept.reverse();
    *list = kept;
}

/// What stands in the way of opening a file.
pub fn wont(path: &Path, refused: &str) -> &'static str {
    if path.is_dir() {
        "folder"
    } else if !path.exists() {
        "gone"
    } else if refused.contains("the limit is") {
        "big"
    } else {
        "refused"
    }
}

/// Whether something on the way to `path` is in a folder macOS guards: opening it may make the
/// machine ask whoever sits there, and wait. Found without going into such a folder.
pub fn guarded(path: &Path, home: Option<&Path>) -> bool {
    use crate::fleet::agent::files::privacy_folder;
    let mut path = path.to_path_buf();
    for _ in 0..16 {
        if privacy_folder(&path, home).is_some() {
            return true;
        }
        // The first link on the way, followed by hand.
        let mut at = std::path::PathBuf::new();
        let mut parts = path.components();
        let mut next = None;
        while let Some(c) = parts.next() {
            at.push(c);
            if let Ok(to) = std::fs::read_link(&at) {
                at.pop();
                next = Some(at.join(to).join(parts.as_path()));
                break;
            }
        }
        let Some(to) = next else {
            return false;
        };
        path = plain_path(&to);
    }
    true
}

/// `path` without `.` and `..`.
fn plain_path(path: &Path) -> std::path::PathBuf {
    let mut out = std::path::PathBuf::new();
    for c in path.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// Look for each of `shown` where `read` opens files (it fails with the reason): one that doesn't
/// open says why, and a made one that doesn't, or that is older than what is said to have made it,
/// is left out. What is in a folder macOS guards is not touched ([`Shown::unchecked`]).
pub fn check(
    shown: &mut Vec<Shown>,
    home: Option<&Path>,
    mut read: impl FnMut(&str) -> Result<(), String>,
) {
    use crate::fleet::agent::files::{expand_tilde, GUARDED};
    let mut out = Vec::with_capacity(shown.len());
    for mut s in shown.drain(..) {
        let dir = s.target.strip_suffix(INSIDE).map(str::to_owned);
        let file = !s.target.contains("://") && s.from != "used";
        let path = expand_tilde(dir.as_deref().unwrap_or(&s.target), home);
        s.unchecked = file && guarded(&path, home);
        match dir {
            Some(_) if s.unchecked => {}
            Some(dir) => out.extend(inside(&dir, &s, home)),
            None => out.push(s),
        }
    }
    *shown = out;
    type Found = (Option<String>, Option<String>);
    let mut seen: std::collections::HashMap<String, Found> = Default::default();
    let files = |s: &&mut Shown| !s.target.contains("://") && s.from != "used" && !s.unchecked;
    for s in shown.iter_mut().filter(files) {
        let (found, to) = seen.entry(s.target.clone()).or_insert_with(|| {
            let path = expand_tilde(&s.target, home);
            let Err(why) = read(&s.target) else {
                return (None, None);
            };
            let why = match why.as_str() {
                GUARDED => why,
                _ => wont(&path, &why).to_owned(),
            };
            let root = looks::in_checkout(&s.target).filter(|_| why == "gone");
            let root = root.filter(|t| !guarded(&expand_tilde(t, home), home));
            match root.filter(|t| read(t).is_ok()) {
                Some(root) => (None, Some(root)),
                None => (Some(why), None),
            }
        });
        if let Some(to) = to
            .as_ref()
            .filter(|_| s.from == "message" || s.from == "dialog")
        {
            // It is not in the worktree, but in the checkout that is of.
            (s.target, s.unchecked) = (to.clone(), false);
            continue;
        }
        if to.is_some() {
            (s.wont, s.unchecked) = (Some("gone".into()), false);
            continue;
        }
        s.unchecked = found.as_deref() == Some(GUARDED);
        s.wont = found.clone().filter(|_| !s.unchecked);
    }
    shown.retain(|s| match s.from.as_str() {
        "made" => {
            let path = expand_tilde(&s.target, home);
            let time = || std::fs::metadata(&path).ok()?.modified().ok();
            let new = || {
                let at = time()?.duration_since(std::time::UNIX_EPOCH).ok()?;
                Some(at.as_millis() as u64 + SKEW >= s.at?)
            };
            s.wont.is_none() && !s.unchecked && new() == Some(true)
        }
        "sent" => s.wont.is_none(),
        _ => true,
    });
}

/// `shown` where nobody looked whether it opens: without the folders, which only looking lists.
pub fn not_looked_at(mut shown: Vec<Shown>) -> Vec<Shown> {
    shown.retain(|s| !s.target.ends_with(INSIDE) && s.from != "made");
    for s in &mut shown {
        s.unchecked = !s.target.contains("://") && s.from != "used";
    }
    shown
}

/// A file of the session's folder `cwd` that isn't there, but on the default branch of its `repo`,
/// is linked to on GitHub.
pub fn else_on_github(shown: &mut [Shown], cwd: &Path, repo: &str) {
    let home = crate::config::home_dir();
    for s in shown
        .iter_mut()
        .filter(|s| s.wont.as_deref() == Some("gone"))
    {
        let path = crate::fleet::agent::files::expand_tilde(&s.target, home.as_deref());
        let Ok(rel) = path.strip_prefix(cwd) else {
            continue;
        };
        if guarded(cwd, home.as_deref()) {
            return;
        }
        if let Some(link) = on_github(cwd, rel, repo) {
            (s.target, s.wont) = (link, None);
        }
    }
}

/// Where `rel` (from `cwd`, else from the top of its repository) is on GitHub, when the default
/// branch of `repo` has it as far as this checkout knows.
fn on_github(cwd: &Path, rel: &Path, repo: &str) -> Option<String> {
    if repo.is_empty() || !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return None;
    }
    let head = git_out(cwd, &["rev-parse", "--abbrev-ref", "origin/HEAD"])?;
    let branch = head.trim().strip_prefix("origin/")?.to_owned();
    let inside = git_out(cwd, &["rev-parse", "--show-prefix"])?;
    let rel = rel.to_string_lossy();
    let has = |p: &String| git_out(cwd, &["cat-file", "-e", &format!("origin/HEAD:{p}")]).is_some();
    let either = [format!("{}{rel}", inside.trim()), rel.into_owned()];
    let path = either.into_iter().find(has)?;
    let parts: Vec<String> = path.split('/').map(crate::cli::client::seg).collect();
    Some(format!(
        "https://github.com/{repo}/blob/{branch}/{}",
        parts.join("/")
    ))
}

/// The files to look at in the folder `dir` a message names: the page made to show them, else
/// each by its name.
fn inside(dir: &str, s: &Shown, home: Option<&Path>) -> Vec<Shown> {
    let path = crate::fleet::agent::files::expand_tilde(dir, home);
    let names = std::fs::read_dir(&path).into_iter().flatten().flatten();
    let names = names
        .take(1000)
        .map(|e| e.file_name().to_string_lossy().into_owned());
    let mut names: Vec<String> = names
        .filter(|n| is_file(n) && !n.starts_with('.'))
        .collect();
    names.sort();
    if let Some(front) = FRONT.iter().find(|f| names.iter().any(|n| n == *f)) {
        names = vec![(*front).to_owned()];
    } else if names.iter().any(|n| !n.ends_with(".md")) {
        names.retain(|n| !n.ends_with(".md"));
    }
    names.truncate(MAX_INSIDE);
    let one = |n: String| Shown {
        target: format!("{dir}{n}"),
        label: n,
        ..s.clone()
    };
    names.into_iter().map(one).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(at: &str, content: Value) -> String {
        json!({"type": "assistant", "timestamp": at, "cwd": "/w/app",
               "message": {"content": content}})
        .to_string()
    }

    fn typed(text: &str) -> Value {
        json!({"type": "user", "uuid": "u1", "origin": {"kind": "human"},
               "promptSource": "typed", "message": {"role": "user", "content": text}})
    }

    /// An issue's address that the owner typed is kept, in the first message too; not what others wrote
    /// as if they did, what the owner only quotes, or other links. A tracker's own tools say nothing.
    #[test]
    fn an_issues_address_that_the_owner_typed_is_kept() {
        let page = |ws: &str| format!("https://linear.app/{ws}/issue/ABC-1/title");
        let typed_of = |rows: Vec<String>| {
            let got = shown(None, rows.into_iter(), |u| u != "gone").into_iter();
            let got = got.filter(|s| !["message", "dialog"].contains(&s.from.as_str()));
            got.inspect(|s| assert_eq!(s.said, ""))
                .map(|s| (s.target, s.from))
                .collect::<Vec<_>>()
        };
        let hi = || says("2026-01-01T10:00:00Z", "Hi");
        let mine = [(page("mine"), "typed".to_owned())];
        let text = format!("Do {}, as in https://example.com/a.", page("mine"));
        let queued = json!({"type": "attachment", "uuid": "u3", "attachment": {
            "type": "queued_command", "commandMode": "prompt", "origin": {"kind": "human"},
            "prompt": text}});
        assert_eq!(typed_of(vec![typed(&text).to_string(), hi()]), mine);
        assert_eq!(typed_of(vec![hi(), queued.to_string()]), mine);
        // Nothing else of theirs goes with it.
        let words = format!(
            "My secret plan: [my private words]({}) are mine",
            page("mine")
        );
        let got = shown(None, [typed(&words).to_string()].into_iter(), |_| true);
        let only = Shown {
            target: page("mine"),
            from: "typed".into(),
            ..Shown::default()
        };
        assert_eq!(got, [only]);
        let with = |k: &str, v: Value| {
            let mut row = typed(&text);
            row[k] = v;
            row.to_string()
        };
        let calls = json!([{"type": "tool_use", "id": "a", "name": "mcp__linear__get_issue",
                            "input": {}}]);
        let issue = json!({"identifier": "ABC-1", "url": page("shop")}).to_string();
        let gave = json!([{"type": "tool_result", "tool_use_id": "a",
                           "content": [{"type": "text", "text": issue}]}]);
        for row in [
            with("origin", json!({"kind": "peer"})),
            with("origin", Value::Null),
            with("promptSource", json!("suggestion_accepted")),
            with("isSidechain", json!(true)),
            with("uuid", json!("gone")),
            typed(&format!("[pooltime] {text}")).to_string(),
            // Too long to be here whole.
            typed(&format!("{text}\n{}", "and more ".repeat(5000))).to_string(),
            typed(&format!("> {text}\n\nNo")).to_string(),
            typed(&format!("You asked: \"{text}\"\n\nYes")).to_string(),
            says("2026-01-01T10:00:00Z", &text),
            json!({"type": "user", "uuid": "u2", "message": {"content": gave}}).to_string(),
        ] {
            let rows = vec![row_of(&calls), row.clone()];
            assert_eq!(typed_of(rows), [], "{row}");
        }
    }

    fn row_of(content: &Value) -> String {
        row("2026-01-01T10:00:00Z", content.clone())
    }

    fn says(at: &str, text: &str) -> String {
        row(at, json!([{"type": "text", "text": text}]))
    }

    fn uses(at: &str, name: &str, input: Value) -> String {
        row(
            at,
            json!([{"type": "tool_use", "id": "t", "name": name, "input": input}]),
        )
    }

    fn told(s: &Shown) -> (&str, &str) {
        (&s.target, &s.from)
    }

    #[test]
    fn a_document_that_is_only_on_github_is_linked_to_there() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().canonicalize().unwrap();
        let git = |args: &[&str]| {
            let id = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
            let all: Vec<&str> = id.iter().chain(args).copied().collect();
            assert!(crate::fleet::git::git_out(&dir, &all).is_some(), "{args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("a.md"), "x").unwrap();
        std::fs::create_dir(dir.join("web")).unwrap();
        std::fs::write(dir.join("web/c.md"), "x").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "x"]);
        git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        let head = "refs/remotes/origin/HEAD";
        git(&["symbolic-ref", head, "refs/remotes/origin/main"]);
        let one = |name: &str| Shown {
            target: dir.join(name).to_string_lossy().into_owned(),
            wont: Some("gone".into()),
            ..Shown::default()
        };
        let mut all = vec![one("a.md"), one("b.md")];
        else_on_github(&mut all, &dir, "o/shop");
        assert_eq!(all[0].target, "https://github.com/o/shop/blob/main/a.md");
        assert_eq!((&all[0].wont, all[1].wont.is_some()), (&None, true));
        // From a folder of the repository: a path from there, else from its top.
        let link = |rel: &str| on_github(&dir.join("web"), Path::new(rel), "o/shop");
        let to = |path: &str| Some(format!("https://github.com/o/shop/blob/main/{path}"));
        assert_eq!(link("c.md"), to("web/c.md"));
        assert_eq!(link("a.md"), to("a.md"));
        assert_eq!(link("../a.md"), None);
    }

    #[test]
    fn links_are_found_across_the_owners_messages() {
        let human = json!({"type": "user", "origin": {"kind": "human"},
            "message": {"content": [{"type": "text", "text": "[x](/w/mine.png)"}]}});
        let text = [
            uses(
                "2026-12-01T10:00:00Z",
                "Write",
                json!({"file_path": "/w/app/a.html", "content": "x"}),
            ),
            uses(
                "2026-12-01T10:01:00Z",
                "Bash",
                json!({"command": "cd /w/shots && draw > b.png"}),
            ),
            uses(
                "2026-12-01T10:02:00Z",
                "Read",
                json!({"file_path": "/w/app/read.png"}),
            ),
            says(
                "2026-12-01T10:03:00Z",
                "See [the cart](cart.png) and `docs/ops/shop.md`.",
            ),
            human.to_string(),
            uses(
                "2026-12-01T10:05:00Z",
                "AskUserQuestion",
                json!({"questions": [{
                "question": "Is it right? Pictures: /w/app/c.png",
                "options": [{"label": "Yes", "description": "As on https://example.com/a"}]}]}),
            ),
            uses(
                "2026-12-01T10:06:00Z",
                "SendUserFile",
                json!({"files": ["/w/app/d.pdf"]}),
            ),
        ];
        let got = shown(Some("-w-app"), text.into_iter(), |_| true);
        let got: Vec<_> = got.iter().map(told).collect();
        assert_eq!(
            got,
            [
                ("/w/app/a.html", "made"),
                ("/w/shots/b.png", "made"),
                ("/w/app/cart.png", "message"),
                ("/w/app/docs/ops/shop.md", "message"),
                ("/w/app/c.png", "dialog"),
                ("https://example.com/a", "dialog"),
                ("/w/app/d.pdf", "sent"),
            ]
        );
    }

    #[test]
    fn only_what_a_tool_wrote_is_made() {
        let bash = |c: &str| {
            let rows = [uses("2026-12-01T10:00:00Z", "Bash", json!({"command": c}))];
            let got = shown(Some("-w-app"), rows.into_iter(), |_| true);
            got.iter().map(|s| s.target.clone()).collect::<Vec<_>>()
        };
        for no in [
            "grep -n fill logo.svg",
            "cat docs/x.md",
            "git log -- docs/x.md",
            "echo 'see > a.png'",
            "cat > run.sh <<'E'\ndraw > a.png\nE",
            "draw a.png 2> log.txt",
            "cd $X && draw > a.png",
            "python3 - <<'E'\nopen('a.png')\nE",
            "# draw > a.png",
        ] {
            assert_eq!(bash(no), Vec::<String>::new(), "{no}");
        }
        for (yes, want) in [
            ("draw > a.png", "/w/app/a.png"),
            ("draw >a.png", "/w/app/a.png"),
            (
                "chrome --headless --screenshot=/w/s.png https://example.com",
                "/w/s.png",
            ),
            ("cd shots; convert x.png -o b.png", "/w/app/shots/b.png"),
            (
                "cp /tmp/x.png .scratch/c.png && ls",
                "/w/app/.scratch/c.png",
            ),
            ("mv /tmp/d.png /w/out/", "/w/out/d.png"),
            ("cat > plan.md <<EOF\nx > y.png\nEOF", "/w/app/plan.md"),
        ] {
            assert_eq!(bash(yes), [want], "{yes}");
        }
        // What is in a file, and a message to another agent, is none either.
        let rows = [
            uses(
                "2026-12-01T10:00:00Z",
                "Write",
                json!({"file_path": "/w/a.txt", "content": "/w/b.png"}),
            ),
            uses(
                "2026-12-01T10:00:00Z",
                "SendMessage",
                json!({"to": "x", "message": "/w/c.png"}),
            ),
            uses(
                "2026-12-01T10:00:00Z",
                "mcp__x__upload",
                json!({"path": "/w/d.png"}),
            ),
        ];
        assert_eq!(shown(Some("-w-app"), rows.into_iter(), |_| true), []);
    }

    #[test]
    fn the_numbers_it_worked_with_are_its_repositorys() {
        let c = "gh pr view 88 && gh issue view '#12' --json body; gh pr merge 5 -R o/other; \
                 gh pr list; cd /x && gh pr view 6";
        let rows = [uses("2026-12-01T10:00:00Z", "Bash", json!({"command": c}))];
        let got = shown(Some("-w-app"), rows.into_iter(), |_| true);
        let got: Vec<_> = got.iter().map(told).collect();
        assert_eq!(got, [("#12", "used"), ("#88", "used")]);
    }

    #[test]
    fn numbers_used_in_another_repositorys_folder_are_not_the_sessions() {
        let used = |project: &str, cwd: &str| {
            let row = json!({"type": "assistant", "cwd": cwd, "message": {"content": [
                {"type": "tool_use", "name": "Bash", "input": {"command": "gh pr view 36"}}]}});
            !shown(Some(project), [row.to_string()].into_iter(), |_| true).is_empty()
        };
        let shop = "-home-me-git-my-shop";
        assert!(used(shop, "/home/me/git/my.shop"));
        assert!(used(shop, "/home/me/git/my.shop/.claude/worktrees/a"));
        let tree = "-home-me-git-my-shop--claude-worktrees-a";
        assert!(used(tree, "/Users/other/git/my.shop"), "moved here");
        for other in [
            "/home/me/git/infra",
            "/home/me/git/my.shop/vendor/x",
            "/",
            "",
        ] {
            assert!(!used(shop, other), "{other}");
            assert!(!used(tree, other), "{other}");
        }
    }

    #[test]
    fn a_file_older_than_what_made_it_was_only_read() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("a.png").to_string_lossy().into_owned();
        std::fs::write(&path, "x").unwrap();
        let now = crate::util::now_ms();
        for (at, stays) in [(now - 60_000, true), (now + 60_000, false)] {
            let mut all = vec![Shown {
                target: path.clone(),
                from: "made".into(),
                at: Some(at),
                ..Shown::default()
            }];
            check(&mut all, None, |_| Ok(()));
            assert_eq!(all.len(), usize::from(stays));
        }
    }

    /// A folder macOS guards is not gone into: opening it may leave the machine asking someone.
    #[test]
    fn a_guarded_folder_is_never_touched() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().canonicalize().unwrap();
        std::fs::create_dir_all(home.join("Desktop/shots")).unwrap();
        std::fs::create_dir(home.join("app")).unwrap();
        std::os::unix::fs::symlink("../Desktop/shots", home.join("app/shots")).unwrap();
        let of = |target: &str| Shown {
            target: target.into(),
            from: "message".into(),
            at: Some(1),
            ..Shown::default()
        };
        let mut all = vec![
            of("~/Desktop/a.png"),
            of("~/app/shots/b.png"),
            of("~/Desktop/shots/*.html"),
            of("~/app/c.png"),
        ];
        let mut asked = Vec::new();
        check(&mut all, Some(&home), |p| {
            asked.push(p.to_owned());
            Err("no".into())
        });
        assert_eq!(asked, ["~/app/c.png"]);
        let got: Vec<_> = all
            .iter()
            .map(|s| (&*s.target, s.unchecked, s.wont.is_some()))
            .collect();
        let want = [
            ("~/Desktop/a.png", true, false),
            ("~/app/shots/b.png", true, false),
            ("~/app/c.png", false, true),
        ];
        assert_eq!(got, want);
        // Nor for a file that is not in the worktree, but may be in its checkout.
        let tree = home.join("app/.claude/worktrees/t");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(home.join("Desktop/shots/d.png"), "x").unwrap();
        let mut all = vec![of("~/app/.claude/worktrees/t/shots/d.png")];
        let mut asked = Vec::new();
        check(&mut all, Some(&home), |p| {
            asked.push(p.to_owned());
            match p.contains("/worktrees/") {
                true => Err("no".into()),
                false => Ok(()),
            }
        });
        assert_eq!(asked, ["~/app/.claude/worktrees/t/shots/d.png"]);
        assert_eq!(all[0].wont.as_deref(), Some("gone"));
        assert_eq!(all[0].target, "~/app/.claude/worktrees/t/shots/d.png");
        // One the session wrote elsewhere, in such a folder: known only by looking.
        let mut all = vec![of("~/app/c.png")];
        check(&mut all, Some(&home), |_| {
            Err(crate::fleet::agent::files::GUARDED.into())
        });
        assert!(all[0].unchecked && all[0].wont.is_none());
        // With no time to look, no name that stands for a folder is left.
        let left = not_looked_at(vec![of("~/x/*.html"), of("~/x/a.png")]);
        assert_eq!(left.len(), 1);
    }

    #[test]
    fn a_file_made_again_is_there_once_and_the_newest_stay() {
        let at = |n: usize| format!("2026-12-01T10:{n:02}:00Z");
        let mut rows: Vec<String> = (0..40)
            .map(|n| uses(&at(n), "Write", json!({"file_path": format!("/w/{n}.md")})))
            .collect();
        rows.push(uses(&at(41), "Write", json!({"file_path": "/w/39.md"})));
        let got = shown(Some("-w-app"), rows.into_iter(), |_| true);
        assert_eq!(got.len(), MAX_MADE);
        assert_eq!(got.last().unwrap().target, "/w/39.md");
        assert_eq!(got.iter().filter(|s| s.target == "/w/39.md").count(), 1);
    }

    /// A path is from the session's folder first: from the checkout its worktree is of only where it
    /// is not in the worktree.
    #[test]
    fn a_file_that_is_not_in_the_worktree_is_looked_for_in_its_checkout() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let tree = root.join(".claude/worktrees/badges");
        std::fs::create_dir_all(tree.join("docs")).unwrap();
        std::fs::create_dir(root.join("docs")).unwrap();
        for f in ["docs/both.svg", "docs/old.svg", "docs/no.svg"] {
            std::fs::write(root.join(f), "x").unwrap();
        }
        std::fs::write(tree.join("docs/both.svg"), "x").unwrap();
        let of = |name: &str, from: &str| Shown {
            target: tree.join("docs").join(name).to_string_lossy().into_owned(),
            from: from.into(),
            ..Shown::default()
        };
        let mut all = vec![
            of("both.svg", "message"),
            of("old.svg", "dialog"),
            of("none.svg", "message"),
            of("no.svg", "message"),
        ];
        check(&mut all, None, |t| {
            let there = Path::new(t).exists() && !t.ends_with("no.svg");
            there.then_some(()).ok_or_else(|| "no".into())
        });
        let got: Vec<_> = (all.iter())
            .map(|s| (Path::new(&s.target).to_path_buf(), s.wont.as_deref()))
            .collect();
        let want = [
            (tree.join("docs/both.svg"), None),
            (root.join("docs/old.svg"), None),
            (tree.join("docs/none.svg"), Some("gone")),
            (tree.join("docs/no.svg"), Some("gone")),
        ];
        assert_eq!(got, want);
    }

    #[test]
    fn what_does_not_open_says_why() {
        let d = tempfile::tempdir().unwrap();
        let p = |n: &str| d.path().join(n).to_string_lossy().into_owned();
        std::fs::write(p("a.png"), "x").unwrap();
        std::fs::write(p("no.png"), "x").unwrap();
        std::fs::create_dir(p("dir.md")).unwrap();
        let of = |target: String, from: &str| Shown {
            target,
            from: from.into(),
            ..Shown::default()
        };
        let mut all = vec![
            of(p("a.png"), "message"),
            of(p("gone.png"), "message"),
            of(p("dir.md"), "message"),
            of(p("no.png"), "message"),
            of(p("gone.png"), "made"),
            of("#12".into(), "used"),
            of("https://example.com".into(), "message"),
        ];
        check(&mut all, None, |t| match t.ends_with("a.png") {
            true => Ok(()),
            false => Err("no".into()),
        });
        let got: Vec<_> = all.iter().map(|s| s.wont.as_deref()).collect();
        let want = [
            None,
            Some("gone"),
            Some("folder"),
            Some("refused"),
            None,
            None,
        ];
        assert_eq!(got, want);
    }
}
