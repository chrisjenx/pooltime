//! Reading the folder of a try-out assistant. Nothing in it is written, run or followed out of it.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{bail, Context};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::{Files, OldNote, OldStage};
use crate::fleet::list::checks::Fact;

/// The most of one file that is read; the history alone may be longer.
const MAX_FILE: u64 = 32 << 20;
const MAX_SCRIPT: u64 = 64 << 10;
/// A look of its collector this long ago says that nothing looks after the files any more.
const RESTS: f64 = 600.0;

/// A folder as it was read.
pub struct Folder {
    pub files: Files,
    /// Its assistant is still at work on it.
    pub at_work: bool,
}

/// Read the files in `dir`; `now` in seconds.
pub fn folder(dir: &Path, now: f64) -> anyhow::Result<Folder> {
    let was = stamps(dir);
    let settings = object(dir, "settings.json")?;
    let list = object(dir, "list.json")?;
    let (Some(settings), Some(list)) = (settings, list) else {
        bail!(
            "{} is no folder of a try-out assistant: it has settings.json and list.json",
            dir.display()
        );
    };
    let text = |k: &str| settings[k].as_str().unwrap_or_default().to_owned();
    let mut unread = Vec::new();
    let stages: Vec<OldStage> = each(&list["stages"], "a stage", &mut unread);
    let scripts = scripts(dir, &stages, &mut unread);
    let (notes, closed_by_owner) = history(dir, &mut unread)?;
    let messages = messages(dir, &mut unread)?;
    let mut questions = any(dir, "questions.json")?;
    for q in questions.as_array_mut().into_iter().flatten() {
        pictures(q);
    }
    let mut rules = any(dir, "rules.json")?;
    let all = rules.as_array_mut().into_iter().flatten();
    for r in all.filter(|r| r.is_object()) {
        r["ended"] = r.get("ended").is_some_and(|e| *e != Value::Null).into();
    }
    let decided = any(dir, "decided.json")?;
    let mut sessions = BTreeMap::new();
    let known = object(dir, "sessions.json")?.unwrap_or_default();
    for s in known["sessions"].as_array().into_iter().flatten() {
        // Of what those sessions said, which is in there too, nothing goes along.
        if let (Some(name), Some(id)) = (s["name"].as_str(), s["id"].as_str()) {
            sessions.insert(name.to_owned(), id.to_owned());
        }
    }
    let files = Files {
        title: text("title"),
        project: text("project"),
        profile: crate::fleet::onboard::profile_id(&text("profile")),
        since: text("since"),
        assistant: text("assistant"),
        stages,
        requests: each(&list["requests"], "a request", &mut unread),
        messages,
        questions: each(&questions, "a question", &mut unread),
        rules: each(&rules, "a rule", &mut unread),
        sessions,
        notes,
        closed_by_owner,
        scripts,
        decisions: decided.as_array().map_or(0, Vec::len),
        unread,
    };
    let beat = object(dir, "beat.json")?.unwrap_or_default();
    let beat = beat["at"].as_f64().unwrap_or(0.0);
    let at_work = settings["on"] == true && now - beat < RESTS;
    if stamps(dir) != was {
        bail!("the files changed while they were read: try again");
    }
    Ok(Folder { files, at_work })
}

fn stamps(dir: &Path) -> Vec<Option<(SystemTime, u64)>> {
    let all = [
        "list.json",
        "messages.jsonl",
        "questions.json",
        "rules.json",
        "history.jsonl",
    ];
    let of = |name: &&str| {
        let m = std::fs::symlink_metadata(dir.join(name)).ok()?;
        Some((m.modified().ok()?, m.len()))
    };
    all.iter().map(of).collect()
}

/// The file `name` in `dir`, `None` when there is none. No link, which could lead anywhere.
fn open(dir: &Path, name: &str, most: u64) -> anyhow::Result<Option<File>> {
    let path: PathBuf = dir.join(name);
    let m = match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        m => m.with_context(|| format!("read {}", path.display()))?,
    };
    if !m.is_file() {
        bail!("{} is no plain file", path.display());
    }
    if m.len() > most {
        bail!("{} is too large", path.display());
    }
    let f = File::open(&path).with_context(|| format!("read {}", path.display()))?;
    Ok(Some(f))
}

/// The JSON in `name`, without its nulls: a field that is null is as good as none.
fn any(dir: &Path, name: &str) -> anyhow::Result<Value> {
    let Some(mut f) = open(dir, name, MAX_FILE)? else {
        return Ok(Value::Null);
    };
    let mut text = Vec::new();
    f.read_to_end(&mut text)
        .with_context(|| format!("read {name}"))?;
    // Never what serde says of it: that can have a piece of the text.
    let v = serde_json::from_str(&String::from_utf8_lossy(&text));
    let Ok(mut v) = v else {
        bail!("{name} is not JSON");
    };
    strip(&mut v);
    Ok(v)
}

fn object(dir: &Path, name: &str) -> anyhow::Result<Option<Value>> {
    match any(dir, name)? {
        Value::Null => Ok(None),
        v if v.is_object() => Ok(Some(v)),
        _ => bail!("{name} is not written as a try-out assistant does"),
    }
}

fn strip(v: &mut Value) {
    match v {
        Value::Object(o) => {
            o.retain(|_, v| !v.is_null());
            o.values_mut().for_each(strip);
        }
        Value::Array(a) => a.iter_mut().for_each(strip),
        _ => {}
    }
}

/// Each of `all` that reads as a `T`. One that doesn't costs no other.
fn each<T: DeserializeOwned>(all: &Value, what: &str, unread: &mut Vec<String>) -> Vec<T> {
    let mut out = Vec::new();
    for v in all.as_array().into_iter().flatten() {
        match serde_json::from_value(v.clone()) {
            Ok(t) => out.push(t),
            Err(_) => {
                let id = v["id"].as_str().or(v["name"].as_str()).unwrap_or("?");
                unread.push(format!("{what} ({id}): it is not written as the others"));
            }
        }
    }
    out
}

/// The whole lines of `name`. One that a crash cut off is counted and skipped.
fn lines(dir: &Path, name: &str, mut each: impl FnMut(Value)) -> anyhow::Result<usize> {
    let Some(f) = open(dir, name, u64::MAX)? else {
        return Ok(0);
    };
    let (mut f, mut line, mut broken) = (BufReader::new(f), Vec::new(), 0);
    loop {
        line.clear();
        let n = (&mut f)
            .take(MAX_FILE)
            .read_until(b'\n', &mut line)
            .with_context(|| format!("read {name}"))?;
        if n == 0 {
            return Ok(broken);
        }
        let text = String::from_utf8_lossy(&line);
        if text.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(&text) {
            Ok(mut v) => {
                strip(&mut v);
                each(v);
            }
            Err(_) => broken += 1,
        }
    }
}

fn broken(n: usize, name: &str, unread: &mut Vec<String>) {
    if n > 0 {
        unread.push(format!("{n} broken in {name}: lines that were cut off"));
    }
}

/// Each message as its last line has it.
fn messages<T: DeserializeOwned>(dir: &Path, unread: &mut Vec<String>) -> anyhow::Result<Vec<T>> {
    const NAME: &str = "messages.jsonl";
    let mut all: Vec<Value> = Vec::new();
    let mut places: BTreeMap<String, usize> = BTreeMap::new();
    let bad = lines(dir, NAME, |v| {
        let Value::Object(new) = v else { return };
        let id = new.get("id").and_then(Value::as_str).unwrap_or_default();
        match places.get(id) {
            Some(i) => {
                if let Some(had) = all[*i].as_object_mut() {
                    had.extend(new);
                }
            }
            None => {
                places.insert(id.to_owned(), all.len());
                all.push(new.into());
            }
        }
    })?;
    broken(bad, NAME, unread);
    Ok(each(&all.into(), "a message", unread))
}

/// What was noted on each request, and those that the owner closed.
#[allow(clippy::type_complexity)]
fn history(
    dir: &Path,
    unread: &mut Vec<String>,
) -> anyhow::Result<(BTreeMap<String, Vec<OldNote>>, Vec<String>)> {
    const NAME: &str = "history.jsonl";
    let mut notes: BTreeMap<String, Vec<OldNote>> = BTreeMap::new();
    let mut closed: BTreeMap<String, bool> = BTreeMap::new();
    let bad = lines(dir, NAME, |v| {
        let Some(id) = v["request"]["id"].as_str() else {
            return;
        };
        match (v["what"].as_str(), v["text"].as_str()) {
            (Some("note"), Some(text)) => notes.entry(id.into()).or_default().push(OldNote {
                at: v["at"].as_f64().unwrap_or(0.0),
                text: text.into(),
            }),
            (Some("closed"), _) => {
                closed.insert(id.into(), v["by"] == "owner");
            }
            _ => {}
        }
    })?;
    broken(bad, NAME, unread);
    let theirs = closed.into_iter().filter(|(_, by)| *by).map(|(r, _)| r);
    Ok((notes, theirs.collect()))
}

/// Put the pictures of question `q` in one place: those of its page, else those that came with it.
fn pictures(q: &mut Value) {
    let items = |v: &Value| {
        let all = v["items"].as_array().cloned().unwrap_or_default();
        (!all.is_empty()).then_some(all)
    };
    let all = items(&q["page"]).or_else(|| items(&q["about_it"]));
    let few = |p: Value| -> Value {
        let keep = ["path", "caption", "session"].into_iter();
        let its = keep.filter_map(|k| Some((k.to_owned(), p.get(k)?.clone())));
        its.collect::<Map<_, _>>().into()
    };
    let all = all.unwrap_or_default().into_iter().map(few);
    if q.is_object() {
        q["pictures"] = all.collect();
    }
}

/// The scripts that `stages` name, by name.
fn scripts(dir: &Path, stages: &[OldStage], unread: &mut Vec<String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let named = stages
        .iter()
        .filter_map(|s| s.check.split_whitespace().next());
    for name in named.filter(|n| Fact::of(n).is_none()) {
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-');
        if out.contains_key(name) || name.starts_with('.') || !name.chars().all(plain) {
            continue;
        }
        let checks = dir.join("checks");
        let inside = std::fs::symlink_metadata(&checks).is_ok_and(|m| m.is_dir());
        let text = || -> anyhow::Result<Option<String>> {
            let Some(mut f) = open(&checks, name, MAX_SCRIPT)?.filter(|_| inside) else {
                return Ok(None);
            };
            let mut text = String::new();
            f.read_to_string(&mut text)?;
            Ok(Some(text))
        };
        match text() {
            Ok(Some(text)) => drop(out.insert(name.to_owned(), text)),
            Ok(None) => {}
            Err(_) => unread.push(format!("the script {name}: no plain text file of its own")),
        }
    }
    out
}
