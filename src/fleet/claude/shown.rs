//! What a session showed lately: the links in its messages and dialogs, the files its messages
//! name by a path from its folder, and those its tools made or sent. Read from the end of its
//! transcript, across the owner's messages: a question often says "the drawings" of links several
//! messages earlier. Whether each opens is looked up on this machine ([`check`]).

use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::Path;

use pooltime_plugin::Shown;
use serde_json::Value;

use super::peek::{redact, written_at};
use super::refs::paths_in_text;
use crate::fleet::looks::{self, is_file, Look};

/// The most kept of what messages and dialogs link to, and of what tools made.
const MAX_LINKED: usize = 48;
const MAX_MADE: usize = 24;
/// The longest command looked into for files.
const MAX_COMMAND: usize = 20_000;
/// Stands for the files of a folder, until [`check`].
const INSIDE: &str = "*.html";
/// The most shown of a folder, and the page that shows the rest, where there is one.
const MAX_INSIDE: usize = 12;
const FRONT: &[&str] = &["index.html", "screens.html", "show.html", "README.md"];
/// Tools that only read or look for files.
const READERS: &[&str] = &["Read", "Glob", "Grep", "LS", "Agent", "Task"];

/// How much of a transcript's end is read: more than a peek does, as a few pictures a tool gave
/// back can take all of that.
const TAIL_BYTES: u64 = 48 << 20;
/// A longer row is no message.
const MAX_ROW: usize = 2 << 20;

/// What the session of the transcript at `path` showed, oldest first; `keep` as for
/// [`super::peek::parse_live`].
pub fn read(path: &Path, keep: impl FnMut(&str) -> bool) -> std::io::Result<Vec<Shown>> {
    let mut file = std::fs::File::open(path)?;
    let len = file.seek(SeekFrom::End(0))?;
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)))?;
    let lines = BufReader::with_capacity(1 << 16, file).split(b'\n');
    let lines = lines.map_while(Result::ok).filter(|l| l.len() <= MAX_ROW);
    Ok(shown(
        lines.map(|l| String::from_utf8_lossy(&l).into_owned()),
        keep,
    ))
}

/// What the transcript lines `rows` show.
fn shown(rows: impl Iterator<Item = String>, mut keep: impl FnMut(&str) -> bool) -> Vec<Shown> {
    let (mut linked, mut made) = (Vec::new(), Vec::new());
    let mut cwd = String::new();
    for line in rows {
        // Most rows are what tools gave back.
        if !line.contains("\"assistant\"") {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if row.get("isSidechain").and_then(Value::as_bool) == Some(true)
            || row.get("type").and_then(Value::as_str) != Some("assistant")
            || (row.get("uuid").and_then(Value::as_str)).is_some_and(|u| !keep(u))
        {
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
                    let mut said = String::new();
                    strings(input, &mut |s| {
                        said.push_str(s);
                        said.push('\n');
                    });
                    add(&mut linked, links(&said, &cwd), at, "dialog");
                }
                "tool_use" if !READERS.contains(&of("name")) => {
                    let input = c.get("input").unwrap_or(&Value::Null);
                    let from = if matches!(of("name"), "Bash" | "Write" | "Edit") {
                        "made"
                    } else {
                        "sent"
                    };
                    add(&mut made, files(input, &cwd), at, from);
                }
                _ => {}
            }
        }
    }
    newest(&mut linked, MAX_LINKED);
    newest(&mut made, MAX_MADE);
    linked.append(&mut made);
    linked.sort_by_key(|s| s.at);
    linked
}

/// The links of a message, and the files it names by a path from the session's folder.
fn links(text: &str, cwd: &str) -> Vec<Look> {
    let text = redact(text);
    let mut out = looks::looks(&text, cwd);
    for path in paths_in_text(&text) {
        // A folder is what is in it ([`check`]).
        if path.ends_with('/') && path.len() > 2 && !text.contains(&format!("]({path}")) {
            named(&format!("{path}{INSIDE}"), cwd, &mut out);
        }
        let from_here = !path.starts_with(['/', '~']) && path.contains('/') && is_file(&path);
        // A name in a longer address is no file here.
        if from_here && !text.contains(&format!("/{path}")) {
            named(&path, cwd, &mut out);
        }
    }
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

/// The files to look at that a tool's `input` names.
fn files(input: &Value, cwd: &str) -> Vec<Look> {
    let mut out = Vec::new();
    strings(input, &mut |s| {
        if s.len() > MAX_COMMAND {
            return;
        }
        // Where a command goes first.
        let dir = s
            .strip_prefix("cd ")
            .and_then(|s| s.split([' ', '\n', ';']).next());
        let dir = dir.filter(|d| d.starts_with('/') || d.starts_with("~/"));
        for path in paths_in_text(&redact(s)) {
            if is_file(&path) && !path.contains(['*', '$', '{']) {
                named(&path, dir.unwrap_or(cwd), &mut out);
            }
        }
    });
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

fn add(to: &mut Vec<Shown>, found: Vec<Look>, at: Option<u64>, from: &str) {
    to.extend(found.into_iter().map(|l| Shown {
        label: l.label,
        target: l.target,
        at,
        from: from.to_owned(),
        wont: None,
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

/// Look for each of `shown` where `read` opens files (it fails with the reason): one that doesn't
/// open says why, and a made one that doesn't is left out.
pub fn check(
    shown: &mut Vec<Shown>,
    home: Option<&Path>,
    mut read: impl FnMut(&str) -> Result<(), String>,
) {
    let mut out = Vec::with_capacity(shown.len());
    for s in shown.drain(..) {
        match s.target.strip_suffix(INSIDE) {
            Some(dir) => out.extend(inside(dir, &s, home)),
            None => out.push(s),
        }
    }
    *shown = out;
    let mut seen: std::collections::HashMap<String, Option<String>> = Default::default();
    for s in shown.iter_mut().filter(|s| !s.target.contains("://")) {
        let found = seen.entry(s.target.clone()).or_insert_with(|| {
            let path = crate::fleet::agent::files::expand_tilde(&s.target, home);
            read(&s.target).err().map(|e| wont(&path, &e).to_owned())
        });
        s.wont.clone_from(found);
    }
    shown.retain(|s| s.wont.is_none() || matches!(s.from.as_str(), "message" | "dialog"));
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
        if let Some((link, _)) = super::named::on_github(cwd, rel, repo) {
            (s.target, s.wont) = (link, None);
        }
    }
}

/// The files to look at in the folder `dir` a message names: the page made to show them, else
/// each by its name.
fn inside(dir: &str, s: &Shown, home: Option<&Path>) -> Vec<Shown> {
    let path = crate::fleet::agent::files::expand_tilde(dir, home);
    if crate::fleet::agent::files::privacy_folder(&path, home).is_some() {
        return Vec::new();
    }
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
        let got = shown(text.into_iter(), |_| true);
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
    fn a_file_made_again_is_there_once_and_the_newest_stay() {
        let at = |n: usize| format!("2026-12-01T10:{n:02}:00Z");
        let mut rows: Vec<String> = (0..40)
            .map(|n| uses(&at(n), "Write", json!({"file_path": format!("/w/{n}.md")})))
            .collect();
        rows.push(uses(&at(41), "Write", json!({"file_path": "/w/39.md"})));
        let got = shown(rows.into_iter(), |_| true);
        assert_eq!(got.len(), MAX_MADE);
        assert_eq!(got.last().unwrap().target, "/w/39.md");
        assert_eq!(got.iter().filter(|s| s.target == "/w/39.md").count(), 1);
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
            of("https://example.com".into(), "message"),
        ];
        check(&mut all, None, |t| match t.ends_with("a.png") {
            true => Ok(()),
            false => Err("no".into()),
        });
        let got: Vec<_> = all.iter().map(|s| s.wont.as_deref()).collect();
        let want = [None, Some("gone"), Some("folder"), Some("refused"), None];
        assert_eq!(got, want);
    }
}
